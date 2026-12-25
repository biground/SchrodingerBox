//! NSH Window Model v2 root orchestrator (`workbench` + independent `settings` windows,
//! single `Rc<UiStore>`, sole App-root reactive tray owner, conditional bare-key selection
//! bindings, unified Esc routing, gated 5s memory telemetry, and graceful async quit;
//! `WO-200 §6.4`, `F1`, `F3`, `F6`, `F7`).

pub mod esc_stack;
pub mod layout;
pub mod overlays;
pub mod session_tabs;
pub mod shortcuts;
pub mod splitter;
pub mod topbar;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use nsh_core::desktop::{WindowKind, WindowMode};
use nsh_core::element::desktop::{
    WindowRef, current_window, on_app_quit, on_quit_request, set_tray, window as app_window,
};
use nsh_core::keymap::Modifiers;
use nsh_core::prelude::*;
use workbench_core::command::UiCommand;
use workbench_core::model::WorkbenchStore;
use workbench_core::process::LifecycleMode;

use crate::bridge::{
    begin_forced_app_quit_fallback, begin_graceful_quit, dispatch_core_command,
    flush_all_dirty_drafts, handle_intent, install_core_pump, spawn_tray_pump,
};
use crate::config::APP_WINDOW_TITLE;
use crate::contracts::{
    FeatureCtx, OverlayDismissTarget, UiIntent, UnfocusedSelectionAction, WindowScope,
};
use crate::features;
use crate::runtime::{BootstrapSnapshot, bootstrap_snapshot, take_initial_core_ingress};
use crate::store::{OverlayFlags, UiStore};
use crate::theme::{current_theme_mode, current_ui_preferences, sync_nsh_runtime_theme};
use crate::window::{
    TRAY_COMMAND_CHANNEL_CAPACITY, TrayCommand, active_backdrop, build_main_window_attributes,
    build_settings_window_attributes, format_window_title, initial_lifecycle_mode,
    sync_quit_mode_for_lifecycle, tray::sync_nsh_tray,
};

pub use esc_stack::{
    BlockingModalState, EscStackState, MainWindowEscAction, decide_main_window_esc_action,
    decide_main_window_esc_from_state, has_blocking_modal_overlay,
};
pub use layout::{
    COLD_START_AUTO_OPEN_RIGHT_MIN_WIDTH, DOCK_MIN_WIDTH, DRAWER_WIDTH, HeaderPlan, MIN_CANVAS,
    NARROW_DRAWER_BREAKPOINT, RAIL_WIDTH, ShellMetrics, TREE_WIDTH, close_right_panel_with_intent,
    compute_header_plan, compute_shell_metrics, open_right_panel_with_intent,
    render_workbench_shell, shell_sidebar_max_width, should_auto_open_right_on_cold_start,
    sync_viewport_resize,
};
pub use overlays::{main_shell_toast_top_offset_px, render_global_overlays};
pub use session_tabs::{
    CLOSED_TABS_UNDO_CAP, DRAFT_TAB_KEY, INITIAL_SEED_TAB_LIMIT, SessionTabMenuState,
    SessionTabsState, TAB_STRIP_HEIGHT,
};
pub use shortcuts::{
    GlobalShellShortcut, GlobalShortcutDecision, SessionTabShortcut, ShellFocusRegion,
    ShellShortcutGuard, UnfocusedSelectionKey, collect_visible_f6_regions, cycle_f6_region,
    decide_global_shell_shortcut, decide_session_tab_shortcut, decide_unfocused_selection_key,
};
pub use splitter::{
    MAIN_CONTENT_SPLITTER_OUTER_OFFSET_DIP, SPLITTER_HIT_WIDTH_DIP, SPLITTER_KEYBOARD_STEP_DIP,
    SplitterKey, render_vertical_splitter, step_main_content_width, step_right_panel_width,
    step_sidebar_width,
};
pub use topbar::{format_update_pill_label, render_topbar, resolve_session_tab_title};

/// Topbar memory telemetry polling interval when the main window is active & visible (`F6`).
pub const TOPBAR_MEMORY_POLL_INTERVAL: Duration = Duration::from_secs(5);

/// Maps a resolved [`UnfocusedSelectionKey`] to its cross-domain [`UiIntent`] (`P1-R2-2`).
pub const fn intent_for_unfocused_selection_key(key: UnfocusedSelectionKey) -> UiIntent {
    let action = match key {
        UnfocusedSelectionKey::CopySelection => UnfocusedSelectionAction::Copy,
        UnfocusedSelectionKey::QuoteSelection => UnfocusedSelectionAction::Quote,
        UnfocusedSelectionKey::AnnotateSelection => UnfocusedSelectionAction::Annotate,
        UnfocusedSelectionKey::SendSelectionToBtw => UnfocusedSelectionAction::SendToBtw,
    };
    UiIntent::TriggerSelectionAction(action)
}

/// Resolves unfocused transcript selection quick keys (`Ctrl/Cmd+C`, `Q`, `A`, `B`) against
/// current overlay, IME, and input-focus guards (`P1-R2-2`).
pub fn resolve_unfocused_selection_intent(
    key: &str,
    mods: &Modifiers,
    overlays: &OverlayFlags,
) -> Option<UiIntent> {
    let text_input_focused =
        overlays.composer_focused || overlays.editing_user_message || overlays.diff_editor_open;
    decide_unfocused_selection_key(
        key,
        mods,
        overlays.is_composing,
        text_input_focused,
        overlays.has_clearable_selection,
        overlays.to_blocking_modal_state(),
    )
    .map(intent_for_unfocused_selection_key)
}

/// Returns `true` when bare `q`/`a`/`b` selection shortcuts should be bound on the workbench
/// window (`§5` micro-tuning: release bare keys when no selection exists or under any guard so
/// non-input areas never swallow stray letters).
pub fn should_bind_unfocused_bare_selection_keys(overlays: &OverlayFlags) -> bool {
    let text_input_focused =
        overlays.composer_focused || overlays.editing_user_message || overlays.diff_editor_open;
    overlays.has_clearable_selection
        && !overlays.is_composing
        && !text_input_focused
        && !has_blocking_modal_overlay(overlays.to_blocking_modal_state())
}

/// Maps every executable layer of the unified [`MainWindowEscAction`] priority stack to its
/// authoritative [`UiIntent`] (`P1-8`, `F7`: zero silent `_ => {}` swallowing).
pub fn intent_for_esc_action(action: MainWindowEscAction) -> Option<UiIntent> {
    match action {
        MainWindowEscAction::PassThroughIme | MainWindowEscAction::None => None,
        MainWindowEscAction::CloseLightbox => {
            Some(UiIntent::DismissOverlay(OverlayDismissTarget::Lightbox))
        }
        MainWindowEscAction::CloseScratchpadConflict => Some(UiIntent::DismissOverlay(
            OverlayDismissTarget::ScratchpadConflict,
        )),
        MainWindowEscAction::CloseImportSessionsModal => Some(UiIntent::DismissOverlay(
            OverlayDismissTarget::ImportSessionsModal,
        )),
        MainWindowEscAction::CloseCommandPalette => Some(UiIntent::DismissOverlay(
            OverlayDismissTarget::CommandPalette,
        )),
        MainWindowEscAction::DismissMentionMenu => {
            Some(UiIntent::DismissOverlay(OverlayDismissTarget::MentionMenu))
        }
        MainWindowEscAction::DismissSlashMenu => {
            Some(UiIntent::DismissOverlay(OverlayDismissTarget::SlashMenu))
        }
        MainWindowEscAction::DismissHeaderMoreMenu => Some(UiIntent::DismissOverlay(
            OverlayDismissTarget::HeaderMoreMenu,
        )),
        MainWindowEscAction::DismissWorkspaceQuickMenu => Some(UiIntent::DismissOverlay(
            OverlayDismissTarget::WorkspaceQuickMenu,
        )),
        MainWindowEscAction::DismissNewThreadMenu => Some(UiIntent::DismissOverlay(
            OverlayDismissTarget::NewThreadMenu,
        )),
        MainWindowEscAction::DismissAddWorkspaceMenu => Some(UiIntent::DismissOverlay(
            OverlayDismissTarget::AddWorkspaceMenu,
        )),
        MainWindowEscAction::DismissWorkspaceContextMenu => Some(UiIntent::DismissOverlay(
            OverlayDismissTarget::WorkspaceContextMenu,
        )),
        MainWindowEscAction::DismissThreadContextMenu => Some(UiIntent::DismissOverlay(
            OverlayDismissTarget::ThreadContextMenu,
        )),
        MainWindowEscAction::DismissComposerMenu => {
            Some(UiIntent::DismissOverlay(OverlayDismissTarget::ComposerMenu))
        }
        MainWindowEscAction::CancelDangerousConfirm => Some(UiIntent::DismissOverlay(
            OverlayDismissTarget::DangerousConfirm,
        )),
        MainWindowEscAction::CloseSlashTemplateModal => Some(UiIntent::DismissOverlay(
            OverlayDismissTarget::SlashTemplateModal,
        )),
        MainWindowEscAction::ClosePeerManagerModal => Some(UiIntent::DismissOverlay(
            OverlayDismissTarget::PeerManagerModal,
        )),
        MainWindowEscAction::DismissAnnotationPopover => Some(UiIntent::DismissOverlay(
            OverlayDismissTarget::AnnotationPopover,
        )),
        MainWindowEscAction::CloseResponsiveDrawer => Some(UiIntent::DismissOverlay(
            OverlayDismissTarget::ResponsiveDrawer,
        )),
        MainWindowEscAction::CloseNarrowSidebarDrawer => Some(UiIntent::DismissOverlay(
            OverlayDismissTarget::NarrowSidebarDrawer,
        )),
        MainWindowEscAction::DismissToast => Some(UiIntent::DismissToast),
        MainWindowEscAction::ClearTextSelection => Some(UiIntent::ClearSelection),
    }
}

/// Evaluates whether the main-window 5s topbar memory sampler is permitted to run right now (`F6`).
pub fn should_poll_topbar_memory(ui: &UiStore) -> bool {
    !*ui.automation_disable_polling.borrow()
        && !*ui.shutdown_closing.borrow()
        && ui.core.is_some()
        && ui.signals.workbench_open.get_untracked()
        && !ui.signals.main_window_hidden.get_untracked()
        && ui.signals.workbench_window_active.get_untracked()
        && !ui.signals.monitor_live_enabled.get_untracked()
}

/// Shared production `workbench` window `on_open_change` close handler (`R2-01`, `P2-13`).
///
/// Used directly by both [`render_app_root`] and the real-root `R2-01` regression tests so
/// closing behavior in `BackgroundHost` (flush dirty drafts + hide to tray) vs `DesktopCoupled`
/// / explicit exit (controlled graceful quit) stays under a single verified implementation.
pub(crate) fn handle_workbench_window_open_change(ui: &UiStore, open: bool) {
    if open {
        return;
    }
    let bg = ui.signals.background_host_mode.get_untracked();
    let explicit_exit = *ui.explicit_exit_requested.borrow();
    if bg && !explicit_exit {
        // F3: flush dirty drafts on hide-to-tray while keeping pump & Core alive.
        let _ = flush_all_dirty_drafts(ui);
        // F1: update signals ONLY — App root's tray effect updates tray under root owner.
        batch(|| {
            ui.signals.workbench_open.set(false);
            ui.signals.workbench_window_active.set(false);
            ui.signals.main_window_hidden.set(true);
            ui.signals.settings_open.set(false);
        });
    } else {
        batch(|| {
            ui.signals.workbench_open.set(false);
            ui.signals.workbench_window_active.set(false);
            ui.signals.settings_open.set(false);
        });
        begin_graceful_quit(ui, true);
    }
}

/// Renders the root NSH desktop shell declaring both visible top-level windows
/// (`workbench` and non-modal `settings`) sharing one [`UiStore`] and one [`CoreIngress`].
pub fn render_app_root() -> AnyElement {
    sync_nsh_runtime_theme();

    let snapshot = bootstrap_snapshot().unwrap_or_else(BootstrapSnapshot::fallback);
    let prefs = current_ui_preferences();
    let theme_mode = current_theme_mode();
    let backdrop = active_backdrop();
    let lifecycle_mode = initial_lifecycle_mode();
    let background_host_mode = lifecycle_mode == LifecycleMode::BackgroundHost;

    // Claim the single pre-subscribed CoreIngress once on the engine thread.
    let ingress = take_initial_core_ingress();
    // F6: real DB persistence path MUST use `WorkbenchStore::empty_for_persistence()` (zero demo data).
    let initial_model = if ingress.is_some() {
        let mut store = WorkbenchStore::empty_for_persistence();
        store.set_background_host_mode(background_host_mode);
        store
    } else {
        snapshot.scenario.build_store()
    };

    let core_handle = ingress.as_ref().map(|ing| ing.handle.clone());
    let ui = Rc::new(UiStore::new_with_options(
        initial_model,
        core_handle,
        prefs,
        theme_mode,
        snapshot.chrome_mode,
        snapshot.initial_tab,
        snapshot.width,
        snapshot.height,
        snapshot.sidebar_collapsed,
        snapshot
            .right_panel_override
            .or_else(|| snapshot.scenario.default_right_panel_override()),
        background_host_mode,
        snapshot.lifecycle_mode_explicit,
        snapshot.automation_disable_polling,
    ));

    // Provide `Rc<UiStore>` once at the application root so both visible windows share it.
    provide_context(Rc::clone(&ui));

    // Install the single-consumer 60 tok/s event pump if SQLite CoreRuntime is attached.
    if let Some(live_ingress) = ingress {
        install_core_pump(live_ingress, Rc::clone(&ui));
    }

    // Build shared Stage 2 feature ports sharing `UiStore`'s live registries.
    let emit: Rc<dyn Fn(UiIntent)> = {
        let ui_emit = Rc::clone(&ui);
        Rc::new(move |intent: UiIntent| handle_intent(&ui_emit, intent))
    };
    let ports = Rc::new(features::build_feature_ports(
        Rc::clone(&ui.event_observers),
        Rc::clone(&ui.intent_handlers),
        Rc::clone(&*ui.preflight_review.borrow()),
        Rc::clone(&ui.settings_close_interceptors),
        Rc::clone(&ui.focus_consumers),
    ));
    let root_ctx = FeatureCtx {
        store: Rc::clone(&ui),
        emit,
        ports,
        window_scope: WindowScope::Workbench,
    };
    features::install_all(&root_ctx);

    // Track live `WindowRef` for the visible `workbench` window; also register restore hook on
    // `UiStore` so toggling off `BackgroundHost` while hidden (`1002`) restores & focuses it (`F1`).
    let workbench_win_ref: Rc<RefCell<Option<WindowRef>>> = Rc::new(RefCell::new(None));
    let (tray_tx, tray_rx) = flume::bounded::<TrayCommand>(TRAY_COMMAND_CHANNEL_CAPACITY);
    *ui.tray_tx.borrow_mut() = Some(tray_tx.clone());

    let restore_workbench: Rc<dyn Fn()> = {
        let win_slot = Rc::clone(&workbench_win_ref);
        Rc::new(move || {
            if let Some(win) = win_slot.borrow().as_ref() {
                win.restore();
                win.show();
                win.focus();
            }
        })
    };
    *ui.restore_workbench_hook.borrow_mut() = Some(Rc::clone(&restore_workbench));

    // R2-01: enforce `QuitMode::Explicit` immediately at startup before any window mounts so
    // NSH `flush_windows` NEVER emits an automatic `DesktopCommand::Quit` on last-window close.
    sync_quit_mode_for_lifecycle(lifecycle_mode);

    // F1 / R2-01: SOLE authoritative tray & quit-mode synchronizer owned strictly by the App
    // root owner. Subscribes reactively to `(background_host_mode, main_window_hidden,
    // tray_withdrawn_for_shutdown)` so tray withdrawal occurs ONLY after draft confirmation or
    // explicit failure recording, while `QuitMode::Explicit` stays pinned throughout lifecycle.
    {
        let bg_sig = ui.signals.background_host_mode;
        let hidden_sig = ui.signals.main_window_hidden;
        let tray_withdrawn_sig = ui.signals.tray_withdrawn_for_shutdown;
        let tx_root = tray_tx;
        effect(move || {
            let bg = bg_sig.get();
            let hidden = hidden_sig.get();
            let tray_withdrawn = tray_withdrawn_sig.get();
            let mode = if bg {
                LifecycleMode::BackgroundHost
            } else {
                LifecycleMode::DesktopCoupled
            };
            sync_quit_mode_for_lifecycle(mode);
            if tray_withdrawn {
                if nsh_core::element::try_os().is_some() {
                    set_tray(None);
                }
                return;
            }
            sync_nsh_tray(mode, hidden, tx_root.clone());
        });
    }

    spawn_tray_pump(tray_rx, Rc::clone(&ui), restore_workbench);

    // F6: gated 5s main-window topbar memory telemetry sampler (silent when hidden, unfocused,
    // automated, or owned by Settings Monitor live mode).
    if ui.core.is_some() && !*ui.automation_disable_polling.borrow() {
        let ui_mem = Rc::downgrade(&ui);
        spawn(async move {
            loop {
                timer(TOPBAR_MEMORY_POLL_INTERVAL).await;
                let Some(store) = ui_mem.upgrade() else {
                    break;
                };
                if *store.shutdown_closing.borrow() {
                    break;
                }
                if should_poll_topbar_memory(&store) {
                    let _ = dispatch_core_command(&store, UiCommand::SampleMemoryTelemetry);
                }
            }
        });
    }

    // F3: intercept menu / Cmd+Q / Ctrl+Q quit requests so normal exit runs the unified async
    // `DraftSaved` + off-engine `shutdown_core()` sequence before calling `desktop::quit()`.
    {
        let ui_req = Rc::downgrade(&ui);
        on_quit_request(move || {
            if let Some(store) = ui_req.upgrade() {
                handle_intent(&store, UiIntent::ExplicitQuit);
            }
        });
    }

    // Fallback cleanup when the OS forces termination without `on_quit_request` (`R2-01`).
    // Performs bounded best-effort teardown and NEVER re-runs `shutdown_core()` if graceful exit
    // already executed it.
    {
        let ui_quit = Rc::downgrade(&ui);
        on_app_quit(move || {
            if let Some(store) = ui_quit.upgrade() {
                begin_forced_app_quit_fallback(&store);
            }
            async {}
        });
    }

    // Ensure dynamic row owners and runtime hooks are disposed if the root owner unmounts.
    {
        let ui_cleanup = Rc::downgrade(&ui);
        cleanup(move || {
            if let Some(store) = ui_cleanup.upgrade() {
                store.dispose_dynamic_rows();
                store.clear_runtime_hooks();
            }
        });
    }

    // Primary `workbench` window bound to reactive `workbench_open` (`P1-1`).
    let workbench_open = ui.signals.workbench_open;
    let workbench_ctx = root_ctx.clone();
    let workbench_win_slot = Rc::clone(&workbench_win_ref);
    let ui_wb_content = Rc::clone(&ui);
    let workbench_window = app_window()
        .id("workbench")
        .attributes(build_main_window_attributes(snapshot.chrome_mode, backdrop))
        .title(APP_WINDOW_TITLE)
        .default_size(size(px(snapshot.width), px(snapshot.height)))
        .open(workbench_open)
        .on_open_change({
            let ui_close = Rc::clone(&ui);
            let win_slot = Rc::clone(&workbench_win_ref);
            move |change| {
                if !change.open {
                    *win_slot.borrow_mut() = None;
                }
                handle_workbench_window_open_change(&ui_close, change.open);
            }
        })
        .content(move || {
            let win = current_window();
            *workbench_win_slot.borrow_mut() = Some(win.clone());
            win.focus();

            // Sync viewport size AND real right-panel / narrow-sidebar visibility on resize (`Prep-C`).
            let ui_bounds = Rc::clone(&ui_wb_content);
            win.on_bounds_change(move |bounds| {
                let w = bounds.size.width.0;
                let h = bounds.size.height.0;
                sync_viewport_resize(&ui_bounds, w, h);
            });

            // Sync real window active & maximized state into topbar / telemetry signals (`F6`/`§5`).
            let ui_state = Rc::clone(&ui_wb_content);
            let win_state_ref = win;
            effect(move || {
                if let Some(st) = win_state_ref.state() {
                    let focused = st.focused;
                    let maximized = st.mode == WindowMode::Maximized;
                    if ui_state.signals.workbench_window_active.get_untracked() != focused {
                        ui_state.signals.workbench_window_active.set(focused);
                    }
                    if ui_state.signals.workbench_window_maximized.get_untracked() != maximized {
                        ui_state.signals.workbench_window_maximized.set(maximized);
                    }
                }
            });

            install_workbench_window_shortcuts(workbench_ctx.clone());
            render_workbench_shell(workbench_ctx.clone())
        });

    let settings_ctx = root_ctx.with_window_scope(WindowScope::Settings);
    let settings_open = ui.signals.settings_open;
    let settings_section = ui.signals.settings_section;
    let (_, settings_bounds, settings_attrs) =
        build_settings_window_attributes(settings_section.get_untracked().label(), None);

    let ui_settings_close = Rc::clone(&ui);
    let ui_settings_mount = Rc::clone(&ui);
    let settings_window = app_window()
        .id("settings")
        .kind(WindowKind::Normal)
        .modal(false)
        .attributes(settings_attrs)
        .title(move || format_window_title(settings_section.get().label()))
        .default_size(settings_bounds.size)
        .open(settings_open)
        .on_open_change(move |change| {
            if !change.open {
                ui_settings_close.signals.settings_open.set(false);
                *ui_settings_close.settings_window_ref.borrow_mut() = None;
                ui_settings_close
                    .settings_coordinator
                    .borrow_mut()
                    .on_closed();
            }
        })
        .content(move || {
            // F6: save real `WindowRef` and confirm open strictly upon actual mount!
            let win = current_window();
            *ui_settings_mount.settings_window_ref.borrow_mut() = Some(win.clone());
            let main_alive = ui_settings_mount.signals.workbench_open.get_untracked();
            if let Some(section) = ui_settings_mount
                .settings_coordinator
                .borrow_mut()
                .finish_open(true, main_alive)
            {
                ui_settings_mount.signals.settings_section.set(section);
            }
            win.focus();

            // Clean up `WindowRef` & coordinator state even on programmatic unmount (`F6`).
            let ui_unmount = Rc::downgrade(&ui_settings_mount);
            cleanup(move || {
                if let Some(store) = ui_unmount.upgrade() {
                    *store.settings_window_ref.borrow_mut() = None;
                    store.settings_coordinator.borrow_mut().on_closed();
                }
            });

            install_settings_window_shortcuts(settings_ctx.clone());
            features::settings_shell::mount(settings_ctx.clone())
        });

    view()
        .child(workbench_window)
        .child(settings_window)
        .into_element()
}

fn install_settings_window_shortcuts(cx: FeatureCtx) {
    if nsh_core::element::try_os().is_none() {
        return;
    }
    let opts = KeyOptions {
        scope: KeyScope::Window,
        ..Default::default()
    };

    // F6: allow `214` to intercept Esc (IME -> sub-popover -> unsaved -> Toast -> close window).
    let cx_esc = cx.clone();
    on_key_with("escape", opts, move |_| {
        if cx_esc.store.overlays.borrow().is_composing {
            return;
        }
        if cx_esc
            .store
            .settings_close_interceptors
            .intercept(&cx_esc.store, true)
        {
            return;
        }
        cx_esc.dispatch(UiIntent::CloseSettings);
    });

    let cx_close = cx;
    on_key_with("mod+w", opts, move |_| {
        if cx_close.store.overlays.borrow().is_composing {
            return;
        }
        if cx_close
            .store
            .settings_close_interceptors
            .intercept(&cx_close.store, false)
        {
            return;
        }
        cx_close.dispatch(UiIntent::CloseSettings);
    });
}

fn install_workbench_window_shortcuts(cx: FeatureCtx) {
    if nsh_core::element::try_os().is_none() {
        return;
    }
    let opts = KeyOptions {
        scope: KeyScope::Window,
        ..Default::default()
    };

    let ctrl_mods = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    let ctrl_shift_mods = Modifiers {
        ctrl: true,
        shift: true,
        ..Default::default()
    };

    // Ctrl+, -> OpenSettings
    {
        let cx_c = cx.clone();
        on_key_with("mod+,", opts, move |_| {
            let guard = cx_c.store.overlays.borrow().to_shortcut_guard();
            if matches!(
                decide_global_shell_shortcut(",", &ctrl_mods, guard),
                GlobalShortcutDecision::Trigger(GlobalShellShortcut::OpenSettings)
            ) {
                let section = cx_c.store.signals.settings_section.get_untracked();
                cx_c.dispatch(UiIntent::OpenSettings(section));
            }
        });
    }

    // Ctrl+K -> ToggleCommandPalette
    {
        let cx_c = cx.clone();
        on_key_with("mod+k", opts, move |_| {
            let guard = cx_c.store.overlays.borrow().to_shortcut_guard();
            if matches!(
                decide_global_shell_shortcut("k", &ctrl_mods, guard),
                GlobalShortcutDecision::Trigger(GlobalShellShortcut::ToggleCommandPalette)
            ) {
                if guard.palette_open {
                    cx_c.dispatch(UiIntent::ClosePalette);
                } else {
                    cx_c.dispatch(UiIntent::OpenPalette {
                        initial_query: None,
                    });
                }
            }
        });
    }

    // Ctrl+N -> NewThread
    {
        let cx_c = cx.clone();
        on_key_with("mod+n", opts, move |_| {
            let guard = cx_c.store.overlays.borrow().to_shortcut_guard();
            if matches!(
                decide_global_shell_shortcut("n", &ctrl_mods, guard),
                GlobalShortcutDecision::Trigger(GlobalShellShortcut::NewThread)
            ) {
                cx_c.dispatch(UiIntent::NewThread {
                    workspace_id: None,
                    harness: None,
                    host_id: None,
                    shared_workspace_id: None,
                });
            }
        });
    }

    // Ctrl+Shift+N -> OpenNewThreadMenu (`P1-8`)
    {
        let cx_c = cx.clone();
        on_key_with("shift+mod+n", opts, move |_| {
            let guard = cx_c.store.overlays.borrow().to_shortcut_guard();
            if matches!(
                decide_global_shell_shortcut("n", &ctrl_shift_mods, guard),
                GlobalShortcutDecision::Trigger(GlobalShellShortcut::OpenNewThreadMenu)
            ) {
                cx_c.dispatch(UiIntent::OpenNewThreadMenu);
            }
        });
    }

    // Ctrl+O -> OpenWorkspacePicker (`P1-8`)
    {
        let cx_c = cx.clone();
        on_key_with("mod+o", opts, move |_| {
            let guard = cx_c.store.overlays.borrow().to_shortcut_guard();
            if matches!(
                decide_global_shell_shortcut("o", &ctrl_mods, guard),
                GlobalShortcutDecision::Trigger(GlobalShellShortcut::OpenLocalWorkspace)
            ) {
                cx_c.dispatch(UiIntent::OpenWorkspacePicker);
            }
        });
    }

    // Ctrl+Tab / Ctrl+Shift+Tab -> CycleSessionTab (`P1-8`)
    for (stroke, reverse, mods) in [
        ("ctrl+tab", false, ctrl_mods),
        ("shift+ctrl+tab", true, ctrl_shift_mods),
    ] {
        let cx_c = cx.clone();
        on_key_with(stroke, opts, move |_| {
            let overlays = cx_c.store.overlays.borrow().clone();
            let nav_mode = cx_c.store.preferences.get_untracked().session_nav_mode;
            let has_closed = !cx_c.store.session_tabs.borrow().closed_stack.is_empty();
            if decide_session_tab_shortcut(
                "Tab",
                &mods,
                nav_mode,
                overlays.is_composing,
                overlays.to_blocking_modal_state(),
                overlays.editing_user_message,
                overlays.diff_editor_open,
                overlays.composer_focused,
                has_closed,
            )
            .is_some()
            {
                cx_c.dispatch(UiIntent::CycleSessionTab { reverse });
            }
        });
    }

    // Ctrl+1..9 -> JumpSessionTab (`P1-8`)
    for (stroke, key_str, digit) in [
        ("mod+1", "1", 1usize),
        ("mod+2", "2", 2usize),
        ("mod+3", "3", 3usize),
        ("mod+4", "4", 4usize),
        ("mod+5", "5", 5usize),
        ("mod+6", "6", 6usize),
        ("mod+7", "7", 7usize),
        ("mod+8", "8", 8usize),
        ("mod+9", "9", 9usize),
    ] {
        let cx_c = cx.clone();
        on_key_with(stroke, opts, move |_| {
            let overlays = cx_c.store.overlays.borrow().clone();
            let nav_mode = cx_c.store.preferences.get_untracked().session_nav_mode;
            let has_closed = !cx_c.store.session_tabs.borrow().closed_stack.is_empty();
            if matches!(
                decide_session_tab_shortcut(
                    key_str,
                    &ctrl_mods,
                    nav_mode,
                    overlays.is_composing,
                    overlays.to_blocking_modal_state(),
                    overlays.editing_user_message,
                    overlays.diff_editor_open,
                    overlays.composer_focused,
                    has_closed,
                ),
                Some(SessionTabShortcut::JumpToIndex(_))
            ) {
                cx_c.dispatch(UiIntent::JumpSessionTab { one_based: digit });
            }
        });
    }

    // Ctrl+Shift+T -> ReopenClosedTab when composer unfocused (`P1-8`)
    {
        let cx_c = cx.clone();
        on_key_with("shift+mod+t", opts, move |_| {
            let overlays = cx_c.store.overlays.borrow().clone();
            let nav_mode = cx_c.store.preferences.get_untracked().session_nav_mode;
            let has_closed = !cx_c.store.session_tabs.borrow().closed_stack.is_empty();
            if matches!(
                decide_session_tab_shortcut(
                    "t",
                    &ctrl_shift_mods,
                    nav_mode,
                    overlays.is_composing,
                    overlays.to_blocking_modal_state(),
                    overlays.editing_user_message,
                    overlays.diff_editor_open,
                    overlays.composer_focused,
                    has_closed,
                ),
                Some(SessionTabShortcut::ReopenLastClosed)
            ) {
                cx_c.dispatch(UiIntent::ReopenClosedTab);
            }
        });
    }

    // F6 / Shift+F6 -> StepF6Region (`P1-8`)
    for (stroke, reverse) in [("f6", false), ("shift+f6", true)] {
        let cx_c = cx.clone();
        on_key_with(stroke, opts, move |_| {
            let overlays = cx_c.store.overlays.borrow().clone();
            if !overlays.is_composing
                && !overlays.editing_user_message
                && !has_blocking_modal_overlay(overlays.to_blocking_modal_state())
            {
                cx_c.dispatch(UiIntent::StepF6Region { reverse });
            }
        });
    }

    // Ctrl/Cmd+C unfocused transcript selection copy (remains bound safely via `Auto` input guard).
    {
        let cx_c = cx.clone();
        on_key_with("mod+c", opts, move |_| {
            let overlays = cx_c.store.overlays.borrow().clone();
            if let Some(intent) = resolve_unfocused_selection_intent("c", &ctrl_mods, &overlays) {
                cx_c.dispatch(intent);
            }
        });
    }

    // §5 micro-tuning: conditionally bind bare `q`/`a`/`b` ONLY when a clearable selection is
    // active and no modal/IME/text-input guard blocks it; when the condition flips false, the
    // reactive `effect` cleans up previous `on_key_with` registrations so keys pass through freely.
    {
        let cx_sel = cx.clone();
        let no_mods = Modifiers::default();
        effect(move || {
            let _ = cx_sel.store.signals.overlay_rev.get();
            let active = {
                let overlays = cx_sel.store.overlays.borrow();
                should_bind_unfocused_bare_selection_keys(&overlays)
            };
            if !active {
                return;
            }
            for (stroke, key) in [("q", "q"), ("a", "a"), ("b", "b")] {
                let cx_c = cx_sel.clone();
                on_key_with(stroke, opts, move |_| {
                    let overlays = cx_c.store.overlays.borrow().clone();
                    if let Some(intent) =
                        resolve_unfocused_selection_intent(key, &no_mods, &overlays)
                    {
                        cx_c.dispatch(intent);
                    }
                });
            }
        });
    }

    // Escape -> Unified Esc priority routing (`P1-8`, `F7`: zero silent drops)
    {
        let cx_esc = cx;
        on_key_with("escape", opts, move |_| {
            let vw = cx_esc.store.signals.viewport_width.get_untracked();
            let drawer_open =
                cx_esc.store.signals.right_panel_open.get_untracked() && vw < DOCK_MIN_WIDTH;
            let narrow_sidebar_open = cx_esc
                .store
                .signals
                .narrow_sidebar_drawer_open
                .get_untracked()
                && vw < NARROW_DRAWER_BREAKPOINT;
            let toast_visible = cx_esc.store.toast.borrow().is_visible();
            let mut esc_state = cx_esc
                .store
                .overlays
                .borrow()
                .to_esc_stack_state(drawer_open, toast_visible);
            esc_state.narrow_sidebar_drawer_open = narrow_sidebar_open;
            let action = decide_main_window_esc_from_state(esc_state);
            if let Some(intent) = intent_for_esc_action(action) {
                cx_esc.dispatch(intent);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn esc_action_maps_all_executable_layers_with_zero_silent_drops() {
        assert!(intent_for_esc_action(MainWindowEscAction::PassThroughIme).is_none());
        assert!(intent_for_esc_action(MainWindowEscAction::None).is_none());

        let executable = [
            MainWindowEscAction::CloseLightbox,
            MainWindowEscAction::CloseScratchpadConflict,
            MainWindowEscAction::CloseImportSessionsModal,
            MainWindowEscAction::CloseCommandPalette,
            MainWindowEscAction::DismissMentionMenu,
            MainWindowEscAction::DismissSlashMenu,
            MainWindowEscAction::DismissHeaderMoreMenu,
            MainWindowEscAction::DismissWorkspaceQuickMenu,
            MainWindowEscAction::DismissNewThreadMenu,
            MainWindowEscAction::DismissAddWorkspaceMenu,
            MainWindowEscAction::DismissWorkspaceContextMenu,
            MainWindowEscAction::DismissThreadContextMenu,
            MainWindowEscAction::DismissComposerMenu,
            MainWindowEscAction::CancelDangerousConfirm,
            MainWindowEscAction::CloseSlashTemplateModal,
            MainWindowEscAction::ClosePeerManagerModal,
            MainWindowEscAction::DismissAnnotationPopover,
            MainWindowEscAction::CloseResponsiveDrawer,
            MainWindowEscAction::CloseNarrowSidebarDrawer,
            MainWindowEscAction::DismissToast,
            MainWindowEscAction::ClearTextSelection,
        ];
        for action in executable {
            assert!(
                intent_for_esc_action(action).is_some(),
                "Esc action {action:?} must not be silently dropped"
            );
        }
    }

    #[test]
    fn bare_selection_keys_only_bind_when_selection_active_and_unblocked() {
        let mut flags = OverlayFlags::default();
        assert!(!should_bind_unfocused_bare_selection_keys(&flags));

        flags.has_clearable_selection = true;
        assert!(should_bind_unfocused_bare_selection_keys(&flags));

        flags.lightbox_open = true;
        assert!(!should_bind_unfocused_bare_selection_keys(&flags));
        flags.lightbox_open = false;

        flags.composer_focused = true;
        assert!(!should_bind_unfocused_bare_selection_keys(&flags));
    }

    #[test]
    fn unfocused_selection_shortcuts_map_all_four_keys_and_respect_guards() {
        let ctrl = Modifiers {
            ctrl: true,
            ..Default::default()
        };
        let bare = Modifiers::default();
        let active_selection = OverlayFlags {
            has_clearable_selection: true,
            ..Default::default()
        };

        assert_eq!(
            resolve_unfocused_selection_intent("c", &ctrl, &active_selection),
            Some(UiIntent::TriggerSelectionAction(
                UnfocusedSelectionAction::Copy
            ))
        );
        assert_eq!(
            resolve_unfocused_selection_intent("q", &bare, &active_selection),
            Some(UiIntent::TriggerSelectionAction(
                UnfocusedSelectionAction::Quote
            ))
        );
        assert_eq!(
            resolve_unfocused_selection_intent("a", &bare, &active_selection),
            Some(UiIntent::TriggerSelectionAction(
                UnfocusedSelectionAction::Annotate
            ))
        );
        assert_eq!(
            resolve_unfocused_selection_intent("b", &bare, &active_selection),
            Some(UiIntent::TriggerSelectionAction(
                UnfocusedSelectionAction::SendToBtw
            ))
        );

        let mut composer_focused = active_selection.clone();
        composer_focused.composer_focused = true;
        assert_eq!(
            resolve_unfocused_selection_intent("q", &bare, &composer_focused),
            None
        );

        let no_selection = OverlayFlags::default();
        assert_eq!(
            resolve_unfocused_selection_intent("c", &ctrl, &no_selection),
            None
        );

        let mut modal_open = active_selection.clone();
        modal_open.palette_open = true;
        assert_eq!(
            resolve_unfocused_selection_intent("a", &bare, &modal_open),
            None
        );

        let mut composing = active_selection;
        composing.is_composing = true;
        assert_eq!(
            resolve_unfocused_selection_intent("b", &bare, &composing),
            None
        );
    }
}
