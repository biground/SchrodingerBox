//! Stage 2 — Independent Settings Window Shell & 5 Core Pages (`WO-214`).
//!
//! Exclusive writable subtree for WO-214: `crates/app-nsh/src/features/settings_shell/**`.
//! Owns 3-group / 8-section navigation, Appearance, Engines, Background, Workspaces, Archived,
//! automatic update state machine (`SB_APP_VERSION`), and delegates Peers / Usage / Monitor
//! strictly to `cx.ports.settings_extra`.

pub mod appearance;
pub mod archived;
pub mod background;
pub mod engines;
pub mod shell;
pub mod state;
pub mod updater;
pub mod workspaces;

#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use nsh_core::element::try_os;
use nsh_core::prelude::*;
use workbench_core::command::CoreEvent;

use crate::contracts::FeatureCtx;
use crate::store::UiStore;
use crate::theme::ToastTone;

use state::{SettingsConfirmModal, ensure_settings_state};

/// Delay before the startup silent update check fires (parity with `crates/app/src/main.rs`).
pub const STARTUP_UPDATE_CHECK_DELAY: Duration = Duration::from_secs(5);

/// Operations whose `CoreEvent::Error` failures surface directly in the Settings feedback banner & Toast.
pub fn is_settings_error_operation(operation: &str) -> bool {
    matches!(
        operation,
        "UpsertSlashTemplate"
            | "DeleteSlashTemplate"
            | "OpenWorkspace"
            | "RemoveWorkspaceMigrateToUncategorized"
            | "SetProjectWorktreePolicy"
            | "SetSharedWorkspaceEnabled"
            | "UnarchiveThread"
            | "ListArchivedThreads"
            | "PurgeAllArchivedThreads"
            | "UpdateLongSessionPolicy"
            | "RefreshModels"
            | "SetHarnessDefaults"
            | "SyncAllHarnessDefaults"
            | "SetWatchdogConfig"
            | "SetBackgroundHostMode"
    )
}

/// One-time root installation hook for WO-214.
///
/// - Registers `settings_close_interceptors` so `Esc` / `mod+w` dismiss Settings sub-overlays,
///   handle dirty unsaved forms, and clear Settings-scoped Toasts before allowing window close.
/// - Registers a read-only `CoreEvent` observer keeping slash templates (`SlashTemplatesUpdated`)
///   and archived/workspace confirmation modals synchronized without mutating `UiStore::model`.
/// - Schedules an optional silent startup update check when `auto_check_updates` is enabled in
///   live desktop runs (never during headless/unit tests or automation replay).
pub fn install(cx: &FeatureCtx) {
    let state = ensure_settings_state(&cx.store);

    // Register Settings window Esc / mod+w close interceptor (`F6` / `R2 §四`).
    {
        let st_close = Rc::clone(&state);
        cx.register_settings_close_interceptor(
            "settings_shell",
            move |ui: &UiStore, is_escape: bool| st_close.intercept_close(ui, is_escape),
        );
    }

    // Observe relevant CoreEvents without touching `bridge/reducer.rs` or `UiStore::model`.
    {
        let st_obs = Rc::clone(&state);
        cx.register_event_observer("settings_shell", move |ui: &UiStore, event: &CoreEvent| {
            match event {
                CoreEvent::SlashTemplatesUpdated { templates } => {
                    st_obs.sync_from_slash_templates_updated(templates);
                }
                CoreEvent::ArchivedThreadsPurged { .. } => {
                    if matches!(
                        st_obs.confirm_modal.borrow().as_ref(),
                        Some(SettingsConfirmModal::PurgeAllArchived { .. })
                    ) {
                        st_obs.set_confirm_modal(None);
                    }
                    st_obs.bump();
                }
                CoreEvent::WorkspaceOpened { .. } | CoreEvent::WorkspaceRemoved { .. } => {
                    let prefs = ui.preferences.get_untracked();
                    st_obs.refresh_engine_probes(&prefs);
                    st_obs.bump();
                }
                CoreEvent::Error { operation, message } => {
                    if is_settings_error_operation(operation.as_str()) {
                        st_obs.set_feedback(true, message.clone());
                        st_obs.show_toast(ToastTone::Error, message.clone());
                    }
                }
                _ => {}
            }
        });
    }

    // Synchronize Settings window open/close lifecycle edges (`DECISION-MEMO §6.4` / `P1-2`):
    // re-derive drafts from authoritative `UiPreferences` on `false -> true` and clear ephemeral
    // overlays/IME flags on `true -> false`, without mutating signals synchronously in `install`.
    {
        let st_open = Rc::clone(&state);
        let ui_open = Rc::clone(&cx.store);
        let prev_open = RefCell::new(ui_open.signals.settings_open.get_untracked());
        effect(move || {
            let is_open = ui_open.signals.settings_open.get();
            let was_open = std::mem::replace(&mut *prev_open.borrow_mut(), is_open);
            if is_open && !was_open {
                st_open.reset_for_window_open(&ui_open);
            } else if !is_open && was_open {
                st_open.reset_ephemeral_on_close();
            }
        });
    }

    // Startup silent update check after 5s delay without mutating signals synchronously in `install`
    // (re-checks `auto_check_updates` and `shutdown_closing` after the delay; `P2-2`).
    let polling_disabled = *cx.store.automation_disable_polling.borrow();
    if !polling_disabled && try_os().is_some() {
        let st_weak = Rc::downgrade(&state);
        let ui_weak = Rc::downgrade(&cx.store);
        spawn(async move {
            timer(STARTUP_UPDATE_CHECK_DELAY).await;
            let (Some(st_upd), Some(ui_upd)) = (st_weak.upgrade(), ui_weak.upgrade()) else {
                return;
            };
            if *ui_upd.shutdown_closing.borrow() {
                return;
            }
            if ui_upd.preferences.get_untracked().auto_check_updates {
                st_upd
                    .updater
                    .trigger_check(Rc::clone(&st_upd), ui_upd, true);
            }
        });
    }
}

/// Mounts the independent Settings window body (`WindowScope::Settings`).
pub fn mount(cx: FeatureCtx) -> AnyElement {
    shell::mount_settings_shell(cx)
}
