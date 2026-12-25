//! `会话 -> 上下文` sub-tab: Token context window breakdown, editable next-send vs view-only
//! history mounted context, environment summary, parent/child session links, and quick actions
//! (`WO-211`, 1:1 parity with `crates/app/src/right_panel/mod.rs`).

use std::collections::BTreeSet;
use std::rc::Rc;

use nsh_core::prelude::*;
use workbench_core::model::{
    AgyBackgroundStatus, DelegationBadge, HarnessKind, ToolPayload, ToolStatus, TranscriptItem,
    WorkbenchStore, format_fork_origin_summary, infer_peer_transport_kind,
    sanitize_reference_short_label,
};
use workbench_core::theme::SignalPriority;

use crate::contracts::{DraftMutation, FeatureCtx, UiIntent};
use crate::theme::{NshTheme, current_theme, with_neutral_focus};
use crate::window::SettingsSection;

use super::files_library::extract_at_file_mentions;
use super::{WorkspaceController, show_workspace_toast};

/// Truthful, zero-leakage session context snapshot built from [`WorkbenchStore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RightPanelSessionContext {
    pub is_remote: bool,
    pub harness: HarnessKind,
    pub model_thinking_label: Option<String>,
    pub execution_mode_label: String,
    pub host_label: String,
    pub project_label: String,
    pub project_subpath: Option<String>,
    pub branch_label: String,
    pub branch_base_ref: Option<String>,
    pub session_id: Option<String>,
    pub native_session_id: Option<String>,
    pub native_session_file: Option<String>,
    pub fork_summary: Option<String>,
    pub parent_thread: Option<SessionLinkItem>,
    pub child_threads: Vec<SessionLinkItem>,
    pub agy_background: Option<AgyBackgroundStatus>,
    pub running_tools: Vec<RunningToolItem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionLinkItem {
    pub thread_id: String,
    pub host_id: Option<String>,
    pub shared_workspace_id: Option<String>,
    pub title: String,
    pub harness: HarnessKind,
    pub status_label: String,
    pub clickable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningToolItem {
    pub tool_item_id: String,
    pub tool_name: String,
    pub summary: String,
}

/// Builds a truthful, zero-leakage session context snapshot from `store`.
pub fn build_session_context(store: &WorkbenchStore) -> RightPanelSessionContext {
    let active_remote = store.active_remote_thread();
    let active_thread = store.active_display_thread();
    let is_remote = active_remote.is_some();
    let harness = store.active_harness();

    let model_thinking_label = active_thread.and_then(|t| {
        let model = t.model_id.as_deref().filter(|s| !s.trim().is_empty());
        let thinking = t.thinking_level.map(|lvl| lvl.label());
        match (model, thinking) {
            (Some(m), Some(th)) => Some(format!("{m} · {th}")),
            (Some(m), None) => Some(m.to_owned()),
            (None, Some(th)) => Some(th.to_owned()),
            (None, None) => None,
        }
    });

    let worktree = if !is_remote {
        active_thread.and_then(|t| store.thread_worktree_for(&t.id))
    } else {
        None
    };

    let execution_mode_label = if is_remote {
        "远程实时订阅（只读文件）".to_owned()
    } else if harness == HarnessKind::Agy {
        match store.active_agy_mode_view() {
            Some(view) => {
                let label = view
                    .available_modes
                    .iter()
                    .find(|m| m.id == view.mode_id)
                    .map(|m| m.name.as_str())
                    .unwrap_or(view.mode_id.as_str());
                if view.is_confirmed {
                    format!("{label}（ACP 已确认）")
                } else {
                    format!("{label}（草稿预设）")
                }
            }
            None => "默认".to_owned(),
        }
    } else if worktree.is_some() {
        "Worktree 隔离".to_owned()
    } else {
        "标准会话".to_owned()
    };

    let host_label = if let Some(remote) = active_remote {
        let transport = store
            .paired_peers
            .iter()
            .find(|p| p.host_id == remote.host_id)
            .map(|p| infer_peer_transport_kind(p).label());
        match transport {
            Some(t) => format!("{} ({}) · {t}", remote.host_display_name, remote.host_id),
            None => format!("{} ({})", remote.host_display_name, remote.host_id),
        }
    } else if let Some(ref local_id) = store.local_host_identity {
        format!("本机 · {}", local_id.host_id)
    } else {
        "本机 (Local)".to_owned()
    };

    let local_workspace = if !is_remote {
        store.active_thread_workspace()
    } else {
        None
    };

    let (project_label, project_subpath) = if let Some(remote) = active_remote {
        (remote.shared_workspace_id.clone(), None)
    } else if let Some(ws) = local_workspace {
        (ws.name.clone(), Some(ws.path.clone()))
    } else {
        ("未选择工作区".to_owned(), None)
    };

    let (branch_label, branch_base_ref) = if is_remote {
        ("远端工作区".to_owned(), None)
    } else if let Some(wt) = worktree {
        (wt.branch.clone(), wt.base_ref.clone())
    } else if local_workspace.is_some() {
        ("主工作区（未绑定 Worktree）".to_owned(), None)
    } else {
        ("-".to_owned(), None)
    };

    let session_id = if let Some(remote) = active_remote {
        Some(remote.summary.thread_id.clone())
    } else {
        active_thread.map(|t| t.id.clone())
    };

    let native_session_id = if let Some(remote) = active_remote {
        Some(format!(
            "thread://{}/{}",
            remote.host_id, remote.summary.thread_id
        ))
    } else {
        active_thread
            .and_then(|t| t.native_session_id.as_deref())
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
    };

    let native_session_file = if !is_remote {
        active_thread
            .and_then(|t| store.native_session_file_for(&t.id))
            .map(str::to_owned)
    } else {
        None
    };

    let fork_summary = if !is_remote {
        active_thread
            .and_then(|t| store.thread_fork_for(&t.id))
            .map(format_fork_origin_summary)
    } else {
        None
    };

    let parent_thread = active_thread.and_then(|t| {
        let pid = t.parent_thread_id.as_deref()?.trim();
        if pid.is_empty() {
            return None;
        }
        if let Some(remote) = active_remote {
            let remote_parent = store
                .remote_host_states
                .get(&remote.host_id)
                .and_then(|st| st.threads.iter().find(|cand| cand.thread_id == pid));
            if let Some(parent) = remote_parent {
                Some(SessionLinkItem {
                    thread_id: parent.thread_id.clone(),
                    host_id: Some(remote.host_id.clone()),
                    shared_workspace_id: Some(parent.shared_workspace_id.clone()),
                    title: parent.title.clone(),
                    harness: parent.harness,
                    status_label: parent.state.label().to_owned(),
                    clickable: true,
                })
            } else {
                Some(SessionLinkItem {
                    thread_id: pid.to_owned(),
                    host_id: Some(remote.host_id.clone()),
                    shared_workspace_id: Some(remote.shared_workspace_id.clone()),
                    title: format!("远端父会话 {pid}"),
                    harness: t.harness,
                    status_label: "远端".to_owned(),
                    clickable: false,
                })
            }
        } else if let Some(parent) = store.threads.iter().find(|cand| cand.id == pid) {
            Some(SessionLinkItem {
                thread_id: parent.id.clone(),
                host_id: None,
                shared_workspace_id: None,
                title: parent.title.clone(),
                harness: parent.harness,
                status_label: parent.state.label().to_owned(),
                clickable: true,
            })
        } else {
            Some(SessionLinkItem {
                thread_id: pid.to_owned(),
                host_id: None,
                shared_workspace_id: None,
                title: pid.to_owned(),
                harness: t.harness,
                status_label: "已归档".to_owned(),
                clickable: false,
            })
        }
    });

    let child_threads = if let Some(remote) = active_remote {
        store
            .remote_host_states
            .get(&remote.host_id)
            .map(|st| {
                st.threads
                    .iter()
                    .filter(|cand| {
                        cand.parent_thread_id.as_deref() == Some(remote.summary.thread_id.as_str())
                    })
                    .map(|child| SessionLinkItem {
                        thread_id: child.thread_id.clone(),
                        host_id: Some(remote.host_id.clone()),
                        shared_workspace_id: Some(child.shared_workspace_id.clone()),
                        title: child.title.clone(),
                        harness: child.harness,
                        status_label: child.state.label().to_owned(),
                        clickable: true,
                    })
                    .collect()
            })
            .unwrap_or_default()
    } else if let Some(current) = active_thread {
        store
            .threads
            .iter()
            .filter(|cand| cand.parent_thread_id.as_deref() == Some(current.id.as_str()))
            .map(|child| {
                let badge = child
                    .delegation_badge()
                    .map(DelegationBadge::label)
                    .unwrap_or_else(|| child.state.label());
                SessionLinkItem {
                    thread_id: child.id.clone(),
                    host_id: None,
                    shared_workspace_id: None,
                    title: child.title.clone(),
                    harness: child.harness,
                    status_label: badge.to_owned(),
                    clickable: true,
                }
            })
            .collect()
    } else {
        Vec::new()
    };

    let agy_background = if !is_remote {
        active_thread
            .filter(|t| t.harness == HarnessKind::Agy)
            .and_then(|t| store.agy_background_status_for(&t.id))
            .cloned()
    } else {
        None
    };

    let running_tools = active_thread
        .map(|t| {
            t.transcript
                .iter()
                .filter_map(|item| match item {
                    TranscriptItem::ToolCall(rec) if rec.status == ToolStatus::Running => {
                        Some(RunningToolItem {
                            tool_item_id: rec.id.clone(),
                            tool_name: rec.tool_name.clone(),
                            summary: rec.collapsed_summary(),
                        })
                    }
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();

    RightPanelSessionContext {
        is_remote,
        harness,
        model_thinking_label,
        execution_mode_label,
        host_label,
        project_label,
        project_subpath,
        branch_label,
        branch_base_ref,
        session_id,
        native_session_id,
        native_session_file,
        fork_summary,
        parent_thread,
        child_threads,
        agy_background,
        running_tools,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenSegmentKind {
    System,
    History,
    ToolOutput,
    CodeReference,
}

impl TokenSegmentKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::System => "系统指令",
            Self::History => "历史对话",
            Self::ToolOutput => "工具输出",
            Self::CodeReference => "代码引用",
        }
    }

    pub fn color(self, theme: &NshTheme) -> Hsla {
        match self {
            Self::System => theme.brand,
            Self::History => theme.signal(SignalPriority::Running).dot,
            Self::ToolOutput => theme.good,
            Self::CodeReference => theme.text_muted,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextTokenSegment {
    pub kind: TokenSegmentKind,
    pub tokens: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenWindowSource {
    HarnessReported,
    ModelCatalog,
    Unknown,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ContextTokenBreakdown {
    pub total_tokens: u64,
    pub window_tokens: u64,
    pub window_source: TokenWindowSource,
    pub utilization_pct: f32,
    pub is_estimated: bool,
    pub segments_estimated: bool,
    pub segments: [ContextTokenSegment; 4],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MountedContextOrigin {
    DraftAttachment,
    DraftText,
    History,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MountedContextAction {
    Remove,
    Locate,
    Hide,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountedContextKind {
    File { path: String },
    Skill { name: String },
    ThreadRef { uri: String, is_draft: bool },
    DraftImage { attachment_id: String },
    DraftFile { path: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountedContextItem {
    pub key: String,
    pub label: String,
    pub badge: &'static str,
    pub origin: MountedContextOrigin,
    pub action: MountedContextAction,
    pub locate_needle: Option<String>,
    pub kind: MountedContextKind,
}

/// Formats integer token counts with thousands separators (`12,460`, `128,000`).
pub fn format_tokens_with_commas(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (idx, ch) in s.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

/// Extracts `/skill` or `$skill` identifiers mentioned in drafts or user messages.
pub fn extract_skill_mentions(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let ch = bytes[i];
        if (ch == b'/' || ch == b'$') && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() {
                let b = bytes[end];
                if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
                    end += 1;
                } else {
                    break;
                }
            }
            if end > start {
                let next_is_sep = end == bytes.len()
                    || bytes[end].is_ascii_whitespace()
                    || matches!(bytes[end], b',' | b'.' | b':' | b';');
                let token = &text[start..end];
                if next_is_sep
                    && token.len() >= 2
                    && token.len() <= 48
                    && !token.chars().all(|c| c.is_ascii_digit())
                    && !out.iter().any(|existing| existing == token)
                {
                    out.push(token.to_owned());
                }
            }
            i = end;
            continue;
        }
        i += 1;
    }
    out
}

/// Builds a unique scope key for view-only dismissed history items.
pub fn context_dismiss_scope_key(store: &WorkbenchStore) -> String {
    if let Some(remote) = store.active_remote_thread() {
        format!(
            "remote::{}::{}::{}",
            remote.host_id, remote.shared_workspace_id, remote.summary.thread_id
        )
    } else if let Some(tid) = store.active_thread_id.as_deref() {
        format!("local::{tid}")
    } else {
        format!("draft::{}", store.active_workspace_id)
    }
}

/// Collects editable next-send draft items and view-only historical records for the active session.
pub fn collect_mounted_context_items(
    store: &WorkbenchStore,
    dismissed_history: Option<&BTreeSet<String>>,
) -> Vec<MountedContextItem> {
    let is_hidden_history = |k: &str| dismissed_history.is_some_and(|set| set.contains(k));
    let mut seen = BTreeSet::new();
    let mut items = Vec::new();

    let draft_key = store.active_composer_draft_key();
    let active_thread = store.active_display_thread();
    let draft_text = store.draft_for(draft_key.as_deref());

    for reference in store.draft_references_for(draft_key.as_deref()) {
        let key = format!("draft:ref:{}", reference.uri);
        if !seen.insert(key.clone()) {
            continue;
        }
        items.push(MountedContextItem {
            key,
            label: sanitize_reference_short_label(&reference.title),
            badge: "引用",
            origin: MountedContextOrigin::DraftAttachment,
            action: MountedContextAction::Remove,
            locate_needle: None,
            kind: MountedContextKind::ThreadRef {
                uri: reference.uri.clone(),
                is_draft: true,
            },
        });
    }

    for att in store.draft_images_for(draft_key.as_deref()) {
        let key = format!("draft:img:{}", att.id);
        if !seen.insert(key.clone()) {
            continue;
        }
        items.push(MountedContextItem {
            key,
            label: att.display_name(),
            badge: "图片",
            origin: MountedContextOrigin::DraftAttachment,
            action: MountedContextAction::Remove,
            locate_needle: None,
            kind: MountedContextKind::DraftImage {
                attachment_id: att.id.clone(),
            },
        });
    }

    for file in store.draft_files_for(draft_key.as_deref()) {
        let key = format!("draft:file:{}", file.path.to_ascii_lowercase());
        if !seen.insert(key.clone()) {
            continue;
        }
        items.push(MountedContextItem {
            key,
            label: file.path.clone(),
            badge: "附件",
            origin: MountedContextOrigin::DraftAttachment,
            action: MountedContextAction::Remove,
            locate_needle: None,
            kind: MountedContextKind::DraftFile {
                path: file.path.clone(),
            },
        });
    }

    for skill in extract_skill_mentions(draft_text) {
        let key = format!("draft_text:skill:{}", skill.to_ascii_lowercase());
        if !seen.insert(key.clone()) {
            continue;
        }
        let needle = if draft_text.contains(&format!("/{skill}")) {
            format!("/{skill}")
        } else {
            format!("${skill}")
        };
        items.push(MountedContextItem {
            key,
            label: format!("Skill · /{skill}"),
            badge: "草稿文本",
            origin: MountedContextOrigin::DraftText,
            action: MountedContextAction::Locate,
            locate_needle: Some(needle),
            kind: MountedContextKind::Skill { name: skill },
        });
    }

    for path in extract_at_file_mentions(draft_text) {
        let norm = path.replace('\\', "/");
        let key = format!("draft_text:file:{}", norm.to_ascii_lowercase());
        if !seen.insert(key.clone()) {
            continue;
        }
        items.push(MountedContextItem {
            key,
            label: norm.clone(),
            badge: "草稿文本",
            origin: MountedContextOrigin::DraftText,
            action: MountedContextAction::Locate,
            locate_needle: Some(format!("@{path}")),
            kind: MountedContextKind::File { path: norm },
        });
    }

    if let Some(thread) = active_thread {
        let mut hist_files = Vec::new();
        for item in &thread.transcript {
            match item {
                TranscriptItem::UserMessage {
                    content,
                    references,
                    ..
                } => {
                    for skill in extract_skill_mentions(content) {
                        let key = format!("hist:skill:{}", skill.to_ascii_lowercase());
                        if is_hidden_history(&key) || !seen.insert(key.clone()) {
                            continue;
                        }
                        items.push(MountedContextItem {
                            key,
                            label: format!("Skill · /{skill}"),
                            badge: "Skill",
                            origin: MountedContextOrigin::History,
                            action: MountedContextAction::Hide,
                            locate_needle: None,
                            kind: MountedContextKind::Skill { name: skill },
                        });
                    }
                    hist_files.extend(extract_at_file_mentions(content));
                    for reference in references {
                        let key = format!("hist:ref:{}", reference.uri);
                        if is_hidden_history(&key) || !seen.insert(key.clone()) {
                            continue;
                        }
                        items.push(MountedContextItem {
                            key,
                            label: sanitize_reference_short_label(&reference.title),
                            badge: "引用",
                            origin: MountedContextOrigin::History,
                            action: MountedContextAction::Hide,
                            locate_needle: None,
                            kind: MountedContextKind::ThreadRef {
                                uri: reference.uri.clone(),
                                is_draft: false,
                            },
                        });
                    }
                }
                TranscriptItem::ToolCall(rec) => {
                    if let ToolPayload::ReadResult { path, .. } = &rec.payload {
                        hist_files.push(path.clone());
                    }
                }
                _ => {}
            }
        }
        for path in hist_files {
            let norm = path.replace('\\', "/");
            let key = format!("hist:file:{}", norm.to_ascii_lowercase());
            if is_hidden_history(&key) || !seen.insert(key.clone()) {
                continue;
            }
            items.push(MountedContextItem {
                key,
                label: norm.clone(),
                badge: "文件",
                origin: MountedContextOrigin::History,
                action: MountedContextAction::Hide,
                locate_needle: None,
                kind: MountedContextKind::File { path: norm },
            });
        }
    }

    items
}

/// Computes the 4-bucket Token context window breakdown without fabricating unknown windows and
/// without letting UI-only hidden history items distort real Token counts.
pub fn compute_context_token_breakdown(
    store: &WorkbenchStore,
    _dismissed: Option<&BTreeSet<String>>,
) -> ContextTokenBreakdown {
    let metrics = store.active_turn_metrics();
    let (window_tokens, window_source) =
        if let Some(w) = metrics.context_window_tokens.filter(|&w| w > 0) {
            (w, TokenWindowSource::HarnessReported)
        } else if let Some(w) = store
            .selected_model()
            .and_then(|m| m.context_window_tokens)
            .filter(|&w| w > 0)
        {
            (w, TokenWindowSource::ModelCatalog)
        } else {
            (0, TokenWindowSource::Unknown)
        };

    let mounted = collect_mounted_context_items(store, None);
    let mut history_chars: u64 = 0;
    let mut tool_chars: u64 = 0;
    let mut ref_chars: u64 = (mounted.len() as u64) * 3_200;

    if let Some(thread) = store.active_display_thread() {
        for item in &thread.transcript {
            match item {
                TranscriptItem::UserMessage {
                    content,
                    annotations,
                    references,
                    images,
                    ..
                } => {
                    history_chars += content.len() as u64;
                    for ann in annotations {
                        ref_chars += (ann.quote.len() + ann.note.len()) as u64;
                    }
                    ref_chars += (references.len() as u64) * 2_000;
                    ref_chars += (images.len() as u64) * 3_500;
                }
                TranscriptItem::AssistantMessage { content, .. } => {
                    history_chars += content.len() as u64;
                }
                TranscriptItem::ToolCall(rec) => {
                    tool_chars += rec.summary.len() as u64;
                    match &rec.payload {
                        ToolPayload::Command {
                            command, output, ..
                        } => {
                            tool_chars += (command.len() + output.len()) as u64;
                        }
                        ToolPayload::Diff { files } => {
                            for f in files {
                                tool_chars += f.path.len() as u64;
                                for h in &f.hunks {
                                    for l in &h.lines {
                                        tool_chars += l.content.len() as u64;
                                    }
                                }
                            }
                        }
                        ToolPayload::ReadResult { path, preview, .. } => {
                            ref_chars += (path.len() + preview.len()) as u64;
                        }
                        ToolPayload::Text { detail } => {
                            tool_chars += detail.len() as u64;
                        }
                    }
                }
                TranscriptItem::Interaction { card, .. } => {
                    history_chars += card.summary.len() as u64;
                }
                TranscriptItem::SystemNotice { content, .. } => {
                    history_chars += content.len() as u64;
                }
            }
        }
    }

    let chars_to_tokens = |c: u64| c.div_ceil(4);
    let est_history = chars_to_tokens(history_chars);
    let est_tool = chars_to_tokens(tool_chars);
    let est_ref = chars_to_tokens(ref_chars);
    let has_content = est_history > 0 || est_tool > 0 || est_ref > 0;
    let est_system = if has_content { 2_400 } else { 0 };

    let (total_tokens, is_estimated, segments) = if let Some(reported) = metrics.context_used_tokens
    {
        if reported == 0 {
            (
                0,
                false,
                [
                    ContextTokenSegment {
                        kind: TokenSegmentKind::System,
                        tokens: 0,
                    },
                    ContextTokenSegment {
                        kind: TokenSegmentKind::History,
                        tokens: 0,
                    },
                    ContextTokenSegment {
                        kind: TokenSegmentKind::ToolOutput,
                        tokens: 0,
                    },
                    ContextTokenSegment {
                        kind: TokenSegmentKind::CodeReference,
                        tokens: 0,
                    },
                ],
            )
        } else {
            let w_sys = est_system.max(1_600);
            let w_hist = est_history.max(1);
            let w_tool = est_tool;
            let w_ref = est_ref;
            let weight_sum = (w_sys + w_hist + w_tool + w_ref).max(1);

            let sys_t = (reported.saturating_mul(w_sys)) / weight_sum;
            let tool_t = (reported.saturating_mul(w_tool)) / weight_sum;
            let ref_t = (reported.saturating_mul(w_ref)) / weight_sum;
            let hist_t = reported.saturating_sub(sys_t + tool_t + ref_t);

            (
                reported,
                false,
                [
                    ContextTokenSegment {
                        kind: TokenSegmentKind::System,
                        tokens: sys_t,
                    },
                    ContextTokenSegment {
                        kind: TokenSegmentKind::History,
                        tokens: hist_t,
                    },
                    ContextTokenSegment {
                        kind: TokenSegmentKind::ToolOutput,
                        tokens: tool_t,
                    },
                    ContextTokenSegment {
                        kind: TokenSegmentKind::CodeReference,
                        tokens: ref_t,
                    },
                ],
            )
        }
    } else {
        let total = est_system + est_history + est_tool + est_ref;
        (
            total,
            true,
            [
                ContextTokenSegment {
                    kind: TokenSegmentKind::System,
                    tokens: est_system,
                },
                ContextTokenSegment {
                    kind: TokenSegmentKind::History,
                    tokens: est_history,
                },
                ContextTokenSegment {
                    kind: TokenSegmentKind::ToolOutput,
                    tokens: est_tool,
                },
                ContextTokenSegment {
                    kind: TokenSegmentKind::CodeReference,
                    tokens: est_ref,
                },
            ],
        )
    };

    let utilization_pct = if window_tokens > 0 {
        (((total_tokens as f64) / (window_tokens as f64)) * 100.0).clamp(0.0, 100.0) as f32
    } else {
        0.0
    };

    ContextTokenBreakdown {
        total_tokens,
        window_tokens,
        window_source,
        utilization_pct,
        is_estimated,
        segments_estimated: true,
        segments,
    }
}

/// Generates a Markdown summary of the current session for clipboard export.
pub fn build_session_summary_markdown(store: &WorkbenchStore) -> String {
    let ctx = build_session_context(store);
    let breakdown = compute_context_token_breakdown(store, None);
    let title = store
        .active_display_thread()
        .map(|t| t.title.as_str())
        .unwrap_or("新会话");
    let mut out = format!("# 会话总结：{title}\n\n");
    out.push_str(&format!("- 引擎：{}\n", ctx.harness.label()));
    if let Some(model) = ctx.model_thinking_label {
        out.push_str(&format!("- 模型：{model}\n"));
    }
    out.push_str(&format!("- 执行模式：{}\n", ctx.execution_mode_label));
    out.push_str(&format!("- 主机：{}\n", ctx.host_label));
    out.push_str(&format!("- 项目：{}\n", ctx.project_label));
    out.push_str(&format!("- 分支：{}\n", ctx.branch_label));
    if let Some(sid) = ctx.session_id {
        out.push_str(&format!("- 会话 ID：`{sid}`\n"));
    }
    if breakdown.window_tokens > 0 {
        out.push_str(&format!(
            "- 上下文窗口：{} / {} ({:.1}%)\n",
            format_tokens_with_commas(breakdown.total_tokens),
            format_tokens_with_commas(breakdown.window_tokens),
            breakdown.utilization_pct
        ));
    } else {
        out.push_str(&format!(
            "- 上下文用量：{} Tokens（窗口未知）\n",
            format_tokens_with_commas(breakdown.total_tokens)
        ));
    }
    out
}

/// Renders the `会话 -> 上下文` sub-tab body.
pub fn render_context_subtab(cx: FeatureCtx, ctl: Rc<WorkspaceController>) -> AnyElement {
    let theme = current_theme();
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let hover_bg = theme.hover;

    let (
        thread_scope,
        dismissed_opt,
        breakdown,
        mounted,
        ctx_snap,
        copy_path_target,
        copy_path_label,
        summary_markdown,
    ) = {
        let model = cx.store.model.borrow();
        let scope = context_dismiss_scope_key(&model);
        let dismissed = ctl.dismissed_context_keys.borrow().get(&scope).cloned();
        let breakdown = compute_context_token_breakdown(&model, dismissed.as_ref());
        let mounted = collect_mounted_context_items(&model, dismissed.as_ref());
        let ctx_snap = build_session_context(&model);
        let wt_path = (!ctx_snap.is_remote)
            .then(|| {
                model
                    .active_display_thread()
                    .and_then(|t| model.thread_worktree_for(&t.id))
                    .map(|wt| wt.path.clone())
            })
            .flatten();
        let copy_label = if wt_path.is_some() {
            "复制 Worktree 路径"
        } else {
            "复制工作区路径"
        };
        let copy_target = wt_path.or_else(|| ctx_snap.project_subpath.clone());
        let summary = build_session_summary_markdown(&model);
        (
            scope,
            dismissed,
            breakdown,
            mounted,
            ctx_snap,
            copy_target,
            copy_label,
            summary,
        )
    };

    let hidden_count = dismissed_opt.as_ref().map_or(0, BTreeSet::len);
    let (next_send_items, history_items): (Vec<_>, Vec<_>) = mounted
        .into_iter()
        .partition(|item| item.origin != MountedContextOrigin::History);
    let copied_key = ctl.copied_key.borrow().clone();
    let path_copied = copied_key.as_deref() == Some("context-worktree-path");

    let total_prefix = if breakdown.is_estimated {
        "约 "
    } else {
        "引擎上报 "
    };
    let window_label = match breakdown.window_source {
        TokenWindowSource::Unknown => "窗口未知".to_owned(),
        TokenWindowSource::HarnessReported | TokenWindowSource::ModelCatalog => {
            format!("/ {}", format_tokens_with_commas(breakdown.window_tokens))
        }
    };
    let pct_label = match breakdown.window_source {
        TokenWindowSource::Unknown => "—".to_owned(),
        TokenWindowSource::HarnessReported | TokenWindowSource::ModelCatalog => {
            format!("{:.1}%", breakdown.utilization_pct)
        }
    };

    let render_mounted_row = |ix: usize,
                              group_tag: &'static str,
                              item: MountedContextItem,
                              cx_row: FeatureCtx,
                              ctl_row: Rc<WorkspaceController>,
                              scope_row: String| {
        let action_label = match item.action {
            MountedContextAction::Remove => "移除",
            MountedContextAction::Locate => "定位",
            MountedContextAction::Hide => "隐藏",
        };
        let key_rm = item.key.clone();
        let label_rm = item.label.clone();
        let kind_rm = item.kind.clone();
        let action_kind = item.action;
        let needle = item.locate_needle.clone();

        view()
            .test_id(&format!("context-mounted-{group_tag}-{ix}"))
            .w_full()
            .px(px(10.))
            .py(px(6.))
            .rounded(theme.r_control)
            .bg(theme.raised)
            .border_1()
            .border_color(theme.line)
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .child(
                view().flex_1().min_w(px(0.)).child(
                    text(SharedString::from(item.label))
                        .text_size(ui_font)
                        .text_color(theme.text)
                        .truncate(),
                ),
            )
            .child(
                view()
                    .px(px(6.))
                    .py(px(2.))
                    .rounded(theme.r_chip)
                    .bg(theme.inset)
                    .flex_shrink_0()
                    .child(
                        text(item.badge)
                            .text_size(ui_font)
                            .text_color(theme.text_muted),
                    ),
            )
            .child(with_neutral_focus(
                view()
                    .test_id(&format!("btn-context-unmount-{group_tag}-{ix}"))
                    .px(px(8.))
                    .py(px(3.))
                    .rounded(theme.r_chip)
                    .flex_shrink_0()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_press(move || match action_kind {
                        MountedContextAction::Remove => match &kind_rm {
                            MountedContextKind::ThreadRef {
                                uri,
                                is_draft: true,
                            } => {
                                cx_row.dispatch(UiIntent::MutateDraft {
                                    target_owner: None,
                                    expected_version: None,
                                    mutation: DraftMutation::RemoveReference(uri.clone()),
                                });
                            }
                            MountedContextKind::DraftImage { attachment_id } => {
                                cx_row.dispatch(UiIntent::MutateDraft {
                                    target_owner: None,
                                    expected_version: None,
                                    mutation: DraftMutation::RemoveImage(attachment_id.clone()),
                                });
                            }
                            MountedContextKind::DraftFile { path } => {
                                cx_row.dispatch(UiIntent::MutateDraft {
                                    target_owner: None,
                                    expected_version: None,
                                    mutation: DraftMutation::RemoveFile(path.clone()),
                                });
                            }
                            _ => {}
                        },
                        MountedContextAction::Locate => {
                            cx_row.dispatch(UiIntent::Custom {
                                domain: "composer",
                                action: "focus_locate".to_owned(),
                                payload: needle.clone(),
                            });
                        }
                        MountedContextAction::Hide => {
                            ctl_row.dismiss_context_item(scope_row.clone(), key_rm.clone());
                            show_workspace_toast(
                                &cx_row.store,
                                crate::theme::ToastTone::Info,
                                format!("已隐藏历史记录（仅当前视图）：{label_rm}"),
                            );
                        }
                    })
                    .child(
                        text(action_label)
                            .text_size(ui_font)
                            .text_color(theme.text_muted),
                    ),
                &theme,
            ))
    };

    let ctl_restore = Rc::clone(&ctl);
    let scope_restore = thread_scope.clone();
    let cx_monitor = cx.clone();
    let ctl_export = Rc::clone(&ctl);
    let cx_export = cx.clone();

    let mut body = scroll()
        .test_id("workspace-context-scroll")
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .px(px(12.))
        .flex()
        .flex_col()
        // Section 1: Token Context Window
        .child(
            view()
                .test_id("context-section-tokens")
                .w_full()
                .py(px(14.))
                .border_b_1()
                .border_color(theme.line)
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(
                    view()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            text("上下文窗口")
                                .text_size(ui_font)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text),
                        )
                        .child(
                            view()
                                .px(px(8.))
                                .py(px(2.))
                                .rounded(theme.r_chip)
                                .bg(theme.inset)
                                .border_1()
                                .border_color(theme.line)
                                .child(
                                    text(if breakdown.is_estimated {
                                        "总量约估 · 估算分布"
                                    } else {
                                        "总量实报 · 估算分布"
                                    })
                                    .text_size(ui_font)
                                    .text_color(theme.text_muted),
                                ),
                        ),
                )
                .child(
                    view()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            view()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    text(SharedString::from(format!(
                                        "{total_prefix}{}",
                                        format_tokens_with_commas(breakdown.total_tokens)
                                    )))
                                    .font_family(theme.fonts.mono_stack.clone())
                                    .text_size(ui_font)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.text),
                                )
                                .child(
                                    text(SharedString::from(window_label))
                                        .font_family(theme.fonts.mono_stack.clone())
                                        .text_size(ui_font)
                                        .text_color(theme.text_muted),
                                ),
                        )
                        .child(
                            text(SharedString::from(pct_label))
                                .font_family(theme.fonts.mono_stack.clone())
                                .text_size(ui_font)
                                .text_color(theme.text_muted),
                        ),
                )
                // Stacked bar
                .child(
                    view()
                        .test_id("context-token-bar")
                        .w_full()
                        .h(px(10.))
                        .rounded(px(4.))
                        .bg(theme.inset)
                        .border_1()
                        .border_color(theme.line)
                        .overflow_hidden()
                        .flex()
                        .flex_row()
                        .gap(px(2.))
                        .children(breakdown.segments.into_iter().filter_map(|seg| {
                            let denom = if breakdown.window_tokens > 0 {
                                breakdown.window_tokens
                            } else {
                                breakdown.total_tokens
                            };
                            if seg.tokens == 0 || denom == 0 {
                                return None;
                            }
                            let frac =
                                ((seg.tokens as f64) / (denom as f64)).clamp(0.015, 1.0) as f32;
                            Some(view().h_full().w(relative(frac)).bg(seg.kind.color(&theme)))
                        })),
                )
                // Legend rows
                .child(view().w_full().flex().flex_col().gap(px(6.)).children(
                    breakdown.segments.into_iter().map(|seg| {
                        view()
                            .w_full()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                view()
                                    .w(px(8.))
                                    .h(px(8.))
                                    .rounded_full()
                                    .flex_shrink_0()
                                    .bg(seg.kind.color(&theme)),
                            )
                            .child(
                                view().flex_1().min_w(px(0.)).child(
                                    text(seg.kind.label())
                                        .text_size(ui_font)
                                        .text_color(theme.text_muted),
                                ),
                            )
                            .child(
                                text(SharedString::from(format_tokens_with_commas(seg.tokens)))
                                    .font_family(theme.fonts.mono_stack.clone())
                                    .text_size(ui_font)
                                    .text_color(theme.text),
                            )
                    }),
                )),
        )
        // Section 2A: Next-send editable draft items
        .child(
            view()
                .test_id("context-section-next-send")
                .w_full()
                .py(px(14.))
                .border_b_1()
                .border_color(theme.line)
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    view()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            text("下次发送")
                                .text_size(ui_font)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text),
                        )
                        .child(
                            view()
                                .px(px(6.))
                                .py(px(1.))
                                .rounded(theme.r_chip)
                                .bg(theme.hover)
                                .child(
                                    text(SharedString::from(next_send_items.len().to_string()))
                                        .text_size(ui_font)
                                        .text_color(theme.text_muted),
                                ),
                        ),
                )
                .when(next_send_items.is_empty(), |sec| {
                    sec.child(
                        text("草稿暂无附加图片、文件、引用或指令（可使用 @ 或 / 添加）")
                            .text_size(ui_font)
                            .text_color(theme.text_muted)
                            .whitespace_normal(),
                    )
                })
                .children(next_send_items.into_iter().enumerate().map(|(ix, item)| {
                    render_mounted_row(
                        ix,
                        "draft",
                        item,
                        cx.clone(),
                        Rc::clone(&ctl),
                        thread_scope.clone(),
                    )
                })),
        )
        // Section 2B: History records (view-only hide)
        .child(
            view()
                .test_id("context-section-history")
                .w_full()
                .py(px(14.))
                .border_b_1()
                .border_color(theme.line)
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    view()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            view()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    text("会话中出现过")
                                        .text_size(ui_font)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.text),
                                )
                                .child(
                                    view()
                                        .px(px(6.))
                                        .py(px(1.))
                                        .rounded(theme.r_chip)
                                        .bg(theme.hover)
                                        .child(
                                            text(SharedString::from(
                                                history_items.len().to_string(),
                                            ))
                                            .text_size(ui_font)
                                            .text_color(theme.text_muted),
                                        ),
                                ),
                        )
                        .when(hidden_count > 0, |row| {
                            row.child(with_neutral_focus(
                                view()
                                    .test_id("btn-context-restore-hidden")
                                    .px(px(8.))
                                    .py(px(3.))
                                    .rounded(theme.r_control)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .on_press(move || {
                                        ctl_restore.restore_dismissed_context(&scope_restore);
                                    })
                                    .child(
                                        text(SharedString::from(format!(
                                            "恢复隐藏 {hidden_count} 项"
                                        )))
                                        .text_size(ui_font)
                                        .text_color(theme.brand),
                                    ),
                                &theme,
                            ))
                        }),
                )
                .when(history_items.is_empty(), |sec| {
                    sec.child(
                        text(if hidden_count > 0 {
                            "历史记录已在当前视图隐藏（不影响模型上下文与 Token）"
                        } else {
                            "历史消息中尚未记录文件、Skill 或会话引用"
                        })
                        .text_size(ui_font)
                        .text_color(theme.text_muted)
                        .whitespace_normal(),
                    )
                })
                .children(history_items.into_iter().enumerate().map(|(ix, item)| {
                    render_mounted_row(
                        ix,
                        "hist",
                        item,
                        cx.clone(),
                        Rc::clone(&ctl),
                        thread_scope.clone(),
                    )
                })),
        );

    // Optional parent/child hierarchy links
    if ctx_snap.parent_thread.is_some() || !ctx_snap.child_threads.is_empty() {
        let mut links_sec = view()
            .test_id("context-section-hierarchy")
            .w_full()
            .py(px(14.))
            .border_b_1()
            .border_color(theme.line)
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                text("父子会话关系")
                    .text_size(ui_font)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text),
            );

        if let Some(parent) = ctx_snap.parent_thread.clone() {
            let cx_p = cx.clone();
            links_sec = links_sec.child(render_session_link_row(
                &theme,
                ui_font,
                "context-parent-link",
                "父会话",
                parent,
                cx_p,
            ));
        }
        for (ix, child) in ctx_snap.child_threads.clone().into_iter().enumerate() {
            let cx_c = cx.clone();
            links_sec = links_sec.child(render_session_link_row(
                &theme,
                ui_font,
                &format!("context-child-link-{ix}"),
                "子会话",
                child,
                cx_c,
            ));
        }
        body = body.child(links_sec);
    }

    // Section 3: Environment Summary + Quick Actions (includes `查看系统监控 ↗` -> SettingsSection::Monitor)
    let mut env_card = view()
        .test_id("context-env-summary")
        .w_full()
        .p(px(10.))
        .rounded(theme.r_shell)
        .bg(theme.inset)
        .border_1()
        .border_color(theme.line)
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(info_kv_row(
            &theme,
            ui_font,
            "引擎",
            ctx_snap.harness.label().to_owned(),
            false,
        ))
        .when_some(ctx_snap.model_thinking_label.clone(), |c, model| {
            c.child(info_kv_row(&theme, ui_font, "模型", model, true))
        })
        .child(info_kv_row(
            &theme,
            ui_font,
            "模式",
            ctx_snap.execution_mode_label.clone(),
            false,
        ))
        .child(info_kv_row(
            &theme,
            ui_font,
            "分支",
            ctx_snap.branch_label.clone(),
            true,
        ))
        .child(info_kv_row(
            &theme,
            ui_font,
            "主机",
            ctx_snap.host_label.clone(),
            true,
        ));

    if let Some(ref fork_info) = ctx_snap.fork_summary {
        env_card = env_card.child(info_kv_row(
            &theme,
            ui_font,
            "分叉",
            fork_info.clone(),
            false,
        ));
    }

    let mut shortcuts = view()
        .test_id("context-section-shortcuts")
        .w_full()
        .py(px(14.))
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            text("快捷操作")
                .text_size(ui_font)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text),
        )
        .child(env_card);

    if let Some(target_path) = copy_path_target {
        let ctl_cp = Rc::clone(&ctl);
        let cx_cp = cx.clone();
        shortcuts = shortcuts.child(with_neutral_focus(
            view()
                .test_id("btn-context-copy-worktree-path")
                .w_full()
                .px(px(10.))
                .py(px(8.))
                .rounded(theme.r_control)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || {
                    ctl_cp.copy_text_with_toast(
                        &cx_cp,
                        "context-worktree-path".to_owned(),
                        target_path.clone(),
                        "已复制路径到剪贴板",
                    );
                })
                .child(
                    text(if path_copied {
                        "✓ 已复制路径"
                    } else {
                        copy_path_label
                    })
                    .text_size(ui_font)
                    .text_color(if path_copied {
                        theme.good_ink
                    } else {
                        theme.text
                    }),
                ),
            &theme,
        ));
    }

    shortcuts = shortcuts
        .child(with_neutral_focus(
            view()
                .test_id("btn-context-export-summary")
                .w_full()
                .px(px(10.))
                .py(px(8.))
                .rounded(theme.r_control)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || {
                    ctl_export.copy_text_with_toast(
                        &cx_export,
                        "context-export-summary".to_owned(),
                        summary_markdown.clone(),
                        "已导出会话总结到剪贴板",
                    );
                })
                .child(
                    text("导出会话总结")
                        .text_size(ui_font)
                        .text_color(theme.text),
                ),
            &theme,
        ))
        .child(with_neutral_focus(
            view()
                .test_id("btn-session-open-monitor")
                .w_full()
                .px(px(10.))
                .py(px(8.))
                .rounded(theme.r_control)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || {
                    cx_monitor.dispatch(UiIntent::OpenSettings(SettingsSection::Monitor));
                })
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    text("查看系统监控 ↗")
                        .text_size(ui_font)
                        .text_color(theme.text),
                )
                .child(text("›").text_size(ui_font).text_color(theme.text_faint)),
            &theme,
        ));

    body.child(shortcuts).into_element()
}

fn render_session_link_row(
    theme: &NshTheme,
    ui_font: Points,
    test_id: &str,
    role_label: &'static str,
    item: SessionLinkItem,
    cx: FeatureCtx,
) -> AnyElement {
    let hover_bg = theme.hover;
    let clickable = item.clickable;
    let host_id = item.host_id.clone();
    let sw_id = item.shared_workspace_id.clone();
    let tid = item.thread_id.clone();

    let row = view()
        .test_id(test_id)
        .w_full()
        .px(px(10.))
        .py(px(6.))
        .rounded(theme.r_control)
        .bg(theme.raised)
        .border_1()
        .border_color(theme.line)
        .when(clickable, |el| {
            el.cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || {
                    cx.dispatch(UiIntent::SelectThread {
                        host_id: host_id.clone(),
                        shared_workspace_id: sw_id.clone(),
                        thread_id: tid.clone(),
                        target_seq: None,
                    });
                })
        })
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            view().flex_1().min_w(px(0.)).child(
                text(SharedString::from(format!("{role_label} · {}", item.title)))
                    .text_size(ui_font)
                    .text_color(theme.text)
                    .truncate(),
            ),
        )
        .child(
            text(SharedString::from(item.status_label))
                .text_size(ui_font)
                .text_color(theme.text_muted),
        );

    with_neutral_focus(row, theme).into_element()
}

fn info_kv_row(
    theme: &NshTheme,
    ui_font: Points,
    label: &'static str,
    value: String,
    mono: bool,
) -> AnyElement {
    let val_el = if mono {
        text(SharedString::from(value))
            .font_family(theme.fonts.mono_stack.clone())
            .text_size(ui_font)
            .text_color(theme.text_muted)
            .truncate()
    } else {
        text(SharedString::from(value))
            .text_size(ui_font)
            .text_color(theme.text_muted)
            .truncate()
    };

    view()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(10.))
        .child(
            view()
                .flex_shrink_0()
                .child(text(label).text_size(ui_font).text_color(theme.text_faint)),
        )
        .child(view().min_w(px(0.)).child(val_el))
        .into_element()
}
