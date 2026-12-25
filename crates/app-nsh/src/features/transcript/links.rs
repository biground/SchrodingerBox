//! Deep-link parser and router for `thread://`, `sb://`, `workbench://`, annotation anchors,
//! local file links, and external URLs inside transcript messages (`WO-207`).

use std::path::Path;

use nsh_core::element::try_os;
use nsh_core::prelude::open_url;
use workbench_core::model::parse_workbench_anchor_url;

use crate::contracts::{FeatureCtx, UiIntent};
use crate::platform_open::reveal_file_in_os;
use crate::store::DirtyFlags;
use crate::theme::{TOAST_DEFAULT_DURATION, ToastTone};

/// Parsed transcript hyperlink classification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscriptLink<'a> {
    LocalThread(String),
    RemoteThread { host_id: String, thread_id: String },
    InvalidThread,
    AnnotationAnchor { item_id: &'a str, index: usize },
    LocalFile(String),
    External(&'a str),
}

/// Observable result returned by [`dispatch_transcript_link`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkDispatchOutcome {
    SelectedLocal(String),
    SelectedRemote { host_id: String, thread_id: String },
    RevealedAnchor { item_id: String, index: usize },
    OpenedLocalFile(String),
    OpenedExternal(String),
    NotFound(String),
}

/// Extracts `(local_thread_id, remote_(host_id, thread_id))` from any internal thread URI:
/// - `thread://<id>` / `thread://local/<id>` -> `(Some(id), None)`
/// - `thread://<host>/<id>` -> `(None, Some((host, id)))`
/// - `sb://local/threads/<id>` / `workbench://local/threads/<id>` -> `(Some(id), None)`
/// - `sb://<host>/threads/<id>` / `workbench://<host>/threads/<id>` -> `(None, Some((host, id)))`
pub fn parse_notice_uri_target(uri: &str) -> (Option<String>, Option<(String, String)>) {
    let trimmed = uri.trim();
    if let Some(rest) = trimmed.strip_prefix("thread://") {
        let rest = rest.trim().trim_matches('/');
        if rest.is_empty() {
            return (None, None);
        }
        if let Some((host, tid)) = rest.split_once('/') {
            let host = host.trim();
            let tid = tid.trim();
            if host.is_empty() || tid.is_empty() || tid.contains('/') {
                return (None, None);
            }
            if host.eq_ignore_ascii_case("local") {
                return (Some(tid.to_string()), None);
            }
            return (None, Some((host.to_string(), tid.to_string())));
        }
        return (Some(rest.to_string()), None);
    }

    if let Some(rest) = trimmed
        .strip_prefix("sb://")
        .or_else(|| trimmed.strip_prefix("workbench://"))
    {
        let rest = rest.trim().trim_matches('/');
        if let Some((host, after_threads)) = rest.split_once("/threads/") {
            let host = host.trim();
            let tid = after_threads.trim().trim_matches('/');
            if host.is_empty() || tid.is_empty() || tid.contains('/') {
                return (None, None);
            }
            if host.eq_ignore_ascii_case("local") {
                return (Some(tid.to_string()), None);
            }
            return (None, Some((host.to_string(), tid.to_string())));
        }
    }

    (None, None)
}

/// Parses a clicked transcript URL into a strongly typed [`TranscriptLink`].
pub fn parse_transcript_link(url: &str, allow_anchor_links: bool) -> TranscriptLink<'_> {
    let trimmed = url.trim();
    if trimmed.starts_with("thread://")
        || trimmed.starts_with("sb://")
        || trimmed.starts_with("workbench://")
    {
        if allow_anchor_links && let Some((item_id, index)) = parse_workbench_anchor_url(trimmed) {
            return TranscriptLink::AnnotationAnchor { item_id, index };
        }
        return match parse_notice_uri_target(trimmed) {
            (Some(id), _) => TranscriptLink::LocalThread(id),
            (_, Some((host_id, thread_id))) => TranscriptLink::RemoteThread { host_id, thread_id },
            _ => TranscriptLink::InvalidThread,
        };
    }

    if allow_anchor_links && let Some((item_id, index)) = parse_workbench_anchor_url(trimmed) {
        return TranscriptLink::AnnotationAnchor { item_id, index };
    }

    if let Some(file_path) = parse_local_file_url(trimmed) {
        return TranscriptLink::LocalFile(file_path);
    }

    TranscriptLink::External(trimmed)
}

fn parse_local_file_url(url: &str) -> Option<String> {
    if let Some(rest) = url.strip_prefix("file:///") {
        let decoded = percent_decode_basic(rest);
        if decoded.is_empty() {
            return None;
        }
        #[cfg(windows)]
        {
            return Some(decoded.replace('/', "\\"));
        }
        #[cfg(not(windows))]
        {
            return Some(format!("/{decoded}"));
        }
    }
    if let Some(rest) = url.strip_prefix("file://") {
        let decoded = percent_decode_basic(rest);
        if !decoded.is_empty() {
            return Some(decoded);
        }
    }
    None
}

fn percent_decode_basic(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

const fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Dispatches a clicked transcript URL through `FeatureCtx`'s typed intent bus and platform
/// openers, matching GPUI's `open_transcript_link` behavior.
pub fn dispatch_transcript_link(
    cx: &FeatureCtx,
    url: &str,
    allow_anchor_links: bool,
) -> LinkDispatchOutcome {
    match parse_transcript_link(url, allow_anchor_links) {
        TranscriptLink::LocalThread(thread_id) => {
            let exists = {
                let model = cx.store.model.borrow();
                model.threads.iter().any(|t| t.id == thread_id)
                    || model
                        .viewing_archived_thread
                        .as_ref()
                        .is_some_and(|t| t.id == thread_id)
            };
            if exists {
                cx.dispatch(UiIntent::SelectThread {
                    host_id: None,
                    shared_workspace_id: None,
                    thread_id: thread_id.clone(),
                    target_seq: None,
                });
                LinkDispatchOutcome::SelectedLocal(thread_id)
            } else {
                show_link_toast(cx, ToastTone::Info, "未找到对应会话");
                LinkDispatchOutcome::NotFound(thread_id)
            }
        }
        TranscriptLink::RemoteThread { host_id, thread_id } => {
            let shared_workspace_id = {
                let model = cx.store.model.borrow();
                model.remote_host_states.get(&host_id).and_then(|st| {
                    st.threads
                        .iter()
                        .find(|t| t.thread_id == thread_id)
                        .map(|t| t.shared_workspace_id.clone())
                })
            };
            cx.dispatch(UiIntent::SelectThread {
                host_id: Some(host_id.clone()),
                shared_workspace_id,
                thread_id: thread_id.clone(),
                target_seq: None,
            });
            LinkDispatchOutcome::SelectedRemote { host_id, thread_id }
        }
        TranscriptLink::InvalidThread => {
            show_link_toast(cx, ToastTone::Info, "未找到对应会话");
            LinkDispatchOutcome::NotFound(url.to_string())
        }
        TranscriptLink::AnnotationAnchor { item_id, index } => {
            let active = cx.store.signals.active_thread.get_untracked();
            let (host_id, thread_id) = match (
                active.local_thread_id,
                active.remote_host_id,
                active.remote_thread_id,
            ) {
                (Some(tid), _, _) => (None, tid),
                (None, Some(h), Some(tid)) => (Some(h), tid),
                _ => return LinkDispatchOutcome::NotFound(item_id.to_string()),
            };
            cx.dispatch(UiIntent::RevealAnnotation {
                host_id,
                thread_id,
                item_id: item_id.to_string(),
                annotation_id: format!("anchor-{index}"),
            });
            LinkDispatchOutcome::RevealedAnchor {
                item_id: item_id.to_string(),
                index,
            }
        }
        TranscriptLink::LocalFile(path) => {
            if let Err(err) = reveal_file_in_os(Path::new(&path)) {
                show_link_toast(cx, ToastTone::Warning, err);
            }
            LinkDispatchOutcome::OpenedLocalFile(path)
        }
        TranscriptLink::External(raw) => {
            if !raw.is_empty() && try_os().is_some() {
                let _ = open_url(raw.to_string());
            }
            LinkDispatchOutcome::OpenedExternal(raw.to_string())
        }
    }
}

fn show_link_toast(cx: &FeatureCtx, tone: ToastTone, msg: impl Into<String>) {
    let id = cx.store.toast.borrow_mut().show(tone, msg);
    cx.store.signals.toast_action.set(None);
    cx.store.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
    let mut dirty = DirtyFlags::default();
    dirty.toast = true;
    cx.store.commit_dirty(&dirty);
}
