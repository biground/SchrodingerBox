//! Structured single-question & multi-question interaction card (`M0-09` / `WO-063`) with
//! strict [`CardTargetContext`] routing, single/multi-select options, optional free-text /
//! multiline inputs, cancellation, anti-double-submit state machine, and error recovery retry.

use std::rc::Rc;

use nsh_core::element::input;
use nsh_core::prelude::*;
use workbench_core::model::{
    InteractionCard, InteractionPayload, QuestionDetail, QuestionOption, QuestionPromptAnswer,
    QuestionPromptItem,
};
use workbench_core::theme::SignalPriority;

use crate::contracts::{CardTargetContext, FeatureCtx, QuestionSubmission, UiIntent};
use crate::store::{
    ApprovalDispatchOutcome, SharedInteractionKey, SharedInteractionKind, SharedSubmissionState,
};
use crate::theme::{NshTheme, ToastTone, with_neutral_focus};

use super::{
    CardIcon, InteractionSubmissionKey, SubmissionKind, SubmissionStatus, SubmitAttempt,
    card_domain_store, card_ui_font_px, push_card_toast, render_card_svg,
    render_resolution_audit_strip,
};

/// Local mutable draft state for one structured question card (single or multi-prompt).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct QuestionPromptDraft {
    pub prompt_id: String,
    pub selected_options: Vec<String>,
    pub free_text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct QuestionCardDraft {
    pub selected_options: Vec<String>,
    pub free_text: String,
    pub prompts: Vec<QuestionPromptDraft>,
}

impl QuestionCardDraft {
    /// Seeds a draft from the authoritative [`QuestionDetail`] snapshot.
    pub fn from_detail(detail: &QuestionDetail) -> Self {
        Self {
            selected_options: detail.draft_selected.clone(),
            free_text: detail.draft_free_text.clone(),
            prompts: detail
                .prompts
                .iter()
                .map(|p| QuestionPromptDraft {
                    prompt_id: p.id.clone(),
                    selected_options: p.selected_option_ids.clone(),
                    free_text: p.draft_free_text.clone(),
                })
                .collect(),
        }
    }

    /// Toggles an option for single-question (`prompt_index == None`) or a specific prompt.
    pub fn toggle_option(
        &mut self,
        detail: &QuestionDetail,
        prompt_index: Option<usize>,
        option_id: &str,
    ) -> bool {
        if let Some(pi) = prompt_index {
            let Some(spec) = detail.prompts.get(pi) else {
                return false;
            };
            if !spec.options.iter().any(|o| o.id == option_id) {
                return false;
            }
            let Some(slot) = self.prompts.get_mut(pi) else {
                return false;
            };
            toggle_vec(&mut slot.selected_options, option_id, spec.is_multi_select);
            return true;
        }
        if !detail.options.iter().any(|o| o.id == option_id) {
            return false;
        }
        toggle_vec(&mut self.selected_options, option_id, detail.multi_select);
        true
    }

    /// Updates free-text content for single-question (`prompt_index == None`) or a specific prompt.
    pub fn set_free_text(
        &mut self,
        detail: &QuestionDetail,
        prompt_index: Option<usize>,
        value: String,
    ) -> bool {
        if let Some(pi) = prompt_index {
            let Some(spec) = detail.prompts.get(pi) else {
                return false;
            };
            if !spec.allow_free_text {
                return false;
            }
            if let Some(slot) = self.prompts.get_mut(pi) {
                slot.free_text = value;
                return true;
            }
            return false;
        }
        if !detail.allow_free_text {
            return false;
        }
        self.free_text = value;
        true
    }

    /// Returns `true` when every required single/multi prompt has a valid answer ready to submit.
    pub fn can_submit(&self, detail: &QuestionDetail) -> bool {
        if detail.has_structured_prompts() {
            return detail.prompts.iter().enumerate().all(|(pi, spec)| {
                if spec.options.is_empty() && !spec.allow_free_text {
                    return true;
                }
                let Some(slot) = self.prompts.get(pi) else {
                    return false;
                };
                !slot.selected_options.is_empty()
                    || (spec.allow_free_text && !slot.free_text.trim().is_empty())
            });
        }
        !self.selected_options.is_empty()
            || (detail.allow_free_text && !self.free_text.trim().is_empty())
    }
}

fn toggle_vec(selected: &mut Vec<String>, option_id: &str, multi_select: bool) {
    if multi_select {
        if let Some(pos) = selected.iter().position(|id| id == option_id) {
            selected.remove(pos);
        } else {
            selected.push(option_id.to_owned());
        }
    } else if selected.as_slice() == [option_id] {
        selected.clear();
    } else {
        selected.clear();
        selected.push(option_id.to_owned());
    }
}

/// Builds a strictly target-scoped [`QuestionSubmission`] for single-question, multi-question,
/// or cancellation without ever reading active-thread state.
pub fn build_question_submission(
    target: &CardTargetContext,
    interaction_id: &str,
    detail: &QuestionDetail,
    draft: &QuestionCardDraft,
    cancelled: bool,
) -> Option<QuestionSubmission> {
    if cancelled {
        let multi_answers = if detail.has_structured_prompts() {
            detail
                .prompts
                .iter()
                .map(|p| QuestionPromptAnswer {
                    prompt_id: p.id.clone(),
                    selected_options: Vec::new(),
                    free_text: None,
                })
                .collect()
        } else {
            Vec::new()
        };
        return Some(QuestionSubmission {
            host_id: target.host_id.clone(),
            shared_workspace_id: target.shared_workspace_id.clone(),
            thread_id: target.thread_id.clone(),
            interaction_id: interaction_id.to_owned(),
            selected_options: Vec::new(),
            free_text: None,
            multi_answers,
            cancelled: true,
        });
    }

    if !draft.can_submit(detail) {
        return None;
    }

    if detail.has_structured_prompts() {
        let mut answers = Vec::with_capacity(detail.prompts.len());
        for (pi, spec) in detail.prompts.iter().enumerate() {
            let slot = draft.prompts.get(pi);
            let selected_options = slot.map(|s| s.selected_options.clone()).unwrap_or_default();
            let free_text = if spec.allow_free_text {
                slot.and_then(|s| {
                    if s.free_text.trim().is_empty() {
                        None
                    } else if spec.multiline {
                        Some(s.free_text.clone())
                    } else {
                        Some(s.free_text.trim().to_owned())
                    }
                })
            } else {
                None
            };
            answers.push(QuestionPromptAnswer {
                prompt_id: spec.id.clone(),
                selected_options,
                free_text,
            });
        }
        return Some(QuestionSubmission {
            host_id: target.host_id.clone(),
            shared_workspace_id: target.shared_workspace_id.clone(),
            thread_id: target.thread_id.clone(),
            interaction_id: interaction_id.to_owned(),
            selected_options: Vec::new(),
            free_text: None,
            multi_answers: answers,
            cancelled: false,
        });
    }

    let free_text = if detail.allow_free_text && !draft.free_text.trim().is_empty() {
        Some(if detail.multiline {
            draft.free_text.clone()
        } else {
            draft.free_text.trim().to_owned()
        })
    } else {
        None
    };

    Some(QuestionSubmission {
        host_id: target.host_id.clone(),
        shared_workspace_id: target.shared_workspace_id.clone(),
        thread_id: target.thread_id.clone(),
        interaction_id: interaction_id.to_owned(),
        selected_options: draft.selected_options.clone(),
        free_text,
        multi_answers: Vec::new(),
        cancelled: false,
    })
}

fn shared_key_for(target: &CardTargetContext, interaction_id: &str) -> SharedInteractionKey {
    SharedInteractionKey {
        host_id: target.host_id.clone(),
        shared_workspace_id: target.shared_workspace_id.clone(),
        thread_id: target.thread_id.clone(),
        interaction_id: interaction_id.to_owned(),
    }
}

/// Attempts to dispatch a structured question submission or cancellation for `(target, card)`
/// with strict anti-double-submit protection unified under `UiStore` shared locks (`C05`).
pub fn try_submit_question(
    cx: &FeatureCtx,
    target: &CardTargetContext,
    card: &InteractionCard,
    cancelled: bool,
) -> SubmitAttempt {
    if card.is_resolved() {
        return SubmitAttempt::AlreadyResolved;
    }
    let InteractionPayload::Question(detail) = &card.payload else {
        return SubmitAttempt::InvalidPayload;
    };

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
                    "原问答提交状态已重置，请重新提交".to_owned(),
                );
            }
        }
    }

    let draft = domain.question_draft(&key, detail);

    let Some(submission) = build_question_submission(target, &card.id, detail, &draft, cancelled)
    else {
        push_card_toast(
            &cx.store,
            &format!("card-question-incomplete:{}", card.id),
            ToastTone::Warning,
            "请先完成所有必答项再提交",
        );
        return SubmitAttempt::InvalidPayload;
    };

    if !domain.begin_submission(key.clone(), SubmissionKind::Question) {
        return SubmitAttempt::AlreadyInFlight;
    }

    let prev_receipt_seq = cx.store.transient.borrow().approval_dispatch_seq;
    let prev_disconnected = *cx.store.transport_disconnected.borrow();
    let prev_exhausted_len = cx.store.exhausted_backpressure.borrow().len();

    cx.dispatch(UiIntent::SubmitQuestion(submission));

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
                    &format!("card-question-fail:{}", card.id),
                    ToastTone::Error,
                    reason,
                );
                return SubmitAttempt::FailedImmediate;
            }
            ApprovalDispatchOutcome::Disconnected => {
                let reason = "后台核心通道已断开，问答未送达，请重连后重试".to_owned();
                domain.fail_submission(&key, reason.clone());
                push_card_toast(
                    &cx.store,
                    &format!("card-question-fail:{}", card.id),
                    ToastTone::Error,
                    reason,
                );
                return SubmitAttempt::FailedImmediate;
            }
        }
    }

    // Fallback path for isolated unit tests whose mock `cx.emit` does not route through
    // `bridge::dispatch::handle_intent`: keep `UiStore` shared lock and `domain` aligned.
    let now_disconnected = *cx.store.transport_disconnected.borrow();
    let now_exhausted_len = cx.store.exhausted_backpressure.borrow().len();
    let immediate_failure = if now_exhausted_len > prev_exhausted_len {
        Some("命令队列背压已耗尽，问答未送达，请重试".to_owned())
    } else if now_disconnected && (!prev_disconnected || cx.store.core.is_some()) {
        Some("后台核心通道已断开，问答未送达，请重连后重试".to_owned())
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
            &format!("card-question-fail:{}", card.id),
            ToastTone::Error,
            reason,
        );
        return SubmitAttempt::FailedImmediate;
    }

    if let Some(token) = cx
        .store
        .begin_interaction_submission_typed(shared_key.clone(), SharedInteractionKind::Question)
    {
        cx.store
            .mark_interaction_attempt_accepted(shared_key, token);
    }
    SubmitAttempt::Dispatched
}

/// Renders the structured question card body (single-prompt or multi-prompt, options, free text,
/// Submit/Cancel actions with submitting/error recovery states, or immutable audit strip).
pub fn render_question_body(
    cx: &FeatureCtx,
    theme: &NshTheme,
    target: &CardTargetContext,
    card: &InteractionCard,
    detail: &QuestionDetail,
) -> AnyElement {
    let domain = card_domain_store(&cx.store);
    let key = InteractionSubmissionKey::from_target(target, &card.id);
    let shared_key = shared_key_for(target, &card.id);
    let pending = card.is_pending();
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

    let draft = domain.question_draft(&key, detail);
    let can_submit = pending && !is_submitting && draft.can_submit(detail);
    let resolved_summary = card.resolution_summary();
    let positive = card.resolution.as_ref().is_some_and(|r| r.is_positive());
    let is_multi_prompt = detail.has_structured_prompts();

    let ui_px = card_ui_font_px(theme);
    let ui_lh = theme.typo.ui_line_height.max(ui_px + 5.0);
    let hover_bg = theme.hover;
    let active_bg = theme.active;
    let press_ink_bg = theme.press_ink_bg();
    let err_sig = theme.signal(SignalPriority::Error);
    let run_sig = theme.signal(SignalPriority::Running);

    let prompt_sections: Vec<AnyElement> = if is_multi_prompt {
        detail
            .prompts
            .iter()
            .enumerate()
            .map(|(pi, spec)| {
                let slot = draft.prompts.get(pi);
                let selected = slot.map(|s| s.selected_options.as_slice()).unwrap_or(&[]);
                let free_text = slot.map(|s| s.free_text.as_str()).unwrap_or("");
                render_prompt_section(
                    theme,
                    &domain,
                    &key,
                    &card.id,
                    pi,
                    detail,
                    spec,
                    selected,
                    free_text,
                    pending && !is_submitting,
                )
            })
            .collect()
    } else {
        Vec::new()
    };

    let single_body = if !is_multi_prompt {
        let dom_input = Rc::clone(&domain);
        let key_input = key.clone();
        let detail_input = detail.clone();
        let placeholder = detail
            .free_text_placeholder
            .clone()
            .unwrap_or_else(|| "输入补充说明…".to_owned());

        Some(
            view()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(9.))
                .child(
                    text(SharedString::from(detail.prompt.clone()))
                        .text_size(px(ui_px))
                        .line_height(px(ui_lh))
                        .text_color(theme.text_muted),
                )
                .when(!detail.options.is_empty(), |col| {
                    col.child(render_question_options_list(
                        theme,
                        &domain,
                        &key,
                        &card.id,
                        detail,
                        &detail.options,
                        &draft.selected_options,
                        detail.multi_select,
                        pending && !is_submitting,
                        None,
                    ))
                })
                .when(pending && detail.allow_free_text, |col| {
                    col.child(render_free_text_input_box(
                        theme,
                        &format!("q-free-text-{}", card.id),
                        draft.free_text.clone(),
                        placeholder,
                        detail.multiline,
                        is_submitting,
                        Rc::new(move |val: String| {
                            dom_input.set_question_free_text(
                                key_input.clone(),
                                &detail_input,
                                None,
                                val,
                            );
                        }),
                    ))
                })
                .into_element(),
        )
    } else {
        None
    };

    let actions_el = if pending {
        let cx_submit = cx.clone();
        let target_submit = target.clone();
        let card_submit = card.clone();

        let cx_cancel = cx.clone();
        let target_cancel = target.clone();
        let card_cancel = card.clone();

        let submit_base = view()
            .test_id(&format!("btn-submit-q-{}", card.id))
            .min_h(px(32.))
            .px(px(14.))
            .py(px(4.))
            .rounded(theme.r_control)
            .bg(if can_submit { theme.ink } else { theme.inset })
            .border_1()
            .border_color(if can_submit { theme.ink } else { theme.line })
            .flex()
            .flex_row()
            .items_center()
            .gap(px(5.))
            .child(render_card_svg(
                CardIcon::Check,
                14.0,
                if can_submit {
                    theme.ink_fg
                } else {
                    theme.text_faint
                },
            ))
            .child(
                text(if is_submitting {
                    "提交中…"
                } else {
                    "提交"
                })
                .text_size(px(ui_px))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if can_submit {
                    theme.ink_fg
                } else {
                    theme.text_faint
                }),
            );

        let submit_btn = if can_submit {
            with_neutral_focus(
                submit_base
                    .cursor_pointer()
                    .hover(|s| s.opacity(0.9))
                    .active(move |s| s.bg(press_ink_bg))
                    .on_press(move || {
                        let _ =
                            try_submit_question(&cx_submit, &target_submit, &card_submit, false);
                    }),
                theme,
            )
            .into_element()
        } else {
            submit_base.opacity(0.65).into_element()
        };

        let cancel_base = view()
            .test_id(&format!("btn-cancel-q-{}", card.id))
            .min_h(px(32.))
            .px(px(12.))
            .py(px(4.))
            .rounded(theme.r_control)
            .bg(theme.panel)
            .border_1()
            .border_color(theme.line)
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.))
            .child(
                text("取消")
                    .text_size(px(ui_px))
                    .text_color(if is_submitting {
                        theme.text_faint
                    } else {
                        theme.text_muted
                    }),
            );

        let cancel_btn = if is_submitting {
            cancel_base.opacity(0.6).into_element()
        } else {
            with_neutral_focus(
                cancel_base
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .active(move |s| s.bg(active_bg))
                    .on_press(move || {
                        let _ = try_submit_question(&cx_cancel, &target_cancel, &card_cancel, true);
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
                .child(submit_btn)
                .child(cancel_btn)
                .when(is_submitting, |row| {
                    let store_withdraw = Rc::clone(&cx.store);
                    let dom_withdraw = Rc::clone(&domain);
                    let key_withdraw = key.clone();
                    let shared_withdraw = shared_key.clone();
                    let withdraw_btn = if is_queued_unaccepted {
                        Some(
                            with_neutral_focus(
                                view()
                                    .test_id("btn-card-withdraw-queued-question")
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
                                                "已撤回排队等待中的问答提交，可重新选择".to_owned(),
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
                                    .test_id(&format!("btn-card-reconcile-question-{}", card.id))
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
                            .test_id(&format!("question-submitting-badge-{}", card.id))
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
        .children(prompt_sections)
        .when_some(single_body, |col, el| col.child(el))
        .when_some(error_msg, |col, err| {
            col.child(
                view()
                    .test_id(&format!("question-error-{}", card.id))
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

#[allow(clippy::too_many_arguments)]
fn render_prompt_section(
    theme: &NshTheme,
    domain: &Rc<super::CardDomainStore>,
    key: &InteractionSubmissionKey,
    card_id: &str,
    prompt_index: usize,
    detail: &QuestionDetail,
    item: &QuestionPromptItem,
    selected: &[String],
    free_text: &str,
    interactive: bool,
) -> AnyElement {
    let ui_px = card_ui_font_px(theme);
    let ui_lh = theme.typo.ui_line_height.max(ui_px + 5.0);
    let mono = theme.fonts.mono_stack.clone();
    let header_text = item.header.trim().to_owned();
    let mode_badge = if item.options.is_empty() {
        "输入"
    } else if item.is_multi_select {
        "多选"
    } else {
        "单选"
    };

    let dom_input = Rc::clone(domain);
    let key_input = key.clone();
    let detail_input = detail.clone();
    let placeholder = item
        .free_text_placeholder
        .clone()
        .unwrap_or_else(|| "输入回答…".to_owned());

    view()
        .test_id(&format!("q-prompt-section-{card_id}-{prompt_index}"))
        .w_full()
        .p(px(10.))
        .rounded(theme.r_control)
        .bg(theme.inset)
        .border_1()
        .border_color(theme.line)
        .flex()
        .flex_col()
        .gap(px(7.))
        .child(
            view()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .min_w(px(0.))
                        .child(
                            view()
                                .px(px(6.))
                                .min_h(px(26.))
                                .rounded(theme.r_chip)
                                .bg(theme.panel)
                                .border_1()
                                .border_color(theme.line)
                                .flex()
                                .items_center()
                                .flex_shrink_0()
                                .child(
                                    text(SharedString::from(format!("Q{}", prompt_index + 1)))
                                        .font_family(mono)
                                        .text_size(px(ui_px))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.text),
                                ),
                        )
                        .when(!header_text.is_empty(), |row| {
                            row.child(
                                text(SharedString::from(header_text))
                                    .text_size(px(ui_px))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.text)
                                    .truncate(),
                            )
                        }),
                )
                .child(
                    view()
                        .px(px(6.))
                        .min_h(px(26.))
                        .rounded(theme.r_chip)
                        .bg(theme.panel)
                        .border_1()
                        .border_color(theme.line)
                        .flex()
                        .items_center()
                        .flex_shrink_0()
                        .child(
                            text(mode_badge)
                                .text_size(px(ui_px))
                                .text_color(theme.text_faint),
                        ),
                ),
        )
        .when(!item.question.trim().is_empty(), |col| {
            col.child(
                text(SharedString::from(item.question.clone()))
                    .text_size(px(ui_px))
                    .line_height(px(ui_lh))
                    .text_color(theme.text_muted),
            )
        })
        .when(!item.options.is_empty(), |col| {
            col.child(render_question_options_list(
                theme,
                domain,
                key,
                card_id,
                detail,
                &item.options,
                selected,
                item.is_multi_select,
                interactive,
                Some(prompt_index),
            ))
        })
        .when(interactive && item.allow_free_text, |col| {
            col.child(render_free_text_input_box(
                theme,
                &format!("q-prompt-input-{card_id}-{prompt_index}"),
                free_text.to_owned(),
                placeholder,
                item.multiline,
                false,
                Rc::new(move |val: String| {
                    dom_input.set_question_free_text(
                        key_input.clone(),
                        &detail_input,
                        Some(prompt_index),
                        val,
                    );
                }),
            ))
        })
        .into_element()
}

#[allow(clippy::too_many_arguments)]
fn render_question_options_list(
    theme: &NshTheme,
    domain: &Rc<super::CardDomainStore>,
    key: &InteractionSubmissionKey,
    card_id: &str,
    detail: &QuestionDetail,
    options: &[QuestionOption],
    selected: &[String],
    multi_select: bool,
    interactive: bool,
    prompt_index: Option<usize>,
) -> AnyElement {
    let ui_px = card_ui_font_px(theme);
    let ui_lh = theme.typo.ui_line_height.max(ui_px + 5.0);
    let hover_bg = theme.hover;
    let active_bg = theme.active;

    let rows: Vec<AnyElement> = options
        .iter()
        .map(|opt| {
            let is_selected = selected.iter().any(|id| id == &opt.id);
            let marker_icon = match (multi_select, is_selected) {
                (false, true) => CardIcon::CircleDot,
                (false, false) => CardIcon::Circle,
                (true, true) => CardIcon::SquareCheck,
                (true, false) => CardIcon::Square,
            };
            let row_id = match prompt_index {
                Some(pi) => format!("q-opt-{card_id}-{pi}-{}", opt.id),
                None => format!("q-opt-{card_id}-{}", opt.id),
            };
            let base = view()
                .test_id(&row_id)
                .w_full()
                .px(px(10.))
                .py(px(8.))
                .rounded(theme.r_control)
                .bg(if is_selected {
                    theme.active
                } else {
                    theme.panel
                })
                .border_1()
                .border_color(if is_selected {
                    theme.line_strong
                } else {
                    theme.line
                })
                .flex()
                .flex_row()
                .items_start()
                .gap(px(8.))
                .child(view().pt(px(3.)).flex_shrink_0().child(render_card_svg(
                    marker_icon,
                    15.0,
                    if is_selected {
                        theme.text
                    } else {
                        theme.text_faint
                    },
                )))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            text(SharedString::from(opt.label.clone()))
                                .text_size(px(ui_px))
                                .line_height(px(ui_lh))
                                .font_weight(if is_selected {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(theme.text),
                        )
                        .when_some(opt.description.as_deref(), |col, desc| {
                            col.child(
                                text(SharedString::from(desc.to_owned()))
                                    .text_size(px(ui_px))
                                    .line_height(px(ui_lh))
                                    .text_color(theme.text_faint),
                            )
                        }),
                );

            if interactive {
                let dom_opt = Rc::clone(domain);
                let key_opt = key.clone();
                let detail_opt = detail.clone();
                let opt_id = opt.id.clone();
                let target_hover = if is_selected { active_bg } else { hover_bg };
                with_neutral_focus(
                    base.cursor_pointer()
                        .hover(move |s| s.bg(target_hover))
                        .active(move |s| s.bg(active_bg))
                        .on_press(move || {
                            dom_opt.toggle_question_option(
                                key_opt.clone(),
                                &detail_opt,
                                prompt_index,
                                &opt_id,
                            );
                        }),
                    theme,
                )
                .into_element()
            } else {
                base.into_element()
            }
        })
        .collect();

    view()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(6.))
        .children(rows)
        .into_element()
}

fn render_free_text_input_box(
    theme: &NshTheme,
    test_id: &str,
    value: String,
    placeholder: String,
    multiline: bool,
    readonly: bool,
    on_change: Rc<dyn Fn(String)>,
) -> AnyElement {
    let ui_px = card_ui_font_px(theme);
    let ui_lh = theme.typo.ui_line_height.max(ui_px + 5.0);
    let mono = theme.fonts.mono_stack.clone();

    let field = input()
        .test_id(test_id)
        .w_full()
        .value(value)
        .placeholder(placeholder)
        .placeholder_color(theme.text_faint)
        .multiline(multiline)
        .readonly(readonly)
        .text_size(px(ui_px))
        .line_height(px(ui_lh))
        .text_color(theme.text)
        .when(multiline, |el| el.min_h(px(72.)).font_family(mono))
        .on_change(move |next: &str| {
            on_change(next.to_owned());
        });

    view()
        .w_full()
        .min_h(if multiline { px(84.) } else { px(38.) })
        .px(px(10.))
        .py(if multiline { px(8.) } else { px(4.) })
        .rounded(theme.r_control)
        .bg(theme.panel)
        .border_1()
        .border_color(theme.line)
        .flex()
        .items_center()
        .child(field)
        .into_element()
}
