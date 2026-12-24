//! Centralized fine-grained NSH Signal Store (`WO-200 §6.4`).
//!
//! Shared across both visible windows (`workbench` and `settings`) via `provide_context(Rc<UiStore>)`.
//! Only `bridge::reducer` and `bridge::dispatch` write to `model`; views read fine-grained
//! signals, per-row [`RowSlot`] revisions, and read-only [`selectors`].

pub mod rows;
pub mod selectors;
pub mod signals;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Arc;

use nsh_core::prelude::*;
use workbench_core::command::{CoreHandle, UiCommand};
use workbench_core::layout::{LayoutState, WindowChromeMode};
use workbench_core::model::{CodexRateLimitsSnapshot, WorkbenchStore};
use workbench_core::theme::ThemeMode;
use workbench_core::watch::WatchdogAlertEntry;

use crate::bridge::recovery::PumpMetrics;
use crate::shell::esc_stack::{BlockingModalState, EscStackState};
use crate::shell::session_tabs::SessionTabsState;
use crate::shell::shortcuts::ShellShortcutGuard;
use crate::theme::{FocusRingRegistry, ToastController, UiPreferences};
use crate::window::SettingsOpenCoordinator;

pub use rows::{Origin, RowKey, RowSlot, RowStore};
pub use selectors::{
    ComposerAgyModeSnapshot, ComposerLongSessionSnapshot, ComposerUsageMetricsSnapshot,
    RightPanelBadgeSnapshot, SidebarSummarySnapshot, TopbarSummarySnapshot,
    select_composer_agy_mode, select_composer_long_session, select_composer_usage_metrics,
    select_right_panel_badges, select_sidebar_summary, select_topbar_summary,
};
pub use signals::{ActiveThreadSignal, DirtyFlags, DomainSignals};

/// Transient `/btw` side-explain stream tracked independently from main transcript prose.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BtwStreamState {
    pub request_id: String,
    pub thread_id: String,
    pub content: String,
    pub finished: bool,
    pub ok: bool,
    pub error: Option<String>,
}

/// Overlay / modal / menu visibility flags consolidated in one place so `ShellShortcutGuard`,
/// 18-layer `EscStackState`, and 11-layer `BlockingModalState` stay strictly consistent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OverlayFlags {
    pub is_composing: bool,
    pub palette_open: bool,
    pub palette_initial_query: Option<String>,
    pub mention_menu_open: bool,
    pub slash_menu_open: bool,
    pub header_more_menu_open: bool,
    pub workspace_quick_menu_open: bool,
    pub new_thread_menu_open: bool,
    pub add_workspace_menu_open: bool,
    pub workspace_context_menu_open: bool,
    pub thread_context_menu_open: bool,
    pub composer_menu_open: bool,
    pub dangerous_confirm_open: bool,
    pub slash_template_modal_open: bool,
    pub peer_manager_open: bool,
    pub annotation_popover_open: bool,
    pub rename_modal_open: bool,
    pub archive_confirm_open: bool,
    pub runtime_monitor_open: bool,
    pub import_sessions_open: bool,
    pub editing_user_message: bool,
    pub diff_editor_open: bool,
    pub scratchpad_conflict_open: bool,
    pub lightbox_open: bool,
    pub composer_focused: bool,
    pub has_clearable_selection: bool,
}

impl OverlayFlags {
    pub fn to_shortcut_guard(&self) -> ShellShortcutGuard {
        ShellShortcutGuard {
            is_composing: self.is_composing,
            slash_template_modal_open: self.slash_template_modal_open,
            peer_manager_open: self.peer_manager_open,
            dangerous_confirm_open: self.dangerous_confirm_open,
            palette_open: self.palette_open,
            annotation_popover_open: self.annotation_popover_open,
            rename_modal_open: self.rename_modal_open,
            archive_confirm_open: self.archive_confirm_open,
            runtime_monitor_open: self.runtime_monitor_open,
            import_sessions_open: self.import_sessions_open,
            editing_user_message: self.editing_user_message,
            diff_editor_open: self.diff_editor_open,
        }
    }

    pub fn to_blocking_modal_state(&self) -> BlockingModalState {
        BlockingModalState {
            palette_open: self.palette_open,
            runtime_monitor_open: self.runtime_monitor_open,
            import_sessions_open: self.import_sessions_open,
            peer_manager_open: self.peer_manager_open,
            slash_template_modal_open: self.slash_template_modal_open,
            rename_modal_open: self.rename_modal_open,
            archive_confirm_open: self.archive_confirm_open,
            dangerous_confirm_open: self.dangerous_confirm_open,
            scratchpad_conflict_open: self.scratchpad_conflict_open,
            annotation_popover_open: self.annotation_popover_open,
            lightbox_open: self.lightbox_open,
        }
    }

    pub fn to_esc_stack_state(&self, drawer_open: bool, toast_visible: bool) -> EscStackState {
        EscStackState {
            is_composing: self.is_composing,
            palette_open: self.palette_open,
            mention_menu_open: self.mention_menu_open,
            slash_menu_open: self.slash_menu_open,
            header_more_menu_open: self.header_more_menu_open,
            workspace_quick_menu_open: self.workspace_quick_menu_open,
            new_thread_menu_open: self.new_thread_menu_open,
            add_workspace_menu_open: self.add_workspace_menu_open,
            workspace_context_menu_open: self.workspace_context_menu_open,
            thread_context_menu_open: self.thread_context_menu_open,
            composer_menu_open: self.composer_menu_open,
            dangerous_confirm_open: self.dangerous_confirm_open,
            slash_template_modal_open: self.slash_template_modal_open,
            peer_manager_open: self.peer_manager_open,
            annotation_popover_open: self.annotation_popover_open,
            drawer_open,
            toast_visible,
            has_clearable_selection: self.has_clearable_selection,
        }
    }
}

/// Root NSH reactive store shared across `workbench` and `settings` windows.
pub struct UiStore {
    pub model: RefCell<WorkbenchStore>,
    pub signals: DomainSignals,
    pub rows: RefCell<RowStore>,
    pub core: Option<Arc<CoreHandle>>,
    pub preferences: Signal<UiPreferences>,
    pub toast: RefCell<ToastController>,
    pub focus_rings: RefCell<FocusRingRegistry>,
    pub metrics: RefCell<PumpMetrics>,
    pub layout: RefCell<LayoutState>,
    pub chrome_mode: WindowChromeMode,
    pub overlays: RefCell<OverlayFlags>,
    pub session_tabs: RefCell<SessionTabsState>,
    pub settings_coordinator: RefCell<SettingsOpenCoordinator>,
    pub pending_backpressure: RefCell<Vec<UiCommand>>,
    pub codex_rate_limits: RefCell<Option<CodexRateLimitsSnapshot>>,
    pub watchdog_alerts: RefCell<Vec<WatchdogAlertEntry>>,
    pub btw_streams: RefCell<BTreeMap<String, BtwStreamState>>,
    pub explicit_exit_requested: RefCell<bool>,
    pub lifecycle_mode_explicit: RefCell<bool>,
    pub initial_state_loaded: RefCell<bool>,
    pub cold_start_auto_open_checked: RefCell<bool>,
}

impl UiStore {
    /// Constructs a new [`UiStore`] under the current NSH reactive owner.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        model: WorkbenchStore,
        core: Option<Arc<CoreHandle>>,
        preferences: UiPreferences,
        theme_mode: ThemeMode,
        chrome_mode: WindowChromeMode,
        initial_width: f32,
        initial_height: f32,
        sidebar_collapsed: bool,
        right_panel_override: Option<bool>,
        background_host_mode: bool,
        lifecycle_mode_explicit: bool,
    ) -> Self {
        let app_owner = Owner::current();
        let mut layout = LayoutState::new(chrome_mode);
        layout.sidebar_user_open = !sidebar_collapsed;
        if let Some(w) = preferences.sidebar_width {
            layout.sidebar_desired_width = Some(w as f32);
        }
        if let Some(w) = preferences.main_content_width {
            layout.main_content_desired_width = Some(w as f32);
        }
        if let Some(open) = right_panel_override {
            layout.right_panel_user_open = Some(open);
        }
        let right_open = layout.right_panel_user_open.unwrap_or(false);

        let active_thread = if let Some(remote) = model.active_remote_thread.as_ref() {
            ActiveThreadSignal::remote(remote.host_id.clone(), remote.summary.thread_id.clone())
        } else if let Some(tid) = model.active_thread_id.as_ref() {
            ActiveThreadSignal::local(tid.clone())
        } else {
            ActiveThreadSignal::default()
        };

        let signals = DomainSignals::new(
            theme_mode,
            initial_width,
            initial_height,
            sidebar_collapsed,
            right_open,
            background_host_mode,
        );
        signals.active_thread.set(active_thread);

        let mut rows = RowStore::new(app_owner);
        if let Some(active) = model.active_thread() {
            let keys: Vec<RowKey> = active
                .transcript
                .iter()
                .map(|item| RowKey::local(active.id.clone(), item.id().to_string()))
                .collect();
            rows.sync_thread_keys(Origin::Local, active.id.clone(), keys);
        }

        let mut session_tabs = SessionTabsState::default();
        session_tabs.sync_from_preferences(&preferences);

        Self {
            model: RefCell::new(model),
            signals,
            rows: RefCell::new(rows),
            core,
            preferences: signal(preferences),
            toast: RefCell::new(ToastController::default()),
            focus_rings: RefCell::new(FocusRingRegistry::new()),
            metrics: RefCell::new(PumpMetrics::default()),
            layout: RefCell::new(layout),
            chrome_mode,
            overlays: RefCell::new(OverlayFlags::default()),
            session_tabs: RefCell::new(session_tabs),
            settings_coordinator: RefCell::new(SettingsOpenCoordinator::default()),
            pending_backpressure: RefCell::new(Vec::new()),
            codex_rate_limits: RefCell::new(None),
            watchdog_alerts: RefCell::new(Vec::new()),
            btw_streams: RefCell::new(BTreeMap::new()),
            explicit_exit_requested: RefCell::new(false),
            lifecycle_mode_explicit: RefCell::new(lifecycle_mode_explicit),
            initial_state_loaded: RefCell::new(false),
            cold_start_auto_open_checked: RefCell::new(false),
        }
    }

    /// Synchronizes `signals.active_thread` from `model` after reduction.
    pub fn sync_active_thread_signal(&self) {
        let next = {
            let model = self.model.borrow();
            if let Some(remote) = model.active_remote_thread.as_ref() {
                ActiveThreadSignal::remote(remote.host_id.clone(), remote.summary.thread_id.clone())
            } else if let Some(tid) = model.active_thread_id.as_ref() {
                ActiveThreadSignal::local(tid.clone())
            } else {
                ActiveThreadSignal::default()
            }
        };
        self.signals.active_thread.set(next);
    }

    /// Publishes row-level and domain-level dirty updates inside a single reactive `batch`.
    pub fn commit_dirty(&self, dirty: &DirtyFlags) {
        if dirty.is_empty() {
            return;
        }
        // Snapshot row keys for any rebuilt thread before entering reactive batch.
        let rebuilt: Vec<(Origin, String, Vec<RowKey>)> = if dirty.thread_list_rebuilds.is_empty() {
            Vec::new()
        } else {
            let model = self.model.borrow();
            dirty
                .thread_list_rebuilds
                .iter()
                .map(|(origin, thread_id)| {
                    let keys = match origin {
                        Origin::Local => model
                            .threads
                            .iter()
                            .find(|t| t.id == *thread_id)
                            .map(|t| {
                                t.transcript
                                    .iter()
                                    .map(|item| {
                                        RowKey::local(thread_id.clone(), item.id().to_string())
                                    })
                                    .collect()
                            })
                            .unwrap_or_default(),
                        Origin::Remote { host } => model
                            .active_remote_thread
                            .as_ref()
                            .filter(|v| v.host_id == *host && v.summary.thread_id == *thread_id)
                            .map(|v| {
                                v.thread
                                    .transcript
                                    .iter()
                                    .map(|item| {
                                        RowKey::remote(
                                            host.clone(),
                                            thread_id.clone(),
                                            item.id().to_string(),
                                        )
                                    })
                                    .collect()
                            })
                            .unwrap_or_default(),
                    };
                    (origin.clone(), thread_id.clone(), keys)
                })
                .collect()
        };

        let active_next = if dirty.active_thread_changed {
            let model = self.model.borrow();
            Some(if let Some(remote) = model.active_remote_thread.as_ref() {
                ActiveThreadSignal::remote(remote.host_id.clone(), remote.summary.thread_id.clone())
            } else if let Some(tid) = model.active_thread_id.as_ref() {
                ActiveThreadSignal::local(tid.clone())
            } else {
                ActiveThreadSignal::default()
            })
        } else {
            None
        };

        batch(|| {
            {
                let mut rows = self.rows.borrow_mut();
                for (origin, thread_id, keys) in rebuilt {
                    rows.sync_thread_keys(origin, thread_id, keys);
                }
                for key in &dirty.row_content_bumps {
                    let _ = rows.bump_content(key.clone());
                }
                for key in &dirty.row_meta_bumps {
                    let _ = rows.bump_meta(key.clone());
                }
            }
            if let Some(next) = active_next {
                self.signals.active_thread.set(next);
            }
            self.signals.publish_dirty(dirty);
        });
    }

    /// Releases all dynamic per-row owners on application root teardown.
    pub fn dispose_dynamic_rows(&self) {
        self.rows.borrow_mut().dispose_all();
    }
}
