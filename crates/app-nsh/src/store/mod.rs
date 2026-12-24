//! Centralized fine-grained NSH Signal Store (`WO-200 §6.4`, `F1`–`F7`).
//!
//! Shared across both visible windows (`workbench` and `settings`) via `provide_context(Rc<UiStore>)`.
//! Only `bridge::reducer` and `bridge::dispatch` write to `model`; views read fine-grained
//! signals, per-row [`RowSlot`] revisions, [`TransientPayloads`], and read-only [`selectors`].

pub mod rows;
pub mod selectors;
pub mod signals;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use nsh_core::element::desktop::WindowRef;
use nsh_core::prelude::*;
use workbench_core::command::{CoreHandle, UiCommand};
use workbench_core::delegation::DelegationRecord;
use workbench_core::layout::{LayoutState, RightPanelTab, WindowChromeMode};
use workbench_core::model::{
    CodexRateLimitsSnapshot, LocalSessionScanSummary, ThreadReferenceExcerpt, ThreadRunState,
    ThreadSearchPage, TranscriptPage, WorkbenchStore,
};
use workbench_core::peer::{IssuedPairingCode, PeerPermissionGrant, RemoteDirEntry};
use workbench_core::theme::ThemeMode;
use workbench_core::watch::WatchdogAlertEntry;

use crate::bridge::recovery::PumpMetrics;
use crate::contracts::{
    DefaultPreflightReviewPort, DraftMutationResult, EventObserverRegistry, FilesSubTab,
    FocusRegionConsumerRegistry, IntentHandlerRegistry, PageConsumer, PreflightReviewPort,
    ReviewSubTab, RightPanelRoute, SearchConsumer, SessionSubTab, SettingsCloseInterceptorRegistry,
};
use crate::shell::esc_stack::{BlockingModalState, EscStackState};
use crate::shell::session_tabs::SessionTabsState;
use crate::shell::shortcuts::ShellShortcutGuard;
use crate::theme::{FocusRingRegistry, ToastController, UiPreferences, current_ui_preferences};
use crate::window::{SettingsOpenCoordinator, TrayCommand};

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

/// Preserved payload for `CoreEvent::PermissionedPairingCodeGenerated` (`215`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionedPairingCodePayload {
    pub invite_id: String,
    pub code: String,
    pub expires_at_ms: i64,
    pub grant_digest: String,
}

/// Preserved payload for `CoreEvent::RemoteWorkspaceDirLoaded` (`211`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteWorkspaceDirSnapshot {
    pub host_id: String,
    pub shared_workspace_id: String,
    pub relative_path: String,
    pub entries: Vec<RemoteDirEntry>,
}

/// Preserved payload for `CoreEvent::RemoteWorkspaceFileLoaded` (`211`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteWorkspaceFileSnapshot {
    pub host_id: String,
    pub shared_workspace_id: String,
    pub relative_path: String,
    pub content: String,
    pub total_bytes: u64,
    pub truncated: bool,
    pub is_binary: bool,
}

/// Preserved payload for `CoreEvent::NextPromptsReady` (`208`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextPromptsSnapshot {
    pub thread_id: String,
    pub user_item_id: String,
    pub user_item_seq: i64,
    pub candidates: Vec<String>,
}

/// Preserved import summary for `CoreEvent::LocalSessionsImported` (`213`, `P2-4`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalSessionsImportSummary {
    pub imported_count: usize,
    pub skipped_duplicate_count: usize,
    pub failed_count: usize,
    pub errors: Vec<String>,
}

/// Preserved payload for `CoreEvent::RemoteDelegationsReconciled` (`206`, `P2-4`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteDelegationsReconciledSnapshot {
    pub host_id: String,
    pub updated: Vec<DelegationRecord>,
}

/// Records the pre/post state of a thread run-state transition for `208` queue auto-dequeue (`F2`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadTransitionRecord {
    pub thread_id: String,
    pub prev_running: bool,
    pub next_state: ThreadRunState,
    pub was_user_stop: bool,
}

/// Ownership metadata for the latest in-flight `SearchThreads` request (`F4`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveSearchRequest {
    pub consumer: SearchConsumer,
    pub query: String,
    pub inbox_only: bool,
    pub page: usize,
    pub generation: u64,
}

/// Ownership metadata for the latest in-flight transcript page request (`F4`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivePageRequest {
    pub consumer: PageConsumer,
    pub thread_id: String,
    pub generation: u64,
}

/// Latest user selection intent across local threads, remote threads, jump-to-seq, and explicit
/// new-thread empty state (`F4`, `P2-3`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LatestSelectionTarget {
    Thread {
        host_id: Option<String>,
        shared_workspace_id: Option<String>,
        thread_id: String,
        generation: u64,
    },
    /// User explicitly navigated to the blank new-thread composer (`UiIntent::NewThread`);
    /// late `ThreadSelected` / `ThreadTailPageLoaded` / `RemoteThreadOpened` replies must NOT
    /// steal focus back to an older session.
    NewThread { generation: u64 },
}

impl LatestSelectionTarget {
    pub fn matches_local(&self, tid: &str) -> bool {
        matches!(
            self,
            Self::Thread {
                host_id: None,
                thread_id,
                ..
            } if thread_id == tid
        )
    }

    pub fn matches_remote(&self, hid: &str, tid: &str) -> bool {
        matches!(
            self,
            Self::Thread {
                host_id: Some(host_id),
                thread_id,
                ..
            } if host_id == hid && thread_id == tid
        )
    }
}

/// Async waiter woken when `CoreEvent::DraftSaved` confirms `(draft_key, target_version)` (`F3`).
#[derive(Debug, Clone)]
pub struct DraftSaveWaiter {
    pub draft_key: String,
    pub target_version: u64,
    pub tx: flume::Sender<bool>,
}

/// Display digest used to suppress redundant `monitor_rev` / `settings_rev` bumps on identical
/// memory telemetry samples (`F6`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorDisplayDigest {
    pub tree_current_kib: Option<u64>,
    pub app_private_ws_kib: Option<u64>,
    pub summary_label: Option<String>,
    pub reclaim_running: bool,
    pub reclaim_alive_children: usize,
    pub reclaim_message: String,
}

/// All Stage 2 transient/domain event payloads preserved verbatim by `205` (`P1-8`, `F2`, `F4`)
/// so `206` / `208` / `211` / `213` / `215` never need to edit `bridge/reducer.rs`.
#[derive(Debug, Clone, Default)]
pub struct TransientPayloads {
    pub last_pairing_code: Option<IssuedPairingCode>,
    pub last_permissioned_pairing_code: Option<PermissionedPairingCodePayload>,
    pub last_cancelled_invite: Option<(String, bool)>,
    pub peer_grants: Vec<PeerPermissionGrant>,
    pub remote_workspace_dir: Option<RemoteWorkspaceDirSnapshot>,
    pub remote_workspace_file: Option<RemoteWorkspaceFileSnapshot>,
    pub thread_descendant_counts: BTreeMap<String, usize>,
    pub last_local_sessions_scan: Option<LocalSessionScanSummary>,
    pub last_local_sessions_import: Option<LocalSessionsImportSummary>,
    pub last_remote_delegations_reconciled: Option<RemoteDelegationsReconciledSnapshot>,
    pub next_prompts: Option<NextPromptsSnapshot>,
    pub prediction_tail_pending: BTreeMap<String, bool>,
    pub last_reference_excerpt: Option<ThreadReferenceExcerpt>,
    /// Isolated command-palette search results (`F4`: never pollutes `WorkbenchStore` sidebar results).
    pub palette_search_results: Option<ThreadSearchPage>,
    /// Isolated Library Inspector transcript page (`F4`: never mutates active main transcript).
    pub library_inspector_page: Option<TranscriptPage>,
    /// Last typed draft mutation outcome (`F2`).
    pub last_draft_mutation: Option<DraftMutationResult>,
    /// Visible reason when preflight review or remote parameter validation blocked a send (`F2`).
    pub last_submit_rejection: Option<String>,
    /// Latest thread run-state transition with `prev_running` & `was_user_stop` (`F2`).
    pub last_thread_transition: Option<ThreadTransitionRecord>,
    /// Explicit startup failure / initial-snapshot timeout reason (`F4`).
    pub startup_error: Option<String>,
}

/// Queued command retained after [`workbench_core::command::CommandSendError::Backpressure`].
#[derive(Debug, Clone)]
pub struct BackpressuredCommand {
    pub command: UiCommand,
    pub idempotent: bool,
    pub attempts: u8,
}

/// Overlay / modal / menu visibility flags consolidated in one place so `ShellShortcutGuard`,
/// `EscStackState`, and `BlockingModalState` stay strictly consistent (`F7`).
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
            scratchpad_conflict_open: self.scratchpad_conflict_open,
            lightbox_open: self.lightbox_open,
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
            lightbox_open: self.lightbox_open,
            scratchpad_conflict_open: self.scratchpad_conflict_open,
            import_sessions_open: self.import_sessions_open,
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

/// Type alias for the recovery target update hook invoked when the user switches threads mid-recovery.
pub type RecoveryTargetHook = Rc<dyn Fn(Option<String>, Option<(String, String, Option<String>)>)>;

/// Root NSH reactive store shared across `workbench` and `settings` windows.
pub struct UiStore {
    pub app_owner: Owner,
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
    pub initial_tab: RightPanelTab,
    pub overlays: RefCell<OverlayFlags>,
    pub session_tabs: RefCell<SessionTabsState>,
    pub settings_coordinator: RefCell<SettingsOpenCoordinator>,
    pub settings_window_ref: RefCell<Option<WindowRef>>,
    pub pending_backpressure: RefCell<Vec<BackpressuredCommand>>,
    /// Commands whose automatic retries exhausted: preserved verbatim for manual retry or cancel (`F3`).
    pub exhausted_backpressure: RefCell<Vec<BackpressuredCommand>>,
    pub codex_rate_limits: RefCell<Option<CodexRateLimitsSnapshot>>,
    pub watchdog_alerts: RefCell<Vec<WatchdogAlertEntry>>,
    pub btw_streams: RefCell<BTreeMap<String, BtwStreamState>>,
    pub transient: RefCell<TransientPayloads>,
    pub needs_page_reload: RefCell<BTreeSet<(Origin, String)>>,
    /// Draft keys modified locally and not yet confirmed persisted by `CoreEvent::DraftSaved` (`F2`/`F3`).
    pub dirty_draft_owners: RefCell<BTreeMap<String, u64>>,
    /// Highest `(version, applied)` confirmed by `CoreEvent::DraftSaved` per `draft_key` (`F2`/`F3`).
    pub confirmed_draft_versions: RefCell<BTreeMap<String, (u64, bool)>>,
    /// Active exit waiters awaiting matching `CoreEvent::DraftSaved` receipts (`F3`).
    pub draft_save_waiters: RefCell<Vec<DraftSaveWaiter>>,
    /// Ownership of the latest in-flight search request (`F4`).
    pub active_search: RefCell<Option<ActiveSearchRequest>>,
    /// Ownership of the latest in-flight transcript page request (`F4`).
    pub active_page_request: RefCell<Option<ActivePageRequest>>,
    /// Latest user thread selection intent (`F4`).
    pub latest_selection: RefCell<Option<LatestSelectionTarget>>,
    /// True while persisted pinned/tab local IDs are still awaiting `PinnedThreadsHydrated` (`F6`).
    pub pending_initial_hydration: RefCell<bool>,
    /// True in automation / replay / benchmark CLI runs where background telemetry polling must stay off (`F6`).
    pub automation_disable_polling: RefCell<bool>,
    /// Last displayed memory telemetry digest used to suppress redundant `monitor_rev` bumps (`F6`).
    pub last_monitor_digest: RefCell<Option<MonitorDisplayDigest>>,
    pub event_observers: Rc<EventObserverRegistry>,
    pub intent_handlers: Rc<IntentHandlerRegistry>,
    pub preflight_review: RefCell<Rc<dyn PreflightReviewPort>>,
    pub settings_close_interceptors: Rc<SettingsCloseInterceptorRegistry>,
    pub focus_consumers: Rc<FocusRegionConsumerRegistry>,
    pub tray_tx: RefCell<Option<flume::Sender<TrayCommand>>>,
    pub pump_flush_hook: RefCell<Option<Rc<dyn Fn()>>>,
    pub backpressure_retry_hook: RefCell<Option<Rc<dyn Fn()>>>,
    pub restore_workbench_hook: RefCell<Option<Rc<dyn Fn()>>>,
    pub recovery_target_hook: RefCell<Option<RecoveryTargetHook>>,
    pub toast_expiry_hook: RefCell<Option<Rc<dyn Fn(u64, Duration)>>>,
    pub shutdown_closing: RefCell<bool>,
    pub explicit_exit_requested: RefCell<bool>,
    pub lifecycle_mode_explicit: RefCell<bool>,
    pub initial_state_loaded: RefCell<bool>,
    pub cold_start_auto_open_checked: RefCell<bool>,
    reveal_request_seq: RefCell<u64>,
    request_generation_seq: RefCell<u64>,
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
        Self::new_with_options(
            model,
            core,
            preferences,
            theme_mode,
            chrome_mode,
            RightPanelTab::Session,
            initial_width,
            initial_height,
            sidebar_collapsed,
            right_panel_override,
            background_host_mode,
            lifecycle_mode_explicit,
            false,
        )
    }

    /// Constructs a new [`UiStore`] with explicit CLI `initial_tab` and `automation_disable_polling`.
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_options(
        mut model: WorkbenchStore,
        core: Option<Arc<CoreHandle>>,
        preferences: UiPreferences,
        theme_mode: ThemeMode,
        chrome_mode: WindowChromeMode,
        initial_tab: RightPanelTab,
        initial_width: f32,
        initial_height: f32,
        sidebar_collapsed: bool,
        right_panel_override: Option<bool>,
        background_host_mode: bool,
        lifecycle_mode_explicit: bool,
        automation_disable_polling: bool,
    ) -> Self {
        let app_owner = Owner::current();
        sync_model_retention_sets(&mut model, &preferences);

        let mut layout = LayoutState::new(chrome_mode);
        layout.sidebar_user_open = !sidebar_collapsed;
        layout.right_panel_tab = initial_tab;
        if let Some(w) = preferences.sidebar_width {
            layout.sidebar_desired_width = Some(w as f32);
        }
        if let Some(w) = preferences.main_content_width {
            layout.main_content_desired_width = Some(w as f32);
        }
        match right_panel_override {
            Some(true) => layout.ensure_right_panel_visible(initial_width),
            Some(false) => layout.close_right_panel(initial_width),
            // F7 / P1-1: without explicit CLI/user override, stay initially closed WITHOUT
            // writing `right_panel_user_open = Some(false)` so the one-shot cold-start
            // `vw >= 1560 && has_pending` check in `maybe_apply_cold_start_right_panel` stays armed.
            None => {
                layout.right_panel_narrow_suppressed = false;
                layout.right_panel_user_open = None;
                if initial_width < 760.0 {
                    layout.active_drawer = None;
                }
            }
        }
        let right_open = match right_panel_override {
            Some(_) => {
                layout
                    .metrics(initial_width, initial_height)
                    .right_panel_visible
            }
            None => false,
        };
        let initial_route = RightPanelRoute::from_tab(
            initial_tab,
            ReviewSubTab::Pending,
            FilesSubTab::Library,
            SessionSubTab::Context,
        );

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
        signals.right_panel_route.set(initial_route);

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

        let needs_hydration =
            !crate::bridge::ingress::collect_local_hydration_ids(&preferences).is_empty();

        Self {
            app_owner,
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
            initial_tab,
            overlays: RefCell::new(OverlayFlags::default()),
            session_tabs: RefCell::new(session_tabs),
            settings_coordinator: RefCell::new(SettingsOpenCoordinator::default()),
            settings_window_ref: RefCell::new(None),
            pending_backpressure: RefCell::new(Vec::new()),
            exhausted_backpressure: RefCell::new(Vec::new()),
            codex_rate_limits: RefCell::new(None),
            watchdog_alerts: RefCell::new(Vec::new()),
            btw_streams: RefCell::new(BTreeMap::new()),
            transient: RefCell::new(TransientPayloads::default()),
            needs_page_reload: RefCell::new(BTreeSet::new()),
            dirty_draft_owners: RefCell::new(BTreeMap::new()),
            confirmed_draft_versions: RefCell::new(BTreeMap::new()),
            draft_save_waiters: RefCell::new(Vec::new()),
            active_search: RefCell::new(None),
            active_page_request: RefCell::new(None),
            latest_selection: RefCell::new(None),
            pending_initial_hydration: RefCell::new(needs_hydration),
            automation_disable_polling: RefCell::new(automation_disable_polling),
            last_monitor_digest: RefCell::new(None),
            event_observers: Rc::new(EventObserverRegistry::new()),
            intent_handlers: Rc::new(IntentHandlerRegistry::new()),
            preflight_review: RefCell::new(Rc::new(DefaultPreflightReviewPort)),
            settings_close_interceptors: Rc::new(SettingsCloseInterceptorRegistry::new()),
            focus_consumers: Rc::new(FocusRegionConsumerRegistry::new()),
            tray_tx: RefCell::new(None),
            pump_flush_hook: RefCell::new(None),
            backpressure_retry_hook: RefCell::new(None),
            restore_workbench_hook: RefCell::new(None),
            recovery_target_hook: RefCell::new(None),
            toast_expiry_hook: RefCell::new(None),
            shutdown_closing: RefCell::new(false),
            explicit_exit_requested: RefCell::new(false),
            lifecycle_mode_explicit: RefCell::new(lifecycle_mode_explicit),
            initial_state_loaded: RefCell::new(false),
            cold_start_auto_open_checked: RefCell::new(false),
            reveal_request_seq: RefCell::new(0),
            request_generation_seq: RefCell::new(0),
        }
    }

    /// Generates the next monotonic request ID for [`crate::contracts::RevealAnnotationRequest`]
    /// or [`crate::contracts::PreflightReviewRequest`].
    pub fn next_reveal_request_id(&self) -> u64 {
        let mut seq = self.reveal_request_seq.borrow_mut();
        *seq = seq.saturating_add(1);
        *seq
    }

    /// Generates the next monotonic request generation for search/page/selection ownership (`F4`).
    pub fn next_request_generation(&self) -> u64 {
        let mut seq = self.request_generation_seq.borrow_mut();
        *seq = seq.saturating_add(1);
        *seq
    }

    /// Synchronizes `self.preferences` Signal from the single authoritative
    /// `theme/preferences.rs` state (`P1-7`).
    pub fn sync_preferences_from_authoritative(&self) -> UiPreferences {
        let authoritative = current_ui_preferences();
        self.preferences.set(authoritative.clone());
        sync_model_retention_sets(&mut self.model.borrow_mut(), &authoritative);
        authoritative
    }

    /// Marks `draft_key` as having unsaved/unconfirmed edits at `version` (`F2`/`F3`).
    pub fn mark_draft_dirty(&self, draft_key: String, version: u64) {
        let mut map = self.dirty_draft_owners.borrow_mut();
        let entry = map.entry(draft_key).or_insert(0);
        if version > *entry {
            *entry = version;
        }
    }

    /// Records a `CoreEvent::DraftSaved` acknowledgement and wakes matching exit waiters (`F2`/`F3`).
    pub fn record_draft_saved(&self, draft_key: &str, version: u64, applied: bool) {
        {
            let mut confirmed = self.confirmed_draft_versions.borrow_mut();
            let should_update = confirmed
                .get(draft_key)
                .is_none_or(|(prev_v, _)| version >= *prev_v);
            if should_update {
                confirmed.insert(draft_key.to_owned(), (version, applied));
            }
        }
        if applied {
            let mut dirty = self.dirty_draft_owners.borrow_mut();
            if dirty.get(draft_key).is_some_and(|v| *v <= version) {
                dirty.remove(draft_key);
            }
        }
        let mut waiters = self.draft_save_waiters.borrow_mut();
        let mut remaining = Vec::with_capacity(waiters.len());
        for waiter in waiters.drain(..) {
            if waiter.draft_key == draft_key && version >= waiter.target_version {
                let _ = waiter.tx.try_send(applied);
            } else {
                remaining.push(waiter);
            }
        }
        *waiters = remaining;
    }

    /// Registers a waiter notified when `CoreEvent::DraftSaved` arrives for `(draft_key, target_version)`.
    pub fn register_draft_save_waiter(
        &self,
        draft_key: String,
        target_version: u64,
    ) -> flume::Receiver<bool> {
        let (tx, rx) = flume::bounded(1);
        if let Some((confirmed_v, applied)) = self
            .confirmed_draft_versions
            .borrow()
            .get(&draft_key)
            .copied()
            && confirmed_v >= target_version
        {
            let _ = tx.try_send(applied);
            return rx;
        }
        self.draft_save_waiters.borrow_mut().push(DraftSaveWaiter {
            draft_key,
            target_version,
            tx,
        });
        rx
    }

    /// Marks `(origin, thread_id)` as requiring a transcript page reload because a streaming
    /// flush targeted a non-resident thread (`P1-3`).
    pub fn mark_thread_needs_page_reload(&self, origin: Origin, thread_id: String) -> bool {
        self.needs_page_reload
            .borrow_mut()
            .insert((origin, thread_id))
    }

    /// Clears any pending page-reload flag once the thread's authoritative page has been loaded.
    pub fn clear_thread_needs_page_reload(&self, origin: &Origin, thread_id: &str) -> bool {
        self.needs_page_reload
            .borrow_mut()
            .remove(&(origin.clone(), thread_id.to_owned()))
    }

    /// Schedules the one-shot Toast auto-expiry timer if registered (`F3`).
    pub fn schedule_toast_expiry(&self, id: u64, duration: Duration) {
        if let Some(hook) = self.toast_expiry_hook.borrow().clone() {
            hook(id, duration);
        }
    }

    /// Publishes row-level and domain-level dirty updates inside a single reactive `batch`.
    pub fn commit_dirty(&self, dirty: &DirtyFlags) {
        if dirty.is_empty() {
            return;
        }
        // Snapshot row keys for any rebuilt thread (including `viewing_archived_thread`, `F5`)
        // and resident thread set for eviction before entering the reactive batch.
        let (rebuilt, resident_set) = {
            let model = self.model.borrow();
            let rebuilt: Vec<(Origin, String, Vec<RowKey>)> = if dirty
                .thread_list_rebuilds
                .is_empty()
            {
                Vec::new()
            } else {
                dirty
                    .thread_list_rebuilds
                    .iter()
                    .map(|(origin, thread_id)| {
                        let keys = match origin {
                            Origin::Local => model
                                .threads
                                .iter()
                                .find(|t| t.id == *thread_id)
                                .or_else(|| {
                                    model
                                        .viewing_archived_thread
                                        .as_ref()
                                        .filter(|t| t.id == *thread_id)
                                })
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

            let resident_set = dirty.evict_non_resident_rows.then(|| {
                let mut set = HashSet::new();
                for t in &model.threads {
                    if t.transcript_loaded || !t.transcript.is_empty() {
                        set.insert((Origin::Local, t.id.clone()));
                    }
                }
                if let Some(archived) = model.viewing_archived_thread.as_ref() {
                    set.insert((Origin::Local, archived.id.clone()));
                }
                if let Some(remote) = model.active_remote_thread.as_ref() {
                    set.insert((
                        Origin::Remote {
                            host: remote.host_id.clone(),
                        },
                        remote.summary.thread_id.clone(),
                    ));
                }
                set
            });
            (rebuilt, resident_set)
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
                for (origin, thread_id) in &dirty.disposed_threads {
                    let _ = rows.dispose_thread(origin, thread_id);
                }
                if let Some(resident) = resident_set.as_ref() {
                    let _ = rows.evict_threads_not_in(resident);
                }
                for (origin, thread_id, keys) in rebuilt {
                    rows.sync_thread_keys(origin, thread_id, keys);
                }
                for (origin, thread_id) in &dirty.refresh_mounted_threads {
                    let _ = rows.bump_mounted_thread_rows(origin, thread_id);
                }
                for key in &dirty.row_content_bumps {
                    let _ = rows.bump_content(key);
                }
                for key in &dirty.row_meta_bumps {
                    let _ = rows.bump_meta(key);
                }
            }
            if let Some(next) = active_next {
                self.signals.active_thread.set(next);
            }
            self.signals.publish_dirty(dirty);
        });
    }

    /// Explicitly drops runtime hook closures, window refs, and tray senders to guarantee zero
    /// reference cycles on teardown (`F3`).
    pub fn clear_runtime_hooks(&self) {
        *self.pump_flush_hook.borrow_mut() = None;
        *self.backpressure_retry_hook.borrow_mut() = None;
        *self.restore_workbench_hook.borrow_mut() = None;
        *self.recovery_target_hook.borrow_mut() = None;
        *self.toast_expiry_hook.borrow_mut() = None;
        *self.tray_tx.borrow_mut() = None;
        *self.settings_window_ref.borrow_mut() = None;
        self.draft_save_waiters.borrow_mut().clear();
    }

    /// Releases all dynamic per-row owners on application root teardown.
    pub fn dispose_dynamic_rows(&self) {
        self.rows.borrow_mut().dispose_all();
    }
}

/// Synchronizes pinned local/remote sets and open local session tabs into `WorkbenchStore` so
/// page-0 refreshes never evict hydrated cross-page roots (`F6`).
pub fn sync_model_retention_sets(model: &mut WorkbenchStore, prefs: &UiPreferences) {
    let mut pinned_local = BTreeSet::new();
    let mut pinned_remote = BTreeSet::new();
    for key in &prefs.pinned_threads {
        if let Some(local_id) = key.strip_prefix("local:") {
            if !local_id.is_empty() {
                pinned_local.insert(local_id.to_owned());
            }
        } else if let Some(rest) = key.strip_prefix("remote:")
            && let Some((host_id, thread_id)) = rest.split_once(':')
            && !host_id.is_empty()
            && !thread_id.is_empty()
        {
            pinned_remote.insert((host_id.to_owned(), thread_id.to_owned()));
        }
    }
    let mut tab_local = BTreeSet::new();
    for key in &prefs.session_tabs {
        if let Some(local_id) = key.strip_prefix("local:")
            && !local_id.is_empty()
        {
            tab_local.insert(local_id.to_owned());
        }
    }
    model.set_pinned_sidebar_thread_ids(pinned_local);
    model.set_pinned_remote_thread_keys(pinned_remote);
    model.set_session_tab_local_thread_ids(tab_local);
}
