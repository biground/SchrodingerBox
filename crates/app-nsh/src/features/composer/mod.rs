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
use workbench_core::model::HarnessKind;

use crate::contracts::ports::{ComposerDraftBridgePort, ComposerExtraSnapshot};
use crate::contracts::{
    FeatureCtx, OverlayDismissTarget, PreflightRevalidateNotice, UiIntent,
    set_ghost_present_receipt_hook,
};
use crate::shell::shortcuts::ShellFocusRegion;
use crate::store::{DirtyFlags, UiStore};
use crate::theme::{TOAST_DEFAULT_DURATION, ToastTone};

pub use usage_bar::{
    COMPOSER_USAGE_BAR_HEIGHT, QuotaBackcalcEstimate, QuotaBackcalcWindowSpec, QuotaModelFamily,
    QuotaWindowUsageSample, UsageMetricTone, UsagePopoverKind, UsageStripItem,
    build_agy_quota_backcalc_specs, build_codex_quota_backcalc_specs, estimate_quota,
    estimate_quota_backcalc, format_codex_reset_local_time, format_iso_reset_local_time,
    format_local_reset_with_today, format_quota_countdown,
};

use self::popovers::{ComposerPopoverKind, close_composer_popover, open_composer_popover};
use self::preflight::{cleanup_removed_preflight_contexts, handle_preflight_revalidate_notice};
use self::queue::{
    enqueue_draft_for_composer, handle_steer_or_queue_intent, process_pending_thread_transitions,
};
use self::slash::{close_slash_menu, close_slash_template_modal};
use self::state::{
    ComposerRuntime, ComposerState, route_ghost_present_receipt_to_runtimes, runtime_for_store,
    snapshot_authoritative_composer_target, try_runtime_for_store_ref,
};

struct ComposerDraftBridge {
    runtime: Rc<ComposerRuntime>,
}

impl ComposerDraftBridgePort for ComposerDraftBridge {
    fn snapshot_for(&self, _ui: &UiStore, draft_key: &str) -> ComposerExtraSnapshot {
        let st = self.runtime.state.borrow();
        let confirmed = st.confirmed_slash_by_draft.get(draft_key);
        let has_config_override = st.draft_model_overrides.contains_key(draft_key)
            || st.draft_thinking_overrides.contains_key(draft_key);
        ComposerExtraSnapshot {
            has_confirmed_slash: confirmed.is_some(),
            confirmed_slash_label: confirmed.map(slash::ConfirmedSlashCommand::display_command),
            has_config_override,
        }
    }

    fn clear_extras_for(&self, _ui: &UiStore, draft_key: &str) {
        let changed = {
            let mut st = self.runtime.state.borrow_mut();
            let removed_slash = st.confirmed_slash_by_draft.remove(draft_key).is_some();
            let removed_model = st.draft_model_overrides.remove(draft_key).is_some();
            let removed_thinking = st.draft_thinking_overrides.remove(draft_key).is_some();
            removed_slash || removed_model || removed_thinking
        };
        if changed {
            self.runtime.bump_local();
        }
    }
}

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

    // 4b. Cross-domain draft extras bridge (`P1-11`: exposes confirmed slash & scoped config
    //     overrides to `212` Scratchpad and clears them atomically on replacement).
    cx.set_composer_draft_bridge(Rc::new(ComposerDraftBridge {
        runtime: Rc::clone(&runtime),
    }));

    // 5. Shared ghost-text presentation receipt hook (`P2-2`: routes genuine presented receipts
    //    emitted by `202`/`216` into live composer trackers without ever synthesizing receipts).
    set_ghost_present_receipt_hook(Some(Arc::new(|receipt| {
        route_ghost_present_receipt_to_runtimes(receipt);
    })));

    // 6. Authoritative target & draft-generation observer (`WO-209c`, `R2-P1-01`, `R2-P1-03`,
    //    `R2-P2-02`): immediately clears stale dangerous-permission confirmation, permission
    //    popover, and `store.overlays.dangerous_confirm_open` on `NewThread`, `WorkspaceOpened`,
    //    `WorkspaceRemoved`, or real thread switch, while ignoring late/background events that
    //    leave the authoritative target and generation unchanged.
    let should_install_effect = {
        let mut st = runtime.state.borrow_mut();
        st.last_authoritative_target = Some(snapshot_authoritative_composer_target(&cx.store));
        st.last_observed_draft_generation = cx.store.local_new_draft_generation();
        if st.authoritative_target_effect_installed {
            false
        } else {
            st.authoritative_target_effect_installed = true;
            true
        }
    };
    if should_install_effect {
        let store_obs = Rc::clone(&cx.store);
        let rt_obs = Rc::clone(&runtime);
        cx.store.app_owner.run(move || {
            effect(move || {
                let _ = store_obs.signals.composer_rev.get();
                let _ = store_obs.signals.active_thread.get();
                let _ = store_obs.signals.transient_rev.get();
                let _ = reconcile_composer_on_authoritative_target_change(&store_obs, &rt_obs);
            });
        });
    }
}

/// Synchronizes composer-local transient state whenever the committed authoritative active target
/// or `local_new_draft_generation` genuinely changes (`WO-209c`, `R2-P1-01`, `R2-P1-03`, `R2-P2-02`).
///
/// Strict no-op when neither the authoritative active target nor draft generation changed (e.g.,
/// late background `RemoteThreadOpened` with `accept_active = false`, stale `ThreadSelected`, or
/// same-thread refresh).
pub(crate) fn reconcile_composer_on_authoritative_target_change(
    ui: &UiStore,
    runtime: &ComposerRuntime,
) -> bool {
    let current_target = snapshot_authoritative_composer_target(ui);
    let current_gen = ui.local_new_draft_generation();
    let (target_changed, gen_changed, overlay_touched) = {
        let Ok(mut st) = runtime.state.try_borrow_mut() else {
            return false;
        };
        let target_changed = st
            .last_authoritative_target
            .as_ref()
            .is_some_and(|prev| prev != &current_target);
        let gen_changed = st.last_observed_draft_generation != current_gen;
        st.last_authoritative_target = Some(current_target);
        st.last_observed_draft_generation = current_gen;
        if !target_changed && !gen_changed {
            return false;
        }
        let mut overlay_touched = false;
        if st.pending_dangerous_permission.take().is_some() {
            overlay_touched = true;
        }
        if matches!(st.open_popover, Some(ComposerPopoverKind::Permission)) {
            st.open_popover = None;
            overlay_touched = true;
        }
        if target_changed {
            st.invalidate_ghost_on_owner_or_draft_change();
            if st.slash_overlay.open || st.slash_overlay.trigger.is_some() {
                st.slash_overlay.open = false;
                st.slash_overlay.trigger = None;
                overlay_touched = true;
            }
            if st.mention_overlay.open || st.mention_overlay.trigger.is_some() {
                st.mention_overlay.open = false;
                st.mention_overlay.trigger = None;
                overlay_touched = true;
            }
            if st.composing || !st.composing_text.is_empty() {
                st.composing = false;
                st.composing_text.clear();
                overlay_touched = true;
            }
        }
        (target_changed, gen_changed, overlay_touched)
    };
    if target_changed {
        let _ = ui.clear_staged_local_codex_permission();
        runtime.bump_ghost();
    }
    if overlay_touched || target_changed || gen_changed {
        runtime.bump_overlay_local(ui);
        runtime.bump_local();
    }
    target_changed || gen_changed
}

fn clear_stop_pending_on_stop_error(st: &mut ComposerState, operation: &str) -> (bool, Vec<u64>) {
    if let Some(inner) = operation
        .strip_prefix("StopRemoteThread(")
        .and_then(|s| s.strip_suffix(')'))
        && let Some((host_id, thread_id)) = inner.split_once('/')
    {
        let owner_key = queue::queue_owner_key(Some(host_id), thread_id);
        let removed = st.stop_pending_threads.remove(&owner_key);
        st.queue.pause_owner(&owner_key);
        let cancelled = st.remove_pending_preflight_for_queue_owner(&owner_key);
        return (removed, cancelled);
    }
    if operation == "StopRemoteThread" {
        let remote_keys: Vec<String> = st
            .stop_pending_threads
            .iter()
            .filter(|k| k.starts_with("remote::"))
            .cloned()
            .collect();
        let mut cancelled = Vec::new();
        for key in &remote_keys {
            st.stop_pending_threads.remove(key);
            st.queue.pause_owner(key);
            cancelled.extend(st.remove_pending_preflight_for_queue_owner(key));
        }
        return (!remote_keys.is_empty(), cancelled);
    }
    if let Some(tid) = operation
        .strip_prefix("StopTurn(")
        .and_then(|s| s.strip_suffix(')'))
    {
        let owner_key = queue::queue_owner_key(None, tid);
        let removed = st.stop_pending_threads.remove(&owner_key);
        st.queue.pause_owner(&owner_key);
        let cancelled = st.remove_pending_preflight_for_queue_owner(&owner_key);
        return (removed, cancelled);
    }
    if operation == "StopTurn" {
        let local_keys: Vec<String> = st
            .stop_pending_threads
            .iter()
            .filter(|k| !k.starts_with("remote::"))
            .cloned()
            .collect();
        let mut cancelled = Vec::new();
        for key in &local_keys {
            st.stop_pending_threads.remove(key);
            st.queue.pause_owner(key);
            cancelled.extend(st.remove_pending_preflight_for_queue_owner(key));
        }
        return (!local_keys.is_empty(), cancelled);
    }
    (false, Vec::new())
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
    let mut check_authoritative_target = false;
    let mut cancelled_preflight_ids: Vec<u64> = Vec::new();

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
            | CoreEvent::RemoteThreadClosed { .. }
            | CoreEvent::WorkspaceRemoved { .. }
            | CoreEvent::InitialStateLoaded(_) => {
                // WO-209c / R2-P1-01 & R2-P1-03: reconcile strictly against the committed
                // authoritative active target & `local_new_draft_generation` after releasing the
                // state borrow so background/stale replies (`accept_active = false`, stale
                // `ThreadSelected`) NEVER wipe live IME, overlays, or staged permissions!
                check_authoritative_target = true;
            }
            CoreEvent::WorkspaceOpened { .. } => {
                // WO-209c / R2-P1-01 & R2-P2-02: authoritative workspace activation always
                // invalidates pending dangerous-permission UI & permission popover.
                if st.pending_dangerous_permission.take().is_some() {
                    needs_overlay_bump = true;
                }
                if matches!(st.open_popover, Some(ComposerPopoverKind::Permission)) {
                    st.open_popover = None;
                    needs_overlay_bump = true;
                }
                check_authoritative_target = true;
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
                    st.stop_pending_threads.remove(tid);
                    st.confirmed_slash_by_draft.remove(tid);
                    st.stale_locks.remove(tid);
                    st.clear_draft_config_overrides(tid);
                    cancelled_preflight_ids
                        .extend(st.remove_pending_preflight_for_queue_owner(tid));
                    cancelled_preflight_ids.extend(st.remove_pending_preflight_for_key(tid, None));
                }
                st.invalidate_ghost_on_owner_or_draft_change();
                needs_queue_bump = true;
                needs_ghost_bump = true;
            }
            CoreEvent::PairedPeerRemoved { host_id, .. } => {
                let prefix = format!("remote::{}::", host_id.trim());
                st.predictions.clear_remote_host(host_id);
                st.queue.clear_remote_host(host_id);
                st.stop_pending_threads.retain(|k| !k.starts_with(&prefix));
                cancelled_preflight_ids
                    .extend(st.remove_pending_preflight_for_remote_host(host_id));
                st.invalidate_ghost_on_owner_or_draft_change();
                needs_queue_bump = true;
                needs_ghost_bump = true;
            }
            CoreEvent::PairedPeerRevocationUpdated {
                host_id, revoked, ..
            } if *revoked => {
                let prefix = format!("remote::{}::", host_id.trim());
                st.predictions.clear_remote_host(host_id);
                st.queue.clear_remote_host(host_id);
                st.stop_pending_threads.retain(|k| !k.starts_with(&prefix));
                cancelled_preflight_ids
                    .extend(st.remove_pending_preflight_for_remote_host(host_id));
                st.invalidate_ghost_on_owner_or_draft_change();
                needs_queue_bump = true;
                needs_ghost_bump = true;
            }
            CoreEvent::TurnStopped { updated_thread, .. } => {
                // WO-209c / R2-P1-02: clear stop-pending spinner ONLY; KEEP queue paused until
                // explicit user resume / immediate send / send all / new turn!
                let owner_key = queue::queue_owner_key(None, &updated_thread.id);
                st.stop_pending_threads.remove(&owner_key);
                st.queue.pause_owner(&owner_key);
                cancelled_preflight_ids
                    .extend(st.remove_pending_preflight_for_queue_owner(&owner_key));
                needs_local_bump = true;
                needs_queue_bump = true;
            }
            CoreEvent::RemoteThreadStopped { host_id, thread_id } => {
                // WO-209c / R2-P1-02: clear stop-pending spinner ONLY; KEEP remote queue paused!
                let owner_key = queue::queue_owner_key(Some(host_id), thread_id);
                st.stop_pending_threads.remove(&owner_key);
                st.queue.pause_owner(&owner_key);
                cancelled_preflight_ids
                    .extend(st.remove_pending_preflight_for_queue_owner(&owner_key));
                needs_local_bump = true;
                needs_queue_bump = true;
            }
            CoreEvent::Error { operation, .. } => {
                // WO-209c / R2-P1-02: stop failure/error clears stop-pending spinner while
                // strictly keeping the target queue paused so pending items never auto-send.
                let (cleared, cancelled) = clear_stop_pending_on_stop_error(&mut st, operation);
                cancelled_preflight_ids.extend(cancelled);
                if cleared {
                    needs_local_bump = true;
                    needs_queue_bump = true;
                }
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

    if !cancelled_preflight_ids.is_empty() {
        cleanup_removed_preflight_contexts(ui, runtime, &cancelled_preflight_ids);
    }

    if check_authoritative_target {
        let _ = reconcile_composer_on_authoritative_target_change(ui, runtime);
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
        } if *domain == "composer" => match action.as_str() {
            "open_model_picker" => {
                let _ = open_composer_popover(ui, runtime, ComposerPopoverKind::Model);
                true
            }
            "open_thinking_picker" => {
                let _ = open_composer_popover(ui, runtime, ComposerPopoverKind::Thinking);
                true
            }
            "open_agy_mode_picker" => {
                let is_local_agy = {
                    let model = ui.model.borrow();
                    model.active_remote_thread.is_none()
                        && model.remote_new_thread_draft.is_none()
                        && model.active_harness() == HarnessKind::Agy
                };
                if is_local_agy {
                    let _ = open_composer_popover(ui, runtime, ComposerPopoverKind::Permission);
                } else {
                    let id = ui.toast.borrow_mut().show(
                        ToastTone::Info,
                        "当前会话非本地 agy 引擎，无法切换 agy 模式".to_owned(),
                    );
                    ui.signals.toast_action.set(None);
                    ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
                    let mut dirty = DirtyFlags::default();
                    dirty.toast = true;
                    ui.commit_dirty(&dirty);
                }
                true
            }
            "focus_input" => {
                let input_ref = runtime.state.borrow().focus_handle.input_ref.clone();
                if let Some(handle) = input_ref {
                    handle.focus();
                }
                runtime.state.borrow_mut().focused = true;
                runtime.bump_overlay_local(ui);
                true
            }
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
        },
        _ => false,
    }
}
