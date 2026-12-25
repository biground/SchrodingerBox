//! Floating Composer Dock & Editor Feature (`WO-208`).
//!
//! Exclusive writable subtree: `crates/app-nsh/src/features/composer/**`.
//! Owns:
//! - Optical glass floating composer dock & multiline native `<Input>` (`dock.rs`)
//! - Multiline inline ghost-text prediction + presentation guard + atomic `insert_text` (`prediction.rs`)
//! - Single authoritative pre-submit annotation review orchestrator (`preflight.rs`)
//! - Per-thread FIFO follow-up queue with per-event transition auto-dequeue (`queue.rs`)
//! - Unified `/` command/skill/template overlay & 3-field prompt template manager modal (`slash.rs`)
//! - `@` workspace file / historical thread / pinned message autocomplete overlay (`mention.rs`)
//! - 6-group chips, annotation shelf, `DraggedThreadRef` drop target, OS file drop & paste (`attachments.rs`)
//! - 5 mutually exclusive popovers (`popovers.rs`)
//! - Session-bottom usage/context/quota strip & reusable `estimate_quota` helpers (`usage_bar.rs`)

pub mod attachments;
pub mod dock;
pub mod mention;
pub mod popovers;
pub mod prediction;
pub mod preflight;
pub mod queue;
pub mod slash;
pub mod state;
pub mod usage_bar;

#[cfg(test)]
mod tests;

use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use nsh_core::prelude::*;
use workbench_core::command::CoreEvent;

use crate::contracts::{
    FeatureCtx, OverlayDismissTarget, PreflightRevalidateNotice, UiIntent,
    set_ghost_present_receipt_hook,
};
use crate::shell::shortcuts::ShellFocusRegion;
use crate::store::UiStore;

pub use usage_bar::{
    COMPOSER_USAGE_BAR_HEIGHT, QuotaBackcalcEstimate, QuotaBackcalcWindowSpec, QuotaModelFamily,
    QuotaWindowUsageSample, UsageMetricTone, UsagePopoverKind, UsageStripItem,
    build_agy_quota_backcalc_specs, build_codex_quota_backcalc_specs, estimate_quota,
    estimate_quota_backcalc, format_codex_reset_local_time, format_iso_reset_local_time,
    format_local_reset_with_today, format_quota_countdown,
};

use self::popovers::{ComposerPopoverKind, close_composer_popover};
use self::preflight::handle_preflight_revalidate_notice;
use self::queue::{
    enqueue_draft_for_composer, handle_steer_or_queue_intent, process_pending_thread_transitions,
};
use self::slash::{close_slash_menu, close_slash_template_modal};
use self::state::{
    ComposerRuntime, route_ghost_present_receipt_to_runtimes, runtime_for_store,
    try_runtime_for_store_ref,
};

/// One-time root installation hook for WO-208 (`features/composer`).
///
/// Wires:
/// 1. `ShellFocusRegion::Composer` real keyboard focus consumer (invalidates on unmount);
/// 2. `register_event_observer("composer-208", ...)` for ordered non-streaming lifecycle events
///    & per-event `store.drain_thread_transitions()` queue auto-dequeue;
/// 3. `register_intent_handler("composer-208", ...)` intercepting `QueueDraft`, `SteerDraft`,
///    `SteerOrQueue` (returning `true` so `bridge/dispatch.rs` never falls back to unqueued send),
///    `DismissOverlay`, and `Custom(domain="composer")`;
/// 4. `register_preflight_revalidate_listener("composer-208", ...)` for `210`/`211` single-shot
///    async revalidation.
pub fn install(cx: &FeatureCtx) {
    let runtime = runtime_for_store(&cx.store);

    // 1. Real F6 focus consumer for `ShellFocusRegion::Composer`.
    {
        let rt_focus = Rc::clone(&runtime);
        cx.register_focus_region_consumer(ShellFocusRegion::Composer, move || {
            let input_ref = rt_focus.state.borrow().focus_handle.input_ref.clone();
            if let Some(handle) = input_ref {
                handle.focus();
                true
            } else {
                false
            }
        });
    }

    // 2. Non-streaming CoreEvent observer (zero per-token streaming subscriptions).
    cx.register_event_observer("composer-208", move |ui: &UiStore, event: &CoreEvent| {
        let Some(rt) = try_runtime_for_store_ref(ui) else {
            return;
        };
        observe_composer_core_event(ui, &rt, event);
    });

    // 3. Intent handler taking ownership of QueueDraft / SteerDraft / SteerOrQueue & overlays.
    cx.register_intent_handler("composer-208", move |ui: &UiStore, intent: &UiIntent| {
        let Some(rt) = try_runtime_for_store_ref(ui) else {
            return false;
        };
        handle_composer_intent(ui, &rt, intent)
    });

    // 4. Async preflight revalidation listener (`210` page load & `211` background diff review).
    cx.register_preflight_revalidate_listener(
        "composer-208",
        move |ui: &UiStore, notice: &PreflightRevalidateNotice| {
            let Some(rt) = try_runtime_for_store_ref(ui) else {
                return;
            };
            let _ = handle_preflight_revalidate_notice(ui, &rt, notice);
        },
    );

    // 5. Shared ghost-text presentation receipt hook (`P2-2`: routes genuine presented receipts
    //    emitted by `202`/`216` into live composer trackers without ever synthesizing receipts).
    set_ghost_present_receipt_hook(Some(Arc::new(|receipt| {
        route_ghost_present_receipt_to_runtimes(receipt);
    })));
}

/// Mounts the floating optical composer dock slot ONCE into `shell/layout.rs`.
pub fn mount(cx: FeatureCtx) -> AnyElement {
    dock::mount(cx)
}

fn observe_composer_core_event(ui: &UiStore, runtime: &ComposerRuntime, event: &CoreEvent) {
    let mut needs_local_bump = false;
    let mut needs_ghost_bump = false;
    let mut needs_prediction_refresh = false;
    let mut needs_overlay_bump = false;
    let mut needs_queue_bump = false;

    // 1. Feed prediction cache lifecycle (strictly non-streaming events).
    {
        let mut st = runtime.state.borrow_mut();
        st.predictions.observe_lifecycle(event);
        match event {
            CoreEvent::NextPromptsReady {
                thread_id,
                user_item_id,
                user_item_seq,
                candidates,
            } => {
                st.predictions
                    .ready(thread_id, user_item_id, *user_item_seq, candidates.clone());
                needs_prediction_refresh = true;
            }
            CoreEvent::PredictionTailPending { thread_id, pending } => {
                st.predictions.set_tail(thread_id, *pending, Instant::now());
                needs_prediction_refresh = true;
            }
            CoreEvent::SlashTemplatesUpdated { .. } => {
                // Keep `208` template manager & `/` menu synchronized bidirectionally with `214`.
                needs_local_bump = true;
            }
            CoreEvent::ThreadSelected { .. }
            | CoreEvent::ThreadCreated { .. }
            | CoreEvent::RemoteThreadOpened { .. }
            | CoreEvent::RemoteThreadClosed { .. } => {
                // P1-4, P2-R2-1 & WO-209b P0-01: synchronously invalidate stale ghost plan/tracker,
                // close slash/mention/permission overlays, clear pending dangerous permission
                // confirmation & staged local Codex permission, and reset IME composing state.
                st.invalidate_ghost_on_owner_or_draft_change();
                st.slash_overlay.open = false;
                st.slash_overlay.trigger = None;
                st.mention_overlay.open = false;
                st.mention_overlay.trigger = None;
                st.pending_dangerous_permission = None;
                st.composing = false;
                st.composing_text.clear();
                if matches!(st.open_popover, Some(ComposerPopoverKind::Permission)) {
                    st.open_popover = None;
                }
                let _ = ui.clear_staged_local_codex_permission();
                needs_ghost_bump = true;
                needs_overlay_bump = true;
                needs_local_bump = true;
            }
            CoreEvent::ThreadConfigUpdated { thread_id, .. } => {
                // P1-2: once authoritative thread config arrives, drop scoped override for that thread.
                st.clear_draft_config_overrides(thread_id);
                needs_local_bump = true;
            }
            CoreEvent::RemoteThreadConfigUpdated {
                host_id, thread_id, ..
            } => {
                let remote_key =
                    workbench_core::model::WorkbenchStore::remote_draft_key(host_id, thread_id);
                st.clear_draft_config_overrides(&remote_key);
                needs_local_bump = true;
            }
            CoreEvent::ThreadArchived {
                archived_thread_ids,
                ..
            } => {
                for tid in archived_thread_ids {
                    st.queue.clear_owner(tid);
                    st.confirmed_slash_by_draft.remove(tid);
                    st.stale_locks.remove(tid);
                    st.clear_draft_config_overrides(tid);
                }
                st.invalidate_ghost_on_owner_or_draft_change();
                needs_queue_bump = true;
                needs_ghost_bump = true;
            }
            CoreEvent::PairedPeerRemoved { host_id, .. } => {
                st.predictions.clear_remote_host(host_id);
                st.queue.clear_remote_host(host_id);
                st.invalidate_ghost_on_owner_or_draft_change();
                needs_queue_bump = true;
                needs_ghost_bump = true;
            }
            CoreEvent::PairedPeerRevocationUpdated {
                host_id, revoked, ..
            } if *revoked => {
                st.predictions.clear_remote_host(host_id);
                st.queue.clear_remote_host(host_id);
                st.invalidate_ghost_on_owner_or_draft_change();
                needs_queue_bump = true;
                needs_ghost_bump = true;
            }
            CoreEvent::TurnStopped { updated_thread, .. } => {
                st.stop_pending_threads.remove(&updated_thread.id);
                needs_local_bump = true;
            }
            CoreEvent::ThreadStateUpdated { .. } | CoreEvent::RemoteThreadUpdated { .. } => {
                needs_local_bump = true;
            }
            CoreEvent::DraftSaved {
                draft_key,
                version,
                applied,
                ..
            } => {
                // P1-R2-2: `DraftSaved` is the persistence ack for our own `SaveDraft`; NEVER wipe
                // the active ghost plan or confirmed presentation receipt for matching/older versions!
                // Only invalidate if an applied external save strictly advances beyond `plan.key.draft_rev`.
                let active_key = ui
                    .model
                    .borrow()
                    .active_composer_draft_key()
                    .unwrap_or_default();
                let externally_advanced = *applied
                    && draft_key == &active_key
                    && st.active_ghost_plan.as_ref().is_some_and(|plan| {
                        plan.key.owner == *draft_key && *version > plan.key.draft_rev
                    });
                if externally_advanced {
                    st.invalidate_ghost_on_owner_or_draft_change();
                    needs_ghost_bump = true;
                }
                needs_local_bump = true;
            }
            _ => {}
        }
    }

    // 2. Drain ALL per-event thread transitions (`Prep-A`: never rely on single-slot `last_thread_transition`).
    let dequeued = process_pending_thread_transitions(ui, runtime);
    if !dequeued.is_empty() {
        needs_queue_bump = true;
    }

    if needs_prediction_refresh {
        // P2-R2-3: recompute active ghost plan immediately when prediction cache updates
        // (mounted UI routes through the lightweight `prediction_rev` effect; headless calls directly).
        if runtime.mounted_signals.borrow().is_some() {
            runtime.bump_prediction();
        } else {
            dock::refresh_ghost_plan_for_active_draft(ui, runtime, 0);
        }
    }
    if needs_overlay_bump {
        runtime.bump_overlay_local(ui);
    }
    if needs_local_bump {
        runtime.bump_local();
    }
    if needs_ghost_bump {
        runtime.bump_ghost();
    }
    if needs_queue_bump {
        runtime.bump_queue();
    }
}

fn handle_composer_intent(ui: &UiStore, runtime: &ComposerRuntime, intent: &UiIntent) -> bool {
    match intent {
        UiIntent::QueueDraft(payload) => {
            let _ = enqueue_draft_for_composer(ui, runtime, payload.clone());
            true
        }
        UiIntent::SteerDraft(payload) => {
            handle_steer_or_queue_intent(ui, runtime, payload.clone(), true)
        }
        UiIntent::SteerOrQueue(payload) => {
            handle_steer_or_queue_intent(ui, runtime, payload.clone(), false)
        }
        UiIntent::DismissOverlay(target) => match target {
            OverlayDismissTarget::SlashMenu => {
                close_slash_menu(ui, runtime);
                true
            }
            OverlayDismissTarget::MentionMenu => {
                mention::close_mention_menu(ui, runtime);
                true
            }
            OverlayDismissTarget::ComposerMenu => close_composer_popover(ui, runtime),
            OverlayDismissTarget::SlashTemplateModal => {
                close_slash_template_modal(ui, runtime);
                true
            }
            OverlayDismissTarget::DangerousConfirm => {
                let had = {
                    let mut st = runtime.state.borrow_mut();
                    let a = st.pending_dangerous_permission.take().is_some();
                    let b = st
                        .slash_template_modal
                        .pending_delete_confirm
                        .take()
                        .is_some();
                    a || b
                };
                if had {
                    runtime.bump_overlay_local(ui);
                }
                had
            }
            _ => false,
        },
        UiIntent::Custom {
            domain,
            action,
            payload,
        } if *domain == "composer" => {
            match action.as_str() {
                "finish_expired_create_verification" => {
                    // Already dispatched by `bridge/dispatch.rs`; refresh local banner state.
                    runtime.bump_local();
                    true
                }
                "acknowledge_unresolved_remote_creates" => {
                    // Support explicit `<host_id>\0<shared_workspace_id>` delimiter in addition
                    // to JSON / `host/sw` already handled by `bridge/dispatch.rs` (`R4 §4`).
                    if let Some(raw) = payload.as_deref()
                        && let Some((host_id, sw_id)) = raw.split_once('\0')
                        && !host_id.trim().is_empty()
                    {
                        let _ = crate::bridge::acknowledge_unresolved_remote_creates(
                            ui,
                            host_id.trim(),
                            sw_id.trim(),
                        );
                    }
                    runtime.bump_local();
                    true
                }
                _ => false,
            }
        }
        _ => false,
    }
}
