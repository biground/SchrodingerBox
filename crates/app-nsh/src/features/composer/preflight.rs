//! Single authoritative pre-submit annotation review orchestrator (`WO-208`, `R2 §四`, `Prep-B`).
//!
//! Invariants:
//! - Both direct composer sends and queued message dequeues MUST pass through [`submit_with_preflight`].
//! - Drafts with zero annotations bypass annotation review immediately (ordinary sends never block
//!   on `210`/`211`).
//! - Drafts carrying annotations invoke `ui.preflight_review` (backed by
//!   [`crate::contracts::CompositePreflightReviewPort`], supporting `PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS`
//!   and `PREFLIGHT_SLOT_DIFF_ANNOTATIONS` without overwriting each other). Missing reviewers fail
//!   closed and preserve the complete draft.
//! - Non-`Ready` outcomes (`NeedPage`, `Loading`, `StaleLocked`, `Blocked`) NEVER send:
//!   - `NeedPage` / `Loading` persist a complete immutable [`PendingSubmitSnapshot`] (`request_id`,
//!     `owner`, `draft_key`, `draft_version`, `annotations`, attachments, and full `SendDraftPayload`).
//!   - `Loading` is NEVER treated as success.
//!   - `StaleLocked` latches the stale annotation IDs until explicitly rebound or deleted.
//! - `PreflightRevalidateNotice` (from `210` page load or `211` background disk diff review)
//!   revalidates the stored immutable snapshot AT MOST ONCE, verifying `request_id`, `owner`,
//!   `draft_key`, `draft_version`, unchanged annotations, unclosed shutdown seal, and absence of
//!   active `StaleLocked` before dispatching.

use std::rc::Rc;

use workbench_core::model::DEFAULT_TRANSCRIPT_PAGE_SIZE;

use crate::bridge::dispatch::handle_intent;
use crate::contracts::{
    PageConsumer, PreflightRevalidateNotice, PreflightReviewOutcome, PreflightReviewPort,
    PreflightReviewRequest, SendDraftPayload, UiIntent,
};
use crate::store::{DirtyFlags, PendingPreflightReview, SubmitDispatchOutcome, UiStore};
use crate::theme::{TOAST_DEFAULT_DURATION, ToastTone};

use super::state::{ComposerRuntime, PendingSubmitSnapshot};

/// Structured outcome of WO-208's unified preflight orchestration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComposerSubmitDecision {
    /// Draft passed preflight (or carried zero annotations) and was dispatched to `UiIntent::SendDraft`.
    Dispatched,
    /// Blocked because graceful shutdown already sealed business writes.
    ShutdownSealed,
    /// Blocked because one or more annotations are latched `StaleLocked` until rebound or deleted.
    StaleLocked {
        stale_annotation_ids: Vec<String>,
        reason: String,
    },
    /// Waiting for `210` to load missing message page(s); immutable snapshot retained for single revalidation.
    AwaitingPage { request_id: u64, thread_id: String },
    /// Waiting for `211` background disk Diff verification; NEVER treated as ready.
    AwaitingLoading { request_id: u64 },
    /// Fail-closed rejection (missing reviewer, corrupted anchor, wrong owner, etc.); draft preserved.
    Blocked { reason: String },
}

/// Single authoritative submission entry point for BOTH direct sends and queue dequeues (`R2 §四`).
pub fn submit_with_preflight(
    ui: &UiStore,
    runtime: &ComposerRuntime,
    payload: SendDraftPayload,
    source_queue_id: Option<u64>,
) -> ComposerSubmitDecision {
    if *ui.shutdown_closing.borrow() {
        return ComposerSubmitDecision::ShutdownSealed;
    }

    let owner = (!payload.draft_key.is_empty()).then(|| payload.draft_key.clone());

    // Ordinary drafts without annotations never depend on `210` / `211`.
    if payload.annotations.is_empty() {
        return dispatch_send_draft_checked(ui, runtime, owner, payload, source_queue_id);
    }

    // Reconcile any existing stale lock against the payload's annotations; if any locked ID is
    // still present with an unchanged anchor/quote fingerprint, remain fail-closed (`P2-1`).
    {
        let mut st = runtime.state.borrow_mut();
        st.reconcile_stale_lock_for_draft(&payload.draft_key, &payload.annotations);
        if let Some(lock) = st.stale_locks.get(&payload.draft_key).cloned() {
            let ids: Vec<String> = lock.locked_annotations.keys().cloned().collect();
            record_submit_notice(ui, &lock.reason, None);
            return ComposerSubmitDecision::StaleLocked {
                stale_annotation_ids: ids,
                reason: lock.reason,
            };
        }
    }

    let request_id = ui.next_reveal_request_id();
    let req = PreflightReviewRequest {
        request_id,
        draft_key: payload.draft_key.clone(),
        draft_version: payload.draft_version,
        host_id: payload.remote_host_id.clone(),
        thread_id: payload.thread_id.clone(),
        annotations: payload.annotations.clone(),
    };

    let reviewer: Rc<dyn PreflightReviewPort> = Rc::clone(&*ui.preflight_review.borrow());
    let outcome = reviewer.review_before_submit(ui, &req);

    apply_preflight_outcome(ui, runtime, owner, payload, source_queue_id, req, outcome)
}

fn apply_preflight_outcome(
    ui: &UiStore,
    runtime: &ComposerRuntime,
    owner: Option<String>,
    payload: SendDraftPayload,
    source_queue_id: Option<u64>,
    req: PreflightReviewRequest,
    outcome: PreflightReviewOutcome,
) -> ComposerSubmitDecision {
    match outcome {
        PreflightReviewOutcome::Ready => {
            let _ = ui.clear_pending_preflight_review();
            dispatch_send_draft_checked(ui, runtime, owner, payload, source_queue_id)
        }
        PreflightReviewOutcome::NeedPage {
            request_id,
            thread_id,
            item_id,
        } => {
            let reason = format!("批注目标消息页尚未加载（{thread_id}），正在补页复查…");
            let pending = PendingPreflightReview {
                request_id,
                draft_key: req.draft_key.clone(),
                draft_version: req.draft_version,
                host_id: req.host_id.clone(),
                thread_id: req.thread_id.clone(),
                annotations: req.annotations.clone(),
                outcome: PreflightReviewOutcome::NeedPage {
                    request_id,
                    thread_id: thread_id.clone(),
                    item_id,
                },
            };
            {
                let mut st = runtime.state.borrow_mut();
                st.pending_preflight_submit = Some(PendingSubmitSnapshot {
                    request_id,
                    owner,
                    draft_key: payload.draft_key.clone(),
                    draft_version: payload.draft_version,
                    annotations: payload.annotations.clone(),
                    payload,
                    source_queue_id,
                    revalidated_once: false,
                });
                st.local_notice = Some((false, reason.clone()));
            }
            record_submit_notice(ui, &reason, Some(pending));
            // Trigger bounded history page load when the target thread is local and has an earlier cursor.
            if req.host_id.is_none() {
                let earliest_seq = ui
                    .model
                    .borrow()
                    .threads
                    .iter()
                    .find(|t| t.id == thread_id)
                    .and_then(|t| t.earliest_loaded_seq);
                if let Some(before_seq) = earliest_seq {
                    handle_intent(
                        ui,
                        UiIntent::LoadOlderTranscript {
                            consumer: PageConsumer::Transcript,
                            thread_id: thread_id.clone(),
                            before_seq,
                            limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
                        },
                    );
                }
            }
            runtime.bump_local();
            ComposerSubmitDecision::AwaitingPage {
                request_id,
                thread_id,
            }
        }
        PreflightReviewOutcome::Loading { request_id } => {
            let reason = "正在后台复核批注引用与磁盘 Diff，完成后将自动复验…".to_owned();
            let pending = PendingPreflightReview {
                request_id,
                draft_key: req.draft_key.clone(),
                draft_version: req.draft_version,
                host_id: req.host_id.clone(),
                thread_id: req.thread_id.clone(),
                annotations: req.annotations.clone(),
                outcome: PreflightReviewOutcome::Loading { request_id },
            };
            {
                let mut st = runtime.state.borrow_mut();
                st.pending_preflight_submit = Some(PendingSubmitSnapshot {
                    request_id,
                    owner,
                    draft_key: payload.draft_key.clone(),
                    draft_version: payload.draft_version,
                    annotations: payload.annotations.clone(),
                    payload,
                    source_queue_id,
                    revalidated_once: false,
                });
                st.local_notice = Some((false, reason.clone()));
            }
            record_submit_notice(ui, &reason, Some(pending));
            runtime.bump_local();
            ComposerSubmitDecision::AwaitingLoading { request_id }
        }
        PreflightReviewOutcome::StaleLocked {
            request_id,
            stale_annotation_ids,
            reason,
        } => {
            let pending = PendingPreflightReview {
                request_id,
                draft_key: req.draft_key.clone(),
                draft_version: req.draft_version,
                host_id: req.host_id.clone(),
                thread_id: req.thread_id.clone(),
                annotations: req.annotations.clone(),
                outcome: PreflightReviewOutcome::StaleLocked {
                    request_id,
                    stale_annotation_ids: stale_annotation_ids.clone(),
                    reason: reason.clone(),
                },
            };
            {
                let mut st = runtime.state.borrow_mut();
                st.pending_preflight_submit = None;
                st.record_stale_lock(
                    &payload.draft_key,
                    &stale_annotation_ids,
                    &payload.annotations,
                    reason.clone(),
                );
                st.local_notice = Some((true, reason.clone()));
            }
            record_submit_notice(ui, &reason, Some(pending));
            runtime.bump_local();
            ComposerSubmitDecision::StaleLocked {
                stale_annotation_ids,
                reason,
            }
        }
        PreflightReviewOutcome::Blocked { reason } => {
            let pending = PendingPreflightReview {
                request_id: req.request_id,
                draft_key: req.draft_key.clone(),
                draft_version: req.draft_version,
                host_id: req.host_id.clone(),
                thread_id: req.thread_id.clone(),
                annotations: req.annotations.clone(),
                outcome: PreflightReviewOutcome::Blocked {
                    reason: reason.clone(),
                },
            };
            {
                let mut st = runtime.state.borrow_mut();
                st.pending_preflight_submit = None;
                st.local_notice = Some((true, reason.clone()));
            }
            record_submit_notice(ui, &reason, Some(pending));
            runtime.bump_local();
            ComposerSubmitDecision::Blocked { reason }
        }
    }
}

/// Handles an async [`PreflightRevalidateNotice`] emitted by `210` (after page load) or `211`
/// (after background disk Diff verification).
///
/// Revalidates the saved complete immutable [`PendingSubmitSnapshot`] AT MOST ONCE:
/// - Rejects if shutdown is closing.
/// - Rejects if `request_id`, `draft_key`, or `draft_version` does not match the stored snapshot.
/// - Rejects if already revalidated once (`revalidated_once == true`).
/// - For direct submits: verifies active composer owner has NOT switched away, live draft version
///   matches `snapshot.draft_version`, and live draft annotations still match `snapshot.annotations`.
/// - For queued submits: verifies the queued item has not been edited or removed.
/// - Re-invokes `ui.preflight_review.review_before_submit` on the original snapshot: ONLY dispatches
///   when the fresh outcome is [`PreflightReviewOutcome::Ready`]. `Loading` / `NeedPage` /
///   `StaleLocked` / `Blocked` NEVER send!
pub fn handle_preflight_revalidate_notice(
    ui: &UiStore,
    runtime: &ComposerRuntime,
    notice: &PreflightRevalidateNotice,
) -> Option<ComposerSubmitDecision> {
    if *ui.shutdown_closing.borrow() {
        return Some(ComposerSubmitDecision::ShutdownSealed);
    }

    let snapshot = {
        let mut st = runtime.state.borrow_mut();
        let Some(pending) = st.pending_preflight_submit.as_mut() else {
            return None;
        };
        if pending.revalidated_once
            || pending.request_id != notice.request_id
            || pending.draft_key != notice.draft_key
            || pending.draft_version != notice.draft_version
        {
            return None;
        }
        // Single-shot gate: claim this snapshot so duplicate notices can NEVER re-trigger sends.
        pending.revalidated_once = true;
        pending.clone()
    };

    // Direct sends must verify owner, draft_version, and exact annotations haven't drifted.
    // Queued sends (`P1-3`) MUST verify the queued item still exists in its owner's queue AND
    // its payload has not been edited or removed while waiting for async preflight revalidation.
    if let Some(qid) = snapshot.source_queue_id {
        let queue_intact = {
            let st = runtime.state.borrow();
            snapshot
                .payload
                .thread_id
                .as_deref()
                .map(|tid| {
                    let owner_key = super::queue::queue_owner_key(
                        snapshot.payload.remote_host_id.as_deref(),
                        tid,
                    );
                    st.queue
                        .find_item(&owner_key, qid)
                        .is_some_and(|item| item.payload == snapshot.payload)
                })
                .unwrap_or(false)
        };
        if !queue_intact {
            runtime.state.borrow_mut().pending_preflight_submit = None;
            let _ = ui.clear_pending_preflight_review();
            runtime.bump_local();
            return None;
        }
    } else {
        let (active_owner, current_version, current_annotations) = {
            let model = ui.model.borrow();
            let active = model.active_composer_draft_key();
            let owner_ref = snapshot.owner.as_deref();
            (
                active,
                model.draft_version_for(owner_ref),
                model.draft_annotations_for(owner_ref).to_vec(),
            )
        };
        if active_owner != snapshot.owner
            || current_version != snapshot.draft_version
            || current_annotations != snapshot.annotations
        {
            runtime.state.borrow_mut().pending_preflight_submit = None;
            let _ = ui.clear_pending_preflight_review();
            runtime.bump_local();
            return None;
        }
    }

    // Never bypass an active stale lock.
    if runtime.state.borrow().has_stale_lock(&snapshot.draft_key) {
        runtime.state.borrow_mut().pending_preflight_submit = None;
        return Some(ComposerSubmitDecision::Blocked {
            reason: "草稿仍存在未解除的过期批注锁".to_owned(),
        });
    }

    let req = PreflightReviewRequest {
        request_id: snapshot.request_id,
        draft_key: snapshot.draft_key.clone(),
        draft_version: snapshot.draft_version,
        host_id: snapshot.payload.remote_host_id.clone(),
        thread_id: snapshot.payload.thread_id.clone(),
        annotations: snapshot.annotations.clone(),
    };
    let reviewer: Rc<dyn PreflightReviewPort> = Rc::clone(&*ui.preflight_review.borrow());
    let outcome = reviewer.review_before_submit(ui, &req);

    match outcome {
        PreflightReviewOutcome::Ready => {
            if let Some(qid) = snapshot.source_queue_id
                && let Some(ref tid) = snapshot.payload.thread_id
            {
                let owner_key =
                    super::queue::queue_owner_key(snapshot.payload.remote_host_id.as_deref(), tid);
                // Re-verify right before dispatch that the item was not removed/mutated (`P1-3`).
                let still_same = runtime
                    .state
                    .borrow()
                    .queue
                    .find_item(&owner_key, qid)
                    .is_some_and(|item| item.payload == snapshot.payload);
                if !still_same {
                    runtime.state.borrow_mut().pending_preflight_submit = None;
                    let _ = ui.clear_pending_preflight_review();
                    runtime.bump_local();
                    return None;
                }
            }
            let _ = ui.clear_pending_preflight_review();
            let decision = dispatch_send_draft_checked(
                ui,
                runtime,
                snapshot.owner,
                snapshot.payload,
                snapshot.source_queue_id,
            );
            Some(decision)
        }
        PreflightReviewOutcome::StaleLocked {
            request_id,
            stale_annotation_ids,
            reason,
        } => {
            {
                let mut st = runtime.state.borrow_mut();
                st.pending_preflight_submit = None;
                st.record_stale_lock(
                    &snapshot.draft_key,
                    &stale_annotation_ids,
                    &snapshot.annotations,
                    reason.clone(),
                );
                st.local_notice = Some((true, reason.clone()));
            }
            record_submit_notice(
                ui,
                &reason,
                Some(PendingPreflightReview {
                    request_id,
                    draft_key: req.draft_key,
                    draft_version: req.draft_version,
                    host_id: req.host_id,
                    thread_id: req.thread_id,
                    annotations: req.annotations,
                    outcome: PreflightReviewOutcome::StaleLocked {
                        request_id,
                        stale_annotation_ids: stale_annotation_ids.clone(),
                        reason: reason.clone(),
                    },
                }),
            );
            runtime.bump_local();
            Some(ComposerSubmitDecision::StaleLocked {
                stale_annotation_ids,
                reason,
            })
        }
        PreflightReviewOutcome::Loading { request_id } => {
            // Re-arm for a subsequent completion notice if another slot is still loading,
            // while strictly refusing to send while Loading!
            if let Some(ref mut pending) = runtime.state.borrow_mut().pending_preflight_submit
                && pending.request_id == request_id
            {
                pending.revalidated_once = false;
            }
            Some(ComposerSubmitDecision::AwaitingLoading { request_id })
        }
        PreflightReviewOutcome::NeedPage {
            request_id,
            thread_id,
            ..
        } => {
            if let Some(ref mut pending) = runtime.state.borrow_mut().pending_preflight_submit
                && pending.request_id == request_id
            {
                pending.revalidated_once = false;
            }
            Some(ComposerSubmitDecision::AwaitingPage {
                request_id,
                thread_id,
            })
        }
        PreflightReviewOutcome::Blocked { reason } => {
            {
                let mut st = runtime.state.borrow_mut();
                st.pending_preflight_submit = None;
                st.local_notice = Some((true, reason.clone()));
            }
            record_submit_notice(ui, &reason, None);
            runtime.bump_local();
            Some(ComposerSubmitDecision::Blocked { reason })
        }
    }
}

/// Dispatches `UiIntent::SendDraft(payload)` to `bridge::dispatch` WITHOUT prematurely clearing
/// confirmed slash commands, scoped config overrides, or queued items (`WO-209b`, `P1-05`).
///
/// Only releases the original item/metadata when `UiStore::transient.last_submit_dispatch_receipt`
/// confirms a fresh (`dispatch_seq > prev_seq`) parent handoff (`Accepted | QueuedBackpressure`).
/// On `Rejected` or `PendingPreflight`, 100% of the original payload, slash chip, overrides, and
/// queue entry remain preserved at their original positions.
fn dispatch_send_draft_checked(
    ui: &UiStore,
    runtime: &ComposerRuntime,
    owner: Option<String>,
    payload: SendDraftPayload,
    source_queue_id: Option<u64>,
) -> ComposerSubmitDecision {
    let draft_key = payload.draft_key.clone();
    let draft_version = payload.draft_version;
    let host_id = payload.remote_host_id.clone();
    let thread_id = payload.thread_id.clone();
    let annotations = payload.annotations.clone();
    let snapshot_payload = (!annotations.is_empty()).then(|| payload.clone());

    let prev_seq = ui.transient.borrow().submit_dispatch_seq;
    handle_intent(ui, UiIntent::SendDraft(payload));

    let receipt = ui
        .transient
        .borrow()
        .last_submit_dispatch_receipt
        .clone()
        .filter(|r| r.dispatch_seq > prev_seq);

    match receipt.map(|r| r.outcome) {
        Some(SubmitDispatchOutcome::Accepted | SubmitDispatchOutcome::QueuedBackpressure) => {
            {
                let mut st = runtime.state.borrow_mut();
                st.pending_preflight_submit = None;
                st.stale_locks.remove(&draft_key);
                st.local_notice = None;
                if let Some(qid) = source_queue_id {
                    if let Some(ref tid) = thread_id {
                        let owner_key = super::queue::queue_owner_key(host_id.as_deref(), tid);
                        let _ = st.queue.remove_item(&owner_key, qid);
                    }
                } else {
                    st.confirmed_slash_by_draft.remove(&draft_key);
                    st.clear_draft_config_overrides(&draft_key);
                }
            }
            if source_queue_id.is_some() {
                runtime.bump_queue();
            }
            runtime.bump_local();
            ComposerSubmitDecision::Dispatched
        }
        Some(SubmitDispatchOutcome::PendingPreflight) => {
            // Secondary preflight inside `handle_submit_draft` returned non-Ready: keep slash
            // chip, overrides, and queue item 100% intact and mirror the pending outcome cleanly.
            let decision = match ui.pending_preflight_review().map(|p| p.outcome) {
                Some(PreflightReviewOutcome::NeedPage {
                    request_id,
                    thread_id,
                    ..
                }) => {
                    if let Some(saved_payload) = snapshot_payload {
                        let mut st = runtime.state.borrow_mut();
                        st.pending_preflight_submit = Some(PendingSubmitSnapshot {
                            request_id,
                            owner,
                            draft_key,
                            draft_version,
                            annotations,
                            payload: saved_payload,
                            source_queue_id,
                            revalidated_once: false,
                        });
                    }
                    ComposerSubmitDecision::AwaitingPage {
                        request_id,
                        thread_id,
                    }
                }
                Some(PreflightReviewOutcome::Loading { request_id }) => {
                    if let Some(saved_payload) = snapshot_payload {
                        let mut st = runtime.state.borrow_mut();
                        st.pending_preflight_submit = Some(PendingSubmitSnapshot {
                            request_id,
                            owner,
                            draft_key,
                            draft_version,
                            annotations,
                            payload: saved_payload,
                            source_queue_id,
                            revalidated_once: false,
                        });
                    }
                    ComposerSubmitDecision::AwaitingLoading { request_id }
                }
                Some(PreflightReviewOutcome::StaleLocked {
                    stale_annotation_ids,
                    reason,
                    ..
                }) => {
                    let mut st = runtime.state.borrow_mut();
                    st.pending_preflight_submit = None;
                    st.record_stale_lock(
                        &draft_key,
                        &stale_annotation_ids,
                        &annotations,
                        reason.clone(),
                    );
                    st.local_notice = Some((true, reason.clone()));
                    ComposerSubmitDecision::StaleLocked {
                        stale_annotation_ids,
                        reason,
                    }
                }
                Some(PreflightReviewOutcome::Blocked { reason }) => {
                    let mut st = runtime.state.borrow_mut();
                    st.pending_preflight_submit = None;
                    st.local_notice = Some((true, reason.clone()));
                    ComposerSubmitDecision::Blocked { reason }
                }
                _ => {
                    let reason = "发送前二次复核未就绪，已保留原草稿".to_owned();
                    let mut st = runtime.state.borrow_mut();
                    st.pending_preflight_submit = None;
                    st.local_notice = Some((true, reason.clone()));
                    ComposerSubmitDecision::Blocked { reason }
                }
            };
            runtime.bump_local();
            decision
        }
        Some(SubmitDispatchOutcome::Rejected(reason)) => {
            {
                let mut st = runtime.state.borrow_mut();
                st.pending_preflight_submit = None;
                st.local_notice = Some((true, reason.clone()));
            }
            runtime.bump_local();
            ComposerSubmitDecision::Blocked { reason }
        }
        None => {
            let reason = "发送未被核心层接管，已保留原内容".to_owned();
            {
                let mut st = runtime.state.borrow_mut();
                st.pending_preflight_submit = None;
                st.local_notice = Some((true, reason.clone()));
            }
            runtime.bump_local();
            ComposerSubmitDecision::Blocked { reason }
        }
    }
}

fn record_submit_notice(ui: &UiStore, reason: &str, pending: Option<PendingPreflightReview>) {
    {
        let mut tr = ui.transient.borrow_mut();
        tr.last_submit_rejection = Some(reason.to_owned());
        tr.remote_create_verification_notice = None;
        if let Some(p) = pending {
            tr.pending_preflight_review = Some(p);
        }
    }
    let id = ui
        .toast
        .borrow_mut()
        .show(ToastTone::Warning, reason.to_owned());
    ui.signals.toast_action.set(None);
    ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
    let mut dirty = DirtyFlags::default();
    dirty.composer = true;
    dirty.toast = true;
    dirty.transient = true;
    ui.commit_dirty(&dirty);
}
