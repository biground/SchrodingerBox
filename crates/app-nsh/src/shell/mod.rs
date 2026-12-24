//! NSH Window Model v2 root orchestrator (`workbench` + independent `settings` windows,
//! single `Rc<UiStore>`, sole tray owner, graceful quit sequence; `WO-200 §6.4`).

pub mod esc_stack;
pub mod layout;
pub mod overlays;
pub mod session_tabs;
pub mod shortcuts;
pub mod splitter;
pub mod topbar;

use std::cell::RefCell;
use std::rc::Rc;

use nsh_core::desktop::WindowKind;
use nsh_core::element::desktop::{
    WindowRef, current_window, on_app_quit, quit, set_tray, window as app_window,
};
use nsh_core::prelude::*;
use workbench_core::model::WorkbenchStore;
use workbench_core::process::LifecycleMode;

use crate::bridge::{handle_intent, install_core_pump, spawn_tray_pump};
use crate::config::APP_WINDOW_TITLE;
use crate::contracts::{FeatureCtx, UiIntent, WindowScope};
use crate::features;
use crate::runtime::{
    BootstrapSnapshot, bootstrap_snapshot, shutdown_core, take_initial_core_ingress,
};
use crate::store::UiStore;
use crate::theme::{current_theme_mode, current_ui_preferences, sync_nsh_runtime_theme};
use crate::window::{
    TRAY_COMMAND_CHANNEL_CAPACITY, TrayCommand, active_backdrop, build_main_window_attributes,
    build_settings_window_attributes, initial_lifecycle_mode, sync_quit_mode_for_lifecycle,
    tray::sync_nsh_tray,
};

pub use esc_stack::{
    BlockingModalState, EscStackState, MainWindowEscAction, decide_main_window_esc_action,
    decide_main_window_esc_from_state, has_blocking_modal_overlay,
};
pub use layout::{
    COLD_START_AUTO_OPEN_RIGHT_MIN_WIDTH, DOCK_MIN_WIDTH, DRAWER_WIDTH, HeaderPlan, MIN_CANVAS,
    RAIL_WIDTH, ShellMetrics, TREE_WIDTH, compute_header_plan, compute_shell_metrics,
    render_workbench_shell, shell_sidebar_max_width, should_auto_open_right_on_cold_start,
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
pub use topbar::{format_update_pill_label, render_topbar};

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
    let initial_model = if ingress.is_some() {
        let mut store = WorkbenchStore::empty_state();
        store.persistence_backed = true;
        store.set_background_host_mode(background_host_mode);
        store
    } else {
        snapshot.scenario.build_store()
    };

    let core_handle = ingress.as_ref().map(|ing| ing.handle.clone());
    let ui = Rc::new(UiStore::new(
        initial_model,
        core_handle,
        prefs,
        theme_mode,
        snapshot.chrome_mode,
        snapshot.width,
        snapshot.height,
        snapshot.sidebar_collapsed,
        snapshot
            .right_panel_override
            .or_else(|| snapshot.scenario.default_right_panel_override()),
        background_host_mode,
        snapshot.lifecycle_mode_explicit,
    ));

    // Provide `Rc<UiStore>` once at the application root so both visible windows share it.
    provide_context(Rc::clone(&ui));

    // Install the single-consumer 60 tok/s event pump if SQLite CoreRuntime is attached.
    if let Some(live_ingress) = ingress {
        install_core_pump(live_ingress, Rc::clone(&ui));
    }

    // Build shared Stage 2 feature ports and install all 11 feature hooks once at app root.
    let emit: Rc<dyn Fn(UiIntent)> = {
        let ui_emit = Rc::clone(&ui);
        Rc::new(move |intent: UiIntent| handle_intent(&ui_emit, intent))
    };
    let ports = Rc::new(features::build_feature_ports());
    let root_ctx = FeatureCtx {
        store: Rc::clone(&ui),
        emit,
        ports,
        window_scope: WindowScope::Workbench,
    };
    features::install_all(&root_ctx);

    // Per WO-200 §6.4: keep root alive in BackgroundHost mode via `QuitMode::Explicit`.
    sync_quit_mode_for_lifecycle(lifecycle_mode);

    // Track live `WindowRef` for the visible `workbench` window so tray double-click / 1001
    // restores and focuses it cleanly.
    let workbench_win_ref: Rc<RefCell<Option<WindowRef>>> = Rc::new(RefCell::new(None));
    let (tray_tx, tray_rx) = flume::bounded::<TrayCommand>(TRAY_COMMAND_CHANNEL_CAPACITY);
    sync_nsh_tray(lifecycle_mode, false, tray_tx.clone());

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
    // Close R-204 note 1: live tray_rx command consumer (zero polling).
    spawn_tray_pump(tray_rx, tray_tx.clone(), Rc::clone(&ui), restore_workbench);

    // Register graceful shutdown cleanup on app quit.
    let ui_quit = Rc::clone(&ui);
    on_app_quit(move || {
        ui_quit.dispose_dynamic_rows();
        if nsh_core::element::try_os().is_some() {
            set_tray(None);
        }
        let _ = shutdown_core();
        async {}
    });

    // Ensure dynamic row owners are disposed if the root owner unmounts.
    let ui_cleanup = Rc::clone(&ui);
    cleanup(move || {
        ui_cleanup.dispose_dynamic_rows();
    });

    // Global capture-phase shortcut hooks bound on the main workbench window.
    let workbench_ctx = root_ctx.clone();
    let workbench_win_slot = Rc::clone(&workbench_win_ref);
    let ui_wb_content = Rc::clone(&ui);
    let tray_tx_wb = tray_tx.clone();
    let workbench_window = app_window()
        .id("workbench")
        .attributes(build_main_window_attributes(snapshot.chrome_mode, backdrop))
        .title(APP_WINDOW_TITLE)
        .default_size(size(px(snapshot.width), px(snapshot.height)))
        .on_open_change({
            let ui_close = Rc::clone(&ui);
            let tray_tx_close = tray_tx_wb;
            move |change| {
                if !change.open {
                    let bg = ui_close.signals.background_host_mode.get_untracked();
                    let explicit_exit = *ui_close.explicit_exit_requested.borrow();
                    if bg && !explicit_exit {
                        ui_close.signals.main_window_hidden.set(true);
                        ui_close.signals.settings_open.set(false);
                        sync_nsh_tray(LifecycleMode::BackgroundHost, true, tray_tx_close.clone());
                    } else {
                        ui_close.signals.settings_open.set(false);
                        let _ = shutdown_core();
                        quit();
                    }
                }
            }
        })
        .content(move || {
            let win = current_window();
            *workbench_win_slot.borrow_mut() = Some(win.clone());

            // Sync viewport size into fine-grained signals only when bounds change.
            let ui_bounds = Rc::clone(&ui_wb_content);
            win.on_bounds_change(move |bounds| {
                let w = bounds.size.width.0;
                let h = bounds.size.height.0;
                if w > 0.0 && h > 0.0 {
                    ui_bounds.signals.viewport_width.set(w);
                    ui_bounds.signals.viewport_height.set(h);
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
    let settings_window = app_window()
        .id("settings")
        .kind(WindowKind::Normal)
        .modal(false)
        .attributes(settings_attrs)
        .default_size(settings_bounds.size)
        .open(settings_open)
        .on_open_change(move |change| {
            if !change.open {
                ui_settings_close.signals.settings_open.set(false);
                ui_settings_close
                    .settings_coordinator
                    .borrow_mut()
                    .on_closed();
            }
        })
        .content(move || features::settings_shell::mount(settings_ctx.clone()));

    view()
        .child(workbench_window)
        .child(settings_window)
        .into_element()
}

fn install_workbench_window_shortcuts(cx: FeatureCtx) {
    if nsh_core::element::try_os().is_none() {
        return;
    }
    let opts = KeyOptions {
        scope: KeyScope::Window,
        ..Default::default()
    };

    let cx_settings = cx.clone();
    on_key_with("mod+,", opts, move |_| {
        let guard = cx_settings.store.overlays.borrow().to_shortcut_guard();
        let mods = nsh_core::keymap::Modifiers {
            ctrl: true,
            ..Default::default()
        };
        if matches!(
            decide_global_shell_shortcut(",", &mods, guard),
            GlobalShortcutDecision::Trigger(GlobalShellShortcut::OpenSettings)
        ) {
            let section = cx_settings.store.signals.settings_section.get_untracked();
            cx_settings.dispatch(UiIntent::OpenSettings(section));
        }
    });

    let cx_palette = cx.clone();
    on_key_with("mod+k", opts, move |_| {
        let guard = cx_palette.store.overlays.borrow().to_shortcut_guard();
        let mods = nsh_core::keymap::Modifiers {
            ctrl: true,
            ..Default::default()
        };
        if matches!(
            decide_global_shell_shortcut("k", &mods, guard),
            GlobalShortcutDecision::Trigger(GlobalShellShortcut::ToggleCommandPalette)
        ) {
            if guard.palette_open {
                cx_palette.dispatch(UiIntent::ClosePalette);
            } else {
                cx_palette.dispatch(UiIntent::OpenPalette {
                    initial_query: None,
                });
            }
        }
    });

    let cx_new = cx.clone();
    on_key_with("mod+n", opts, move |_| {
        let guard = cx_new.store.overlays.borrow().to_shortcut_guard();
        let mods = nsh_core::keymap::Modifiers {
            ctrl: true,
            ..Default::default()
        };
        if matches!(
            decide_global_shell_shortcut("n", &mods, guard),
            GlobalShortcutDecision::Trigger(GlobalShellShortcut::NewThread)
        ) {
            cx_new.dispatch(UiIntent::NewThread {
                workspace_id: None,
                harness: None,
            });
        }
    });

    let cx_esc = cx;
    on_key_with("escape", opts, move |_| {
        let drawer_open = cx_esc.store.signals.right_panel_open.get_untracked()
            && cx_esc.store.signals.viewport_width.get_untracked() < DOCK_MIN_WIDTH;
        let toast_visible = cx_esc.store.toast.borrow().is_visible();
        let esc_state = cx_esc
            .store
            .overlays
            .borrow()
            .to_esc_stack_state(drawer_open, toast_visible);
        match decide_main_window_esc_from_state(esc_state) {
            MainWindowEscAction::CloseCommandPalette => cx_esc.dispatch(UiIntent::ClosePalette),
            MainWindowEscAction::CloseResponsiveDrawer => {
                cx_esc.dispatch(UiIntent::CloseRightPanel)
            }
            MainWindowEscAction::DismissToast => cx_esc.dispatch(UiIntent::DismissToast),
            _ => {}
        }
    });
}
