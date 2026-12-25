//! Cross-session Pending Approvals & Questions panel + read-only Compare View (`WO-211`).
//!
//! Architectural guarantees:
//! - Constructs exact per-request [`CardTargetContext`] (`local(thread_id)` or
//!   `remote(host_id, Some(shared_workspace_id), thread_id)`) and delegates rendering of live
//!   interaction cards to `cx.ports.cards.render_interaction_card` without cross-thread mixing.
//! - Isolates rejection reason drafts strictly per [`PendingTarget`] (`P1-7`), attaches notes
//!   exclusively to rejections (never approvals, `P2-9`), and shares the unified parent-layer
//!   `UiStore::shared_interaction_submissions` lock with `209` cards (`P1-07`).
//! - Uses `ui_font` (`>= 15px`) for all UI metadata including 4-tuple verification (`P2-12`),
//!   and `code_font` (`>= 13px`) strictly for command/diff code blocks.

use nsh_base::input;
use nsh_core::prelude::*;
use workbench_core::model::{
    ApprovalDetail, ApprovalTargetKind, InteractionCard, InteractionPayload,
    PendingInteractionKind, ThreadSummary, TranscriptItem, WorkbenchStore,
};
use workbench_core::theme::SignalPriority;

use crate::contracts::ports::InspectApprovalPayload;
use crate::contracts::{ApprovalDecision, CardTargetContext, FeatureCtx, UiIntent};
use crate::store::{ApprovalDispatchOutcome, SharedInteractionKey, SharedSubmissionState};
use crate::theme::{NshTheme, ToastTone, current_theme, with_neutral_focus};

use super::review_diff::render_unified_diff_readonly;
use super::{WorkspaceController, show_workspace_toast};

/// Exact 4-tuple coordinate binding one pending approval or question across local & remote hosts.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PendingTarget {
    pub host: String,
    pub workspace: String,
    pub thread: String,
    pub interaction: String,
    pub remote: bool,
}

/// Aggregated cross-session pending request entry shown in `审阅 -> 待处理`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingRequest {
    pub key: PendingTarget,
    pub name: String,
    pub title: String,
    pub subtitle: String,
    pub summary: String,
    pub kind: PendingInteractionKind,
}

fn local_host_id(store: &WorkbenchStore) -> String {
    store
        .local_host_identity
        .as_ref()
        .map_or_else(|| "local".to_owned(), |id| id.host_id.clone())
}

fn numbered_thread_title(store: &WorkbenchStore, thread: &ThreadSummary) -> String {
    if let Some(parent) = &thread.parent_thread_id {
        let index = store
            .threads
            .iter()
            .filter(|s| s.parent_thread_id.as_ref() == Some(parent))
            .position(|s| s.id == thread.id)
            .unwrap_or(0);
        format!("子会话 #{}", index + 1)
    } else {
        thread.title.clone()
    }
}

impl PendingTarget {
    /// Verifies that all 4 coordinates are non-empty and match a live pending approval in `store`.
    pub fn is_live_approval(&self, store: &WorkbenchStore) -> bool {
        if self.host.is_empty()
            || self.workspace.is_empty()
            || self.thread.is_empty()
            || self.interaction.is_empty()
        {
            return false;
        }
        collect_pending_requests(store)
            .iter()
            .any(|r| r.key == *self && r.kind == PendingInteractionKind::Approval)
    }

    /// Constructs the exact [`CardTargetContext`] targeting this request's own thread/host (`F5`).
    pub fn to_card_target_context(&self) -> CardTargetContext {
        if self.remote {
            CardTargetContext::remote(
                self.host.clone(),
                (!self.workspace.is_empty()).then(|| self.workspace.clone()),
                self.thread.clone(),
            )
        } else {
            CardTargetContext::local(self.thread.clone())
        }
    }

    /// Constructs the unified [`SharedInteractionKey`] shared across `209` cards and `211`
    /// Pending (`P1-07`).
    pub fn to_shared_interaction_key(&self) -> SharedInteractionKey {
        SharedInteractionKey {
            host_id: self.remote.then(|| self.host.clone()),
            shared_workspace_id: self.remote.then(|| self.workspace.clone()),
            thread_id: self.thread.clone(),
            interaction_id: self.interaction.clone(),
        }
    }
}

/// Decodes either the structured JSON [`InspectApprovalPayload`] (`213b` / `P1-06`) OR the legacy
/// pipe-delimited `host|workspace|thread|interaction` format emitted by `cards / inspect_approval`.
pub fn decode_inspect_approval_payload(raw: &str) -> Option<InspectApprovalPayload> {
    if let Some(decoded) = InspectApprovalPayload::decode(raw) {
        if !decoded.thread_id.trim().is_empty() && !decoded.interaction_id.trim().is_empty() {
            return Some(decoded);
        }
        return None;
    }
    let mut parts = raw.splitn(4, '|');
    let host_raw = parts.next()?.trim();
    let workspace_raw = parts.next()?.trim();
    let thread_id = parts.next()?.trim().to_owned();
    let interaction_id = parts.next()?.trim().to_owned();
    if thread_id.is_empty() || interaction_id.is_empty() {
        return None;
    }
    Some(InspectApprovalPayload {
        host_id: (!host_raw.is_empty()).then(|| host_raw.to_owned()),
        shared_workspace_id: (!workspace_raw.is_empty()).then(|| workspace_raw.to_owned()),
        thread_id,
        interaction_id,
    })
}

/// Finds an exact live pending request matching the 4-tuple [`InspectApprovalPayload`] (`P1-06`).
pub fn find_pending_request_by_quad(
    store: &WorkbenchStore,
    payload: &InspectApprovalPayload,
) -> Option<PendingRequest> {
    let all = collect_pending_requests(store);
    let host_opt = payload
        .host_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let ws_opt = payload
        .shared_workspace_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(host) = host_opt {
        if let Some(remote_hit) = all.iter().find(|req| {
            req.key.remote
                && req.key.host == host
                && ws_opt.is_none_or(|ws| req.key.workspace == ws)
                && req.key.thread == payload.thread_id
                && req.key.interaction == payload.interaction_id
        }) {
            return Some(remote_hit.clone());
        }
        // Fallback when caller explicitly encoded the local host identity in `host_id`.
        let local_host = local_host_id(store);
        if host == local_host || host == "local" {
            return all.into_iter().find(|req| {
                !req.key.remote
                    && ws_opt.is_none_or(|ws| req.key.workspace == ws)
                    && req.key.thread == payload.thread_id
                    && req.key.interaction == payload.interaction_id
            });
        }
        None
    } else {
        all.into_iter().find(|req| {
            !req.key.remote
                && ws_opt.is_none_or(|ws| req.key.workspace == ws)
                && req.key.thread == payload.thread_id
                && req.key.interaction == payload.interaction_id
        })
    }
}

/// Atomically withdraws an unaccepted queued approval command from `pending_backpressure`
/// directly from `211` Pending detail (`B04`), restoring any backed-up rejection note (`N05`)
/// and surfacing clear feedback so the user can change or retry their decision even after the
/// transient 5s backpressure Toast has expired.
pub fn withdraw_pending_queued_approval(
    cx: &FeatureCtx,
    ctl: &WorkspaceController,
    key: &PendingTarget,
) -> bool {
    let shared_key = key.to_shared_interaction_key();
    if !cx.store.is_approval_queued_unaccepted(&shared_key) {
        return false;
    }
    let withdrawn = crate::bridge::dispatch::withdraw_queued_approval(&cx.store, &shared_key);
    if withdrawn {
        let _ = ctl.restore_failed_pending_reason_backups(&cx.store);
        show_workspace_toast(
            &cx.store,
            ToastTone::Info,
            "已撤回排队中的审批决定，可重新选择或重试",
        );
        ctl.bump_local();
    }
    withdrawn
}

/// Submits an approval/rejection decision from `211` Pending using the parent `UiStore` unified
/// [`SharedInteractionKey`] submission lock (`P1-07`):
/// - Rejects duplicates whenever `209` cards OR `211` Pending already has the same interaction
///   in flight;
/// - Independent interactions never block each other;
/// - Never clears the lock immediately after dispatch (released solely by `bridge/dispatch.rs`
///   and `bridge/reducer.rs` on immediate failure, disconnect, backpressure exhaustion, core
///   error, or resolution receipt).
pub fn try_submit_pending_approval(
    cx: &FeatureCtx,
    ctl: &WorkspaceController,
    key: &PendingTarget,
    approved: bool,
) -> bool {
    let _ = ctl.restore_failed_pending_reason_backups_silent(&cx.store);
    let shared_key = key.to_shared_interaction_key();
    if cx.store.is_interaction_submitting(&shared_key) {
        return false;
    }

    // P2-9: approval NEVER carries a rejection reason note.
    // P2-3 / N05: read draft non-destructively BEFORE dispatch; back up the submitted rejection
    // note until confirmed `InteractionResolved` / `RemoteInteractionResolved` so async
    // backpressure exhaustion, disconnect, withdrawal, or `CoreEvent::Error` restores it safely.
    let note = if approved {
        None
    } else {
        let raw = ctl.pending_reason_draft_for(key);
        let trimmed = raw.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    };

    let prev_receipt_seq = cx.store.transient.borrow().approval_dispatch_seq;
    let prev_disconnected = *cx.store.transport_disconnected.borrow();
    let prev_exhausted_len = cx.store.exhausted_backpressure.borrow().len();

    cx.dispatch(UiIntent::ResolveApproval(ApprovalDecision {
        host_id: key.remote.then(|| key.host.clone()),
        shared_workspace_id: key.remote.then(|| key.workspace.clone()),
        thread_id: key.thread.clone(),
        interaction_id: key.interaction.clone(),
        approved,
        for_session: false,
        note: note.clone(),
    }));

    let latest_receipt = {
        let tr = cx.store.transient.borrow();
        if tr.approval_dispatch_seq > prev_receipt_seq {
            tr.last_approval_dispatch_receipt.clone()
        } else {
            None
        }
    };

    if let Some(receipt) = latest_receipt {
        match receipt.outcome {
            ApprovalDispatchOutcome::Accepted | ApprovalDispatchOutcome::QueuedBackpressure => {
                if !approved {
                    if let Some(trimmed_note) = note {
                        let token = cx.store.interaction_submission_attempt_token(&shared_key);
                        ctl.backup_submitted_pending_reason(key, token, trimmed_note);
                    }
                    let _ = ctl.take_pending_reason_note_for(key);
                }
                show_workspace_toast(
                    &cx.store,
                    if approved {
                        ToastTone::Success
                    } else {
                        ToastTone::Info
                    },
                    if approved {
                        "已提交批准请求"
                    } else {
                        "已提交拒绝决定"
                    },
                );
                ctl.bump_local();
                return true;
            }
            ApprovalDispatchOutcome::Rejected(reason) => {
                if !cx.store.is_interaction_submitting(&shared_key) {
                    show_workspace_toast(&cx.store, ToastTone::Error, reason);
                }
                ctl.bump_local();
                return false;
            }
            ApprovalDispatchOutcome::Disconnected => {
                show_workspace_toast(
                    &cx.store,
                    ToastTone::Error,
                    "后台核心通道已断开，审批未送达，请重连后重试",
                );
                ctl.bump_local();
                return false;
            }
        }
    }

    // Fallback for isolated unit tests whose mock `cx.emit` does not route through
    // `bridge::dispatch::handle_intent`: keep `UiStore` shared lock aligned.
    let now_disconnected = *cx.store.transport_disconnected.borrow();
    let now_exhausted_len = cx.store.exhausted_backpressure.borrow().len();
    let immediate_failure = if now_exhausted_len > prev_exhausted_len {
        Some("命令队列背压已耗尽，审批未送达，请重试".to_owned())
    } else if now_disconnected && (!prev_disconnected || cx.store.core.is_some()) {
        Some("后台核心通道已断开，审批未送达，请重连后重试".to_owned())
    } else {
        None
    };

    if let Some(reason) = immediate_failure {
        let _ = cx
            .store
            .fail_interaction_submission(&shared_key, reason.clone());
        show_workspace_toast(&cx.store, ToastTone::Error, reason);
        ctl.bump_local();
        return false;
    }

    let token = cx.store.begin_interaction_submission_with_token(shared_key);
    if !approved {
        if let Some(trimmed_note) = note {
            ctl.backup_submitted_pending_reason(key, token, trimmed_note);
        }
        let _ = ctl.take_pending_reason_note_for(key);
    }
    show_workspace_toast(
        &cx.store,
        if approved {
            ToastTone::Success
        } else {
            ToastTone::Info
        },
        if approved {
            "已提交批准请求"
        } else {
            "已提交拒绝决定"
        },
    );
    ctl.bump_local();
    true
}

/// Aggregates every live pending approval and question across all local threads and active
/// (non-revoked) paired remote hosts, sorting approvals ahead of questions.
pub fn collect_pending_requests(store: &WorkbenchStore) -> Vec<PendingRequest> {
    let mut result = Vec::new();
    let host_id = local_host_id(store);

    for thread in &store.threads {
        for pending in &thread.pending_interactions {
            let name = numbered_thread_title(store, thread);
            let workspace = store
                .workspaces
                .iter()
                .find(|w| w.id == thread.workspace_id)
                .map_or(thread.workspace_id.as_str(), |w| w.name.as_str());
            result.push(PendingRequest {
                key: PendingTarget {
                    host: host_id.clone(),
                    workspace: thread.workspace_id.clone(),
                    thread: thread.id.clone(),
                    interaction: pending.id.clone(),
                    remote: false,
                },
                title: if thread.is_child_thread() {
                    format!("{name} · {}", thread.title)
                } else {
                    thread.title.clone()
                },
                name,
                subtitle: format!(
                    "本机 · {workspace} · {} · {}",
                    thread.harness.label(),
                    pending.id
                ),
                summary: pending.summary.clone(),
                kind: pending.kind,
            });
        }
    }

    for (host, state) in &store.remote_host_states {
        if store
            .paired_peers
            .iter()
            .any(|p| p.host_id == *host && p.revoked)
        {
            continue;
        }
        for pending in &state.pending_interactions {
            if pending.host_id != *host {
                continue;
            }
            result.push(PendingRequest {
                key: PendingTarget {
                    host: host.clone(),
                    workspace: pending.shared_workspace_id.clone(),
                    thread: pending.thread_id.clone(),
                    interaction: pending.interaction_id.clone(),
                    remote: true,
                },
                title: pending.thread_title.clone(),
                name: pending.thread_title.clone(),
                subtitle: format!(
                    "{} · {} · {} · {}",
                    store.peer_display_name(host),
                    pending.shared_workspace_id,
                    pending.harness.label(),
                    pending.interaction_id
                ),
                summary: pending.summary.clone(),
                kind: pending.kind,
            });
        }
    }

    result.sort_by_key(|r| r.kind != PendingInteractionKind::Approval);
    result
}

/// Resolves the resident [`InteractionCard`] for `target` from `store`.
pub fn resolve_pending_interaction_card<'a>(
    store: &'a WorkbenchStore,
    target: &PendingTarget,
) -> Option<&'a InteractionCard> {
    let items: &[TranscriptItem] = if target.remote {
        let view = store.active_remote_thread().filter(|r| {
            r.host_id == target.host
                && r.shared_workspace_id == target.workspace
                && r.summary.thread_id == target.thread
        })?;
        view.thread.transcript.as_slice()
    } else {
        let thread = store
            .threads
            .iter()
            .find(|t| t.id == target.thread && t.workspace_id == target.workspace)?;
        thread.transcript.as_slice()
    };

    items.iter().rev().find_map(|item| match item {
        TranscriptItem::Interaction { card, .. }
            if card.id == target.interaction && card.is_pending() =>
        {
            Some(card)
        }
        _ => None,
    })
}

/// Extracts [`ApprovalDetail`] if `target` resolves to a live resident approval card.
pub fn resolve_approval_detail<'a>(
    store: &'a WorkbenchStore,
    target: &PendingTarget,
) -> Option<&'a ApprovalDetail> {
    let card = resolve_pending_interaction_card(store, target)?;
    match &card.payload {
        InteractionPayload::Approval(detail) => Some(detail),
        _ => None,
    }
}

/// Read-only Compare View state allowing side-by-side / swap inspection between a primary
/// selected request and a pinned reference request without switching the active main thread.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PendingCompareState {
    pub primary: Option<PendingRequest>,
    pub pinned_compare: Option<PendingRequest>,
}

impl PendingCompareState {
    /// Selects `req` as primary and clears `pinned_compare` if it matches the same key (`P2-9`).
    pub fn select_primary(&mut self, req: PendingRequest) {
        if self
            .pinned_compare
            .as_ref()
            .is_some_and(|p| p.key == req.key)
        {
            self.pinned_compare = None;
        }
        self.primary = Some(req);
    }

    /// Pins `req` as the read-only comparison reference (if distinct from primary).
    pub fn pin_compare(&mut self, req: PendingRequest) {
        if self.primary.as_ref().is_some_and(|p| p.key == req.key) {
            return;
        }
        self.pinned_compare = Some(req);
    }

    /// Swaps `primary` and `pinned_compare` in place so the user can toggle back and forth
    /// without losing either target.
    pub fn swap(&mut self) -> bool {
        if self.primary.is_some() && self.pinned_compare.is_some() {
            std::mem::swap(&mut self.primary, &mut self.pinned_compare);
            true
        } else {
            false
        }
    }

    pub fn clear_compare(&mut self) {
        self.pinned_compare = None;
    }
}

/// Renders the `审阅 -> 待处理` sub-tab body.
pub fn render_pending_subtab(cx: FeatureCtx, ctl: std::rc::Rc<WorkspaceController>) -> AnyElement {
    let theme = current_theme();
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let code_font = px(theme.typo.code_size.max(13.));

    // N05: ensure any backed-up rejection note for an asynchronously failed/withdrawn attempt is
    // restored before reading `pending_reason_draft_for` (never overwrites newer user edits and
    // never writes reactive signals inside a view render pass).
    let _ = ctl.restore_failed_pending_reason_backups_silent(&cx.store);

    let (all_requests, compare_state, expanded_reason, copied_key) = {
        let model = cx.store.model.borrow();
        let reqs = collect_pending_requests(&model);
        let cmp = ctl.pending_compare.borrow().clone();
        let exp = ctl.pending_expanded_reason.borrow().clone();
        let copied = ctl.copied_key.borrow().clone();
        (reqs, cmp, exp, copied)
    };

    if let Some(selected_snap) = compare_state.primary.clone() {
        // Refresh title/summary from the live request list if still present (`P2-9`).
        let selected = all_requests
            .iter()
            .find(|r| r.key == selected_snap.key)
            .cloned()
            .unwrap_or(selected_snap);
        let reason_draft = ctl.pending_reason_draft_for(&selected.key);
        let submission_state = cx
            .store
            .interaction_submission_state(&selected.key.to_shared_interaction_key());
        return render_pending_detail_view(
            cx,
            ctl,
            &theme,
            ui_font,
            code_font,
            selected,
            compare_state.pinned_compare,
            all_requests,
            expanded_reason,
            reason_draft,
            submission_state,
            copied_key,
        );
    }

    let mut list = scroll()
        .test_id("workspace-pending-list-scroll")
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .p(px(12.))
        .flex()
        .flex_col()
        .gap(px(10.));

    if let Some(ref pinned) = compare_state.pinned_compare {
        let ctl_unpin = std::rc::Rc::clone(&ctl);
        let hover_bg = theme.hover;
        list = list.child(
            view()
                .test_id("workspace-pending-pinned-banner")
                .w_full()
                .px(px(10.))
                .py(px(8.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.brand.opacity(0.4))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    view().flex_1().min_w(px(0.)).child(
                        text(SharedString::from(format!("已钉选对照：{}", pinned.title)))
                            .text_size(ui_font)
                            .text_color(theme.brand)
                            .truncate(),
                    ),
                )
                .child(with_neutral_focus(
                    view()
                        .test_id("btn-pending-banner-clear-pin")
                        .px(px(8.))
                        .py(px(3.))
                        .rounded(theme.r_chip)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_press(move || ctl_unpin.clear_compare_request())
                        .child(text("取消").text_size(ui_font).text_color(theme.text_muted)),
                    &theme,
                )),
        );
    }

    if all_requests.is_empty() {
        return list
            .child(
                view()
                    .test_id("workspace-pending-empty")
                    .w_full()
                    .py(px(28.))
                    .px(px(12.))
                    .rounded(theme.r_shell)
                    .bg(theme.inset)
                    .border_1()
                    .border_color(theme.line)
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        text("暂无待处理审批或问答")
                            .text_size(ui_font)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text),
                    )
                    .child(
                        text("跨会话和远端主机的待审批与提问会自动汇总在此")
                            .text_size(ui_font)
                            .text_color(theme.text_muted),
                    ),
            )
            .into_element();
    }

    let sig_pending = theme.signal(SignalPriority::Pending);
    let sig_running = theme.signal(SignalPriority::Running);

    for (ix, req) in all_requests.iter().enumerate() {
        let target_ctx = req.key.to_card_target_context();
        let resident_card: Option<InteractionCard> = {
            let model = cx.store.model.borrow();
            resolve_pending_interaction_card(&model, &req.key).cloned()
        };

        let is_approval = req.kind == PendingInteractionKind::Approval;
        let badge_sig = if is_approval {
            sig_pending
        } else {
            sig_running
        };
        let badge_label = if is_approval {
            "待审批"
        } else {
            "待回答"
        };

        let ctl_open = std::rc::Rc::clone(&ctl);
        let req_open = req.clone();
        let ctl_pin = std::rc::Rc::clone(&ctl);
        let req_pin = req.clone();
        let cx_jump = cx.clone();
        let key_jump = req.key.clone();
        let hover_bg = theme.hover;

        let mut card_box = view()
            .test_id(&format!("workspace-pending-item-{ix}"))
            .w_full()
            .p(px(12.))
            .rounded(theme.r_shell)
            .bg(theme.raised)
            .border_1()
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
                        view().flex_1().min_w(px(0.)).child(
                            text(SharedString::from(req.title.clone()))
                                .text_size(ui_font)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text)
                                .truncate(),
                        ),
                    )
                    .child(
                        view()
                            .px(px(8.))
                            .py(px(2.))
                            .rounded(theme.r_chip)
                            .bg(badge_sig.bg)
                            .border_1()
                            .border_color(badge_sig.border)
                            .flex_shrink_0()
                            .child(
                                text(badge_label)
                                    .text_size(ui_font)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(badge_sig.ink),
                            ),
                    ),
            )
            .child(
                text(SharedString::from(req.subtitle.clone()))
                    .text_size(ui_font)
                    .text_color(theme.text_muted)
                    .truncate(),
            )
            .child(
                text(SharedString::from(req.summary.clone()))
                    .text_size(ui_font)
                    .text_color(theme.text)
                    .whitespace_normal(),
            );

        if let Some(card) = resident_card.as_ref() {
            let delegated = cx
                .ports
                .cards
                .render_interaction_card(&cx, &target_ctx, card);
            card_box = card_box.child(
                view()
                    .test_id(&format!("workspace-pending-delegated-card-{ix}"))
                    .w_full()
                    .child(delegated),
            );
        }

        card_box = card_box.child(
            view()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .child(with_neutral_focus(
                    view()
                        .test_id(&format!("btn-pending-inspect-{ix}"))
                        .px(px(10.))
                        .py(px(5.))
                        .rounded(theme.r_control)
                        .bg(theme.panel)
                        .border_1()
                        .border_color(theme.line_strong)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_press(move || {
                            ctl_open.select_pending_request(req_open.clone());
                        })
                        .child(text("查看证据").text_size(ui_font).text_color(theme.text)),
                    &theme,
                ))
                .child(with_neutral_focus(
                    view()
                        .test_id(&format!("btn-pending-pin-compare-{ix}"))
                        .px(px(10.))
                        .py(px(5.))
                        .rounded(theme.r_control)
                        .bg(theme.inset)
                        .border_1()
                        .border_color(theme.line)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_press(move || {
                            ctl_pin.pin_compare_request(req_pin.clone());
                        })
                        .child(
                            text("钉选对照")
                                .text_size(ui_font)
                                .text_color(theme.text_muted),
                        ),
                    &theme,
                ))
                .child(with_neutral_focus(
                    view()
                        .test_id(&format!("btn-pending-jump-{ix}"))
                        .px(px(10.))
                        .py(px(5.))
                        .rounded(theme.r_control)
                        .bg(theme.inset)
                        .border_1()
                        .border_color(theme.line)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_press(move || {
                            cx_jump.dispatch(UiIntent::SelectThread {
                                host_id: key_jump.remote.then(|| key_jump.host.clone()),
                                shared_workspace_id: key_jump
                                    .remote
                                    .then(|| key_jump.workspace.clone()),
                                thread_id: key_jump.thread.clone(),
                                target_seq: None,
                            });
                        })
                        .child(
                            text("前往会话")
                                .text_size(ui_font)
                                .text_color(theme.text_muted),
                        ),
                    &theme,
                )),
        );

        list = list.child(card_box);
    }

    list.into_element()
}

#[allow(clippy::too_many_arguments)]
fn render_pending_detail_view(
    cx: FeatureCtx,
    ctl: std::rc::Rc<WorkspaceController>,
    theme: &NshTheme,
    ui_font: Points,
    code_font: Points,
    selected: PendingRequest,
    pinned_compare: Option<PendingRequest>,
    all_requests: Vec<PendingRequest>,
    expanded_reason: Option<PendingTarget>,
    reason_draft: String,
    submission_state: Option<SharedSubmissionState>,
    copied_key: Option<String>,
) -> AnyElement {
    let key = &selected.key;
    let shared_key = key.to_shared_interaction_key();
    let is_queued_unaccepted = cx.store.is_approval_queued_unaccepted(&shared_key);
    let live = all_requests
        .iter()
        .any(|r| r.key == *key && r.kind == selected.kind);
    let busy = matches!(submission_state, Some(SharedSubmissionState::InFlight));
    let failed_error = match submission_state {
        Some(SharedSubmissionState::Failed(msg)) => Some(msg),
        _ => None,
    };
    let (detail, resident_card) = {
        let model = cx.store.model.borrow();
        (
            resolve_approval_detail(&model, key).cloned(),
            resolve_pending_interaction_card(&model, key).cloned(),
        )
    };
    let is_live_approval = {
        let model = cx.store.model.borrow();
        key.is_live_approval(&model)
    };

    let ctl_back = std::rc::Rc::clone(&ctl);
    let hover_bg = theme.hover;

    let mut header = view()
        .test_id("workspace-pending-detail-bar")
        .w_full()
        .px(px(12.))
        .py(px(8.))
        .border_b_1()
        .border_color(theme.line)
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .child(with_neutral_focus(
            view()
                .test_id("btn-pending-back-list")
                .px(px(8.))
                .py(px(4.))
                .rounded(theme.r_control)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || ctl_back.clear_selected_pending())
                .child(
                    text("‹ 待处理列表")
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                ),
            theme,
        ))
        .child(
            view().flex_1().min_w(px(0.)).child(
                text(SharedString::from(selected.title.clone()))
                    .text_size(ui_font)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .truncate(),
            ),
        );

    if pinned_compare.is_some() {
        let ctl_swap = std::rc::Rc::clone(&ctl);
        let ctl_unpin = std::rc::Rc::clone(&ctl);
        header = header
            .child(with_neutral_focus(
                view()
                    .test_id("btn-pending-compare-swap")
                    .px(px(8.))
                    .py(px(4.))
                    .rounded(theme.r_control)
                    .bg(theme.accent_soft)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_press(move || {
                        let _ = ctl_swap.swap_pending_compare();
                    })
                    .child(text("互换对照").text_size(ui_font).text_color(theme.brand)),
                theme,
            ))
            .child(with_neutral_focus(
                view()
                    .test_id("btn-pending-compare-clear")
                    .px(px(6.))
                    .py(px(4.))
                    .rounded(theme.r_control)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_press(move || ctl_unpin.clear_compare_request())
                    .child(
                        text("取消对照")
                            .text_size(ui_font)
                            .text_color(theme.text_muted),
                    ),
                theme,
            ));
    }

    let mut body = scroll()
        .test_id("workspace-pending-detail-scroll")
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .p(px(12.))
        .flex()
        .flex_col()
        .gap(px(10.));

    if let Some(ref cmp) = pinned_compare {
        let cmp_detail = {
            let model = cx.store.model.borrow();
            resolve_approval_detail(&model, &cmp.key).cloned()
        };
        body = body.child(
            view()
                .test_id("workspace-pending-compare-readonly")
                .w_full()
                .p(px(10.))
                .rounded(theme.r_shell)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.brand.opacity(0.4))
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    text(SharedString::from(format!(
                        "只读对照 · {}（{}）",
                        cmp.title, cmp.subtitle
                    )))
                    .text_size(ui_font)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.brand),
                )
                .child(
                    text(SharedString::from(cmp.summary.clone()))
                        .text_size(ui_font)
                        .text_color(theme.text_muted)
                        .whitespace_normal(),
                )
                .when_some(cmp_detail.and_then(|d| d.command), |el, cmd| {
                    el.child(
                        view()
                            .w_full()
                            .p(px(8.))
                            .rounded(theme.r_control)
                            .bg(theme.panel)
                            .child(
                                text(SharedString::from(cmd))
                                    .font_family(theme.fonts.mono_stack.clone())
                                    .text_size(code_font)
                                    .text_color(theme.text)
                                    .whitespace_normal(),
                            ),
                    )
                }),
        );
    }

    if busy {
        body = body.child(
            view()
                .test_id("workspace-pending-submitting")
                .w_full()
                .p(px(12.))
                .rounded(theme.r_shell)
                .bg(theme.raised)
                .border_1()
                .border_color(theme.line)
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    text(if is_queued_unaccepted {
                        "审批决定正在写队列中排队等待送出…"
                    } else {
                        "正在提交审批结果 · 等待回执…"
                    })
                    .text_size(ui_font)
                    .text_color(theme.text),
                )
                .when(is_queued_unaccepted, |el| {
                    el.child(
                        text("前序命令尚未完成或队列背压中，该审批尚未送入核心，可随时撤回排队后改选或重试。")
                            .text_size(ui_font)
                            .text_color(theme.text_muted)
                            .whitespace_normal(),
                    )
                }),
        );
        if is_queued_unaccepted {
            let cx_withdraw = cx.clone();
            let ctl_withdraw = std::rc::Rc::clone(&ctl);
            let key_withdraw = key.clone();
            let queued_decision_bar = view()
                .test_id("workspace-pending-decision-bar")
                .w_full()
                .px(px(12.))
                .py(px(10.))
                .flex_shrink_0()
                .border_t_1()
                .border_color(theme.line_strong)
                .bg(theme.panel)
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    text("排队未送出 · 可撤回")
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                )
                .child(with_neutral_focus(
                    view()
                        .test_id("btn-pending-withdraw-queued-approval")
                        .px(px(12.))
                        .py(px(6.))
                        .rounded(theme.r_control)
                        .bg(theme.inset)
                        .border_1()
                        .border_color(theme.bad.opacity(0.45))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_press(move || {
                            let _ = withdraw_pending_queued_approval(
                                &cx_withdraw,
                                &ctl_withdraw,
                                &key_withdraw,
                            );
                        })
                        .child(
                            text("撤回排队")
                                .text_size(ui_font)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.bad),
                        ),
                    theme,
                ));
            return view()
                .test_id("workspace-pending-detail")
                .size_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(header)
                .child(body)
                .child(queued_decision_bar)
                .into_element();
        }
    } else if !live {
        let ctl_ret = std::rc::Rc::clone(&ctl);
        body = body.child(
            view()
                .test_id("workspace-pending-expired")
                .w_full()
                .p(px(12.))
                .rounded(theme.r_shell)
                .bg(theme.raised)
                .border_1()
                .border_color(theme.line)
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    text("请求已失效 · 不可操作")
                        .text_size(ui_font)
                        .text_color(theme.text),
                )
                .child(with_neutral_focus(
                    view()
                        .test_id("btn-pending-expired-back")
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(theme.r_control)
                        .bg(theme.inset)
                        .border_1()
                        .border_color(theme.line)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_press(move || ctl_ret.clear_selected_pending())
                        .child(text("返回待处理").text_size(ui_font).text_color(theme.text)),
                    theme,
                )),
        );
    } else if selected.kind == PendingInteractionKind::Question {
        let target_ctx = key.to_card_target_context();
        let cx_q = cx.clone();
        let k_q = key.clone();
        let mut q_box = view()
            .test_id("workspace-pending-question-detail")
            .w_full()
            .p(px(12.))
            .rounded(theme.r_shell)
            .bg(theme.raised)
            .border_1()
            .border_color(theme.line)
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                text(SharedString::from(selected.summary.clone()))
                    .text_size(ui_font)
                    .text_color(theme.text)
                    .whitespace_normal(),
            );
        if let Some(card) = resident_card.as_ref() {
            q_box = q_box.child(
                cx.ports
                    .cards
                    .render_interaction_card(&cx, &target_ctx, card),
            );
        }
        q_box = q_box.child(with_neutral_focus(
            view()
                .test_id("btn-pending-open-question")
                .px(px(10.))
                .py(px(6.))
                .rounded(theme.r_control)
                .bg(theme.brand)
                .cursor_pointer()
                .on_press(move || {
                    cx_q.dispatch(UiIntent::SelectThread {
                        host_id: k_q.remote.then(|| k_q.host.clone()),
                        shared_workspace_id: k_q.remote.then(|| k_q.workspace.clone()),
                        thread_id: k_q.thread.clone(),
                        target_seq: None,
                    });
                })
                .child(
                    text("前往会话回答")
                        .text_size(ui_font)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.brand_fg),
                ),
            theme,
        ));
        body = body.child(q_box);
    } else {
        let mut evidence = view()
            .test_id("workspace-pending-approval-evidence")
            .w_full()
            .p(px(12.))
            .rounded(theme.r_shell)
            .bg(theme.raised)
            .border_1()
            .border_color(theme.line)
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                text(detail.as_ref().map_or("待审批", |d| d.target.label()))
                    .text_size(ui_font)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text),
            )
            .child(
                text(SharedString::from(selected.summary.clone()))
                    .text_size(ui_font)
                    .text_color(theme.text)
                    .whitespace_normal(),
            );

        if let Some(d) = detail.as_ref() {
            if let Some(cmd) = d.command.clone() {
                let copy_id = format!("approval-copy-{}", key.interaction);
                let is_copied = copied_key.as_deref() == Some(copy_id.as_str());
                let ctl_copy = std::rc::Rc::clone(&ctl);
                let cx_copy = cx.clone();
                let cmd_copy = cmd.clone();
                evidence = evidence.child(
                    view()
                        .w_full()
                        .p(px(10.))
                        .rounded(theme.r_control)
                        .bg(theme.inset)
                        .border_1()
                        .border_color(theme.line)
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(
                            view()
                                .w_full()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .child(
                                    text("完整命令")
                                        .text_size(ui_font)
                                        .text_color(theme.text_muted),
                                )
                                .child(with_neutral_focus(
                                    view()
                                        .test_id("btn-pending-copy-command")
                                        .px(px(8.))
                                        .py(px(3.))
                                        .rounded(theme.r_chip)
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(hover_bg))
                                        .on_press(move || {
                                            ctl_copy.copy_text_with_toast(
                                                &cx_copy,
                                                copy_id.clone(),
                                                cmd_copy.clone(),
                                                "已复制命令到剪贴板",
                                            );
                                        })
                                        .child(
                                            text(if is_copied { "已复制" } else { "复制" })
                                                .text_size(ui_font)
                                                .text_color(theme.text_muted),
                                        ),
                                    theme,
                                )),
                        )
                        .child(
                            text(SharedString::from(cmd))
                                .font_family(theme.fonts.mono_stack.clone())
                                .text_size(code_font)
                                .text_color(theme.text)
                                .whitespace_normal(),
                        ),
                );
            }
            if let Some(cwd) = d.cwd.as_deref() {
                evidence = evidence.child(
                    text(SharedString::from(format!("工作目录：{cwd}")))
                        .text_size(ui_font)
                        .text_color(theme.text_muted)
                        .whitespace_normal(),
                );
            }
            if let Some(reason) = d.reason.as_deref() {
                evidence = evidence.child(
                    text(SharedString::from(reason.to_owned()))
                        .text_size(ui_font)
                        .text_color(theme.text_muted)
                        .whitespace_normal(),
                );
            }
            for (i, file) in d.diff_files.iter().enumerate() {
                evidence = evidence.child(render_unified_diff_readonly(
                    theme,
                    &format!("approval-diff-{i}"),
                    file,
                    true,
                ));
            }
        } else {
            evidence = evidence.child(
                text(if key.remote {
                    "远端仅同步了摘要，需在来源会话核对完整证据后批准。"
                } else {
                    "尚未取得完整审批证据，批准已停用。"
                })
                .text_size(ui_font)
                .text_color(theme.text_muted)
                .whitespace_normal(),
            );
        }

        // P2-12: 4-tuple verification metadata is UI text, strictly `>= 15px` (`ui_font`).
        body = body.child(evidence).child(
            view()
                .test_id("workspace-pending-quad-verify")
                .w_full()
                .p(px(10.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    text("四元组绑定校验")
                        .text_size(ui_font)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text_muted),
                )
                .child(
                    text(SharedString::from(format!(
                        "主机：{} · 工作区：{} · 会话：{} · 请求：{}",
                        key.host, key.workspace, key.thread, key.interaction
                    )))
                    .font_family(theme.fonts.mono_stack.clone())
                    .text_size(ui_font)
                    .text_color(theme.text_muted)
                    .whitespace_normal(),
                )
                .child(
                    text("仅处理当前请求，下一项需重新选中。")
                        .text_size(ui_font)
                        .text_color(theme.text_faint),
                ),
        );

        for (ix, other) in all_requests
            .into_iter()
            .filter(|r| r.key != *key)
            .enumerate()
        {
            let ctl_sw = std::rc::Rc::clone(&ctl);
            let req_sw = other.clone();
            let ctl_cmp = std::rc::Rc::clone(&ctl);
            let req_cmp = other.clone();
            body = body.child(
                view()
                    .test_id(&format!("workspace-pending-other-{ix}"))
                    .w_full()
                    .p(px(8.))
                    .rounded(theme.r_control)
                    .bg(theme.raised)
                    .border_1()
                    .border_color(theme.line)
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
                            .on_press(move || ctl_sw.select_pending_request(req_sw.clone()))
                            .child(
                                text(SharedString::from(format!(
                                    "选为当前 · {} · {}",
                                    other.title, other.summary
                                )))
                                .text_size(ui_font)
                                .text_color(theme.text)
                                .truncate(),
                            ),
                    )
                    .child(with_neutral_focus(
                        view()
                            .test_id(&format!("btn-pending-other-compare-{ix}"))
                            .px(px(8.))
                            .py(px(3.))
                            .rounded(theme.r_chip)
                            .bg(theme.inset)
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_press(move || ctl_cmp.pin_compare_request(req_cmp.clone()))
                            .child(text("对照").text_size(ui_font).text_color(theme.text_muted)),
                        theme,
                    )),
            );
        }

        let show_reason = expanded_reason.as_ref() == Some(key);
        let ctl_reason_toggle = std::rc::Rc::clone(&ctl);
        let key_reason = key.clone();
        let ctl_reason_edit = std::rc::Rc::clone(&ctl);
        let key_reason_edit = key.clone();
        let cx_reject = cx.clone();
        let ctl_reject = std::rc::Rc::clone(&ctl);
        let key_reject = key.clone();
        let cx_approve = cx.clone();
        let ctl_approve = std::rc::Rc::clone(&ctl);
        let key_approve = key.clone();

        let target_label = match detail.as_ref().map(|d| d.target) {
            Some(ApprovalTargetKind::Command) => "的命令",
            Some(ApprovalTargetKind::FileChange) => "的改动",
            _ => "的请求",
        };

        let mut decision_bar = view()
            .test_id("workspace-pending-decision-bar")
            .w_full()
            .px(px(12.))
            .py(px(10.))
            .flex_shrink_0()
            .border_t_1()
            .border_color(theme.line_strong)
            .bg(theme.panel)
            .flex()
            .flex_col()
            .gap(px(8.));

        if show_reason {
            decision_bar = decision_bar.child(
                input()
                    .test_id("input-pending-reject-reason")
                    .w_full()
                    .min_h(px(64.))
                    .px(px(8.))
                    .py(px(6.))
                    .rounded(theme.r_control)
                    .bg(theme.inset)
                    .border_1()
                    .border_color(theme.line)
                    .text_size(ui_font)
                    .text_color(theme.text)
                    .multiline(true)
                    .placeholder("可选：填写拒绝理由…")
                    .value(reason_draft)
                    .on_change(move |text: &str| {
                        ctl_reason_edit
                            .set_pending_reason_draft_for(key_reason_edit.clone(), text.to_owned());
                    }),
            );
        }

        if let Some(err_msg) = failed_error {
            body = body.child(
                view()
                    .test_id("workspace-pending-submit-error")
                    .w_full()
                    .p(px(10.))
                    .rounded(theme.r_control)
                    .bg(theme.inset)
                    .border_1()
                    .border_color(theme.bad.opacity(0.45))
                    .child(
                        text(SharedString::from(format!(
                            "上次提交未送达：{err_msg}（可重试）"
                        )))
                        .text_size(ui_font)
                        .text_color(theme.bad)
                        .whitespace_normal(),
                    ),
            );
        }

        let can_submit = !busy;
        let mut controls = view()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .child(with_neutral_focus(
                view()
                    .test_id("btn-pending-reject")
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(theme.r_control)
                    .border_1()
                    .border_color(theme.bad.opacity(0.45))
                    .when(can_submit, |el| {
                        el.cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_press(move || {
                                let _ = try_submit_pending_approval(
                                    &cx_reject,
                                    &ctl_reject,
                                    &key_reject,
                                    false,
                                );
                            })
                    })
                    .child(text("拒绝").text_size(ui_font).text_color(theme.bad)),
                theme,
            ))
            .child(with_neutral_focus(
                view()
                    .test_id("btn-pending-toggle-reason")
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(theme.r_control)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_press(move || {
                        ctl_reason_toggle.toggle_pending_reason(key_reason.clone());
                    })
                    .child(
                        text(if show_reason {
                            "收起理由"
                        } else {
                            "填写理由"
                        })
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                    ),
                theme,
            ))
            .child(view().flex_1());

        if detail.is_some() && is_live_approval && can_submit {
            controls = controls.child(with_neutral_focus(
                view()
                    .test_id("btn-pending-approve")
                    .px(px(12.))
                    .py(px(6.))
                    .rounded(theme.r_control)
                    .bg(theme.text)
                    .cursor_pointer()
                    .on_press(move || {
                        let _ = try_submit_pending_approval(
                            &cx_approve,
                            &ctl_approve,
                            &key_approve,
                            true,
                        );
                    })
                    .child(
                        text(SharedString::from(format!(
                            "批准{}{target_label}",
                            selected.name
                        )))
                        .text_size(ui_font)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.panel),
                    ),
                theme,
            ));
        }

        decision_bar = decision_bar.child(controls);

        return view()
            .test_id("workspace-pending-detail")
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(header)
            .child(body)
            .child(decision_bar)
            .into_element();
    }

    view()
        .test_id("workspace-pending-detail")
        .size_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(header)
        .child(body)
        .into_element()
}
