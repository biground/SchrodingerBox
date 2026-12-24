//! Read-only domain projection selectors replacing GPUI's per-frame `cx.set_global` bus
//! (`A/layout/view.rs:3443-3520`, `WO-200 §6.4`).
//!
//! Each selector subscribes strictly to its minimal domain signal(s) so streaming tokens
//! never trigger Settings, static sidebar, or unrelated projections.

use workbench_core::model::{
    AgyActiveModeView, AgyQuotaSnapshot, CodexRateLimitsSnapshot, HarnessKind, LongSessionPhase,
    LongSessionPolicyConfig, SessionUsageSnapshot, TurnMetrics,
};

use super::UiStore;

/// Read-only composer execution / permission mode snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposerAgyModeSnapshot {
    pub harness: HarnessKind,
    pub mode_view: Option<AgyActiveModeView>,
}

/// Read-only composer usage, performance, and quota snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposerUsageMetricsSnapshot {
    pub harness: HarnessKind,
    pub model_id: Option<String>,
    pub is_remote: bool,
    pub turn_metrics: TurnMetrics,
    pub usage: Option<SessionUsageSnapshot>,
    pub agy_quota: Option<AgyQuotaSnapshot>,
    pub agy_quota_refreshing: bool,
    pub agy_quota_error: Option<String>,
    pub codex_rate_limits: Option<CodexRateLimitsSnapshot>,
}

/// Read-only composer long-session auto-maintenance snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposerLongSessionSnapshot {
    pub thread_id: Option<String>,
    pub enabled: bool,
    pub phase: LongSessionPhase,
    pub policy: LongSessionPolicyConfig,
}

/// Read-only topbar summary snapshot for the optical 44 DIP header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopbarSummarySnapshot {
    pub workspace_name: String,
    pub workspace_path: Option<String>,
    pub thread_title: Option<String>,
    pub is_remote: bool,
    pub pending_interactions: usize,
    pub changes_count: usize,
    pub has_active_thread: bool,
}

/// Read-only badge counts displayed in the right inspector header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RightPanelBadgeSnapshot {
    pub pending_count: usize,
    pub changes_count: usize,
    pub background_running_count: usize,
}

/// Read-only sidebar aggregate counters (subscribes to `sidebar_rev`, never per-token deltas).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarSummarySnapshot {
    pub workspace_count: usize,
    pub local_thread_count: usize,
    pub paired_peer_count: usize,
    pub active_workspace_id: String,
}

/// Selects the active composer permission/execution mode view (subscribes to `composer_rev`).
pub fn select_composer_agy_mode(store: &UiStore) -> ComposerAgyModeSnapshot {
    let _ = store.signals.composer_rev.get();
    let _ = store.signals.active_thread.get();
    let model = store.model.borrow();
    let harness = model.active_harness();
    let mode_view = match harness {
        HarnessKind::Agy => model.active_agy_mode_view(),
        HarnessKind::Codex => model.active_codex_permission_view(),
        HarnessKind::Pi => None,
    };
    ComposerAgyModeSnapshot { harness, mode_view }
}

/// Selects composer usage, turn metrics, and quota (subscribes to `usage_rev` & `composer_rev`).
pub fn select_composer_usage_metrics(store: &UiStore) -> ComposerUsageMetricsSnapshot {
    let _ = store.signals.usage_rev.get();
    let _ = store.signals.composer_rev.get();
    let model = store.model.borrow();
    let is_remote = model.is_remote_composer_target();
    let harness = model.active_harness();
    let model_id = model.active_selected_model().map(|m| m.id).or_else(|| {
        model
            .active_display_thread()
            .and_then(|t| t.model_id.clone())
    });
    let usage = if is_remote {
        None
    } else {
        model.active_thread_usage().cloned()
    };
    ComposerUsageMetricsSnapshot {
        harness,
        model_id,
        is_remote,
        turn_metrics: model.active_turn_metrics(),
        usage,
        agy_quota: model.agy_quota.clone(),
        agy_quota_refreshing: model.agy_quota_refreshing,
        agy_quota_error: model.agy_quota_error.clone(),
        codex_rate_limits: store.codex_rate_limits.borrow().clone(),
    }
}

/// Selects long-session auto-maintenance state for the active local thread.
pub fn select_composer_long_session(store: &UiStore) -> ComposerLongSessionSnapshot {
    let _ = store.signals.composer_rev.get();
    let _ = store.signals.active_thread.get();
    let model = store.model.borrow();
    let policy = model.long_session_policy.clone().normalized();
    if model.is_remote_composer_target() {
        return ComposerLongSessionSnapshot {
            thread_id: None,
            enabled: false,
            phase: LongSessionPhase::Normal,
            policy,
        };
    }
    let thread_id = model.active_thread_id.clone();
    let (enabled, phase) = match thread_id.as_deref() {
        Some(tid) => (
            model.is_thread_long_session_enabled(tid),
            model.thread_long_session_phase(tid),
        ),
        None => (false, LongSessionPhase::Normal),
    };
    ComposerLongSessionSnapshot {
        thread_id,
        enabled,
        phase,
        policy,
    }
}

/// Selects lightweight topbar metadata (subscribes to `sidebar_rev`, `workspace_rev`, `active_thread`).
pub fn select_topbar_summary(store: &UiStore) -> TopbarSummarySnapshot {
    let _ = store.signals.sidebar_rev.get();
    let _ = store.signals.workspace_rev.get();
    let _ = store.signals.active_thread.get();
    let model = store.model.borrow();
    let active_ws = model
        .active_thread_workspace()
        .or_else(|| model.active_workspace());
    let workspace_name = active_ws
        .map(|ws| ws.name.clone())
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| "未选择工作区".to_owned());
    let workspace_path = active_ws
        .map(|ws| ws.path.clone())
        .filter(|p| !p.trim().is_empty());

    let display_thread = model.active_display_thread();
    let is_remote = model.active_remote_thread.is_some();
    let thread_title = display_thread.map(|t| t.title.clone());
    let pending_interactions = display_thread.map_or(0, |t| t.pending_interactions.len());
    let changes_count = display_thread.map_or(0, |t| t.turn_changes.len());

    TopbarSummarySnapshot {
        workspace_name,
        workspace_path,
        thread_title,
        is_remote,
        pending_interactions,
        changes_count,
        has_active_thread: display_thread.is_some(),
    }
}

/// Selects right-panel tab badge counts.
pub fn select_right_panel_badges(store: &UiStore) -> RightPanelBadgeSnapshot {
    let _ = store.signals.workspace_rev.get();
    let _ = store.signals.active_thread.get();
    let model = store.model.borrow();
    let display_thread = model.active_display_thread();
    let pending_count = display_thread.map_or(0, |t| t.pending_interactions.len());
    let changes_count = display_thread.map_or(0, |t| t.turn_changes.len());
    let background_running_count = model
        .active_thread_id
        .as_deref()
        .and_then(|tid| model.agy_background_statuses.get(tid))
        .map_or(0, |status| {
            status.detached_task_count + status.running_subagent_count
        });
    RightPanelBadgeSnapshot {
        pending_count,
        changes_count,
        background_running_count,
    }
}

/// Selects high-level sidebar counters without subscribing to per-token row updates.
pub fn select_sidebar_summary(store: &UiStore) -> SidebarSummarySnapshot {
    let _ = store.signals.sidebar_rev.get();
    let model = store.model.borrow();
    SidebarSummarySnapshot {
        workspace_count: model.workspaces.len(),
        local_thread_count: model.threads.len(),
        paired_peer_count: model.paired_peers.len(),
        active_workspace_id: model.active_workspace_id.clone(),
    }
}
