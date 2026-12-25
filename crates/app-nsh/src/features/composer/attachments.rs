//! Composer attachments, 6-group chips, annotation shelf, `DraggedThreadRef` drop handling,
//! OS external file drop filtering, clipboard image/file paste, and remote-create verification
//! acknowledgement controls (`WO-208`, `DECISION-MEMO §5.3`, `R4 §4`).

use std::path::{Path, PathBuf};
use std::rc::Rc;

use nsh_core::prelude::*;
use workbench_core::model::{
    DraftAnnotation, DraftPayload, FilePathAttachment, ImageAttachment, MAX_IMAGES_PER_MESSAGE,
    MAX_TOTAL_IMAGE_ATTACHMENT_BYTES, ThreadReference, attachments_dir_for_db_path,
    ingest_image_bytes, is_supported_image_file_extension, sanitize_reference_short_label,
};
use workbench_core::theme::SignalPriority;

use crate::contracts::{
    DraftMutation, DraftTarget, DraggedThreadRef, FeatureCtx, UiIntent, is_diff_annotation,
};
use crate::runtime::bootstrap_snapshot;
use crate::store::{PendingCreateLifecycle, PendingCreateOrigin, UiStore};
use crate::theme::NshTheme;

use super::slash::ConfirmedSlashCommand;
use super::state::ComposerRuntime;

/// Builds a `CanDrop` predicate accepting ONLY in-window [`DraggedThreadRef`] payloads (`§5.3`).
pub fn thread_ref_can_drop() -> CanDrop {
    CanDrop::new(|value: &DragValue| value.downcast_ref::<DraggedThreadRef>().is_some())
}

/// Resolves the **current** writable composer draft target (`DraftTarget::LocalNewThread` for
/// blank local draft, `DraftTarget::Thread(key)` for existing local/remote or remote-new draft).
pub fn current_writable_draft_target(store: &UiStore) -> DraftTarget {
    match store.model.borrow().active_composer_draft_key() {
        None => DraftTarget::LocalNewThread,
        Some(owner) => DraftTarget::Thread(owner),
    }
}

/// Handles dropping a [`DraggedThreadRef`] onto either the empty-state composer or bottom dock:
/// - Reads the **current** writable draft owner (never stale capture).
/// - Dispatches `UiIntent::AttachReference` (deduplicated via `matches_same_thread`).
/// - NEVER alters draft text, selection, caret, or IME composition (`§5.3`).
pub fn handle_dropped_thread_ref(
    cx: &FeatureCtx,
    runtime: &ComposerRuntime,
    reference: ThreadReference,
) -> bool {
    if *cx.store.shutdown_closing.borrow() {
        return false;
    }
    {
        let model = cx.store.model.borrow();
        if model.viewing_archived_thread.is_some() {
            return false;
        }
        // Duplicate check via `matches_same_thread` (store also deduplicates).
        let owner = model.active_composer_draft_key();
        if model
            .draft_references_for(owner.as_deref())
            .iter()
            .any(|existing| existing.matches_same_thread(&reference))
        {
            runtime.state.borrow_mut().drag_over_thread_ref = false;
            runtime.bump_local();
            return false;
        }
    }

    let target = current_writable_draft_target(&cx.store);
    cx.dispatch(UiIntent::AttachReference {
        target_thread_id: target.into_target_owner(),
        reference,
    });
    runtime.state.borrow_mut().drag_over_thread_ref = false;
    runtime.bump_local();
    true
}

/// Parses an OS `file://` URL into a local [`PathBuf`], strictly rejecting `thread://`, `sb://`,
/// `http://`, and `https://` URIs so internal thread links are NEVER mistaken for local files (`§5.3`).
pub fn parse_dropped_file_uri(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("thread://")
        || lower.starts_with("sb://")
        || lower.starts_with("http://")
        || lower.starts_with("https://")
    {
        return None;
    }
    let without_scheme = if let Some(rest) = trimmed.strip_prefix("file:///") {
        // Windows `file:///C:/foo` -> `C:/foo`; POSIX `file:///tmp/a` -> `/tmp/a`.
        let decoded = percent_decode_utf8(rest);
        if decoded.as_bytes().get(1) == Some(&b':') {
            decoded
        } else {
            format!("/{decoded}")
        }
    } else if let Some(rest) = trimmed.strip_prefix("file://") {
        let decoded = percent_decode_utf8(rest);
        if let Some(after_local) = decoded.strip_prefix("localhost/") {
            if after_local.as_bytes().get(1) == Some(&b':') {
                after_local.to_owned()
            } else {
                format!("/{after_local}")
            }
        } else {
            format!("//{decoded}")
        }
    } else if Path::new(trimmed).is_absolute() {
        trimmed.to_owned()
    } else {
        return None;
    };

    let clean = without_scheme.trim();
    if clean.is_empty() {
        None
    } else {
        Some(PathBuf::from(clean))
    }
}

fn percent_decode_utf8(input: &str) -> String {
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

/// Resolves the attachments root directory alongside the active SQLite database (or temp fallback).
pub fn resolve_attachments_root() -> PathBuf {
    if let Some(snap) = bootstrap_snapshot()
        && let Some(db_path) = snap.db_path
    {
        return attachments_dir_for_db_path(&db_path);
    }
    std::env::temp_dir()
        .join("gpui-harness-workbench")
        .join("attachments")
}

/// Outcome summary returned by external file drop / clipboard paste processing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AttachmentIngestReport {
    pub attached_images: usize,
    pub attached_files: usize,
    pub rejected_reasons: Vec<String>,
}

/// Validates and ingests dropped OS URIs / paths into the active composer draft via `MutateDraft`.
///
/// Safety rules:
/// - Rejects `thread://`, `sb://`, `http://`, `https://` URIs completely.
/// - Remote composer targets reject image attachments and local file paths with clear notices.
/// - Image files respect `MAX_IMAGES_PER_MESSAGE` and `MAX_TOTAL_IMAGE_ATTACHMENT_BYTES`.
pub fn handle_external_file_uris(
    cx: &FeatureCtx,
    runtime: &ComposerRuntime,
    uris: &[String],
    attachments_root: &Path,
) -> AttachmentIngestReport {
    let mut report = AttachmentIngestReport::default();
    if *cx.store.shutdown_closing.borrow() || uris.is_empty() {
        return report;
    }

    let (is_remote, target, existing_images_count, existing_images_bytes) = {
        let model = cx.store.model.borrow();
        let owner = model.active_composer_draft_key();
        let imgs = model.draft_images_for(owner.as_deref());
        let bytes: u64 = imgs.iter().map(|i| i.byte_len).sum();
        let target = match owner {
            None => DraftTarget::LocalNewThread,
            Some(o) => DraftTarget::Thread(o),
        };
        (model.is_remote_composer_target(), target, imgs.len(), bytes)
    };
    let target_owner = target.into_target_owner();

    let mut cur_img_count = existing_images_count;
    let mut cur_img_bytes = existing_images_bytes;
    let now_ms = workbench_core::store::unix_epoch_ms();

    for raw_uri in uris {
        let Some(path) = parse_dropped_file_uri(raw_uri) else {
            continue;
        };
        let is_image = !path.is_dir() && is_supported_image_file_extension(&path);
        if is_image {
            if is_remote {
                report
                    .rejected_reasons
                    .push("远端会话暂不支持附加图片，已忽略拖入图片".to_owned());
                continue;
            }
            if cur_img_count >= MAX_IMAGES_PER_MESSAGE {
                report
                    .rejected_reasons
                    .push(format!("单条消息最多附加 {MAX_IMAGES_PER_MESSAGE} 张图片"));
                continue;
            }
            let Ok(raw_bytes) = std::fs::read(&path) else {
                report
                    .rejected_reasons
                    .push(format!("无法读取图片文件：{}", path.display()));
                continue;
            };
            let file_name = path.file_name().and_then(|n| n.to_str());
            match ingest_image_bytes(attachments_root, &raw_bytes, None, file_name, now_ms) {
                Ok(img) => {
                    if cur_img_bytes.saturating_add(img.byte_len)
                        > MAX_TOTAL_IMAGE_ATTACHMENT_BYTES as u64
                    {
                        report
                            .rejected_reasons
                            .push("当前草稿图片总大小超过 16 MiB 上限".to_owned());
                        continue;
                    }
                    cur_img_count += 1;
                    cur_img_bytes = cur_img_bytes.saturating_add(img.byte_len);
                    cx.dispatch(UiIntent::MutateDraft {
                        target_owner: target_owner.clone(),
                        expected_version: None,
                        mutation: DraftMutation::AttachImage(img),
                    });
                    report.attached_images += 1;
                }
                Err(err) => report.rejected_reasons.push(err),
            }
        } else {
            if is_remote {
                report
                    .rejected_reasons
                    .push("远端会话不支持直接挂载本机文件路径".to_owned());
                continue;
            }
            if let Some(file_att) = FilePathAttachment::from_path(&path) {
                cx.dispatch(UiIntent::MutateDraft {
                    target_owner: target_owner.clone(),
                    expected_version: None,
                    mutation: DraftMutation::AttachFile(file_att),
                });
                report.attached_files += 1;
            }
        }
    }

    if let Some(first_err) = report.rejected_reasons.first() {
        runtime.state.borrow_mut().local_notice = Some((true, first_err.clone()));
    }
    runtime.state.borrow_mut().drag_over_files = false;
    runtime.bump_local();
    report
}

/// Handles `Input::on_paste` for clipboard images (`paste.files`) and copied local files (`paste.uris`).
/// Plain text paste continues via native `PasteBehavior::Insert` so undo history stays intact.
pub fn handle_composer_paste_event(
    cx: &FeatureCtx,
    runtime: &ComposerRuntime,
    paste: &PasteEvent,
    attachments_root: &Path,
) -> AttachmentIngestReport {
    let mut report = AttachmentIngestReport::default();
    if *cx.store.shutdown_closing.borrow() {
        return report;
    }

    if !paste.uris.is_empty() {
        let uri_report = handle_external_file_uris(cx, runtime, &paste.uris, attachments_root);
        report.attached_images += uri_report.attached_images;
        report.attached_files += uri_report.attached_files;
        report.rejected_reasons.extend(uri_report.rejected_reasons);
    }

    if !paste.too_large.is_empty() {
        report
            .rejected_reasons
            .push("剪贴板图片体积超过限制，未附加".to_owned());
    }

    if !paste.files.is_empty() {
        let (is_remote, target, existing_count, existing_bytes) = {
            let model = cx.store.model.borrow();
            let owner = model.active_composer_draft_key();
            let imgs = model.draft_images_for(owner.as_deref());
            let target = match owner {
                None => DraftTarget::LocalNewThread,
                Some(o) => DraftTarget::Thread(o),
            };
            (
                model.is_remote_composer_target(),
                target,
                imgs.len(),
                imgs.iter().map(|i| i.byte_len).sum::<u64>(),
            )
        };
        if is_remote {
            report
                .rejected_reasons
                .push("远端会话暂不支持粘贴图片".to_owned());
        } else {
            let target_owner = target.into_target_owner();
            let mut cur_count = existing_count;
            let mut cur_bytes = existing_bytes;
            let now_ms = workbench_core::store::unix_epoch_ms();
            for pasted in &paste.files {
                if cur_count >= MAX_IMAGES_PER_MESSAGE {
                    report
                        .rejected_reasons
                        .push(format!("单条消息最多附加 {MAX_IMAGES_PER_MESSAGE} 张图片"));
                    break;
                }
                let hint = (!pasted.mime.trim().is_empty()).then_some(pasted.mime.as_str());
                let name = (!pasted.name.trim().is_empty()).then_some(pasted.name.as_str());
                match ingest_image_bytes(attachments_root, &pasted.data, hint, name, now_ms) {
                    Ok(img) => {
                        if cur_bytes.saturating_add(img.byte_len)
                            > MAX_TOTAL_IMAGE_ATTACHMENT_BYTES as u64
                        {
                            report
                                .rejected_reasons
                                .push("当前草稿图片总大小超过 16 MiB 上限".to_owned());
                            continue;
                        }
                        cur_count += 1;
                        cur_bytes = cur_bytes.saturating_add(img.byte_len);
                        cx.dispatch(UiIntent::MutateDraft {
                            target_owner: target_owner.clone(),
                            expected_version: None,
                            mutation: DraftMutation::AttachImage(img),
                        });
                        report.attached_images += 1;
                    }
                    Err(err) => report.rejected_reasons.push(err),
                }
            }
        }
    }

    if let Some(first_err) = report.rejected_reasons.first() {
        runtime.state.borrow_mut().local_notice = Some((true, first_err.clone()));
        runtime.bump_local();
    }
    report
}

/// Builds the explicit JSON payload for `UiIntent::Custom { domain: "composer", action: "acknowledge_unresolved_remote_creates", payload }`
/// targeting a specific `(host_id, shared_workspace_id)` without clearing unrelated errors (`R4 §4`).
pub fn format_acknowledge_remote_create_payload(
    host_id: &str,
    shared_workspace_id: &str,
) -> String {
    serde_json::json!({
        "host_id": host_id,
        "shared_workspace_id": shared_workspace_id,
    })
    .to_string()
}

/// Renders the remote-create verification banner distinguishing:
/// 1. "结束等待" (`finish_expired_create_verification` — releases single-flight slot while keeping
///    the unresolved disambiguation guard for late replies), vs.
/// 2. "确认无残留" (`acknowledge_unresolved_remote_creates` — explicitly clears only the specified
///    `(host_id, shared_workspace_id)` queue & keyed reminder once user verified the sidebar).
pub fn render_remote_create_verification_banner(
    cx: &FeatureCtx,
    theme: &NshTheme,
) -> Option<AnyElement> {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let sig = theme.signal(SignalPriority::Pending);

    // Case 1: active `PendingThreadCreate` in `ExpiredAwaitingVerification`.
    let expired_info = cx
        .store
        .pending_thread_create
        .borrow()
        .as_ref()
        .and_then(|p| {
            if let PendingCreateLifecycle::ExpiredAwaitingVerification { reason, .. } = &p.lifecycle
            {
                Some((
                    p.origin == PendingCreateOrigin::Remote,
                    p.host_id.clone(),
                    p.shared_workspace_id.clone(),
                    reason.clone(),
                ))
            } else {
                None
            }
        });
    if let Some((_is_remote, _host_id, _sw_id, reason)) = expired_info {
        let cx_finish = cx.clone();
        return Some(
            view()
                .test_id("composer-expired-create-banner")
                .w_full()
                .px(px(12.))
                .py(px(8.))
                .rounded(theme.r_control)
                .bg(sig.bg)
                .border_1()
                .border_color(sig.border)
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    text(SharedString::from(reason))
                        .text_size(ui_font)
                        .text_color(sig.ink)
                        .flex_1(),
                )
                .child(
                    view()
                        .test_id("btn-finish-expired-create-wait")
                        .px(px(10.))
                        .h(px(30.))
                        .rounded(theme.r_control)
                        .bg(theme.inset)
                        .border_1()
                        .border_color(sig.border)
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .on_press(move || {
                            cx_finish.dispatch(UiIntent::Custom {
                                domain: "composer",
                                action: "finish_expired_create_verification".to_owned(),
                                payload: None,
                            });
                        })
                        .child(text("结束等待").text_size(ui_font).text_color(theme.text)),
                )
                .into_element(),
        );
    }

    // Case 2: unresolved expired remote creates queued for the active remote workspace target.
    let active_remote_target = {
        let model = cx.store.model.borrow();
        model
            .remote_new_thread_draft
            .as_ref()
            .map(|d| (d.host_id.clone(), d.shared_workspace_id.clone()))
            .or_else(|| {
                cx.store
                    .transient
                    .borrow()
                    .remote_create_verification_notice
                    .clone()
            })
    };
    if let Some((host_id, sw_id)) = active_remote_target {
        let unresolved_count = cx
            .store
            .unresolved_expired_remote_creates
            .borrow()
            .get(&(host_id.clone(), sw_id.clone()))
            .map_or(0, |q| q.len());
        if unresolved_count > 0 {
            let cx_ack = cx.clone();
            let payload = format_acknowledge_remote_create_payload(&host_id, &sw_id);
            return Some(
                view()
                    .test_id("composer-unresolved-remote-create-banner")
                    .w_full()
                    .px(px(12.))
                    .py(px(8.))
                    .rounded(theme.r_control)
                    .bg(sig.bg)
                    .border_1()
                    .border_color(sig.border)
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        text(SharedString::from(format!(
                            "当前远端工作区有 {unresolved_count} 条未决过期新建；核对侧栏确认无残留后可清除保护"
                        )))
                        .text_size(ui_font)
                        .text_color(sig.ink)
                        .flex_1(),
                    )
                    .child(
                        view()
                            .test_id("btn-ack-unresolved-remote-creates")
                            .px(px(10.))
                            .h(px(30.))
                            .rounded(theme.r_control)
                            .bg(theme.inset)
                            .border_1()
                            .border_color(sig.border)
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .on_press(move || {
                                cx_ack.dispatch(UiIntent::Custom {
                                    domain: "composer",
                                    action: "acknowledge_unresolved_remote_creates".to_owned(),
                                    payload: Some(payload.clone()),
                                });
                            })
                            .child(
                                text("确认无残留")
                                    .text_size(ui_font)
                                    .text_color(theme.text),
                            ),
                    )
                    .into_element(),
            );
        }
    }

    None
}

/// Renders the annotation shelf (`render_annotation_shelf`) displaying quote-only excerpts and
/// noted annotations (with `StaleLocked` badges, reveal jump, and remove buttons).
pub fn render_annotation_shelf(
    cx: &FeatureCtx,
    runtime: &Rc<ComposerRuntime>,
    theme: &NshTheme,
    draft: &DraftPayload,
    target_owner: Option<String>,
) -> Option<AnyElement> {
    if draft.annotations.is_empty() {
        return None;
    }

    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let code_font = px(theme.typo.code_size.max(13.));
    let (collapsed, stale_ids) = {
        let st = runtime.state.borrow();
        let locked = st
            .stale_locks
            .get(&draft.draft_key)
            .map(|l| l.locked_annotation_ids.clone())
            .unwrap_or_default();
        (st.annotation_shelf_collapsed, locked)
    };

    let rt_toggle = Rc::clone(runtime);
    let active_host_thread = {
        let model = cx.store.model.borrow();
        if let Some(ref r) = model.active_remote_thread {
            (Some(r.host_id.clone()), Some(r.summary.thread_id.clone()))
        } else {
            (None, model.active_thread_id.clone())
        }
    };

    let mut shelf = view()
        .test_id("composer-annotation-shelf")
        .w_full()
        .px(px(10.))
        .py(px(6.))
        .rounded(theme.r_control)
        .bg(theme.annotation_amber_soft())
        .border_1()
        .border_color(theme.annotation_amber_line())
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(
            view()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .cursor_pointer()
                .on_press(move || {
                    let mut st = rt_toggle.state.borrow_mut();
                    st.annotation_shelf_collapsed = !st.annotation_shelf_collapsed;
                    drop(st);
                    rt_toggle.bump_local();
                })
                .child(
                    text(SharedString::from(format!(
                        "批注与摘录 ({}){}",
                        draft.annotations.len(),
                        if stale_ids.is_empty() {
                            ""
                        } else {
                            " · 含过期批注"
                        }
                    )))
                    .text_size(ui_font)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if stale_ids.is_empty() {
                        theme.annotation_amber_ink()
                    } else {
                        theme.bad_ink
                    }),
                )
                .child(
                    text(if collapsed { "展开" } else { "收起" })
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                ),
        );

    if !collapsed {
        let mut cards = view().flex().flex_col().gap(px(4.));
        for (idx, ann) in draft.annotations.iter().enumerate() {
            let is_stale = stale_ids.contains(&ann.id);
            let is_diff = is_diff_annotation(ann);
            let badge = if is_diff {
                format!("Diff #{}", idx + 1)
            } else if ann.is_quote_only() {
                format!("摘录 #{}", idx + 1)
            } else {
                format!("批注 #{}", idx + 1)
            };
            let cx_reveal = cx.clone();
            let ann_id_reveal = ann.id.clone();
            let item_id_reveal = ann.target_item_id.clone();
            let (host_rev, tid_rev) = active_host_thread.clone();

            let cx_remove = cx.clone();
            let rt_remove = Rc::clone(runtime);
            let ann_id_rm = ann.id.clone();
            let draft_key_rm = draft.draft_key.clone();
            let target_rm = target_owner.clone();

            cards = cards.child(
                view()
                    .test_id(&format!("composer-annotation-chip-{}", ann.id))
                    .px(px(8.))
                    .py(px(5.))
                    .rounded(theme.r_chip)
                    .bg(theme.raised)
                    .border_1()
                    .border_color(if is_stale {
                        theme.bad
                    } else {
                        theme.annotation_amber_line()
                    })
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.))
                            .cursor_pointer()
                            .on_press(move || {
                                if let Some(tid) = tid_rev.clone() {
                                    cx_reveal.dispatch(UiIntent::RevealAnnotation {
                                        host_id: host_rev.clone(),
                                        thread_id: tid,
                                        item_id: item_id_reveal.clone(),
                                        annotation_id: ann_id_reveal.clone(),
                                    });
                                }
                            })
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                text(SharedString::from(badge))
                                    .font_family(theme.fonts.mono_stack.clone())
                                    .text_size(code_font)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(if is_stale {
                                        theme.bad_ink
                                    } else {
                                        theme.annotation_amber_ink()
                                    }),
                            )
                            .when(is_stale, |row| {
                                row.child(
                                    text("已过期")
                                        .text_size(ui_font)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.bad_ink),
                                )
                            })
                            .child(
                                text(SharedString::from(if ann.is_quote_only() {
                                    ann.compact_quote(48)
                                } else {
                                    format!("{} — {}", ann.compact_quote(28), ann.compact_note(36))
                                }))
                                .text_size(ui_font)
                                .text_color(theme.text)
                                .truncate(),
                            ),
                    )
                    .child(
                        view()
                            .test_id(&format!("composer-annotation-rm-{}", ann.id))
                            .w(px(28.))
                            .h(px(28.))
                            .rounded(theme.r_chip)
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_press(move || {
                                rt_remove
                                    .state
                                    .borrow_mut()
                                    .unlock_stale_annotation(&draft_key_rm, &ann_id_rm);
                                cx_remove.dispatch(UiIntent::MutateDraft {
                                    target_owner: target_rm.clone(),
                                    expected_version: None,
                                    mutation: DraftMutation::RemoveAnnotation(ann_id_rm.clone()),
                                });
                                rt_remove.bump_local();
                            })
                            .child(text("×").text_size(ui_font).text_color(theme.text_muted)),
                    ),
            );
        }
        shelf = shelf.child(cards);
    }

    Some(shelf.into_element())
}

/// Renders all composer chip groups (confirmed slash, references, images, files) in one compact wrap row.
pub fn render_composer_chip_tray(
    cx: &FeatureCtx,
    runtime: &Rc<ComposerRuntime>,
    theme: &NshTheme,
    draft: &DraftPayload,
    confirmed_slash: Option<&ConfirmedSlashCommand>,
    is_remote: bool,
    target_owner: Option<String>,
) -> Option<AnyElement> {
    if confirmed_slash.is_none()
        && draft.references.is_empty()
        && draft.images.is_empty()
        && draft.files.is_empty()
    {
        return None;
    }

    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let code_font = px(theme.typo.code_size.max(13.));
    let mut row = view()
        .test_id("composer-chip-tray")
        .w_full()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.));

    // Group 1: Confirmed `/` slash command chip
    if let Some(cmd) = confirmed_slash {
        let rt_rm = Rc::clone(runtime);
        let dk = draft.draft_key.clone();
        row = row.child(
            view()
                .test_id("composer-confirmed-slash-chip")
                .h(px(30.))
                .px(px(8.))
                .rounded(theme.r_chip)
                .bg(theme.accent_soft)
                .border_1()
                .border_color(theme.brand.opacity(0.35))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .child(
                    text(SharedString::from(cmd.display_command()))
                        .font_family(theme.fonts.mono_stack.clone())
                        .text_size(code_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.accent_ink),
                )
                .child(
                    text(cmd.kind_badge())
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                )
                .child(
                    view()
                        .test_id("composer-confirmed-slash-remove")
                        .cursor_pointer()
                        .px(px(4.))
                        .on_press(move || {
                            rt_rm
                                .state
                                .borrow_mut()
                                .confirmed_slash_by_draft
                                .remove(&dk);
                            rt_rm.bump_local();
                        })
                        .child(text("×").text_size(ui_font).text_color(theme.text_muted)),
                ),
        );
    }

    // Group 2: ThreadReference chips (dragged or `@` mentioned)
    for reference in &draft.references {
        let cx_rm = cx.clone();
        let target_rm = target_owner.clone();
        let uri_rm = reference.uri.clone();
        let label = sanitize_reference_short_label(&reference.title);
        let pinned_badge = reference.pinned_badge_label();
        let remote_tag = reference
            .host_id
            .as_deref()
            .filter(|_| reference.is_remote())
            .map(|h| format!("@{h}"));

        row = row.child(
            view()
                .test_id(&format!("composer-ref-chip-{}", reference.thread_id))
                .h(px(30.))
                .px(px(8.))
                .rounded(theme.r_chip)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.))
                .when_some(remote_tag, |c, tag| {
                    c.child(
                        text(SharedString::from(tag))
                            .text_size(code_font)
                            .text_color(theme.text_muted),
                    )
                })
                .child(
                    text(SharedString::from(label))
                        .text_size(ui_font)
                        .text_color(theme.text),
                )
                .when_some(pinned_badge, |c, seq| {
                    c.child(
                        text(SharedString::from(seq))
                            .font_family(theme.fonts.mono_stack.clone())
                            .text_size(code_font)
                            .text_color(theme.accent_ink),
                    )
                })
                .child(
                    view()
                        .cursor_pointer()
                        .px(px(4.))
                        .on_press(move || {
                            cx_rm.dispatch(UiIntent::MutateDraft {
                                target_owner: target_rm.clone(),
                                expected_version: None,
                                mutation: DraftMutation::RemoveReference(uri_rm.clone()),
                            });
                        })
                        .child(text("×").text_size(ui_font).text_color(theme.text_muted)),
                ),
        );
    }

    // Group 3: ImageAttachment chips
    for image in &draft.images {
        let cx_rm = cx.clone();
        let target_rm = target_owner.clone();
        let img_id = image.id.clone();
        let label = format!("{} ({})", image.display_name(), image.format_size());
        row = row.child(
            view()
                .test_id(&format!("composer-img-chip-{}", image.id))
                .h(px(30.))
                .px(px(8.))
                .rounded(theme.r_chip)
                .bg(if is_remote {
                    theme.signal(SignalPriority::Error).bg
                } else {
                    theme.inset
                })
                .border_1()
                .border_color(if is_remote { theme.bad } else { theme.line })
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .child(
                    text(SharedString::from(label))
                        .text_size(ui_font)
                        .text_color(if is_remote { theme.bad_ink } else { theme.text }),
                )
                .child(
                    view()
                        .cursor_pointer()
                        .px(px(4.))
                        .on_press(move || {
                            cx_rm.dispatch(UiIntent::MutateDraft {
                                target_owner: target_rm.clone(),
                                expected_version: None,
                                mutation: DraftMutation::RemoveImage(img_id.clone()),
                            });
                        })
                        .child(text("×").text_size(ui_font).text_color(theme.text_muted)),
                ),
        );
    }

    // Group 4: FilePathAttachment chips
    for file in &draft.files {
        let cx_rm = cx.clone();
        let target_rm = target_owner.clone();
        let path_rm = file.path.clone();
        let prefix = if file.is_dir { "📁 " } else { "📄 " };
        let label = format!("{prefix}{}", file.display_name());
        row = row.child(
            view()
                .test_id("composer-file-chip")
                .h(px(30.))
                .px(px(8.))
                .rounded(theme.r_chip)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .child(
                    text(SharedString::from(label))
                        .font_family(theme.fonts.mono_stack.clone())
                        .text_size(code_font)
                        .text_color(theme.text),
                )
                .child(
                    view()
                        .cursor_pointer()
                        .px(px(4.))
                        .on_press(move || {
                            cx_rm.dispatch(UiIntent::MutateDraft {
                                target_owner: target_rm.clone(),
                                expected_version: None,
                                mutation: DraftMutation::RemoveFile(path_rm.clone()),
                            });
                        })
                        .child(text("×").text_size(ui_font).text_color(theme.text_muted)),
                ),
        );
    }

    Some(row.into_element())
}

/// Validates whether an image attachment slice satisfies local capacity caps.
pub fn can_attach_more_images(existing: &[ImageAttachment], next_bytes: u64) -> Result<(), String> {
    if existing.len() >= MAX_IMAGES_PER_MESSAGE {
        return Err(format!("单条消息最多附加 {MAX_IMAGES_PER_MESSAGE} 张图片"));
    }
    let total: u64 = existing.iter().map(|i| i.byte_len).sum();
    if total.saturating_add(next_bytes) > MAX_TOTAL_IMAGE_ATTACHMENT_BYTES as u64 {
        return Err("图片总体积超过 16 MiB 上限".to_owned());
    }
    Ok(())
}

/// Helper checking whether a draft carries any annotation referencing a Diff anchor.
pub fn draft_has_diff_annotation(annotations: &[DraftAnnotation]) -> bool {
    annotations.iter().any(is_diff_annotation)
}
