//! Stage 2 — `Ctrl+K` Five-Domain Command Palette & Local Session Importer (`WO-213`).
//!
//! Exclusive writable subtree for WO-213: `crates/app-nsh/src/features/commands/**`.
//!
//! Architectural guarantees:
//! - Consumes [`crate::contracts::PaletteCommandRegistry`] alongside built-in commands,
//!   threads/messages/prompts, workspaces/files, and all 8 `SettingsSection` direct jumps.
//! - Strictly isolates palette search under `SearchConsumer::Palette` (never pollutes
//!   `SearchConsumer::Sidebar` or `WorkbenchStore::filter`).
//! - Never registers duplicate root `Ctrl+K` / `Esc` shortcuts; reuses parent shell
//!   `OpenPalette` / `ClosePalette` / `OpenImportModal` / `CloseImportModal` and the
//!   unified `Esc` priority stack.
//! - Keeps sibling scrim backdrop + centered foreground card nodes so clicking inside a
//!   dialog card never bubbles onto the backdrop.
//! - Enforces the `>= 15.0 px` UI font floor (`>= 13.0 px` for monospace path/ID code).

pub mod import_modal;
pub mod palette;

#[cfg(test)]
mod tests;

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use nsh_core::prelude::*;
use workbench_core::command::{CoreEvent, UiCommand};
use workbench_core::model::normalize_local_workspace_path;

use crate::contracts::{FeatureCtx, OverlayDismissTarget, SearchConsumer, UiIntent};
use crate::store::{ImportOutcomeAttribution, SearchCoordinatorState, UiStore};
use crate::theme::{NshTheme, TOAST_DEFAULT_DURATION, ToastTone};

/// Hard minimum font size for all UI prose, buttons, tabs, badges, and shortcut hints (`WO-213`).
pub const UI_MIN_FONT_PX: f32 = 15.0;

/// Hard minimum font size for inline monospace paths and session IDs (`WO-213`).
pub const CODE_MIN_FONT_PX: f32 = 13.0;

/// Resolves the UI font size in logical pixels, floored at [`UI_MIN_FONT_PX`] (`15.0 px`).
#[inline]
pub fn ui_font_px(theme: &NshTheme) -> Points {
    px(theme.typo.ui_sm_size.max(UI_MIN_FONT_PX))
}

/// Resolves the primary/input UI font size in logical pixels, floored at [`UI_MIN_FONT_PX`] (`15.0 px`).
#[inline]
pub fn ui_primary_font_px(theme: &NshTheme) -> Points {
    px(theme.typo.ui_size.max(UI_MIN_FONT_PX))
}

/// Resolves the monospace code/path font size in logical pixels, floored at [`CODE_MIN_FONT_PX`] (`13.0 px`).
#[inline]
pub fn code_font_px(theme: &NshTheme) -> Points {
    px(theme.typo.code_size.max(CODE_MIN_FONT_PX))
}

/// Persistent per-[`UiStore`] state surviving `shell/overlays.rs` `overlay_rev` remounts.
pub struct CommandsFeatureState {
    pub palette: RefCell<palette::CommandPaletteState>,
    pub import_sessions: RefCell<import_modal::ImportSessionsModalState>,
    pub pending_import_workspace_filter: RefCell<Option<String>>,
    pub pending_palette_scope: RefCell<Option<palette::Scope>>,
    pub palette_search_seq: Cell<u64>,
    pub palette_query_sig: Signal<String>,
    pub import_query_sig: Signal<String>,
    pub ui_rev: Signal<u64>,
}

impl CommandsFeatureState {
    fn new(store: &UiStore) -> Self {
        let (palette_query_sig, import_query_sig, ui_rev) = store
            .app_owner
            .run(|| (signal(String::new()), signal(String::new()), signal(0u64)));
        Self {
            palette: RefCell::new(palette::CommandPaletteState::default()),
            import_sessions: RefCell::new(import_modal::ImportSessionsModalState::default()),
            pending_import_workspace_filter: RefCell::new(None),
            pending_palette_scope: RefCell::new(None),
            palette_search_seq: Cell::new(0),
            palette_query_sig,
            import_query_sig,
            ui_rev,
        }
    }

    /// Bumps the domain-local reactive revision so typing, navigation, and selection updates
    /// refresh modal content in place without bumping `store.signals.overlay_rev`.
    pub fn bump_ui(&self) {
        let next = self.ui_rev.get_untracked().saturating_add(1);
        self.ui_rev.set(next);
    }

    /// Cancels any pending debounced palette search timer by advancing `palette_search_seq`.
    pub fn next_palette_search_seq(&self) -> u64 {
        let next = self.palette_search_seq.get().saturating_add(1);
        self.palette_search_seq.set(next);
        next
    }
}

thread_local! {
    static STORE_STATES: RefCell<Vec<(Weak<UiStore>, Rc<CommandsFeatureState>)>> =
        const { RefCell::new(Vec::new()) };
}

/// Returns (or lazily initializes) the persistent [`CommandsFeatureState`] bound to `store`.
pub fn state_for_store(store: &Rc<UiStore>) -> Rc<CommandsFeatureState> {
    STORE_STATES.with(|cell| {
        let mut list = cell.borrow_mut();
        list.retain(|(w, _)| w.strong_count() > 0);
        if let Some((_, existing)) = list
            .iter()
            .find(|(w, _)| w.upgrade().is_some_and(|rc| Rc::ptr_eq(&rc, store)))
        {
            return Rc::clone(existing);
        }
        let created = Rc::new(CommandsFeatureState::new(store));
        list.push((Rc::downgrade(store), Rc::clone(&created)));
        created
    })
}

fn find_state_by_ref(store: &UiStore) -> Option<Rc<CommandsFeatureState>> {
    let target_ptr: *const UiStore = store;
    STORE_STATES.with(|cell| {
        let list = cell.borrow();
        list.iter().find_map(|(w, st)| {
            let rc = w.upgrade()?;
            (Rc::as_ptr(&rc) == target_ptr).then(|| Rc::clone(st))
        })
    })
}

/// Shows a transient non-blocking Toast directly via `UiStore::toast` + `toast_rev`.
pub(crate) fn show_local_toast(store: &UiStore, tone: ToastTone, message: impl Into<String>) {
    let id = store.toast.borrow_mut().show(tone, message.into());
    store.signals.toast_action.set(None);
    store.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
    let next = store.signals.toast_rev.get_untracked().saturating_add(1);
    store.signals.toast_rev.set(next);
}

/// Returns `true` when the single-flight [`SearchCoordinatorState`] still holds an active,
/// pending-dispatch, or queued `SearchConsumer::Palette` request.
pub fn coordinator_has_palette_search(coord: &SearchCoordinatorState) -> bool {
    coord
        .in_flight
        .as_ref()
        .is_some_and(|req| req.consumer == SearchConsumer::Palette)
        || coord
            .pending_dispatch
            .as_ref()
            .is_some_and(|req| req.consumer == SearchConsumer::Palette)
        || coord.queued_palette.is_some()
}

/// Fail-closed attribution predicate for `CoreEvent::Error { operation: "SearchThreads" }` (`P1-2`).
///
/// Only clears `pal.awaiting_request` when:
/// 1. The palette is open and its awaited request has ALREADY been dispatched to Core (protecting
///    newer debounced queries that have not been sent yet from stale in-flight errors); AND
/// 2. `search_coordinator` has NO remaining Palette request in `in_flight`, `pending_dispatch`, or
///    `queued_palette` (protecting queued Palette requests promoted after a Sidebar error or newer
///    queued Palette requests after an older Palette query failed).
pub fn should_clear_palette_awaiting_on_search_error(
    pal: &palette::CommandPaletteState,
    coord: &SearchCoordinatorState,
) -> bool {
    pal.open
        && pal
            .awaiting_request
            .as_ref()
            .is_some_and(|req| req.dispatched)
        && !coordinator_has_palette_search(coord)
}

/// Synchronizes `store.overlays.is_composing` from the active command/import modal IME state.
pub(crate) fn sync_overlay_composing_flag(store: &UiStore, state: &CommandsFeatureState) {
    let composing = {
        let p = state.palette.borrow();
        let i = state.import_sessions.borrow();
        (p.open && p.is_composing) || (i.open && i.is_composing)
    };
    let mut overlays = store.overlays.borrow_mut();
    if overlays.is_composing != composing {
        overlays.is_composing = composing;
    }
}

/// Reconciles any parent-recorded terminal import failure (`Disconnected` or backpressure
/// exhaustion/cancellation) so the import modal never stays locked (`P1-13`).
pub(crate) fn consume_import_terminal_failure(ui: &UiStore, state: &CommandsFeatureState) -> bool {
    let failure = ui.transient.borrow().import_terminal_failure.clone();
    let Some((fail_seq, reason)) = failure else {
        return false;
    };
    let should_apply = {
        let imp = state.import_sessions.borrow();
        imp.importing
            && fail_seq > imp.last_consumed_terminal_failure_seq
            && imp
                .active_import_batch_seq
                .is_none_or(|seq| fail_seq == seq)
            && imp
                .import_origin_target
                .as_ref()
                .is_none_or(|origin| fail_seq == origin.batch_seq)
    };
    if !should_apply {
        return false;
    }
    {
        let mut imp = state.import_sessions.borrow_mut();
        imp.last_consumed_terminal_failure_seq = fail_seq;
        imp.fail_import_batch(reason.clone());
    }
    show_local_toast(ui, ToastTone::Error, reason);
    state.bump_ui();
    true
}

/// Reconciles an accepted import whose reply may have been lost across `Lagged` or event-channel
/// closure (`B05`): unlocks `importing = false` so `Esc`/close works safely, clears
/// `import_origin_target` without auto-jumping or replaying `ImportLocalSessions`, updates
/// already-imported flags from `ui.model.threads`, and triggers a read-only `ScanLocalSessions`
/// refresh when the command channel is still live.
pub(crate) fn consume_import_uncertain_outcome(
    ui: &UiStore,
    state: &CommandsFeatureState,
    emit: &dyn Fn(UiIntent),
) -> bool {
    let uncertain = ui.transient.borrow().import_uncertain_outcome.clone();
    let Some((seq, reason)) = uncertain else {
        return false;
    };
    let should_apply = {
        let imp = state.import_sessions.borrow();
        imp.importing
            && seq > imp.last_consumed_uncertain_outcome_seq
            && imp.active_import_batch_seq.is_none_or(|s| seq == s)
            && imp
                .import_origin_target
                .as_ref()
                .is_none_or(|origin| seq == origin.batch_seq)
    };
    if !should_apply {
        return false;
    }
    ui.transient.borrow_mut().import_uncertain_outcome = None;
    {
        let model = ui.model.borrow();
        let mut imp = state.import_sessions.borrow_mut();
        imp.last_consumed_uncertain_outcome_seq = seq;
        imp.importing = false;
        imp.active_import_batch_seq = None;
        imp.import_origin_thread_id = None;
        imp.import_origin_target = None;
        imp.error_message = Some(reason.clone());
        imp.sync_already_imported_from_model(&model);
    }
    show_local_toast(ui, ToastTone::Warning, reason);
    // D12: never trigger a futile read-only scan after the event subscription channel has closed.
    let can_rescan = !*ui.transport_disconnected.borrow()
        && !*ui.event_channel_closed.borrow()
        && ui.has_live_transport();
    if can_rescan {
        state.import_sessions.borrow_mut().scanning = true;
        emit(UiIntent::DispatchCore(Box::new(
            UiCommand::ScanLocalSessions { roots: None },
        )));
    }
    state.bump_ui();
    true
}

/// Attempts to consume a freshly landed `SearchConsumer::Palette` page at most once (`P1-14`).
fn try_consume_palette_search_result(ui: &UiStore, state: &CommandsFeatureState) -> bool {
    let (page_opt, result_seq, result_gen) = {
        let tr = ui.transient.borrow();
        (
            tr.palette_search_results.clone(),
            tr.palette_search_result_seq,
            tr.palette_search_result_generation,
        )
    };
    let Some(page) = page_opt else {
        return false;
    };
    let current_coord_gen = ui.search_coordinator.borrow().palette_generation;
    let applied = state.palette.borrow_mut().apply_search_page_with_receipt(
        &page,
        result_seq,
        result_gen,
        current_coord_gen,
    );
    if applied {
        state.bump_ui();
    }
    applied
}

/// Consumes a consumer-isolated `palette_search_error` (whether emitted by `CoreEvent::Error`
/// or recorded directly by transport disconnect / unconfirmed recovery abort, `P2-4`).
fn try_consume_palette_search_error(ui: &UiStore, state: &CommandsFeatureState) -> bool {
    let palette_err = ui.transient.borrow().palette_search_error.clone();
    let Some((err_gen, err_msg)) = palette_err else {
        return false;
    };
    let should_clear = {
        let pal = state.palette.borrow();
        let coord = ui.search_coordinator.borrow();
        let matches_palette_err = pal
            .awaiting_request
            .as_ref()
            .and_then(|r| r.coordinator_generation)
            .is_none_or(|g| g == err_gen);
        matches_palette_err && should_clear_palette_awaiting_on_search_error(&pal, &coord)
    };
    if !should_clear {
        return false;
    }
    {
        let mut pal = state.palette.borrow_mut();
        pal.awaiting_request = None;
        pal.search_error = Some(err_msg);
    }
    state.bump_ui();
    true
}

/// Synchronizes open/close transitions and transient Core replies between `UiStore` and
/// [`CommandsFeatureState`] (called on `overlay_rev`/`transient_rev` effect and at [`mount`]).
pub fn sync_overlay_transitions(cx: &FeatureCtx, state: &CommandsFeatureState) {
    let overlays = cx.store.overlays.borrow().clone();

    // 1. Command Palette open/close transitions.
    let palette_was_open = state.palette.borrow().open;
    if overlays.palette_open && !palette_was_open {
        let initial_scope = state
            .pending_palette_scope
            .borrow_mut()
            .take()
            .unwrap_or(palette::Scope::All);
        let initial_query = overlays.palette_initial_query.clone().unwrap_or_default();
        state.palette_query_sig.set(initial_query.clone());
        let current_result_seq = cx.store.transient.borrow().palette_search_result_seq;
        let base_coord_gen = cx.store.search_coordinator.borrow().palette_generation;
        let (should_dispatch_search, search_query) = {
            let model = cx.store.model.borrow();
            let mut pal = state.palette.borrow_mut();
            pal.on_opened(
                &model,
                &cx.ports.palette_commands,
                initial_query.clone(),
                initial_scope,
            );
            pal.last_consumed_result_seq = current_result_seq;
            let has_core = cx.store.core.is_some();
            if palette::is_palette_command_mode(&pal.query) {
                (false, String::new())
            } else if has_core && (!pal.query.trim().is_empty() || model.filter.is_active()) {
                let query = pal.query.clone();
                pal.mark_awaiting_with_base(query.clone(), 0, base_coord_gen);
                (true, query)
            } else if !has_core && !pal.query.trim().is_empty() {
                let (threads, results) = palette::search_store_threads_in_memory(
                    &model,
                    &pal.query,
                    palette::PALETTE_SEARCH_PAGE_SIZE,
                );
                pal.threads = threads;
                pal.results_by_thread = results;
                pal.has_more = false;
                pal.total_matches = pal.threads.len();
                pal.clamp_selection();
                (false, String::new())
            } else {
                (false, String::new())
            }
        };
        if should_dispatch_search {
            let _ = state.next_palette_search_seq();
            palette::dispatch_palette_search(cx, state, search_query, 0);
        }
    } else if !overlays.palette_open && palette_was_open {
        let _ = state.next_palette_search_seq();
        state.palette.borrow_mut().on_closed();
        state.palette_query_sig.set(String::new());
        sync_overlay_composing_flag(&cx.store, state);
    }

    // Consume any freshly landed Palette search page or disconnect/abort error (`P1-14` / `P2-4`).
    if overlays.palette_open {
        let _ = try_consume_palette_search_result(&cx.store, state);
        let _ = try_consume_palette_search_error(&cx.store, state);
    }

    // Always keep registered external commands synchronized with `PaletteCommandRegistry`.
    if overlays.palette_open {
        let latest = cx.ports.palette_commands.list();
        let mut pal = state.palette.borrow_mut();
        if pal.registered_commands != latest {
            pal.registered_commands = latest;
            pal.clamp_selection();
        }
    }

    // 2. Import Local Sessions modal open/close transitions.
    let import_was_open = state.import_sessions.borrow().open;
    if overlays.import_sessions_open && !import_was_open {
        let ws_filter = state.pending_import_workspace_filter.borrow_mut().take();
        let active_ws_path = ws_filter
            .clone()
            .or_else(|| {
                let model = cx.store.model.borrow();
                model
                    .workspaces
                    .iter()
                    .find(|w| w.id == model.active_workspace_id)
                    .map(|w| w.path.clone())
            })
            .map(|p| normalize_local_workspace_path(&p))
            .filter(|p| !p.is_empty());

        let has_core = cx.store.core.is_some();
        let channel_dead =
            *cx.store.event_channel_closed.borrow() || *cx.store.transport_disconnected.borrow();
        let can_scan = !channel_dead && cx.store.has_live_transport();
        let start_scanning = has_core && can_scan;
        let existing_scan = cx.store.transient.borrow().last_local_sessions_scan.clone();
        {
            let mut imp = state.import_sessions.borrow_mut();
            imp.on_opened(active_ws_path, ws_filter.is_some(), start_scanning);
            if !start_scanning {
                if let Some(summary) = existing_scan {
                    imp.apply_scan_summary(summary);
                }
                if channel_dead {
                    imp.error_message =
                        Some("事件通道已关闭或核心已断开，无法扫描本地会话".to_owned());
                }
            }
        }
        state.import_query_sig.set(String::new());
        if start_scanning {
            cx.dispatch(UiIntent::DispatchCore(Box::new(
                UiCommand::ScanLocalSessions { roots: None },
            )));
        }
    } else if !overlays.import_sessions_open && import_was_open {
        state.import_sessions.borrow_mut().on_closed();
        state.import_query_sig.set(String::new());
        sync_overlay_composing_flag(&cx.store, state);
    }

    // H08: if the Core event channel closes while a local session scan is in flight, clear
    // `scanning` immediately and surface an explicit interruption notice.
    if *cx.store.event_channel_closed.borrow() && state.import_sessions.borrow().scanning {
        {
            let mut imp = state.import_sessions.borrow_mut();
            imp.scanning = false;
            imp.error_message = Some("事件通道已关闭，本地会话扫描已中断".to_owned());
        }
        state.bump_ui();
    }

    // Reconcile disconnect / backpressure terminal import failure & uncertain-outcome unlock
    // so modal never stays locked (`P1-13`, `B04`, `B05`).
    if overlays.import_sessions_open || state.import_sessions.borrow().importing {
        let _ = consume_import_terminal_failure(&cx.store, state);
        let _ = consume_import_uncertain_outcome(&cx.store, state, &*cx.emit);
    }
}

/// One-time root installation hook for WO-213 (`features/commands`).
///
/// Installs:
/// - Per-[`UiStore`] persistent [`CommandsFeatureState`]
/// - Read-only [`CoreEvent`] observer syncing `SearchResults`, `LocalSessionsScanned`,
///   `LocalSessionsImported`, and command-domain `CoreEvent::Error`
/// - Custom & dismiss [`UiIntent`] handler
/// - Reactive `overlay_rev` transition synchronizer under `cx.store.app_owner`
///
/// Strictly NEVER registers `Ctrl+K` or `Esc` root shortcuts (reuses parent shell bindings).
pub fn install(cx: &FeatureCtx) {
    let state = state_for_store(&cx.store);

    // Register cleanup when app_owner disposes so dead store entries are purged promptly.
    {
        let weak_store = Rc::downgrade(&cx.store);
        cx.store.app_owner.run(move || {
            cleanup(move || {
                STORE_STATES.with(|cell| {
                    cell.borrow_mut()
                        .retain(|(w, _)| w.strong_count() > 0 && !Weak::ptr_eq(w, &weak_store));
                });
            });
        });
    }

    // 1. CoreEvent observer: react to SearchResults, LocalSessionsScanned, LocalSessionsImported, Error.
    let emit_obs = Rc::clone(&cx.emit);
    cx.register_event_observer("wo-213-commands", move |ui, event| {
        let Some(state) = find_state_by_ref(ui) else {
            return;
        };
        match event {
            CoreEvent::InitialStateLoaded(_) => {
                let _ = consume_import_uncertain_outcome(ui, &state, &*emit_obs);
            }
            CoreEvent::SearchResults(_) => {
                if ui.overlays.borrow().palette_open {
                    let _ = try_consume_palette_search_result(ui, &state);
                }
            }
            CoreEvent::LocalSessionsScanned(summary) => {
                state
                    .import_sessions
                    .borrow_mut()
                    .apply_scan_summary(summary.clone());
                state.bump_ui();
            }
            CoreEvent::LocalSessionsImported(outcome) => {
                let attribution = ui
                    .transient
                    .borrow_mut()
                    .import_outcome_attributions
                    .pop_front();
                let (modal_importing, modal_batch_seq) = {
                    let imp = state.import_sessions.borrow();
                    (imp.importing, imp.active_import_batch_seq)
                };
                let modal_batch_is_queued_unaccepted = modal_importing
                    && modal_batch_seq.is_some_and(|s| ui.is_import_batch_queued_unaccepted(s));
                let apply_non_settling_late = || {
                    state
                        .import_sessions
                        .borrow_mut()
                        .apply_late_import_outcome_non_settling(outcome);
                    // J13: ONLY display the in-progress late-batch toast while `modal_importing`
                    // is still active; if active batch `B` already settled and closed in the same
                    // batch (`[B, A]`), preserve `B`'s completion toast verbatim!
                    if modal_importing {
                        let (tone, notice) =
                            import_modal::format_import_outcome_toast_with_tone(outcome);
                        show_local_toast(
                            ui,
                            tone,
                            format!("前序导入批次已在后台完成（{notice}），当前批次仍在导入中"),
                        );
                    }
                    state.bump_ui();
                };
                match attribution {
                    Some(ImportOutcomeAttribution::LateUncertainBatch { .. }) => {
                        // E07 + G06: late completion from an earlier `OutcomeUncertain` batch `A`
                        // while newer active or queued-unaccepted batch `B` is locked — update
                        // summaries & already-imported flags ONLY; NEVER touch `B`!
                        apply_non_settling_late();
                    }
                    Some(ImportOutcomeAttribution::AmbiguousWithActiveBatch {
                        active_seq, ..
                    }) => {
                        let matches_modal = modal_importing
                            && !modal_batch_is_queued_unaccepted
                            && modal_batch_seq.is_none_or(|s| s == active_seq);
                        if !matches_modal {
                            apply_non_settling_late();
                        } else {
                            // E07: attribution between old `A` and active `B` was indeterminate —
                            // update summaries & unlock modal safely for exit/rescan WITHOUT
                            // auto-closing or auto-jumping focus and with 0 write replay!
                            {
                                let mut imp = state.import_sessions.borrow_mut();
                                imp.apply_late_import_outcome_non_settling(outcome);
                                imp.importing = false;
                                imp.active_import_batch_seq = None;
                                imp.import_origin_thread_id = None;
                                imp.import_origin_target = None;
                                imp.error_message = Some(
                                    "收到无法区分批次归属的导入回执，已更新列表并解锁弹窗；请核对后退出或重扫"
                                        .to_owned(),
                                );
                            }
                            show_local_toast(
                                ui,
                                ToastTone::Warning,
                                "收到待核对的导入回执，已安全解锁弹窗并保留当前焦点",
                            );
                            state.bump_ui();
                        }
                    }
                    Some(ImportOutcomeAttribution::ActiveBatch { seq }) => {
                        // G05 + G06: ONLY settle when the modal is actively locked on THIS exact
                        // Core-accepted `batch_seq` (never let another batch or a late event steal
                        // focus or settle a queued-unaccepted batch!).
                        let matches_modal = modal_importing
                            && modal_batch_seq == Some(seq)
                            && !ui.is_import_batch_queued_unaccepted(seq);
                        if !matches_modal {
                            apply_non_settling_late();
                        } else {
                            let first_imported_tid =
                                outcome.imported_threads.first().map(|t| t.id.clone());
                            let (origin_target, origin_tid) = {
                                let mut imp = state.import_sessions.borrow_mut();
                                (
                                    imp.import_origin_target.take(),
                                    imp.import_origin_thread_id.take(),
                                )
                            };
                            let user_stayed_on_origin = {
                                let model = ui.model.borrow();
                                if let Some(origin) = origin_target {
                                    origin.matches_current(&model)
                                } else {
                                    model.active_remote_thread.is_none()
                                        && model.active_thread_id == origin_tid
                                }
                            };
                            state
                                .import_sessions
                                .borrow_mut()
                                .apply_import_outcome(outcome);
                            let (tone, notice) =
                                import_modal::format_import_outcome_toast_with_tone(outcome);
                            show_local_toast(ui, tone, notice);
                            state.bump_ui();

                            if outcome.failed_count == 0
                                && outcome.imported_count > 0
                                && user_stayed_on_origin
                            {
                                (emit_obs)(UiIntent::CloseImportModal);
                                if let Some(tid) = first_imported_tid {
                                    (emit_obs)(UiIntent::SelectThread {
                                        host_id: None,
                                        shared_workspace_id: None,
                                        thread_id: tid,
                                        target_seq: None,
                                    });
                                }
                            }
                        }
                    }
                    Some(ImportOutcomeAttribution::Unattributed) | None => {
                        // G06: an unattributed outcome MUST NEVER settle a queued-unaccepted batch!
                        if modal_batch_is_queued_unaccepted {
                            apply_non_settling_late();
                        } else {
                            let first_imported_tid =
                                outcome.imported_threads.first().map(|t| t.id.clone());
                            let (was_importing, origin_target, origin_tid) = {
                                let mut imp = state.import_sessions.borrow_mut();
                                (
                                    imp.importing,
                                    imp.import_origin_target.take(),
                                    imp.import_origin_thread_id.take(),
                                )
                            };
                            // C07: if the modal was already unlocked via `OutcomeUncertain`
                            // (`!was_importing`), a late `LocalSessionsImported` updates summaries
                            // idempotently WITHOUT auto-closing or auto-jumping focus.
                            let user_stayed_on_origin = if !was_importing {
                                false
                            } else {
                                let model = ui.model.borrow();
                                if let Some(origin) = origin_target {
                                    origin.matches_current(&model)
                                } else {
                                    model.active_remote_thread.is_none()
                                        && model.active_thread_id == origin_tid
                                }
                            };
                            state
                                .import_sessions
                                .borrow_mut()
                                .apply_import_outcome(outcome);
                            let (tone, notice) =
                                import_modal::format_import_outcome_toast_with_tone(outcome);
                            show_local_toast(ui, tone, notice);
                            state.bump_ui();

                            if outcome.failed_count == 0
                                && outcome.imported_count > 0
                                && user_stayed_on_origin
                            {
                                (emit_obs)(UiIntent::CloseImportModal);
                                if let Some(tid) = first_imported_tid {
                                    (emit_obs)(UiIntent::SelectThread {
                                        host_id: None,
                                        shared_workspace_id: None,
                                        thread_id: tid,
                                        target_seq: None,
                                    });
                                }
                            }
                        }
                    }
                }
            }
            CoreEvent::Error { operation, message } => {
                let op = operation.as_str();
                if op.starts_with("ScanLocalSessions") {
                    let mut imp = state.import_sessions.borrow_mut();
                    imp.scanning = false;
                    imp.error_message = Some(format!("扫描本地会话失败：{message}"));
                    drop(imp);
                    state.bump_ui();
                } else if op.starts_with("ImportLocalSessions") {
                    let err_attr = ui
                        .transient
                        .borrow_mut()
                        .import_error_attributions
                        .pop_front();
                    let (modal_importing, modal_batch_seq) = {
                        let imp = state.import_sessions.borrow();
                        (imp.importing, imp.active_import_batch_seq)
                    };
                    let modal_batch_is_queued_unaccepted = modal_importing
                        && modal_batch_seq
                            .is_some_and(|s| ui.is_import_batch_queued_unaccepted(s));
                    match err_attr {
                        Some(ImportOutcomeAttribution::LateUncertainBatch { .. }) => {
                            // G06: late error from an earlier uncertain batch MUST NOT fail or
                            // unlock a queued-unaccepted or newer active batch!
                            show_local_toast(
                                ui,
                                ToastTone::Warning,
                                format!("前序导入批次在后台失败：{message}"),
                            );
                            state.bump_ui();
                        }
                        Some(ImportOutcomeAttribution::AmbiguousWithActiveBatch {
                            active_seq,
                            ..
                        }) => {
                            let matches_modal = modal_importing
                                && !modal_batch_is_queued_unaccepted
                                && modal_batch_seq.is_none_or(|s| s == active_seq);
                            if matches_modal {
                                state.import_sessions.borrow_mut().fail_import_batch(format!(
                                    "前序或当前导入返回错误（{message}），当前批次结果待核对，弹窗已解锁可安全退出或重扫核对"
                                ));
                                state.bump_ui();
                            }
                        }
                        Some(ImportOutcomeAttribution::ActiveBatch { seq }) => {
                            let matches_modal = modal_importing
                                && modal_batch_seq == Some(seq)
                                && !ui.is_import_batch_queued_unaccepted(seq);
                            if matches_modal {
                                state
                                    .import_sessions
                                    .borrow_mut()
                                    .fail_import_batch(format!("导入本地会话失败：{message}"));
                                state.bump_ui();
                            }
                        }
                        Some(ImportOutcomeAttribution::Unattributed) | None => {
                            if !modal_batch_is_queued_unaccepted {
                                state
                                    .import_sessions
                                    .borrow_mut()
                                    .fail_import_batch(format!("导入本地会话失败：{message}"));
                                state.bump_ui();
                            }
                        }
                    }
                } else if op.starts_with("SearchThreads") && ui.overlays.borrow().palette_open {
                    let _ = try_consume_palette_search_error(ui, &state);
                }
            }
            _ => {}
        }
    });

    // 2. Intent handler: handle DismissOverlay cleanup & custom domain entrypoints.
    let emit_handler = Rc::clone(&cx.emit);
    cx.register_intent_handler("wo-213-commands", move |ui, intent| {
        let Some(state) = find_state_by_ref(ui) else {
            return false;
        };
        match intent {
            UiIntent::DismissOverlay(OverlayDismissTarget::CommandPalette) => {
                let _ = state.next_palette_search_seq();
                state.palette.borrow_mut().on_closed();
                sync_overlay_composing_flag(ui, &state);
                state.bump_ui();
                true
            }
            UiIntent::DismissOverlay(OverlayDismissTarget::ImportSessionsModal) => {
                if state.import_sessions.borrow().importing {
                    // Active-import lock (`P2-2`): block Esc dismissal & preserve `importing == true`.
                    ui.overlays.borrow_mut().import_sessions_open = true;
                    let next = ui.signals.overlay_rev.get_untracked().saturating_add(1);
                    ui.signals.overlay_rev.set(next);
                    return true;
                }
                state.import_sessions.borrow_mut().on_closed();
                sync_overlay_composing_flag(ui, &state);
                state.bump_ui();
                true
            }
            UiIntent::Custom {
                domain,
                action,
                payload,
            } if *domain == "commands" => match action.as_str() {
                "withdraw_queued_import" => {
                    let _ = consume_import_terminal_failure(ui, &state);
                    true
                }
                "open_import_modal" => {
                    *state.pending_import_workspace_filter.borrow_mut() = payload
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    let palette_open = ui.overlays.borrow().palette_open;
                    if palette_open {
                        (emit_handler)(UiIntent::ClosePalette);
                    }
                    (emit_handler)(UiIntent::OpenImportModal);
                    true
                }
                "open_palette_scope" => {
                    if state.import_sessions.borrow().importing {
                        return true;
                    }
                    let scope = payload
                        .as_deref()
                        .and_then(palette::Scope::from_key)
                        .unwrap_or(palette::Scope::All);
                    let import_open = ui.overlays.borrow().import_sessions_open;
                    if import_open {
                        (emit_handler)(UiIntent::CloseImportModal);
                    }
                    let palette_already_open =
                        ui.overlays.borrow().palette_open && state.palette.borrow().open;
                    if palette_already_open {
                        *state.pending_palette_scope.borrow_mut() = None;
                        let exited_cmd = state.palette.borrow_mut().set_scope(scope);
                        if exited_cmd {
                            state.palette_query_sig.set(String::new());
                        }
                        state.bump_ui();
                    } else {
                        *state.pending_palette_scope.borrow_mut() = Some(scope);
                        (emit_handler)(UiIntent::OpenPalette {
                            initial_query: None,
                        });
                    }
                    true
                }
                _ => false,
            },
            _ => false,
        }
    });

    // 3. Reactive effect synchronizing `overlay_rev` & `transient_rev` transitions even before `mount()`.
    {
        let cx_eff = cx.clone();
        let state_eff = Rc::clone(&state);
        cx.store.app_owner.run(move || {
            effect(move || {
                let _ = cx_eff.store.signals.overlay_rev.get();
                let _ = cx_eff.store.signals.transient_rev.get();
                sync_overlay_transitions(&cx_eff, &state_eff);
            });
        });
    }
}

/// Mounts the active command palette or local session import modal overlay into
/// `shell/overlays.rs`.
///
/// Renders strictly two sibling nodes (full-window scrim backdrop + centered foreground card)
/// so clicking inside the card never bubbles to dismiss the overlay.
pub fn mount(cx: FeatureCtx) -> AnyElement {
    let state = state_for_store(&cx.store);
    sync_overlay_transitions(&cx, &state);

    let overlays = cx.store.overlays.borrow().clone();
    if overlays.import_sessions_open {
        import_modal::render_import_sessions_overlay(cx, state)
    } else if overlays.palette_open {
        palette::render_command_palette_overlay(cx, state)
    } else {
        view()
            .test_id("commands-overlay-empty")
            .absolute()
            .top(px(0.))
            .bottom(px(0.))
            .left(px(0.))
            .right(px(0.))
            .pointer_events(PointerEvents::None)
            .into_element()
    }
}
