//! Inline approval card (`M0-09` / `WO-021` / `WO-088` / `WO-091`) with strict
//! [`CardTargetContext`] routing, session-allow support, optional note input, anti-double-submit
//! state machine, error recovery retry, and immutable post-resolution audit strip.

use std::rc::Rc;

use nsh_core::element::input;
use nsh_core::prelude::*;
use workbench_core::model::{
    ApprovalDetail, ApprovalTargetKind, HarnessKind, InteractionCard, InteractionResolution,
};
use workbench_core::theme::SignalPriority;

use crate::contracts::{ApprovalDecision, CardTargetContext, FeatureCtx, UiIntent};
use crate::store::{ApprovalDispatchOutcome, SharedInteractionKey, SharedSubmissionState};
use crate::theme::{
    APPROVAL_PRIMARY_BTN_WIDTH, MIN_DANGEROUS_HIT_SIZE, NshTheme, ToastTone, with_neutral_focus,
};

use super::diff::render_unified_diff_file;
use super::{
    CardIcon, InteractionSubmissionKey, SubmissionKind, SubmissionStatus, SubmitAttempt,
    card_code_font_px, card_domain_store, card_ui_font_px, push_card_toast, render_card_svg,
    render_resolution_audit_strip,
};

/// Returns `true` when an inline approval card supports session-scoped approval
/// (`acceptForSession` / MCP `_meta.persist = "session"` / permissions `scope = "session"`, `WO-091`).
/// Strictly limited to `HarnessKind::Codex` because `agy` ACP only answers `allow_once` and
/// `Pi` strips `SESSION_APPROVAL_NOTE_MARKER`.
pub fn approval_target_supports_session_allow(
    harness: HarnessKind,
    target: ApprovalTargetKind,
) -> bool {
    harness == HarnessKind::Codex
        && matches!(
            target,
            ApprovalTargetKind::Command
                | ApprovalTargetKind::FileChange
                | ApprovalTargetKind::Elicitation
                | ApprovalTargetKind::Permissions
        )
}

/// Fail-closed gate for showing the "本会话始终允许" button on an approval card (`P2-1`).
/// Unknown harness (`None`) hides session-allow so non-Codex remote threads never expose it.
pub fn should_show_session_allow_button(
    harness: Option<HarnessKind>,
    target: ApprovalTargetKind,
) -> bool {
    harness.is_some_and(|h| approval_target_supports_session_allow(h, target))
}

/// Builds a host/workspace/thread-isolated key for approval Diff full-expand state (`P2-2`).
pub fn approval_diff_expand_key(target: &CardTargetContext, card_id: &str, ix: usize) -> String {
    format!(
        "approval-diff:{}:{}:{}:{card_id}:{ix}",
        target.host_id.as_deref().unwrap_or("local"),
        target.shared_workspace_id.as_deref().unwrap_or(""),
        target.thread_id,
    )
}

/// Encodes the session-scoped approval marker submitted so core adapters send
/// `acceptForSession` / session persistence without altering single-shot approve or reject flows
/// (`WO-088` / `WO-091`).
pub fn session_approval_submission_note() -> String {
    InteractionResolution::encode_session_approval_note(None)
}

/// Builds a strictly target-scoped [`ApprovalDecision`] from `target` (NEVER guessing from
/// active thread state).
pub fn build_approval_decision(
    target: &CardTargetContext,
    interaction_id: &str,
    approved: bool,
    for_session: bool,
    raw_note: Option<&str>,
) -> ApprovalDecision {
    let cleaned = raw_note
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let effective_for_session = approved && for_session;
    let note = if effective_for_session && target.host_id.is_some() {
        // Remote RPC carries Approval { approved, note }; encode session marker for peer parity.
        Some(InteractionResolution::encode_session_approval_note(cleaned))
    } else {
        cleaned
    };

    ApprovalDecision {
        host_id: target.host_id.clone(),
        shared_workspace_id: target.shared_workspace_id.clone(),
        thread_id: target.thread_id.clone(),
        interaction_id: interaction_id.to_owned(),
        approved,
        for_session: effective_for_session,
        note,
    }
}

fn shared_key_for(target: &CardTargetContext, interaction_id: &str) -> SharedInteractionKey {
    SharedInteractionKey {
        host_id: target.host_id.clone(),
        shared_workspace_id: target.shared_workspace_id.clone(),
        thread_id: target.thread_id.clone(),
        interaction_id: interaction_id.to_owned(),
    }
}

/// Attempts to dispatch an approval decision for `(target, card)` with strict idempotency:
/// - Already resolved cards are rejected without dispatching.
/// - Already accepted / in-flight submissions across BOTH `209` cards and `211` Pending
///   (via `UiStore::shared_interaction_submissions`) are blocked without re-sending (`P1-07`).
/// - Immediate transport disconnect or backpressure exhaustion transitions to `Failed` so the
///   user can retry once healthy, and emits a deduplicated global Toast via `cx.store.toast`.
pub fn try_submit_approval(
    cx: &FeatureCtx,
    target: &CardTargetContext,
    card: &InteractionCard,
    approved: bool,
    for_session: bool,
) -> SubmitAttempt {
    if card.is_resolved() {
        return SubmitAttempt::AlreadyResolved;
    }
    let domain = card_domain_store(&cx.store);
    let key = InteractionSubmissionKey::from_target(target, &card.id);
    let shared_key = shared_key_for(target, &card.id);
    match cx.store.interaction_submission_state(&shared_key) {
        Some(SharedSubmissionState::InFlight) => {
            return SubmitAttempt::AlreadyInFlight;
        }
        Some(SharedSubmissionState::Failed(msg)) => {
            if matches!(domain.submission_status(&key), SubmissionStatus::Submitting) {
                domain.reconcile_failed_from_shared(&key, msg);
            }
        }
        None => {
            if matches!(domain.submission_status(&key), SubmissionStatus::Submitting) {
                domain.reconcile_failed_from_shared(
                    &key,
                    "原审批提交状态已重置，请重新提交".to_owned(),
                );
            }
        }
    }
    if !domain.begin_submission(key.clone(), SubmissionKind::Approval) {
        return SubmitAttempt::AlreadyInFlight;
    }

    let draft_note = domain.approval_note(&key);
    let decision = build_approval_decision(
        target,
        &card.id,
        approved,
        for_session,
        (!draft_note.trim().is_empty()).then_some(draft_note.as_str()),
    );

    let prev_receipt_seq = cx.store.transient.borrow().approval_dispatch_seq;
    let prev_disconnected = *cx.store.transport_disconnected.borrow();
    let prev_exhausted_len = cx.store.exhausted_backpressure.borrow().len();

    cx.dispatch(UiIntent::ResolveApproval(decision));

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
                return SubmitAttempt::Dispatched;
            }
            ApprovalDispatchOutcome::Rejected(reason) => {
                if cx.store.is_interaction_submitting(&shared_key) {
                    return SubmitAttempt::AlreadyInFlight;
                }
                domain.fail_submission(&key, reason.clone());
                push_card_toast(
                    &cx.store,
                    &format!("card-approval-fail:{}", card.id),
                    ToastTone::Error,
                    reason,
                );
                return SubmitAttempt::FailedImmediate;
            }
            ApprovalDispatchOutcome::Disconnected => {
                let reason = "后台核心通道已断开，审批未送达，请重连后重试".to_owned();
                domain.fail_submission(&key, reason.clone());
                push_card_toast(
                    &cx.store,
                    &format!("card-approval-fail:{}", card.id),
                    ToastTone::Error,
                    reason,
                );
                return SubmitAttempt::FailedImmediate;
            }
        }
    }

    // Fallback path for isolated unit tests whose mock `cx.emit` does not route through
    // `bridge::dispatch::handle_intent`: keep `UiStore` shared lock and `domain` strictly aligned.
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
        domain.fail_submission(&key, reason.clone());
        push_card_toast(
            &cx.store,
            &format!("card-approval-fail:{}", card.id),
            ToastTone::Error,
            reason,
        );
        return SubmitAttempt::FailedImmediate;
    }

    if let Some(token) = cx
        .store
        .begin_interaction_submission_with_token(shared_key.clone())
    {
        cx.store
            .mark_interaction_attempt_accepted(shared_key, token);
    }
    SubmitAttempt::Dispatched
}

/// Renders the approval card body (reason, command/cwd/remote-host metadata, diff previews,
/// optional note input, action buttons with submitting/error states, or immutable audit strip).
#[allow(clippy::too_many_arguments)]
pub fn render_approval_body(
    cx: &FeatureCtx,
    theme: &NshTheme,
    target: &CardTargetContext,
    harness: Option<HarnessKind>,
    card: &InteractionCard,
    detail: &ApprovalDetail,
    remote_host_label: Option<&str>,
) -> AnyElement {
    let domain = card_domain_store(&cx.store);
    let key = InteractionSubmissionKey::from_target(target, &card.id);
    let shared_key = shared_key_for(target, &card.id);
    let sub_status = if card.is_resolved() {
        SubmissionStatus::Settled
    } else {
        match cx.store.interaction_submission_state(&shared_key) {
            Some(SharedSubmissionState::InFlight) => SubmissionStatus::Submitting,
            Some(SharedSubmissionState::Failed(msg)) => match domain.submission_status(&key) {
                SubmissionStatus::Settled => SubmissionStatus::Settled,
                SubmissionStatus::Failed(local_msg) => SubmissionStatus::Failed(local_msg),
                SubmissionStatus::Idle | SubmissionStatus::Submitting => {
                    SubmissionStatus::Failed(msg)
                }
            },
            None => domain.submission_status(&key),
        }
    };
    let is_submitting = matches!(sub_status, SubmissionStatus::Submitting);
    let is_queued_unaccepted = is_submitting && cx.store.is_approval_queued_unaccepted(&shared_key);
    let is_uncertain = is_submitting && cx.store.is_interaction_uncertain(&shared_key);
    let error_msg = match &sub_status {
        SubmissionStatus::Failed(msg) => Some(msg.clone()),
        _ => None,
    };

    let resolved_summary = card.resolution_summary();
    let positive = card.resolution.as_ref().is_some_and(|r| r.is_positive());
    let show_session_allow = should_show_session_allow_button(harness, detail.target);

    let ui_px = card_ui_font_px(theme);
    let ui_lh = theme.typo.ui_line_height.max(ui_px + 5.0);
    let code_px = card_code_font_px(theme);
    let code_lh = theme.typo.code_line_height.max(code_px + 6.0);
    let mono = theme.fonts.mono_stack.clone();
    let hover_bg = theme.hover;
    let active_bg = theme.active;
    let press_ink_bg = theme.press_ink_bg();
    let press_danger_bg = theme.press_danger_bg();
    let err_sig = theme.signal(SignalPriority::Error);
    let run_sig = theme.signal(SignalPriority::Running);
    let note_value = domain.approval_note(&key);

    let diff_views: Vec<AnyElement> = detail
        .diff_files
        .iter()
        .enumerate()
        .map(|(ix, file)| {
            let full_key = approval_diff_expand_key(target, &card.id, ix);
            let show_all = domain.is_diff_full_expanded(&full_key);
            let dom_diff = Rc::clone(&domain);
            let key_diff = full_key.clone();
            render_unified_diff_file(
                theme,
                &cx.store,
                &format!("approval-diff-{}-{ix}", card.id),
                file,
                false,
                None,
                true,
                show_all,
                Some(Rc::new(move || {
                    dom_diff.toggle_diff_full_expanded(&key_diff);
                })),
            )
        })
        .collect();

    let note_input_el = if card.is_pending() {
        let dom_note = Rc::clone(&domain);
        let key_note = key.clone();
        Some(
            view()
                .test_id(&format!("approval-note-box-{}", card.id))
                .w_full()
                .min_h(px(36.))
                .px(px(10.))
                .py(px(4.))
                .rounded(theme.r_control)
                .bg(theme.panel)
                .border_1()
                .border_color(theme.line)
                .flex()
                .items_center()
                .child(
                    input()
                        .test_id(&format!("approval-note-input-{}", card.id))
                        .w_full()
                        .value(note_value)
                        .placeholder("可选：填写审批备注…".to_owned())
                        .placeholder_color(theme.text_faint)
                        .readonly(is_submitting)
                        .text_size(px(ui_px))
                        .text_color(theme.text)
                        .on_change(move |val: &str| {
                            dom_note.set_approval_note(key_note.clone(), val.to_owned());
                        }),
                )
                .into_element(),
        )
    } else {
        None
    };

    let actions_el = if card.is_pending() {
        let cx_approve = cx.clone();
        let target_approve = target.clone();
        let card_approve = card.clone();

        let cx_session = cx.clone();
        let target_session = target.clone();
        let card_session = card.clone();

        let cx_reject = cx.clone();
        let target_reject = target.clone();
        let card_reject = card.clone();

        let approve_btn_base = view()
            .test_id(&format!("btn-approve-{}", card.id))
            .min_w(px(APPROVAL_PRIMARY_BTN_WIDTH.max(MIN_DANGEROUS_HIT_SIZE)))
            .min_h(px(32.))
            .px(px(14.))
            .py(px(4.))
            .rounded(theme.r_control)
            .bg(if is_submitting {
                theme.inset
            } else {
                theme.ink
            })
            .border_1()
            .border_color(if is_submitting { theme.line } else { theme.ink })
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .gap(px(5.))
            .child(render_card_svg(
                CardIcon::Check,
                14.0,
                if is_submitting {
                    theme.text_faint
                } else {
                    theme.ink_fg
                },
            ))
            .child(
                text(if is_submitting {
                    "提交中…"
                } else {
                    detail.target.confirm_label()
                })
                .text_size(px(ui_px))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if is_submitting {
                    theme.text_faint
                } else {
                    theme.ink_fg
                }),
            );

        let approve_btn = if is_submitting {
            approve_btn_base.opacity(0.65).into_element()
        } else {
            with_neutral_focus(
                approve_btn_base
                    .cursor_pointer()
                    .shadow(theme.primary_button_metallic_shadow())
                    .hover(|s| s.opacity(0.92))
                    .active(move |s| s.bg(press_ink_bg))
                    .on_press(move || {
                        let _ = try_submit_approval(
                            &cx_approve,
                            &target_approve,
                            &card_approve,
                            true,
                            false,
                        );
                    }),
                theme,
            )
            .into_element()
        };

        let session_btn = if show_session_allow {
            let base = view()
                .test_id(&format!("btn-approve-session-{}", card.id))
                .min_w(px(MIN_DANGEROUS_HIT_SIZE))
                .min_h(px(32.))
                .px(px(12.))
                .py(px(4.))
                .rounded(theme.r_control)
                .bg(theme.panel)
                .border_1()
                .border_color(theme.line_strong)
                .flex()
                .flex_row()
                .items_center()
                .justify_center()
                .gap(px(5.))
                .child(render_card_svg(
                    CardIcon::Check,
                    14.0,
                    if is_submitting {
                        theme.text_faint
                    } else {
                        theme.text
                    },
                ))
                .child(
                    text("本会话始终允许")
                        .text_size(px(ui_px))
                        .font_weight(FontWeight::MEDIUM)
                        .whitespace_nowrap()
                        .text_color(if is_submitting {
                            theme.text_faint
                        } else {
                            theme.text
                        }),
                );
            if is_submitting {
                Some(base.opacity(0.6).into_element())
            } else {
                Some(
                    with_neutral_focus(
                        base.cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .active(move |s| s.bg(active_bg))
                            .on_press(move || {
                                let _ = try_submit_approval(
                                    &cx_session,
                                    &target_session,
                                    &card_session,
                                    true,
                                    true,
                                );
                            }),
                        theme,
                    )
                    .into_element(),
                )
            }
        } else {
            None
        };

        let reject_btn_base = view()
            .test_id(&format!("btn-reject-{}", card.id))
            .min_w(px(MIN_DANGEROUS_HIT_SIZE))
            .min_h(px(32.))
            .px(px(14.))
            .py(px(4.))
            .rounded(theme.r_control)
            .bg(theme.panel)
            .border_1()
            .border_color(if is_submitting {
                theme.line
            } else {
                err_sig.border
            })
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .gap(px(5.))
            .child(render_card_svg(
                CardIcon::X,
                14.0,
                if is_submitting {
                    theme.text_faint
                } else {
                    err_sig.ink
                },
            ))
            .child(
                text(detail.target.reject_label())
                    .text_size(px(ui_px))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if is_submitting {
                        theme.text_faint
                    } else {
                        err_sig.ink
                    }),
            );

        let reject_btn = if is_submitting {
            reject_btn_base.opacity(0.6).into_element()
        } else {
            with_neutral_focus(
                reject_btn_base
                    .cursor_pointer()
                    .hover(move |s| s.bg(err_sig.bg))
                    .active(move |s| s.bg(press_danger_bg))
                    .on_press(move || {
                        let _ = try_submit_approval(
                            &cx_reject,
                            &target_reject,
                            &card_reject,
                            false,
                            false,
                        );
                    }),
                theme,
            )
            .into_element()
        };

        Some(
            view()
                .pt(px(2.))
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .child(approve_btn)
                .when_some(session_btn, |row, btn| row.child(btn))
                .child(reject_btn)
                .when(is_submitting, |row| {
                    let store_withdraw = Rc::clone(&cx.store);
                    let dom_withdraw = Rc::clone(&domain);
                    let key_withdraw = key.clone();
                    let shared_withdraw = shared_key.clone();
                    let withdraw_btn = if is_queued_unaccepted {
                        Some(
                            with_neutral_focus(
                                view()
                                    .test_id("btn-card-withdraw-queued-approval")
                                    .min_h(px(32.))
                                    .px(px(12.))
                                    .py(px(4.))
                                    .rounded(theme.r_control)
                                    .bg(theme.panel)
                                    .border_1()
                                    .border_color(err_sig.border)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(err_sig.bg))
                                    .on_press(move || {
                                        if crate::bridge::dispatch::withdraw_queued_approval(
                                            &store_withdraw,
                                            &shared_withdraw,
                                        ) {
                                            dom_withdraw.reconcile_failed_from_shared(
                                                &key_withdraw,
                                                "已撤回排队等待中的审批决定，可重新选择".to_owned(),
                                            );
                                        }
                                    })
                                    .child(
                                        text("撤回排队")
                                            .text_size(px(ui_px))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(err_sig.ink),
                                    ),
                                theme,
                            )
                            .into_element(),
                        )
                    } else {
                        None
                    };
                    let store_refresh = Rc::clone(&cx.store);
                    let shared_refresh = shared_key.clone();
                    let refresh_btn = if is_uncertain {
                        Some(
                            with_neutral_focus(
                                view()
                                    .test_id(&format!("btn-card-reconcile-approval-{}", card.id))
                                    .min_h(px(32.))
                                    .px(px(12.))
                                    .py(px(4.))
                                    .rounded(theme.r_control)
                                    .bg(theme.panel)
                                    .border_1()
                                    .border_color(run_sig.border)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(run_sig.bg))
                                    .on_press(move || {
                                        let _ = crate::bridge::dispatch::request_manual_interaction_reconcile(
                                            &store_refresh,
                                            &shared_refresh,
                                        );
                                    })
                                    .child(
                                        text("刷新核对状态")
                                            .text_size(px(ui_px))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(run_sig.ink),
                                    ),
                                theme,
                            )
                            .into_element(),
                        )
                    } else {
                        None
                    };
                    row.child(
                        view()
                            .test_id(&format!("approval-submitting-badge-{}", card.id))
                            .px(px(8.))
                            .py(px(4.))
                            .rounded(theme.r_chip)
                            .bg(run_sig.bg)
                            .border_1()
                            .border_color(run_sig.border)
                            .child(
                                text(if is_queued_unaccepted {
                                    "排队等待发送中…"
                                } else if is_uncertain {
                                    "结果待核对，请刷新状态…"
                                } else {
                                    "已提交，等待回执…"
                                })
                                .text_size(px(ui_px))
                                .text_color(run_sig.ink),
                            ),
                    )
                    .when_some(withdraw_btn, |r, btn| r.child(btn))
                    .when_some(refresh_btn, |r, btn| r.child(btn))
                })
                .into_element(),
        )
    } else {
        None
    };

    view()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(9.))
        .when_some(detail.reason.as_deref(), |col, reason| {
            col.child(
                text(SharedString::from(reason.to_owned()))
                    .text_size(px(ui_px))
                    .line_height(px(ui_lh))
                    .text_color(theme.text_muted),
            )
        })
        .when(
            detail.command.is_some() || detail.cwd.is_some() || remote_host_label.is_some(),
            |col| {
                col.child(
                    view()
                        .w_full()
                        .p(px(10.))
                        .rounded(theme.r_control)
                        .bg(theme.inset)
                        .border_1()
                        .border_color(theme.line)
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .when_some(remote_host_label, |well, host| {
                            well.child(
                                text(SharedString::from(format!("来源远端主机：@{host}")))
                                    .text_size(px(ui_px))
                                    .line_height(px(ui_lh))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text_muted),
                            )
                        })
                        .when_some(detail.command.as_deref(), |well, cmd| {
                            well.child(
                                text(SharedString::from(format!("$ {cmd}")))
                                    .font_family(mono.clone())
                                    .text_size(px(code_px))
                                    .line_height(px(code_lh))
                                    .text_color(theme.text),
                            )
                        })
                        .when_some(detail.cwd.as_deref(), |well, dir| {
                            well.child(
                                text(SharedString::from(format!("目标目录：{dir}")))
                                    .font_family(mono.clone())
                                    .text_size(px(ui_px))
                                    .line_height(px(ui_lh))
                                    .text_color(theme.text_muted),
                            )
                        }),
                )
            },
        )
        .children(diff_views)
        .when_some(note_input_el, |col, el| col.child(el))
        .when_some(error_msg, |col, err| {
            col.child(
                view()
                    .test_id(&format!("approval-error-{}", card.id))
                    .w_full()
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(theme.r_control)
                    .bg(err_sig.bg)
                    .border_1()
                    .border_color(err_sig.border)
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .child(render_card_svg(CardIcon::CircleAlert, 14.0, err_sig.ink))
                    .child(
                        text(SharedString::from(format!("提交失败（可重试）：{err}")))
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(px(ui_px))
                            .line_height(px(ui_lh))
                            .text_color(err_sig.ink),
                    ),
            )
        })
        .when_some(actions_el, |col, el| col.child(el))
        .when_some(resolved_summary, |col, summary| {
            col.child(render_resolution_audit_strip(theme, &summary, positive))
        })
        .into_element()
}
