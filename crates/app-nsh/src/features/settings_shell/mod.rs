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

use std::rc::Rc;

use nsh_core::element::try_os;
use nsh_core::prelude::*;
use workbench_core::command::CoreEvent;

use crate::contracts::FeatureCtx;
use crate::store::UiStore;
use crate::theme::ToastTone;

use state::{SettingsConfirmModal, ensure_settings_state};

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
                    if matches!(
                        operation.as_str(),
                        "UpsertSlashTemplate"
                            | "DeleteSlashTemplate"
                            | "OpenWorkspace"
                            | "RemoveWorkspaceMigrateToUncategorized"
                            | "SetProjectWorktreePolicy"
                            | "UnarchiveThread"
                            | "PurgeAllArchivedThreads"
                            | "UpdateLongSessionPolicy"
                    ) {
                        st_obs.set_feedback(true, message.clone());
                        st_obs.show_toast(ToastTone::Error, message.clone());
                    }
                }
                _ => {}
            }
        });
    }

    // Startup silent update check (guarded strictly against unit tests & automation runs).
    let auto_check = cx.store.preferences.get_untracked().auto_check_updates;
    let polling_disabled = *cx.store.automation_disable_polling.borrow();
    if auto_check && !polling_disabled && try_os().is_some() {
        let st_upd = Rc::clone(&state);
        let ui_upd = Rc::clone(&cx.store);
        st_upd.updater.trigger_check(st_upd.clone(), ui_upd, true);
    }
}

/// Mounts the independent Settings window body (`WindowScope::Settings`).
pub fn mount(cx: FeatureCtx) -> AnyElement {
    shell::mount_settings_shell(cx)
}
