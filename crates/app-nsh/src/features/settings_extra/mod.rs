//! Stage 2 Slot — Settings Extra Pages: Peers, Usage & Monitor (`WO-215`).
//!
//! Exclusive writable subtree for WO-215: `crates/app-nsh/src/features/settings_extra/**`.
//! Implements [`SettingsExtraPagesPort`] consumed by `214` (`features/settings_shell`):
//! - [`peers`]: Remote access sharing, 2×2 connectivity channels, permissioned `sbpair2:` pairing,
//!   single-workspace grant granularity, revoke/unpair secondary confirmations, and MCP Gateway.
//! - [`qr`]: Zero-dependency ISO/IEC 18004 QR encoder and NSH [`Painter`] canvas renderer.
//! - [`usage`]: Token/cost/harness analytics, 5h & weekly quota back-calculation strictly reusing
//!   `features::composer::estimate_quota` and `crate::platform_open` local time helpers.
//! - [`monitor`]: Process memory telemetry, idle-reclaim gate inspection, and strict 5s polling
//!   lifecycle active ONLY when Settings is open on `SettingsSection::Monitor` with live enabled.

pub mod monitor;
pub mod peers;
pub mod qr;
pub mod usage;

#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::time::Duration;

use nsh_core::prelude::*;
use workbench_core::command::{CoreEvent, UiCommand};
use workbench_core::store::unix_epoch_ms;

use crate::contracts::{FeatureCtx, SettingsExtraPagesPort, SettingsExtraSection, UiIntent};
use crate::store::UiStore;
use crate::theme::current_theme;
use crate::window::SettingsSection;

pub use monitor::{
    MONITOR_POLL_INTERVAL, MonitorLiveCoordinator, cancel_and_reset_monitor_live,
    effective_monitor_live_enabled, format_local_hms, format_local_hms_now,
    refresh_memory_telemetry_once, render_monitor_page, should_poll_monitor_live,
    toggle_monitor_live,
};
pub use peers::{
    DraftFieldGuard, GRANT_HARNESS_ORDER, PairingCodePreview, PeerGrantDraftState, PeerGrantPreset,
    PeerShareChannel, PeersPageState, PeersSettingsTab, SELF_HOSTED_RELAY_AI_PROMPT,
    active_permissioned_invite, build_mcp_dot_subscription_prompt, build_mcp_generic_client_json,
    capability_preset_label, confirm_revoke_peer, confirm_unpair_peer, format_mcp_endpoint_url,
    format_mcp_subscription_expiry, format_mcp_tailscale_funnel_command, format_pairing_countdown,
    format_permissioned_invite_summary_from_code, format_short_fingerprint,
    generate_permissioned_pairing_code, invalidate_active_permissioned_invite,
    is_permissioned_invite_active, mask_mcp_bearer_token, parse_pairing_code_preview,
    peer_grant_read_write_tag, refresh_peers_section_data, render_peers_page,
    resolve_channel_pairing_transport, restore_revoked_peer, save_custom_public_addr,
    save_editing_peer_grant, save_mcp_bridge_port, save_peer_relay_url, select_peer_share_channel,
    should_run_any_pairing_countdown, toggle_capability_bit, toggle_remote_access_enabled,
    validate_custom_public_addr, validate_mcp_bridge_port,
};
pub use qr::{QR_QUIET_ZONE_MODULES, QrCode, build_qr_canvas_painter};
pub use usage::{
    USAGE_DAY_MS, UsagePageState, UsagePreset, UsageQuotaBackcalcRow, UsageQuotaBackcalcSummary,
    UsageReport, UsageSelection, UsageSort, UsageSortColumn, UsageTab, agy_quota_backcalc_key,
    classify_codex_window_period, codex_quota_backcalc_key, compute_usage_quota_backcalc_summary,
    compute_usage_range, drill_usage_filter, export_usage_csv_to_disk,
    format_local_ymd_from_wall_ms, format_usage_compact, format_usage_cost, format_usage_percent,
    format_usage_usd, hour_precision_allowed, load_usage_report_from_conn,
    local_datetime_to_wall_secs, local_month_start_wall_ms, local_tz_offset_secs_at,
    query_quota_samples_in_conn, recommend_precision, refresh_usage_page, render_usage_page,
    requery_usage_page, resolve_precision,
};

struct RuntimeEntry {
    store_weak: Weak<UiStore>,
    runtime: Rc<SettingsExtraRuntime>,
}

thread_local! {
    static SETTINGS_EXTRA_RUNTIMES: RefCell<HashMap<usize, RuntimeEntry>> =
        RefCell::new(HashMap::new());
}

/// Per-[`UiStore`] runtime state for WO-215 (`Peers`, `Usage`, and `Monitor`).
pub struct SettingsExtraRuntime {
    pub local_rev: Signal<u64>,
    pub usage_requery_rev: Signal<u64>,
    pub peer_resync_rev: Signal<u64>,
    pub monitor: RefCell<MonitorLiveCoordinator>,
    pub peers: RefCell<PeersPageState>,
    pub usage: RefCell<UsagePageState>,
}

impl SettingsExtraRuntime {
    fn new() -> Self {
        Self {
            local_rev: signal(0),
            usage_requery_rev: signal(0),
            peer_resync_rev: signal(0),
            monitor: RefCell::new(MonitorLiveCoordinator::new()),
            peers: RefCell::new(PeersPageState::default()),
            usage: RefCell::new(UsagePageState::default()),
        }
    }

    pub fn bump_local(&self) {
        let next = self.local_rev.get_untracked().saturating_add(1);
        self.local_rev.set(next);
    }

    pub fn bump_usage_requery(&self) {
        let next = self.usage_requery_rev.get_untracked().saturating_add(1);
        self.usage_requery_rev.set(next);
    }

    pub fn bump_peer_resync(&self) {
        let next = self.peer_resync_rev.get_untracked().saturating_add(1);
        self.peer_resync_rev.set(next);
    }
}

/// Returns (or lazily creates) the isolated [`SettingsExtraRuntime`] bound to `store`.
pub fn runtime_for_store(store: &Rc<UiStore>) -> Rc<SettingsExtraRuntime> {
    let key = (Rc::as_ptr(store) as *const UiStore) as usize;
    SETTINGS_EXTRA_RUNTIMES.with(|cell| {
        let mut map = cell.borrow_mut();
        map.retain(|_, entry| entry.store_weak.strong_count() > 0);
        if let Some(entry) = map.get(&key) {
            return Rc::clone(&entry.runtime);
        }
        let runtime = Rc::new(SettingsExtraRuntime::new());
        map.insert(
            key,
            RuntimeEntry {
                store_weak: Rc::downgrade(store),
                runtime: Rc::clone(&runtime),
            },
        );
        runtime
    })
}

/// Looks up an already-installed [`SettingsExtraRuntime`] for a `&UiStore` reference.
pub fn try_runtime_for_store_ref(store: &UiStore) -> Option<Rc<SettingsExtraRuntime>> {
    let key = (store as *const UiStore) as usize;
    SETTINGS_EXTRA_RUNTIMES.with(|cell| {
        let map = cell.borrow();
        map.get(&key)
            .filter(|entry| entry.store_weak.strong_count() > 0)
            .map(|entry| Rc::clone(&entry.runtime))
    })
}

/// One-time root installation hook for WO-215 (`features/settings_extra`).
///
/// Wires:
/// 1. `CoreEvent` observer (`"settings-extra-215"`) keeping Monitor sample timestamps, Peers
///    draft guards/grants/feedback, and Usage quota updates in sync without touching parent files;
/// 2. Settings close interceptor (`"settings-extra-215"`) letting `Esc` cancel inline Peers
///    confirmations/editors first and guaranteeing Monitor/Peers/Usage cleanup on close;
/// 3. Reactive lifecycle `effect` enforcing the strict 5s Monitor polling guard (active ONLY when
///    Settings is open on `SettingsSection::Monitor` with live polling enabled; immediately
///    cancelled and reset on section switch, window close, or shutdown).
pub fn install(cx: &FeatureCtx) {
    let runtime = runtime_for_store(&cx.store);
    runtime.peers.borrow_mut().sync_from_store(&cx.store);

    // 1. Non-streaming CoreEvent observer.
    cx.register_event_observer(
        "settings-extra-215",
        move |ui: &UiStore, event: &CoreEvent| {
            let Some(rt) = try_runtime_for_store_ref(ui) else {
                return;
            };
            observe_settings_extra_core_event(ui, &rt, event);
        },
    );

    // 2. Settings window Esc / mod+w close interceptor.
    cx.register_settings_close_interceptor(
        "settings-extra-215",
        move |ui: &UiStore, is_escape: bool| {
            let Some(rt) = try_runtime_for_store_ref(ui) else {
                return false;
            };
            let section = ui.signals.settings_section.get_untracked();
            if is_escape && section == SettingsSection::Peers {
                let consumed = rt.peers.borrow_mut().consume_escape();
                if consumed {
                    rt.bump_local();
                    return true;
                }
            }
            // Settings window is closing: immediately cancel Monitor polling, hide sensitive MCP
            // token/QR state, and cancel any active Usage log scan.
            let _ = cancel_and_reset_monitor_live(ui, &rt);
            rt.peers.borrow_mut().on_leave_or_close();
            rt.usage.borrow_mut().cancel_background_work();
            false
        },
    );

    // 3. Authoritative reactive lifecycle effect for Monitor 5s polling, Peers, and Usage.
    let cx_eff = cx.clone();
    let rt_eff = Rc::clone(&runtime);
    effect(move || {
        let settings_open = cx_eff.store.signals.settings_open.get();
        let section = cx_eff.store.signals.settings_section.get();
        let live_sig = cx_eff.store.signals.monitor_live_enabled.get();
        let shutdown = cx_eff.store.signals.shutdown_closing.get();

        // A. Strict 5s Monitor polling lifecycle guard (`R2 §四`):
        // Active ONLY when `settings_open && section == Monitor && live_sig && !shutdown && !automation_off`.
        // Switching section or closing Settings window IMMEDIATELY cancels & resets.
        let automation_off = *cx_eff.store.automation_disable_polling.borrow();
        let allowed = !shutdown
            && !automation_off
            && effective_monitor_live_enabled(settings_open, section, live_sig);
        if !allowed {
            let cancelled = rt_eff.monitor.borrow_mut().reconcile_lifecycle(
                settings_open,
                section,
                shutdown || automation_off,
            );
            if !live_sig {
                // Ensure generation advances even if toggled off externally.
                let _ = rt_eff.monitor.borrow_mut().stop();
            }
            if cx_eff.store.signals.monitor_live_enabled.get_untracked() {
                cx_eff.store.signals.monitor_live_enabled.set(false);
            }
            if cancelled {
                rt_eff.bump_local();
            }
        } else if should_poll_monitor_live(&cx_eff.store, true) {
            let poll_gen = rt_eff.monitor.borrow().poll_generation();
            if try_os().is_some() {
                let cx_poll = cx_eff.clone();
                let rt_poll = Rc::clone(&rt_eff);
                spawn(async move {
                    loop {
                        timer(MONITOR_POLL_INTERVAL).await;
                        if !rt_poll
                            .monitor
                            .borrow()
                            .should_dispatch_tick(&cx_poll.store, poll_gen)
                        {
                            break;
                        }
                        cx_poll.dispatch(UiIntent::DispatchCore(Box::new(
                            UiCommand::SampleMemoryTelemetry,
                        )));
                    }
                });
            }
        }

        // B. Peers lifecycle: lazy refresh on entry, clear sensitive state on leave/close,
        // and single-task zero-idle-repaint 1s pairing countdown strictly while an active
        // (non-cancelled, non-redeemed, unexpired) invite is visible (`P2-1`).
        if settings_open && section == SettingsSection::Peers {
            let needs_load = !rt_eff.peers.borrow().loaded_once;
            if needs_load {
                refresh_peers_section_data(&cx_eff, &rt_eff);
            }
            let _ = cx_eff.store.signals.transient_rev.get();
            let now_ms = unix_epoch_ms();
            let countdown_active = {
                let st = rt_eff.peers.borrow();
                let tr = cx_eff.store.transient.borrow();
                should_run_any_pairing_countdown(
                    settings_open,
                    section,
                    st.legacy_v1_expanded,
                    tr.last_pairing_code.as_ref(),
                    tr.last_permissioned_pairing_code.as_ref(),
                    tr.last_cancelled_invite.as_ref(),
                    &tr.peer_grants,
                    st.invalidated_invite_id.as_deref(),
                    now_ms,
                )
            };
            if countdown_active {
                let spawn_gen = {
                    let mut st = rt_eff.peers.borrow_mut();
                    if st.countdown_running {
                        None
                    } else {
                        st.countdown_running = true;
                        st.countdown_generation = st.countdown_generation.saturating_add(1);
                        Some(st.countdown_generation)
                    }
                };
                if let Some(my_gen) = spawn_gen
                    && try_os().is_some()
                {
                    let rt_tick = Rc::clone(&rt_eff);
                    let store_tick = Rc::clone(&cx_eff.store);
                    spawn(async move {
                        loop {
                            timer(Duration::from_secs(1)).await;
                            let still_active = {
                                let open = store_tick.signals.settings_open.get_untracked();
                                let sec = store_tick.signals.settings_section.get_untracked();
                                let st = rt_tick.peers.borrow();
                                let tr = store_tick.transient.borrow();
                                st.countdown_running
                                    && st.countdown_generation == my_gen
                                    && should_run_any_pairing_countdown(
                                        open,
                                        sec,
                                        st.legacy_v1_expanded,
                                        tr.last_pairing_code.as_ref(),
                                        tr.last_permissioned_pairing_code.as_ref(),
                                        tr.last_cancelled_invite.as_ref(),
                                        &tr.peer_grants,
                                        st.invalidated_invite_id.as_deref(),
                                        unix_epoch_ms(),
                                    )
                            };
                            if !still_active {
                                let mut st = rt_tick.peers.borrow_mut();
                                if st.countdown_generation == my_gen {
                                    st.countdown_running = false;
                                }
                                break;
                            }
                            rt_tick.bump_local();
                        }
                    });
                }
            } else {
                let mut st = rt_eff.peers.borrow_mut();
                st.countdown_running = false;
                st.countdown_generation = st.countdown_generation.saturating_add(1);
            }
        } else {
            rt_eff.peers.borrow_mut().on_leave_or_close();
        }

        // C. Usage lifecycle (`P1-3`): refresh whenever entering Usage with no scan/query in flight,
        // and cancel background work on leave/close so re-entering always gets fresh data.
        if settings_open && section == SettingsSection::Usage {
            let should_refresh = {
                let st = rt_eff.usage.borrow();
                !st.active_in_usage_section && !st.scanning && !st.querying
            };
            if should_refresh {
                refresh_usage_page(&cx_eff, &rt_eff);
            }
        } else {
            rt_eff.usage.borrow_mut().cancel_background_work();
        }
    });

    // 4. Reactive quota-snapshot requery effect for Usage (`P1-3`).
    let cx_uq = cx.clone();
    let rt_uq = Rc::clone(&runtime);
    effect(move || {
        let rev = rt_uq.usage_requery_rev.get();
        if rev == 0 {
            return;
        }
        let open = cx_uq.store.signals.settings_open.get_untracked();
        let sec = cx_uq.store.signals.settings_section.get_untracked();
        let should_requery = {
            let mut st = rt_uq.usage.borrow_mut();
            let pending = st.pending_quota_requery;
            st.pending_quota_requery = false;
            pending && open && sec == SettingsSection::Usage
        };
        if should_requery {
            requery_usage_page(&cx_uq, &rt_uq);
        }
    });

    // 5. Reactive optimistic-version-conflict resync effect for inline peer grant editing (`P2-6`).
    let cx_pr = cx.clone();
    let rt_pr = Rc::clone(&runtime);
    effect(move || {
        let rev = rt_pr.peer_resync_rev.get();
        if rev == 0 {
            return;
        }
        if rt_pr.peers.borrow().editing_grant_needs_version_resync {
            cx_pr.dispatch(UiIntent::DispatchCore(Box::new(UiCommand::ListPeerGrants)));
        }
    });
}

fn observe_settings_extra_core_event(
    ui: &UiStore,
    runtime: &SettingsExtraRuntime,
    event: &CoreEvent,
) {
    let mut dirty = false;
    match event {
        CoreEvent::MemoryTelemetryUpdated(telemetry) => {
            if telemetry.app_private_ws_bytes > 0 {
                runtime.monitor.borrow_mut().record_sampled_now();
                dirty = true;
            }
        }
        CoreEvent::PermissionedPairingCodeGenerated { .. } => {
            let mut st = runtime.peers.borrow_mut();
            st.permissioned_invite_invalidated = false;
            st.invalidated_invite_id = None;
            st.qr_revealed = false;
            st.feedback = Some((
                false,
                "已生成一次性分权限配对码（10 分钟有效，点击二维码卡片可展示扫码）".to_owned(),
            ));
            dirty = true;
        }
        CoreEvent::PeerInviteCancelled {
            invite_id,
            cancelled,
        } => {
            let mut st = runtime.peers.borrow_mut();
            st.invalidated_invite_id = Some(invite_id.clone());
            st.qr_revealed = false;
            st.countdown_running = false;
            st.countdown_generation = st.countdown_generation.saturating_add(1);
            if *cancelled {
                st.feedback = Some((false, "已取消待配对邀请".to_owned()));
            }
            dirty = true;
        }
        CoreEvent::PeerGrantUpdated { grant } => {
            let current_invite_id = ui
                .transient
                .borrow()
                .last_permissioned_pairing_code
                .as_ref()
                .map(|inv| inv.invite_id.clone());
            let mut st = runtime.peers.borrow_mut();
            if let Some(source_id) = grant.source_invite_id.as_deref()
                && current_invite_id.as_deref() == Some(source_id)
            {
                st.invalidated_invite_id = Some(source_id.to_owned());
                st.qr_revealed = false;
                st.countdown_running = false;
                st.countdown_generation = st.countdown_generation.saturating_add(1);
            }
            if st.editing_grant_peer_id.as_deref() == Some(grant.peer_id.as_str()) {
                st.editing_grant_peer_id = None;
                st.editing_grant_error = None;
                st.editing_grant_needs_version_resync = false;
            }
            st.feedback = Some((
                false,
                format!(
                    "已保存「{}」的入站权限（v{}）",
                    grant.peer_id, grant.version
                ),
            ));
            dirty = true;
        }
        CoreEvent::PeerGrantsLoaded { grants } => {
            let mut st = runtime.peers.borrow_mut();
            if st.editing_grant_needs_version_resync
                && let Some(pid) = st.editing_grant_peer_id.clone()
            {
                let model = ui.model.borrow();
                if let Some(latest) = grants.iter().find(|g| g.peer_id == pid) {
                    st.editing_grant_expected_version = latest.version;
                    st.editing_grant_draft =
                        PeerGrantDraftState::from_grant_for_store(latest, &model);
                } else {
                    st.editing_grant_expected_version = 0;
                    st.editing_grant_draft = PeerGrantDraftState::default();
                }
                st.editing_grant_needs_version_resync = false;
                st.feedback = Some((false, "已同步最新权限版本，请确认后重新保存".to_owned()));
                dirty = true;
            }
        }
        CoreEvent::PeerGrantRevoked { peer_id } => {
            let mut st = runtime.peers.borrow_mut();
            if st.editing_grant_peer_id.as_deref() == Some(peer_id.as_str()) {
                st.editing_grant_peer_id = None;
                st.editing_grant_error = None;
            }
            st.feedback = Some((false, format!("已撤销「{peer_id}」的入站授权")));
            dirty = true;
        }
        CoreEvent::PeerRelayConfigUpdated { relay_url } => {
            let mut st = runtime.peers.borrow_mut();
            let _ = st
                .relay_url_guard
                .on_external_update(relay_url.clone().unwrap_or_default());
            st.feedback = Some((false, "已更新中继地址配置".to_owned()));
            dirty = true;
        }
        CoreEvent::McpBridgeStatusUpdated(status) => {
            let mut st = runtime.peers.borrow_mut();
            let _ = st
                .mcp_port_guard
                .on_external_update(status.port.to_string());
            dirty = true;
        }
        CoreEvent::PairedPeerRemoved { host_id, .. } => {
            let mut st = runtime.peers.borrow_mut();
            if st.pending_revoke_peer_id.as_deref() == Some(host_id.as_str()) {
                st.pending_revoke_peer_id = None;
            }
            if st.pending_unpair_peer_id.as_deref() == Some(host_id.as_str()) {
                st.pending_unpair_peer_id = None;
            }
            if st.editing_grant_peer_id.as_deref() == Some(host_id.as_str()) {
                st.editing_grant_peer_id = None;
                st.editing_grant_error = None;
            }
            st.feedback = Some((false, format!("已永久解除与 {host_id} 的配对")));
            dirty = true;
        }
        CoreEvent::PairedPeerRevocationUpdated {
            host_id, revoked, ..
        } => {
            let mut st = runtime.peers.borrow_mut();
            if st.pending_revoke_peer_id.as_deref() == Some(host_id.as_str()) {
                st.pending_revoke_peer_id = None;
            }
            st.feedback = Some((
                false,
                if *revoked {
                    format!("已吊销远程主机 {host_id}")
                } else {
                    format!("已恢复远程主机 {host_id} 的信任")
                },
            ));
            dirty = true;
        }
        CoreEvent::Error { operation, message } => {
            let mut st = runtime.peers.borrow_mut();
            if operation.contains("PeerRelay") {
                st.relay_url_guard.on_submit_failed();
                st.feedback = Some((true, format!("中继配置失败：{message}")));
                dirty = true;
            } else if operation.contains("McpBridge") {
                st.mcp_port_guard.on_submit_failed();
                st.feedback = Some((true, format!("MCP 网关操作失败：{message}")));
                dirty = true;
            } else if operation.contains("UpdatePeerGrant") {
                st.editing_grant_error = Some(message.clone());
                st.feedback = Some((true, format!("保存权限失败：{message}")));
                let is_conflict =
                    message.contains("version_conflict") || message.contains("版本冲突");
                if is_conflict {
                    st.editing_grant_needs_version_resync = true;
                }
                drop(st);
                if is_conflict {
                    runtime.bump_peer_resync();
                }
                dirty = true;
            } else if operation.contains("Pairing") || operation.contains("Peer") {
                st.feedback = Some((true, format!("跨机互联错误：{message}")));
                dirty = true;
            }
        }
        CoreEvent::AgyQuotaUpdated { .. }
        | CoreEvent::CodexRateLimitsUpdated(_)
        | CoreEvent::InitialStateLoaded(_) => {
            if ui.signals.settings_open.get_untracked()
                && ui.signals.settings_section.get_untracked() == SettingsSection::Usage
            {
                runtime.usage.borrow_mut().pending_quota_requery = true;
                runtime.bump_usage_requery();
                dirty = true;
            }
        }
        _ => {}
    }

    if dirty {
        runtime.bump_local();
    }
}

struct LiveSettingsExtraPort;

impl SettingsExtraPagesPort for LiveSettingsExtraPort {
    fn render_extra_section(&self, cx: &FeatureCtx, section: SettingsExtraSection) -> AnyElement {
        let runtime = runtime_for_store(&cx.store);
        let cx_dyn = cx.clone();
        dynamic(move || {
            let _ = runtime.local_rev.get();
            let _ = cx_dyn.store.signals.theme_mode.get();
            let theme = current_theme();
            match section {
                SettingsExtraSection::Peers => render_peers_page(&cx_dyn, &runtime, &theme),
                SettingsExtraSection::Usage => render_usage_page(&cx_dyn, &runtime, &theme),
                SettingsExtraSection::Monitor => render_monitor_page(&cx_dyn, &runtime, &theme),
            }
        })
        .into_element()
    }
}

/// Returns WO-215's live [`SettingsExtraPagesPort`] implementation consumed by `214`.
pub fn settings_extra_pages_port() -> Rc<dyn SettingsExtraPagesPort> {
    Rc::new(LiveSettingsExtraPort)
}
