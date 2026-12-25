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

use crate::contracts::{FeatureCtx, OverlayDismissTarget, UiIntent};
use crate::store::UiStore;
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
    pub last_seen_scan_count: Cell<u64>,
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
            last_seen_scan_count: Cell::new(0),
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

/// Synchronizes open/close transitions and transient Core replies between `UiStore` and
/// [`CommandsFeatureState`] (called on `overlay_rev` effect and at the top of [`mount`]).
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
        let (should_dispatch_search, search_query) = {
            let model = cx.store.model.borrow();
            let mut pal = state.palette.borrow_mut();
            pal.on_opened(
                &model,
                &cx.ports.palette_commands,
                initial_query.clone(),
                initial_scope,
            );
            let has_core = cx.store.core.is_some();
            if palette::is_palette_command_mode(&pal.query) {
                (false, String::new())
            } else if has_core && (!pal.query.trim().is_empty() || model.filter.is_active()) {
                let query = pal.query.clone();
                pal.mark_awaiting(query.clone(), 0);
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
            palette::dispatch_palette_search(cx, search_query, 0);
        }
    } else if !overlays.palette_open && palette_was_open {
        let _ = state.next_palette_search_seq();
        state.palette.borrow_mut().on_closed();
        state.palette_query_sig.set(String::new());
        sync_overlay_composing_flag(&cx.store, state);
    }

    // Consume any freshly landed Palette search page stored in `transient.palette_search_results`.
    if overlays.palette_open
        && let Some(page) = cx.store.transient.borrow().palette_search_results.clone()
    {
        let mut pal = state.palette.borrow_mut();
        if pal.apply_search_page(&page) {
            state.bump_ui();
        }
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
        let existing_scan = cx.store.transient.borrow().last_local_sessions_scan.clone();
        {
            let mut imp = state.import_sessions.borrow_mut();
            imp.on_opened(active_ws_path, ws_filter.is_some(), has_core);
            if !has_core && let Some(summary) = existing_scan {
                imp.apply_scan_summary(summary);
            }
        }
        state.import_query_sig.set(String::new());
        if has_core {
            cx.dispatch(UiIntent::DispatchCore(Box::new(
                UiCommand::ScanLocalSessions { roots: None },
            )));
        }
    } else if !overlays.import_sessions_open && import_was_open {
        state.import_sessions.borrow_mut().on_closed();
        state.import_query_sig.set(String::new());
        sync_overlay_composing_flag(&cx.store, state);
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
    cx.register_event_observer("wo-213-commands", |ui, event| {
        let Some(state) = find_state_by_ref(ui) else {
            return;
        };
        match event {
            CoreEvent::SearchResults(_) => {
                if ui.overlays.borrow().palette_open
                    && let Some(page) = ui.transient.borrow().palette_search_results.clone()
                {
                    let applied = state.palette.borrow_mut().apply_search_page(&page);
                    if applied {
                        state.bump_ui();
                    }
                }
            }
            CoreEvent::LocalSessionsScanned(summary) => {
                state
                    .import_sessions
                    .borrow_mut()
                    .apply_scan_summary(summary.clone());
                let cnt = state.last_seen_scan_count.get().saturating_add(1);
                state.last_seen_scan_count.set(cnt);
                state.bump_ui();
            }
            CoreEvent::LocalSessionsImported(outcome) => {
                state
                    .import_sessions
                    .borrow_mut()
                    .apply_import_outcome(outcome);
                let tone = if outcome.failed_count > 0 && outcome.imported_count == 0 {
                    ToastTone::Error
                } else if outcome.failed_count > 0 {
                    ToastTone::Warning
                } else if outcome.imported_count > 0 {
                    ToastTone::Success
                } else {
                    ToastTone::Info
                };
                let notice = import_modal::format_import_outcome_toast(outcome);
                show_local_toast(ui, tone, notice);
                state.bump_ui();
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
                    let mut imp = state.import_sessions.borrow_mut();
                    imp.importing = false;
                    imp.error_message = Some(format!("导入本地会话失败：{message}"));
                    drop(imp);
                    state.bump_ui();
                } else if op.starts_with("SearchThreads") && ui.overlays.borrow().palette_open {
                    let mut pal = state.palette.borrow_mut();
                    if pal.awaiting_request.is_some() {
                        pal.awaiting_request = None;
                        pal.search_error = Some(message.clone());
                        drop(pal);
                        state.bump_ui();
                    }
                }
            }
            _ => {}
        }
    });

    // 2. Intent handler: handle DismissOverlay cleanup & custom domain entrypoints.
    cx.register_intent_handler("wo-213-commands", |ui, intent| {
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
                "open_import_modal" => {
                    *state.pending_import_workspace_filter.borrow_mut() = payload
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    {
                        let mut overlays = ui.overlays.borrow_mut();
                        overlays.palette_open = false;
                        overlays.palette_initial_query = None;
                        overlays.import_sessions_open = true;
                    }
                    let next = ui.signals.overlay_rev.get_untracked().saturating_add(1);
                    ui.signals.overlay_rev.set(next);
                    true
                }
                "open_palette_scope" => {
                    let scope = payload
                        .as_deref()
                        .and_then(palette::Scope::from_key)
                        .unwrap_or(palette::Scope::All);
                    *state.pending_palette_scope.borrow_mut() = Some(scope);
                    {
                        let mut overlays = ui.overlays.borrow_mut();
                        overlays.import_sessions_open = false;
                        overlays.palette_open = true;
                    }
                    let next = ui.signals.overlay_rev.get_untracked().saturating_add(1);
                    ui.signals.overlay_rev.set(next);
                    true
                }
                _ => false,
            },
            _ => false,
        }
    });

    // 3. Reactive effect synchronizing `overlay_rev` transitions even before `mount()` runs.
    {
        let cx_eff = cx.clone();
        let state_eff = Rc::clone(&state);
        cx.store.app_owner.run(move || {
            effect(move || {
                let _ = cx_eff.store.signals.overlay_rev.get();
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
