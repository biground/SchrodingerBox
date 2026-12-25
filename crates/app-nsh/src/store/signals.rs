//! Fine-grained per-domain reactive signals and single-batch dirty publication (`WO-200 §6.4`).
//!
//! Strictly avoids placing the entire `WorkbenchStore` inside one Signal updated per token.

use nsh_core::prelude::*;
use workbench_core::layout::{
    MAIN_CONTENT_DEFAULT_WIDTH, RIGHT_PANEL_DEFAULT_WIDTH, SIDEBAR_WIDE_WIDTH,
};
use workbench_core::theme::ThemeMode;

use crate::contracts::{
    RevealAnnotationRequest, RightPanelRoute, SessionSubTab, ToastActionIntent,
};
use crate::shell::shortcuts::ShellFocusRegion;
use crate::window::{SettingsSection, render_pipeline_label};

use super::rows::{Origin, RowKey};

/// Active thread identity tracked as a small comparable signal value.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ActiveThreadSignal {
    pub local_thread_id: Option<String>,
    pub remote_host_id: Option<String>,
    pub remote_thread_id: Option<String>,
}

impl ActiveThreadSignal {
    pub fn local(thread_id: impl Into<String>) -> Self {
        Self {
            local_thread_id: Some(thread_id.into()),
            remote_host_id: None,
            remote_thread_id: None,
        }
    }

    pub fn remote(host_id: impl Into<String>, thread_id: impl Into<String>) -> Self {
        Self {
            local_thread_id: None,
            remote_host_id: Some(host_id.into()),
            remote_thread_id: Some(thread_id.into()),
        }
    }

    pub fn is_empty_state(&self) -> bool {
        self.local_thread_id.is_none() && self.remote_thread_id.is_none()
    }
}

/// Fine-grained reactive signals partitioned by domain invalidation boundaries.
#[derive(Clone, Copy)]
pub struct DomainSignals {
    /// Coarse lifecycle / bootstrap revision (connection status, initial load).
    pub app_rev: Signal<u64>,
    /// Controls whether the primary `workbench` window is open (`P1-1`, tray reopenable).
    pub workbench_open: Signal<bool>,
    /// Whether the main workbench window is currently focused/active (`F6` / topbar chrome).
    pub workbench_window_active: Signal<bool>,
    /// Whether the main workbench window is currently maximized (`F7` / topbar chrome).
    pub workbench_window_maximized: Signal<bool>,
    /// Reactive flag mirrored with `UiStore::shutdown_closing` sealing new business commands (`R2-01`).
    pub shutdown_closing: Signal<bool>,
    /// Set to `true` ONLY after graceful exit finishes draft ack wait (or records explicit failure)
    /// so the App root tray effect calls `set_tray(None)` in the exact `R2-01` shutdown order.
    pub tray_withdrawn_for_shutdown: Signal<bool>,
    /// Controls the full-window unclipped narrow-screen (`640–759 DIP`) sidebar overlay (`Prep-C`).
    pub narrow_sidebar_drawer_open: Signal<bool>,
    /// Whether Settings -> Monitor live telemetry polling currently owns memory sampling (`F6`).
    pub monitor_live_enabled: Signal<bool>,
    /// Active light/dark theme polarity.
    pub theme_mode: Signal<ThemeMode>,
    /// Controls whether the independent secondary `settings` window is open.
    pub settings_open: Signal<bool>,
    /// Currently selected section inside the Settings window.
    pub settings_section: Signal<SettingsSection>,
    /// User preference for left sidebar collapse (rail vs tree).
    pub sidebar_collapsed: Signal<bool>,
    /// Effective left sidebar width in DIP.
    pub sidebar_width: Signal<f32>,
    /// Whether the right inspector panel is open.
    pub right_panel_open: Signal<bool>,
    /// Effective right panel width in DIP.
    pub right_panel_width: Signal<f32>,
    /// Active route inside the 4-tab right panel.
    pub right_panel_route: Signal<RightPanelRoute>,
    /// Effective centered main conversation column width in DIP.
    pub main_content_width: Signal<f32>,
    /// Currently displayed local/remote thread identity.
    pub active_thread: Signal<ActiveThreadSignal>,
    /// Top session tabs revision.
    pub session_tabs_rev: Signal<u64>,
    /// Left sidebar projection revision (does not bump on streaming text deltas).
    pub sidebar_rev: Signal<u64>,
    /// Composer dock / draft / model / queue revision.
    pub composer_rev: Signal<u64>,
    /// Draft persistence acknowledgement revision bumped on `CoreEvent::DraftSaved` (`F2`).
    pub draft_save_ack_rev: Signal<u64>,
    /// Right workspace/files/review/context revision.
    pub workspace_rev: Signal<u64>,
    /// Cross-host peers / relay / MCP bridge revision.
    pub peers_rev: Signal<u64>,
    /// Usage / quota / Codex rate limits revision.
    pub usage_rev: Signal<u64>,
    /// Memory / process reclaim monitor revision (bumped only when display digest changes, `F6`).
    pub monitor_rev: Signal<u64>,
    /// Topbar update availability pill label (`None` when hidden).
    pub update_pill_label: Signal<Option<String>>,
    /// Global overlays / modals / palette revision.
    pub overlay_rev: Signal<u64>,
    /// Floating single-slot Toast revision.
    pub toast_rev: Signal<u64>,
    /// Typed action attached to the active Toast pill (`P2`).
    pub toast_action: Signal<Option<ToastActionIntent>>,
    /// Revision bumped whenever `exhausted_backpressure` changes (`F3`).
    pub exhausted_commands_rev: Signal<u64>,
    /// Visible recovery / startup error banner message (`None` when healthy, `F4`).
    pub recovery_error: Signal<Option<String>>,
    /// Static/runtime rendering pipeline diagnostic label (`render_pipeline_label()`).
    pub pipeline_label: Signal<SharedString>,
    /// Topbar compact memory monitor summary label (updated only on visible change).
    pub memory_summary_label: Signal<Option<String>>,
    /// Active main window viewport width in DIP.
    pub viewport_width: Signal<f32>,
    /// Active main window viewport height in DIP.
    pub viewport_height: Signal<f32>,
    /// Whether the main window is currently hidden to system tray.
    pub main_window_hidden: Signal<bool>,
    /// Whether close-to-tray background host mode is enabled.
    pub background_host_mode: Signal<bool>,
    /// Prompt anchor rail revision (only updated on message/turn boundaries).
    pub prompt_rail_rev: Signal<u64>,
    /// Active target identity revision (bumped on every `active_thread_changed`, `P1-05`).
    pub active_target_rev: Signal<u64>,
    /// `/btw` side-explain & scratchpad auxiliary structural revision.
    pub aux_rev: Signal<u64>,
    /// Fine-grained `/btw` streaming delta revision (decoupled from `aux_rev`, `P1-15`).
    pub btw_stream_rev: Signal<u64>,
    /// Settings window non-streaming domain revision.
    pub settings_rev: Signal<u64>,
    /// Pending annotation reveal request preserved for `210` (`P1-8`).
    pub pending_reveal_annotation: Signal<Option<RevealAnnotationRequest>>,
    /// Current keyboard landmark tracked by `F6` / `Shift+F6`.
    pub active_focus_region: Signal<Option<ShellFocusRegion>>,
    /// Revision bumped whenever Stage 2 transient payloads update (`P1-8`).
    pub transient_rev: Signal<u64>,
    /// Revision bumped when a non-resident thread flush flags a needed page reload (`P1-3`).
    pub needs_page_reload_rev: Signal<u64>,
}

impl DomainSignals {
    /// Creates all domain signals under the current NSH owner.
    pub fn new(
        theme_mode: ThemeMode,
        initial_width: f32,
        initial_height: f32,
        sidebar_collapsed: bool,
        right_panel_open: bool,
        background_host_mode: bool,
    ) -> Self {
        Self {
            app_rev: signal(0),
            workbench_open: signal(true),
            workbench_window_active: signal(true),
            workbench_window_maximized: signal(false),
            shutdown_closing: signal(false),
            tray_withdrawn_for_shutdown: signal(false),
            narrow_sidebar_drawer_open: signal(false),
            monitor_live_enabled: signal(false),
            theme_mode: signal(theme_mode),
            settings_open: signal(false),
            settings_section: signal(SettingsSection::Appearance),
            sidebar_collapsed: signal(sidebar_collapsed),
            sidebar_width: signal(SIDEBAR_WIDE_WIDTH),
            right_panel_open: signal(right_panel_open),
            right_panel_width: signal(RIGHT_PANEL_DEFAULT_WIDTH),
            right_panel_route: signal(RightPanelRoute::Session(SessionSubTab::Context)),
            main_content_width: signal(MAIN_CONTENT_DEFAULT_WIDTH),
            active_thread: signal(ActiveThreadSignal::default()),
            session_tabs_rev: signal(0),
            sidebar_rev: signal(0),
            composer_rev: signal(0),
            draft_save_ack_rev: signal(0),
            workspace_rev: signal(0),
            peers_rev: signal(0),
            usage_rev: signal(0),
            monitor_rev: signal(0),
            update_pill_label: signal(None),
            overlay_rev: signal(0),
            toast_rev: signal(0),
            toast_action: signal(None),
            exhausted_commands_rev: signal(0),
            recovery_error: signal(None),
            pipeline_label: signal(SharedString::from(render_pipeline_label())),
            memory_summary_label: signal(None),
            viewport_width: signal(initial_width),
            viewport_height: signal(initial_height),
            main_window_hidden: signal(false),
            background_host_mode: signal(background_host_mode),
            prompt_rail_rev: signal(0),
            active_target_rev: signal(0),
            aux_rev: signal(0),
            btw_stream_rev: signal(0),
            settings_rev: signal(0),
            pending_reveal_annotation: signal(None),
            active_focus_region: signal(None),
            transient_rev: signal(0),
            needs_page_reload_rev: signal(0),
        }
    }

    /// Publishes all accumulated [`DirtyFlags`] inside a single NSH [`batch`] notification.
    pub fn publish_dirty(&self, dirty: &DirtyFlags) {
        if dirty.is_empty() {
            return;
        }
        batch(|| {
            if dirty.app {
                bump(self.app_rev);
            }
            if dirty.sidebar {
                bump(self.sidebar_rev);
            }
            if dirty.session_tabs {
                bump(self.session_tabs_rev);
            }
            if dirty.composer {
                bump(self.composer_rev);
            }
            if dirty.draft_save_ack {
                bump(self.draft_save_ack_rev);
            }
            if dirty.workspace {
                bump(self.workspace_rev);
            }
            if dirty.peers {
                bump(self.peers_rev);
            }
            if dirty.usage {
                bump(self.usage_rev);
            }
            if dirty.monitor {
                bump(self.monitor_rev);
            }
            if dirty.overlay {
                bump(self.overlay_rev);
            }
            if dirty.toast {
                bump(self.toast_rev);
            }
            if dirty.exhausted_commands {
                bump(self.exhausted_commands_rev);
            }
            if dirty.prompt_rail {
                bump(self.prompt_rail_rev);
            }
            if dirty.active_thread_changed {
                bump(self.active_target_rev);
            }
            if dirty.aux {
                bump(self.aux_rev);
            }
            if dirty.btw_stream {
                bump(self.btw_stream_rev);
            }
            if dirty.settings {
                bump(self.settings_rev);
            }
            if dirty.transient {
                bump(self.transient_rev);
            }
            if dirty.needs_page_reload {
                bump(self.needs_page_reload_rev);
            }
        });
    }
}

fn bump(sig: Signal<u64>) {
    let next = sig.get_untracked().saturating_add(1);
    sig.set(next);
}

/// Accumulated dirty domains collected during one reduction pass before batch publication.
#[derive(Debug, Default, Clone)]
pub struct DirtyFlags {
    pub app: bool,
    pub sidebar: bool,
    pub session_tabs: bool,
    pub composer: bool,
    pub draft_save_ack: bool,
    pub workspace: bool,
    pub peers: bool,
    pub usage: bool,
    pub monitor: bool,
    pub overlay: bool,
    pub toast: bool,
    pub exhausted_commands: bool,
    pub prompt_rail: bool,
    pub aux: bool,
    pub btw_stream: bool,
    pub settings: bool,
    pub transient: bool,
    pub needs_page_reload: bool,
    pub active_thread_changed: bool,
    /// When true, `commit_dirty` sweeps non-resident thread `RowSlot`s after eviction (`F5`).
    pub evict_non_resident_rows: bool,
    /// Specific rows whose text content updated (only bumps that row's mounted `content_rev`).
    pub row_content_bumps: Vec<RowKey>,
    /// Specific rows whose metadata/status changed (only bumps that row's mounted `meta_rev`).
    pub row_meta_bumps: Vec<RowKey>,
    /// Threads whose ordered row key list changed (append/prepend/truncate/replace).
    pub thread_list_rebuilds: Vec<(Origin, String)>,
    /// Threads whose already-mounted rows need in-place refresh after same-key page replacement (`F5`).
    pub refresh_mounted_threads: Vec<(Origin, String)>,
    /// Archived or closed threads whose `RowSlot` owners must be disposed (`P2`).
    pub disposed_threads: Vec<(Origin, String)>,
}

impl DirtyFlags {
    pub fn is_empty(&self) -> bool {
        !(self.app
            || self.sidebar
            || self.session_tabs
            || self.composer
            || self.draft_save_ack
            || self.workspace
            || self.peers
            || self.usage
            || self.monitor
            || self.overlay
            || self.toast
            || self.exhausted_commands
            || self.prompt_rail
            || self.aux
            || self.btw_stream
            || self.settings
            || self.transient
            || self.needs_page_reload
            || self.active_thread_changed
            || self.evict_non_resident_rows
            || !self.row_content_bumps.is_empty()
            || !self.row_meta_bumps.is_empty()
            || !self.thread_list_rebuilds.is_empty()
            || !self.refresh_mounted_threads.is_empty()
            || !self.disposed_threads.is_empty())
    }

    pub fn mark_row_content(&mut self, key: RowKey) {
        if !self.row_content_bumps.contains(&key) {
            self.row_content_bumps.push(key);
        }
    }

    pub fn mark_row_meta(&mut self, key: RowKey) {
        if !self.row_meta_bumps.contains(&key) {
            self.row_meta_bumps.push(key);
        }
    }

    pub fn mark_thread_list_rebuild(&mut self, origin: Origin, thread: String) {
        let target = (origin, thread);
        if !self.thread_list_rebuilds.contains(&target) {
            self.thread_list_rebuilds.push(target);
        }
    }

    pub fn mark_refresh_mounted_thread(&mut self, origin: Origin, thread: String) {
        let target = (origin, thread);
        if !self.refresh_mounted_threads.contains(&target) {
            self.refresh_mounted_threads.push(target);
        }
    }

    pub fn mark_dispose_thread(&mut self, origin: Origin, thread: String) {
        let target = (origin, thread);
        if !self.disposed_threads.contains(&target) {
            self.disposed_threads.push(target);
        }
    }
}
