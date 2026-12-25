//! Comprehensive unit tests for WO-215 (`features/settings_extra/**`).
//!
//! Covers:
//! - Peers grant granularity (single-workspace, engine/model whitelist, `allow_read_file_bytes`
//!   opt-in reset), revoke & unpair secondary confirmation state machine, custom public address
//!   validation, channel transport resolution, non-leaking `sbpair2:` preview, and MCP Gateway.
//! - ISO/IEC 18004 QR Code matrix generation and NSH canvas painter rendering.
//! - Usage analytics strictly reusing `features::composer::estimate_quota` and
//!   `crate::platform_open` local time helpers, date presets, precision, drill/sort, and SQLite.
//! - Monitor strict 5s polling lifecycle (active ONLY when Settings window open + Monitor section
//!   + enabled; immediate cancel & reset on section switch or window close; topbar isolation).
//! - Static audits across all production files: zero `< 15px` UI font sizes and zero
//!   `unwrap`/`expect`/`panic`/`todo`.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::rc::Rc;
use std::time::Duration;

use nsh_core::element::create_root;
use nsh_core::element::reactive::Runtime;
use nsh_core::prelude::*;
use workbench_core::command::{CoreEvent, SendDisposition, UiCommand};
use workbench_core::layout::WindowChromeMode;
use workbench_core::mcp_bridge::McpBridgeStatusSnapshot;
use workbench_core::model::{
    AgyQuotaSnapshot, CodexRateLimitWindow, CodexRateLimitsSnapshot, HarnessKind,
    InitialStoreSnapshot, QuotaBucket, QuotaPeriodKind, ThreadSearchPage, WorkbenchStore,
};
use workbench_core::peer::{
    HostIdentity, PAIRING_V2_PREFIX, PAIRING_V2_VERSION, PairingV2Payload, PairingV2Summary,
    PeerCapabilities, PeerCapabilityKind, PeerGrantDraft, PeerPermissionGrant,
    SharedWorkspaceRecord, encode_pairing_v2_code, generate_pairing_v2_secret_hex,
};
use workbench_core::theme::ThemeMode;
use workbench_core::usage_analytics::{
    BucketPrecision, Connection, UsageAgg, UsageFilter, UsageQuery, ensure_usage_ledger_schema,
};

use crate::bridge::dispatch::handle_intent;
use crate::contracts::{
    FeatureCtx, SettingsExtraSection, UiIntent, UiPreferencePatch, WindowScope,
};
use crate::features::build_feature_ports;
use crate::features::composer::{
    QuotaWindowUsageSample, build_agy_quota_backcalc_specs, build_codex_quota_backcalc_specs,
    estimate_quota,
};
use crate::platform_open::LocalDateTime;
use crate::shell::should_poll_topbar_memory;
use crate::store::{PermissionedPairingCodePayload, UiStore};
use crate::theme::{ToastTone, UiPreferences};
use crate::window::SettingsSection;

use super::monitor::{
    MONITOR_POLL_INTERVAL, MonitorLiveCoordinator, cancel_and_reset_monitor_live,
    effective_monitor_live_enabled, format_local_hms, should_poll_monitor_live,
    toggle_monitor_live,
};
use super::peers::{
    DraftFieldGuard, PairingCodePreview, PeerGrantDraftState, PeerGrantPreset, PeerShareChannel,
    PeersPageState, active_permissioned_invite, build_mcp_dot_subscription_prompt,
    build_mcp_generic_client_json, confirm_revoke_peer, confirm_unpair_peer,
    format_mcp_endpoint_url, format_mcp_tailscale_funnel_command,
    generate_permissioned_pairing_code, invalidate_active_permissioned_invite,
    is_permissioned_invite_active, mask_mcp_bearer_token, parse_pairing_code_preview,
    resolve_channel_pairing_transport, restore_revoked_peer, save_custom_public_addr,
    save_mcp_bridge_port, save_peer_relay_url, select_peer_share_channel,
    should_run_any_pairing_countdown, toggle_remote_access_enabled, validate_custom_public_addr,
    validate_mcp_bridge_port,
};
use super::qr::{QrCode, build_qr_canvas_painter};
use super::usage::{
    USAGE_DAY_MS, UsagePreset, UsageSelection, UsageSort, UsageSortColumn, UsageTab,
    agy_quota_backcalc_key, codex_quota_backcalc_key, compute_usage_quota_backcalc_summary,
    compute_usage_range, drill_usage_filter, format_local_ymd_from_wall_ms, format_usage_cost,
    hour_precision_allowed, load_usage_report_from_conn, local_month_start_wall_ms,
    local_tz_offset_secs_at, query_quota_samples_in_conn, recommend_precision, resolve_precision,
};
use super::{install, runtime_for_store, settings_extra_pages_port};

struct TestHarness {
    owner: Owner,
    cx: FeatureCtx,
    sent_commands: Rc<RefCell<Vec<UiCommand>>>,
}

impl Drop for TestHarness {
    fn drop(&mut self) {
        self.owner.dispose();
    }
}

impl TestHarness {
    fn run(model: WorkbenchStore, f: impl FnOnce(&Self)) {
        Self::run_with_prefs(model, UiPreferences::default(), f);
    }

    fn run_with_prefs(model: WorkbenchStore, prefs: UiPreferences, f: impl FnOnce(&Self)) {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let sent_commands = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
        let sent_for_root = Rc::clone(&sent_commands);
        let mut cx_opt: Option<FeatureCtx> = None;
        let (owner, ()) = create_root(|| {
            let store = Rc::new(UiStore::new(
                model,
                None,
                prefs,
                ThemeMode::Dark,
                WindowChromeMode::Native,
                1440.0,
                900.0,
                false,
                None,
                false,
                false,
            ));
            let sent_clone = Rc::clone(&sent_for_root);
            *store.command_sink.borrow_mut() = Some(Rc::new(move |cmd: UiCommand| {
                sent_clone.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }));

            let ports = Rc::new(build_feature_ports(
                Rc::clone(&store.event_observers),
                Rc::clone(&store.intent_handlers),
                Rc::clone(&*store.preflight_review.borrow()),
                Rc::clone(&store.settings_close_interceptors),
                Rc::clone(&store.focus_consumers),
            ));
            let store_emit = Rc::clone(&store);
            let cx = FeatureCtx {
                store,
                emit: Rc::new(move |intent: UiIntent| match intent {
                    UiIntent::UpdatePreferencePatch(patch) => {
                        let mut next_prefs = store_emit.preferences.get_untracked();
                        let mut stop_peer = false;
                        match patch {
                            UiPreferencePatch::RemoteAccessEnabled(enabled) => {
                                next_prefs.remote_access_enabled = enabled;
                                stop_peer = !enabled;
                            }
                            UiPreferencePatch::PeerShareChannel(ch) => {
                                next_prefs.peer_share_channel = ch;
                            }
                            UiPreferencePatch::CustomPublicAddr(addr) => {
                                next_prefs.custom_public_addr = addr;
                            }
                            other => {
                                handle_intent(&store_emit, UiIntent::UpdatePreferencePatch(other));
                                return;
                            }
                        }
                        store_emit.preferences.set(next_prefs);
                        let rev = store_emit
                            .signals
                            .peers_rev
                            .get_untracked()
                            .saturating_add(1);
                        store_emit.signals.peers_rev.set(rev);
                        if stop_peer {
                            handle_intent(
                                &store_emit,
                                UiIntent::DispatchCore(Box::new(UiCommand::StopPeerServer)),
                            );
                        }
                    }
                    other => handle_intent(&store_emit, other),
                }),
                ports,
                window_scope: WindowScope::Settings,
            };
            install(&cx);
            cx_opt = Some(cx);
        });
        let cx = cx_opt.expect("test FeatureCtx created");
        let harness = Self {
            owner,
            cx,
            sent_commands,
        };
        f(&harness);
    }

    fn take_commands(&self) -> Vec<UiCommand> {
        std::mem::take(&mut *self.sent_commands.borrow_mut())
    }
}

fn empty_initial_snapshot() -> InitialStoreSnapshot {
    InitialStoreSnapshot {
        projects: Vec::new(),
        threads_page: ThreadSearchPage {
            query: String::new(),
            inbox_only: false,
            threads: Vec::new(),
            results: Vec::new(),
            total_matches: 0,
            page: 0,
            page_size: 20,
            has_more: false,
        },
        drafts: BTreeMap::new(),
        draft_payloads: BTreeMap::new(),
        native_session_files: BTreeMap::new(),
        thread_worktrees: BTreeMap::new(),
        thread_forks: BTreeMap::new(),
        background_host_mode: false,
        long_session_policy: Default::default(),
        long_session_enabled_threads: Vec::new(),
        local_host_identity: None,
        paired_peers: Vec::new(),
        shared_workspaces: Vec::new(),
        peer_relay_url: None,
        mcp_bridge: Default::default(),
        agy_workspace_commands: BTreeMap::new(),
        slash_templates: Vec::new(),
        harness_defaults: BTreeMap::new(),
    }
}

fn sample_invite(invite_id: &str, expires_at_ms: i64) -> PermissionedPairingCodePayload {
    PermissionedPairingCodePayload {
        invite_id: invite_id.to_owned(),
        code: format!("sbpair2:sample-{invite_id}"),
        expires_at_ms,
        grant_digest: "deadbeef".repeat(8),
    }
}

fn store_with_shared_workspaces() -> WorkbenchStore {
    let mut store = WorkbenchStore::empty_state();
    store.shared_workspaces = vec![
        SharedWorkspaceRecord {
            shared_workspace_id: "sws-alpha".to_owned(),
            project_id: "proj-alpha".to_owned(),
            enabled: true,
            updated_at_ms: 1_700_000_000_000,
        },
        SharedWorkspaceRecord {
            shared_workspace_id: "sws-beta".to_owned(),
            project_id: "proj-beta".to_owned(),
            enabled: true,
            updated_at_ms: 1_700_000_000_000,
        },
    ];
    store
}

// =========================================================================
// 1. Peers Grant Granularity, Revoke/Remove State Machine & MCP Gateway
// =========================================================================

#[test]
fn peers_grant_single_workspace_granularity_and_file_bytes_opt_in_reset() {
    let store = store_with_shared_workspaces();
    let mut draft = PeerGrantDraftState::default();
    assert!(!draft.restricted);
    assert!(!draft.capabilities.allow_read_file_bytes);

    // Default full-open covers all enabled shared workspaces.
    let full = draft
        .validate_for_store(&store)
        .expect("full-open draft validates");
    assert_eq!(full.allowed_workspace_ids, vec!["sws-alpha", "sws-beta"]);

    // Switching to restricted seeds workspaces and keeps allow_read_file_bytes off.
    draft.set_restricted(true, &store);
    assert!(draft.restricted);
    assert!(!draft.capabilities.allow_read_file_bytes);

    // Opt-in file bytes, then narrow to a single workspace: opt-in MUST reset.
    draft.toggle_capability(PeerCapabilityKind::ReadFileBytes);
    assert!(draft.capabilities.allow_read_file_bytes);
    draft.toggle_workspace("sws-beta");
    assert!(!draft.capabilities.allow_read_file_bytes);
    assert_eq!(draft.selected_workspace_ids.len(), 1);
    assert!(draft.selected_workspace_ids.contains("sws-alpha"));

    // Apply read-only preset + validate single-workspace restricted grant.
    draft.apply_preset(PeerGrantPreset::ReadOnly);
    assert!(!draft.capabilities.allow_send);
    assert!(!draft.capabilities.allow_read_file_bytes);
    let core_draft = draft
        .validate_for_store(&store)
        .expect("single-workspace restricted grant validates");
    assert_eq!(core_draft.allowed_workspace_ids, vec!["sws-alpha"]);

    // Manual model validation rejects control chars and empty IDs.
    assert!(draft.add_manual_model(HarnessKind::Codex, "   ").is_err());
    assert!(
        draft
            .add_manual_model(HarnessKind::Codex, "bad\nmodel")
            .is_err()
    );
    assert!(
        draft
            .add_manual_model(HarnessKind::Codex, "gpt-5.4-custom")
            .is_ok()
    );

    // Revoked persisted grant MUST clear allow_read_file_bytes upon re-editing.
    let mut models = BTreeMap::new();
    models.insert(HarnessKind::Codex, vec!["gpt-5.4".to_owned()]);
    let revoked_grant = PeerPermissionGrant {
        peer_id: "peer-1".to_owned(),
        grant_id: "g-1".to_owned(),
        bound_fp: "a".repeat(64),
        version: 2,
        source_invite_id: None,
        allowed_workspace_ids: vec!["sws-alpha".to_owned()],
        allowed_harnesses: vec![HarnessKind::Codex],
        allowed_models: models,
        capabilities: PeerCapabilities::all().with_read_file_bytes(true),
        expires_at_ms: None,
        revoked_at_ms: Some(1_700_000_001_000),
        updated_at_ms: 1_700_000_001_000,
    };
    let reopened = PeerGrantDraftState::from_grant(&revoked_grant);
    assert!(!reopened.capabilities.allow_read_file_bytes);
}

#[test]
fn peers_revoke_and_remove_secondary_confirmation_state_machine() {
    TestHarness::run(store_with_shared_workspaces(), |h| {
        let rt = runtime_for_store(&h.cx.store);

        // Requesting revoke opens confirmation and does NOT dispatch immediately.
        rt.peers
            .borrow_mut()
            .request_revoke_peer("host-alpha".to_owned());
        assert_eq!(
            rt.peers.borrow().pending_revoke_peer_id.as_deref(),
            Some("host-alpha")
        );
        assert!(h.take_commands().is_empty());

        // Switching to unpair confirmation clears revoke confirmation (mutually exclusive).
        rt.peers
            .borrow_mut()
            .request_unpair_peer("host-alpha".to_owned());
        assert_eq!(rt.peers.borrow().pending_revoke_peer_id, None);
        assert_eq!(
            rt.peers.borrow().pending_unpair_peer_id.as_deref(),
            Some("host-alpha")
        );

        // Esc consumes pending unpair confirmation without dispatching removal.
        assert!(rt.peers.borrow_mut().consume_escape());
        assert_eq!(rt.peers.borrow().pending_unpair_peer_id, None);
        assert!(h.take_commands().is_empty());

        // Confirming revoke dispatches SetPairedPeerRevoked(revoked=true).
        rt.peers
            .borrow_mut()
            .request_revoke_peer("host-alpha".to_owned());
        confirm_revoke_peer(&h.cx, &rt, "host-alpha".to_owned());
        assert_eq!(rt.peers.borrow().pending_revoke_peer_id, None);
        assert_eq!(
            h.take_commands(),
            vec![UiCommand::SetPairedPeerRevoked {
                host_id: "host-alpha".to_owned(),
                revoked: true,
            }]
        );

        // Restoring dispatches SetPairedPeerRevoked(revoked=false).
        restore_revoked_peer(&h.cx, &rt, "host-alpha".to_owned());
        assert_eq!(
            h.take_commands(),
            vec![UiCommand::SetPairedPeerRevoked {
                host_id: "host-alpha".to_owned(),
                revoked: false,
            }]
        );

        // Confirming unpair dispatches RemovePairedPeer and clears any open inline grant editor.
        rt.peers.borrow_mut().editing_grant_peer_id = Some("host-alpha".to_owned());
        rt.peers
            .borrow_mut()
            .request_unpair_peer("host-alpha".to_owned());
        confirm_unpair_peer(&h.cx, &rt, "host-alpha".to_owned());
        assert_eq!(rt.peers.borrow().pending_unpair_peer_id, None);
        assert_eq!(rt.peers.borrow().editing_grant_peer_id, None);
        assert_eq!(
            h.take_commands(),
            vec![UiCommand::RemovePairedPeer {
                host_id: "host-alpha".to_owned(),
            }]
        );
    });
}

#[test]
fn peers_custom_addr_channel_transport_and_draft_guard() {
    assert_eq!(
        validate_custom_public_addr("my.host.com:47821").as_deref(),
        Ok("my.host.com:47821")
    );
    assert_eq!(
        validate_custom_public_addr("[2001:db8::1]:47821").as_deref(),
        Ok("[2001:db8::1]:47821")
    );
    assert!(validate_custom_public_addr("").is_err());
    assert!(validate_custom_public_addr("wss://my.host.com:443").is_err());
    assert!(validate_custom_public_addr("my.host.com:0").is_err());
    assert!(validate_custom_public_addr("my host.com:443").is_err());

    // LAN rejects wildcard addresses.
    assert!(
        resolve_channel_pairing_transport(
            PeerShareChannel::Lan,
            Some("0.0.0.0:41234"),
            None,
            &[],
            None,
        )
        .is_err()
    );
    assert_eq!(
        resolve_channel_pairing_transport(
            PeerShareChannel::Lan,
            Some("192.168.1.50:41234"),
            None,
            &[],
            None,
        )
        .expect("reachable LAN"),
        (Some(vec!["192.168.1.50:41234".to_owned()]), Some(None))
    );

    // Tailscale builds endpoints using discovered Tailnet IPs.
    assert!(
        resolve_channel_pairing_transport(PeerShareChannel::Tailscale, None, None, &[], None)
            .is_err()
    );
    assert_eq!(
        resolve_channel_pairing_transport(
            PeerShareChannel::Tailscale,
            Some("100.64.0.1:41234"),
            None,
            &["100.88.1.2".to_owned()],
            None,
        )
        .expect("tailscale endpoints"),
        (Some(vec!["100.88.1.2:41234".to_owned()]), Some(None))
    );

    // DraftFieldGuard preserves newer local edits when an older external snapshot arrives.
    let mut guard = DraftFieldGuard::new("wss://old.example".to_owned());
    guard.on_user_edit("wss://new.example".to_owned());
    assert!(guard.is_dirty());
    assert!(!guard.on_external_update("wss://old.example".to_owned()));
    assert_eq!(guard.draft(), "wss://new.example");
}

#[test]
fn peers_pairing_preview_and_mcp_gateway_never_leak_secrets() {
    let host = HostIdentity::generate_ephemeral().expect("host identity");
    let secret = generate_pairing_v2_secret_hex().expect("secret");
    let mut allowed_models = BTreeMap::new();
    allowed_models.insert(HarnessKind::Codex, vec!["gpt-5.4".to_owned()]);
    let draft = PeerGrantDraft {
        allowed_workspace_ids: vec!["sws-alpha".to_owned()],
        allowed_harnesses: vec![HarnessKind::Codex],
        allowed_models,
        capabilities: PeerCapabilities::read_only(),
        expires_at_ms: None,
    };
    let payload = PairingV2Payload {
        version: PAIRING_V2_VERSION,
        invite_id: "inv-wo215-1".to_owned(),
        secret: secret.clone(),
        issuer_host_id: host.host_id().to_owned(),
        issuer_display_name: "Studio-Win".to_owned(),
        issuer_fp: host.cert_sha256().to_owned(),
        endpoints: vec!["100.64.10.25:41234".to_owned()],
        relay_url: Some("wss://relay.example.com".to_owned()),
        expires_at_ms: 2_000_000_000_000,
        summary: PairingV2Summary::from_draft(&draft),
        grant_digest: draft.digest_hex(),
    };
    let code = encode_pairing_v2_code(&payload).expect("encode sbpair2");

    let preview = parse_pairing_code_preview(&code, 1_900_000_000_000);
    let debug_str = format!("{preview:?}");
    assert!(!debug_str.contains(&secret));
    match preview {
        PairingCodePreview::ValidV2 {
            workspace_count,
            harness_count,
            expired,
            ..
        } => {
            assert_eq!(workspace_count, 1);
            assert_eq!(harness_count, 1);
            assert!(!expired);
        }
        other => panic!("expected ValidV2 preview, got {other:?}"),
    }

    let expired_preview = parse_pairing_code_preview(&code, 2_000_000_000_001);
    assert!(matches!(
        expired_preview,
        PairingCodePreview::ValidV2 { expired: true, .. }
    ));

    // MCP gateway validation & secret masking.
    assert_eq!(validate_mcp_bridge_port("41235"), Ok(41235));
    assert!(validate_mcp_bridge_port("80").is_err());
    assert!(validate_mcp_bridge_port("0").is_err());
    assert_eq!(format_mcp_endpoint_url(41235), "http://127.0.0.1:41235/mcp");
    assert_eq!(
        format_mcp_tailscale_funnel_command(41235),
        "tailscale funnel 41235"
    );
    let fake_token = "sb_tok_9999888877776666abcd";
    let masked = mask_mcp_bearer_token(fake_token);
    assert!(!masked.contains("99998888"));
    assert!(masked.ends_with("abcd"));
    assert!(!build_mcp_dot_subscription_prompt().contains(fake_token));
    assert!(build_mcp_generic_client_json(41235).contains("<YOUR_TOKEN>"));

    // Leaving Peers clears sensitive visibility flags.
    let mut state = PeersPageState::default();
    state.mcp_token_revealed = true;
    state.pending_rotate_mcp_token = true;
    state.qr_revealed = true;
    state.request_revoke_peer("peer-x".to_owned());
    state.on_leave_or_close();
    assert!(!state.mcp_token_revealed);
    assert!(!state.pending_rotate_mcp_token);
    assert!(!state.qr_revealed);
    assert!(state.pending_revoke_peer_id.is_none());
}

// =========================================================================
// 2. QR Code Matrix Generation & NSH Canvas Painter
// =========================================================================

fn assert_finder_pattern_intact(qr: &QrCode, top_x: usize, top_y: usize) {
    for dy in 0..7usize {
        for dx in 0..7usize {
            let expected_dark = dx == 0
                || dx == 6
                || dy == 0
                || dy == 6
                || ((2..=4).contains(&dx) && (2..=4).contains(&dy));
            assert_eq!(
                qr.get(top_x + dx, top_y + dy),
                expected_dark,
                "finder mismatch at ({}, {})",
                top_x + dx,
                top_y + dy
            );
        }
    }
}

#[test]
fn qr_matrix_encodes_sbpair2_payload_and_builds_canvas_painter() {
    let host = HostIdentity::generate_ephemeral().expect("host identity");
    let secret = generate_pairing_v2_secret_hex().expect("secret");
    let mut allowed_models = BTreeMap::new();
    allowed_models.insert(HarnessKind::Codex, vec!["gpt-5.4".to_owned()]);
    allowed_models.insert(HarnessKind::Agy, vec!["gemini-2.5-pro".to_owned()]);
    let draft = PeerGrantDraft {
        allowed_workspace_ids: vec!["sws-alpha".to_owned(), "sws-beta".to_owned()],
        allowed_harnesses: vec![HarnessKind::Codex, HarnessKind::Agy],
        allowed_models,
        capabilities: PeerCapabilities::read_only(),
        expires_at_ms: None,
    };
    let payload = PairingV2Payload {
        version: PAIRING_V2_VERSION,
        invite_id: "inv-qr-wo215".to_owned(),
        secret,
        issuer_host_id: host.host_id().to_owned(),
        issuer_display_name: "SchrodingerBox NSH".to_owned(),
        issuer_fp: host.cert_sha256().to_owned(),
        endpoints: vec!["100.64.10.25:41234".to_owned()],
        relay_url: Some("wss://relay.schrodingerbox.example/ws".to_owned()),
        expires_at_ms: 1_900_000_000_000,
        summary: PairingV2Summary::from_draft(&draft),
        grant_digest: draft.digest_hex(),
    };
    let code = encode_pairing_v2_code(&payload).expect("encode sbpair2");
    assert!(code.starts_with(PAIRING_V2_PREFIX));

    let qr = QrCode::encode(code.as_bytes()).expect("encode QR");
    let expected_size = 21 + 4 * (qr.version() as usize - 1);
    assert_eq!(qr.size(), expected_size);
    assert!((1..=25).contains(&qr.version()));

    assert_finder_pattern_intact(&qr, 0, 0);
    assert_finder_pattern_intact(&qr, qr.size() - 7, 0);
    assert_finder_pattern_intact(&qr, 0, qr.size() - 7);
    assert!(qr.get(8, qr.size() - 8));
    assert!(!qr.get(qr.size(), qr.size()));

    for i in 8..qr.size() - 8 {
        assert_eq!(qr.get(i, 6), i.is_multiple_of(2));
        assert_eq!(qr.get(6, i), i.is_multiple_of(2));
    }

    // Verify NSH canvas painter builds cleanly without panicking.
    let _painter = build_qr_canvas_painter(&qr, 236.0, 236.0);
}

// =========================================================================
// 3. Usage Analytics (Reusing `composer::estimate_quota` + `platform_open`)
// =========================================================================

#[test]
fn usage_reuses_composer_estimate_quota_for_5h_and_weekly_windows() {
    let codex = CodexRateLimitsSnapshot {
        plan_type: Some("Pro".to_owned()),
        primary: Some(CodexRateLimitWindow {
            used_percent: Some(25),
            window_duration_mins: Some(300),
            resets_at: Some(1_700_010_000),
        }),
        secondary: Some(CodexRateLimitWindow {
            used_percent: Some(50),
            window_duration_mins: Some(10_080),
            resets_at: Some(1_700_500_000),
        }),
        ..Default::default()
    };
    let agy_bucket_5h = QuotaBucket {
        id: "b-5h".to_owned(),
        group_name: Some("Gemini Models".to_owned()),
        group_order: 0,
        window: "5h".to_owned(),
        period: QuotaPeriodKind::FiveHour,
        remaining_permille: 800,
        used_percent: 20,
        remaining_percent: 80,
        reset_time: Some("2026-12-25T20:00:00Z".to_owned()),
        description: None,
    };
    let agy_bucket_low = QuotaBucket {
        id: "b-week".to_owned(),
        group_name: Some("Claude and GPT Models".to_owned()),
        group_order: 1,
        window: "weekly".to_owned(),
        period: QuotaPeriodKind::Weekly,
        remaining_permille: 1000,
        used_percent: 0,
        remaining_percent: 100,
        reset_time: None,
        description: None,
    };
    let agy = AgyQuotaSnapshot {
        buckets: vec![agy_bucket_5h.clone(), agy_bucket_low.clone()],
        fetched_at_ms: 1_700_000_000_000,
        description: None,
        source: "test".to_owned(),
    };

    let mut samples = BTreeMap::new();
    samples.insert(
        codex_quota_backcalc_key("primary"),
        QuotaWindowUsageSample {
            cost_micros: 2_500_000, // $2.50 at 25% -> $10 total, $7.5 remaining
            tokens: 50_000,
        },
    );
    samples.insert(
        codex_quota_backcalc_key("secondary"),
        QuotaWindowUsageSample {
            cost_micros: 15_000_000, // $15 at 50% -> $30 total, $15 remaining
            tokens: 300_000,
        },
    );
    samples.insert(
        agy_quota_backcalc_key(&agy_bucket_5h),
        QuotaWindowUsageSample {
            cost_micros: 4_000_000, // $4 at 20% -> $20 total, $16 remaining
            tokens: 80_000,
        },
    );

    let summary =
        compute_usage_quota_backcalc_summary(Some(&agy), Some(&codex), &samples, 1_700_000_000);
    assert!(summary.has_any_account_snapshot);
    assert_eq!(summary.five_hour_rows.len(), 2);
    assert_eq!(summary.weekly_rows.len(), 2);

    // Must match `features::composer::estimate_quota` byte-for-byte.
    let expected_codex_5h = estimate_quota(25.0, 75.0, 2.5, 50_000);
    assert_eq!(summary.five_hour_rows[0].estimate, expected_codex_5h);

    let expected_agy_5h = estimate_quota(20.0, 80.0, 4.0, 80_000);
    assert_eq!(summary.five_hour_rows[1].estimate, expected_agy_5h);

    let expected_codex_week = estimate_quota(50.0, 50.0, 15.0, 300_000);
    assert_eq!(summary.weekly_rows[0].estimate, expected_codex_week);

    // 0% used must honestly stay `None` ("反推待采样").
    assert!(summary.weekly_rows[1].estimate.is_none());

    // Cross-assert `usage` backcalc cache keys match `features::composer::build_*_quota_backcalc_specs` (`P2-8`).
    let codex_specs = build_codex_quota_backcalc_specs(&codex, 1_700_000_000_000);
    assert!(
        codex_specs
            .iter()
            .any(|s| s.cache_key == codex_quota_backcalc_key("primary"))
    );
    assert!(
        codex_specs
            .iter()
            .any(|s| s.cache_key == codex_quota_backcalc_key("secondary"))
    );
    let agy_specs = build_agy_quota_backcalc_specs(&agy, 1_700_000_000_000);
    assert!(
        agy_specs
            .iter()
            .any(|s| s.cache_key == agy_quota_backcalc_key(&agy_bucket_5h))
    );
}

#[test]
fn usage_local_time_aggregation_presets_precision_drill_and_sqlite_report() {
    // Host timezone offset via `platform_open` stays within real-world bounds (-14h..=+14h).
    let offset = local_tz_offset_secs_at(1_700_000_000);
    assert!((-14 * 3600..=14 * 3600).contains(&offset));

    let dt = LocalDateTime {
        year: 2026,
        month: 12,
        day: 25,
        hour: 9,
        minute: 5,
        second: 3,
    };
    assert_eq!(format_local_hms(dt), "09:05:03");
    let month_wall = local_month_start_wall_ms(dt);
    assert_eq!(format_local_ymd_from_wall_ms(month_wall), "2026-12-01");

    // Date range presets & custom inclusive end.
    let now = 40 * USAGE_DAY_MS + USAGE_DAY_MS / 2;
    let bounds = |preset, custom| {
        compute_usage_range(preset, custom, now, 31 * USAGE_DAY_MS, 3 * USAGE_DAY_MS + 1)
    };
    assert_eq!(bounds(UsagePreset::Today, None), [40 * USAGE_DAY_MS, now]);
    assert_eq!(bounds(UsagePreset::Week, None), [34 * USAGE_DAY_MS, now]);
    assert_eq!(bounds(UsagePreset::Thirty, None), [11 * USAGE_DAY_MS, now]);
    assert_eq!(
        bounds(UsagePreset::ThisMonth, None),
        [31 * USAGE_DAY_MS, now]
    );
    assert_eq!(bounds(UsagePreset::All, None), [3 * USAGE_DAY_MS, now]);
    assert_eq!(
        bounds(
            UsagePreset::Custom,
            Some([20 * USAGE_DAY_MS, 23 * USAGE_DAY_MS])
        ),
        [20 * USAGE_DAY_MS, 24 * USAGE_DAY_MS]
    );

    // Precision rules match Core `UsageQuery::validate`.
    assert_eq!(recommend_precision(2 * USAGE_DAY_MS), BucketPrecision::Hour);
    assert_eq!(
        recommend_precision(2 * USAGE_DAY_MS + 1),
        BucketPrecision::Day
    );
    assert_eq!(recommend_precision(91 * USAGE_DAY_MS), BucketPrecision::Day);
    assert_eq!(
        recommend_precision(91 * USAGE_DAY_MS + 1),
        BucketPrecision::Month
    );
    for span in [31 * USAGE_DAY_MS, 31 * USAGE_DAY_MS + 1] {
        let q = UsageQuery {
            start_ms: 0,
            end_ms: span,
            tz_offset_secs: 0,
            precision: BucketPrecision::Hour,
            filter: UsageFilter::default(),
        };
        assert_eq!(hour_precision_allowed(span), q.validate().is_ok());
        assert_eq!(
            resolve_precision(span, Some(BucketPrecision::Hour)),
            if span == 31 * USAGE_DAY_MS {
                BucketPrecision::Hour
            } else {
                BucketPrecision::Day
            }
        );
    }

    // Drill-down & sort & missing price formatting.
    let mut filter = UsageFilter::default();
    assert_eq!(
        drill_usage_filter(&mut filter, UsageTab::Harness, "codex"),
        UsageTab::Model
    );
    assert_eq!(
        drill_usage_filter(&mut filter, UsageTab::Model, "gpt-5.4"),
        UsageTab::Project
    );
    assert_eq!(
        drill_usage_filter(&mut filter, UsageTab::Model, "gpt-5.4"),
        UsageTab::Model
    );
    assert!(filter.model.is_none());

    let mut unpriced = UsageAgg {
        requests: 2,
        unpriced_requests: 2,
        ..Default::default()
    };
    assert_eq!(format_usage_cost(&unpriced), "未定价");
    unpriced.unpriced_requests = 1;
    unpriced.cost_micros = 1_250_000;
    assert_eq!(format_usage_cost(&unpriced), "$1.25*");

    let mut sort = UsageSort::default();
    let low = UsageAgg {
        cost_micros: 1,
        requests: 3,
        ..Default::default()
    };
    let high = UsageAgg {
        cost_micros: 2,
        requests: 2,
        ..Default::default()
    };
    assert!(sort.compare(&low, &high).is_gt());
    sort.toggle(UsageSortColumn::Cost);
    assert!(sort.compare(&low, &high).is_lt());

    // In-memory SQLite ledger report + stacked harness parity + quota window query.
    let mut conn = Connection::open_in_memory().expect("in-memory sqlite");
    ensure_usage_ledger_schema(&conn).expect("usage schema");
    conn.execute_batch(
        "
        INSERT INTO usage_sources(id,harness,path) VALUES (1,'codex','a'),(2,'pi','b');
        INSERT INTO usage_events(source_id,native_session,seq,ts_ms,harness,model,
            input_uncached,output,cost_micros) VALUES
            (1,'a',1,1700000000000,'codex','gpt-5.4',10,4,100),
            (2,'b',1,1700000000000,'pi','claude-sonnet',5,6,NULL),
            (2,'b',2,1700003600000,'pi','claude-sonnet',2,3,30);
    ",
    )
    .expect("seed usage events");

    let report = load_usage_report_from_conn(
        &mut conn,
        UsageSelection {
            manual: Some(BucketPrecision::Hour),
            ..Default::default()
        },
        1_700_004_000_000,
    )
    .expect("load usage report");
    assert_eq!(report.series.len(), 2);
    assert_eq!(report.data.totals.total_tokens(), 30);
    assert_eq!(report.data.totals.unpriced_requests, 1);
    for (i, b) in report.data.buckets.iter().enumerate() {
        for col in [UsageSortColumn::Tokens, UsageSortColumn::Cost] {
            let sum: u64 = report.series.iter().map(|s| col.value(&s[i])).sum();
            assert_eq!(sum, col.value(&b.agg));
        }
    }

    let codex_snap = CodexRateLimitsSnapshot {
        plan_type: None,
        primary: Some(CodexRateLimitWindow {
            used_percent: Some(10),
            window_duration_mins: Some(300),
            resets_at: Some(1_700_010_000),
        }),
        secondary: None,
        ..Default::default()
    };
    let queried = query_quota_samples_in_conn(&conn, None, Some(&codex_snap), 1_700_004_000_000);
    assert_eq!(
        queried
            .get(&codex_quota_backcalc_key("primary"))
            .map(|s| (s.cost_micros, s.tokens)),
        Some((100, 14))
    );
}

// =========================================================================
// 4. Monitor Strict 5s Polling Lifecycle & Isolation
// =========================================================================

#[test]
fn monitor_5s_polling_lifecycle_and_immediate_reset_on_switch_or_close() {
    assert_eq!(MONITOR_POLL_INTERVAL, Duration::from_secs(5));
    assert!(!effective_monitor_live_enabled(
        false,
        SettingsSection::Monitor,
        true
    ));
    assert!(!effective_monitor_live_enabled(
        true,
        SettingsSection::Peers,
        true
    ));
    assert!(!effective_monitor_live_enabled(
        true,
        SettingsSection::Monitor,
        false
    ));
    assert!(effective_monitor_live_enabled(
        true,
        SettingsSection::Monitor,
        true
    ));

    // Pure coordinator check.
    let mut coord = MonitorLiveCoordinator::new();
    assert!(!coord.is_live_enabled());
    let (enabled_closed, _) = coord.toggle(false, SettingsSection::Monitor);
    assert!(!enabled_closed);
    let (enabled_wrong_sec, _) = coord.toggle(true, SettingsSection::Usage);
    assert!(!enabled_wrong_sec);
    let (enabled_ok, gen_active) = coord.toggle(true, SettingsSection::Monitor);
    assert!(enabled_ok);
    assert!(coord.reconcile_lifecycle(true, SettingsSection::Peers, false));
    assert!(!coord.is_live_enabled());
    assert_ne!(coord.poll_generation(), gen_active);

    // Full reactive `UiStore` + `install(cx)` lifecycle check.
    TestHarness::run(store_with_shared_workspaces(), |h| {
        let store = &h.cx.store;
        let rt = runtime_for_store(store);

        // 1. Default: settings closed -> toggling monitor live stays disabled.
        assert!(!toggle_monitor_live(&h.cx, &rt));
        assert!(!store.signals.monitor_live_enabled.get_untracked());
        assert!(!should_poll_monitor_live(store, true));
        assert!(h.take_commands().is_empty());

        // 2. Open Settings on Monitor & enable live polling.
        batch(|| {
            store.signals.settings_open.set(true);
            store.signals.settings_section.set(SettingsSection::Monitor);
        });
        assert!(toggle_monitor_live(&h.cx, &rt));
        assert!(store.signals.monitor_live_enabled.get_untracked());
        assert!(should_poll_monitor_live(store, true));
        let active_gen = rt.monitor.borrow().poll_generation();
        assert!(rt.monitor.borrow().should_dispatch_tick(store, active_gen));
        // Main topbar memory polling MUST yield while Monitor live is enabled.
        assert!(!should_poll_topbar_memory(store));
        assert!(
            h.take_commands()
                .iter()
                .any(|c| matches!(c, UiCommand::SampleMemoryTelemetry))
        );

        // 3. Switch away from Monitor -> Peers: IMMEDIATELY cancels & resets!
        store.signals.settings_section.set(SettingsSection::Peers);
        assert!(!store.signals.monitor_live_enabled.get_untracked());
        assert!(!rt.monitor.borrow().is_live_enabled());
        assert!(!rt.monitor.borrow().should_dispatch_tick(store, active_gen));

        // 4. Returning to Monitor does NOT auto-resume without user opt-in.
        store.signals.settings_section.set(SettingsSection::Monitor);
        assert!(!store.signals.monitor_live_enabled.get_untracked());
        assert!(!rt.monitor.borrow().is_live_enabled());

        // 5. Re-enable live, then close Settings window -> IMMEDIATELY cancels & resets!
        assert!(toggle_monitor_live(&h.cx, &rt));
        let gen2 = rt.monitor.borrow().poll_generation();
        assert!(store.signals.monitor_live_enabled.get_untracked());
        store.signals.settings_open.set(false);
        assert!(!store.signals.monitor_live_enabled.get_untracked());
        assert!(!rt.monitor.borrow().is_live_enabled());
        assert!(!rt.monitor.borrow().should_dispatch_tick(store, gen2));

        // 6. Explicit cancel helper and shutdown/automation guards.
        batch(|| {
            store.signals.settings_open.set(true);
            store.signals.settings_section.set(SettingsSection::Monitor);
        });
        assert!(toggle_monitor_live(&h.cx, &rt));
        *store.automation_disable_polling.borrow_mut() = true;
        assert!(!should_poll_monitor_live(store, true));
        *store.automation_disable_polling.borrow_mut() = false;
        assert!(cancel_and_reset_monitor_live(store, &rt));
        assert!(!store.signals.monitor_live_enabled.get_untracked());

        // 7. Render all 3 extra sections via `settings_extra_pages_port()` cleanly.
        let port = settings_extra_pages_port();
        let _peers_el = port.render_extra_section(&h.cx, SettingsExtraSection::Peers);
        let _usage_el = port.render_extra_section(&h.cx, SettingsExtraSection::Usage);
        let _monitor_el = port.render_extra_section(&h.cx, SettingsExtraSection::Monitor);
    });
}

// =========================================================================
// 5. Round-1 Review Regressions (P1-1, P1-2, P1-3, P2-1, P2-3, P2-4, P2-5, P2-6)
// =========================================================================

#[test]
fn p1_1_active_invite_invalidated_on_changes_and_hidden_when_cancelled_or_redeemed() {
    let mut prefs = UiPreferences::default();
    prefs.remote_access_enabled = true;
    prefs.peer_share_channel = PeerShareChannel::SelfHostedRelay.key().to_owned();

    TestHarness::run_with_prefs(store_with_shared_workspaces(), prefs, |h| {
        let store = &h.cx.store;
        let rt = runtime_for_store(store);
        let far_future = 4_102_444_800_000_i64; // 2100-01-01

        // Seed active invite `inv-1` and reveal QR.
        store.transient.borrow_mut().last_permissioned_pairing_code =
            Some(sample_invite("inv-1", far_future));
        rt.peers.borrow_mut().qr_revealed = true;
        assert!(active_permissioned_invite(store, &rt.peers.borrow()).is_some());

        // P2-5: Clicking the already-selected channel is a strict no-op.
        assert!(!select_peer_share_channel(
            &h.cx,
            &rt,
            PeerShareChannel::SelfHostedRelay
        ));
        assert!(h.take_commands().is_empty());
        assert!(rt.peers.borrow().qr_revealed);
        assert!(!rt.peers.borrow().permissioned_invite_invalidated);

        // P1-1: Switching to a different channel cancels the active invite & hides QR immediately.
        assert!(select_peer_share_channel(&h.cx, &rt, PeerShareChannel::Lan));
        assert!(h.take_commands().contains(&UiCommand::CancelPeerInvite {
            invite_id: "inv-1".to_owned(),
        }));
        assert!(!rt.peers.borrow().qr_revealed);
        assert!(rt.peers.borrow().permissioned_invite_invalidated);
        assert!(active_permissioned_invite(store, &rt.peers.borrow()).is_none());

        // Re-issue `inv-2` via CoreEvent observer; verify `save_peer_relay_url` trims before
        // `begin_submit()` (P2-4) AND invalidates `inv-2` (P1-1).
        store.transient.borrow_mut().last_permissioned_pairing_code =
            Some(sample_invite("inv-2", far_future));
        store.event_observers.notify(
            store,
            &CoreEvent::PermissionedPairingCodeGenerated {
                invite_id: "inv-2".to_owned(),
                code: "sbpair2:sample-inv-2".to_owned(),
                expires_at_ms: far_future,
                grant_digest: "deadbeef".repeat(8),
            },
        );
        rt.peers.borrow_mut().qr_revealed = true;
        rt.peers
            .borrow_mut()
            .relay_url_guard
            .on_user_edit("  wss://relay.example.com  ".to_owned());
        save_peer_relay_url(&h.cx, &rt);
        let cmds = h.take_commands();
        assert!(cmds.contains(&UiCommand::SetPeerRelayUrl {
            relay_url: Some("wss://relay.example.com".to_owned()),
        }));
        assert!(cmds.contains(&UiCommand::CancelPeerInvite {
            invite_id: "inv-2".to_owned(),
        }));
        assert!(!rt.peers.borrow().qr_revealed);
        // Server echo with normalized URL MUST clear `pending_submit` and `dirty` (P2-4).
        store.event_observers.notify(
            store,
            &CoreEvent::PeerRelayConfigUpdated {
                relay_url: Some("wss://relay.example.com".to_owned()),
            },
        );
        assert!(!rt.peers.borrow().relay_url_guard.has_pending_submit());
        assert!(!rt.peers.borrow().relay_url_guard.is_dirty());

        // Re-issue `inv-3`; verify `save_custom_public_addr` cancels it on save and on clear.
        store.transient.borrow_mut().last_permissioned_pairing_code =
            Some(sample_invite("inv-3", far_future));
        rt.peers.borrow_mut().invalidated_invite_id = None;
        rt.peers.borrow_mut().custom_public_addr_draft = "my.host.com:47821".to_owned();
        assert!(save_custom_public_addr(&h.cx, &rt));
        assert!(h.take_commands().contains(&UiCommand::CancelPeerInvite {
            invite_id: "inv-3".to_owned(),
        }));
        store.transient.borrow_mut().last_permissioned_pairing_code =
            Some(sample_invite("inv-3b", far_future));
        rt.peers.borrow_mut().invalidated_invite_id = None;
        rt.peers.borrow_mut().custom_public_addr_draft.clear();
        assert!(save_custom_public_addr(&h.cx, &rt));
        assert!(h.take_commands().contains(&UiCommand::CancelPeerInvite {
            invite_id: "inv-3b".to_owned(),
        }));

        // P1-1: `last_cancelled_invite` with `cancelled == false` MUST still hide invite & stop countdown.
        let inv4 = sample_invite("inv-4", far_future);
        store.transient.borrow_mut().last_permissioned_pairing_code = Some(inv4.clone());
        store.transient.borrow_mut().last_cancelled_invite = Some(("inv-4".to_owned(), false));
        rt.peers.borrow_mut().invalidated_invite_id = None;
        assert!(!is_permissioned_invite_active(
            &inv4,
            Some(&("inv-4".to_owned(), false)),
            &[],
            None
        ));
        assert!(active_permissioned_invite(store, &rt.peers.borrow()).is_none());
        assert!(!should_run_any_pairing_countdown(
            true,
            SettingsSection::Peers,
            false,
            None,
            Some(&inv4),
            Some(&("inv-4".to_owned(), false)),
            &[],
            None,
            1_700_000_000_000,
        ));

        // P1-1: Redeemed invite matched via `peer_grants.source_invite_id` MUST hide invite & QR & stop countdown.
        let inv5 = sample_invite("inv-5", far_future);
        store.transient.borrow_mut().last_permissioned_pairing_code = Some(inv5.clone());
        store.transient.borrow_mut().last_cancelled_invite = None;
        rt.peers.borrow_mut().invalidated_invite_id = None;
        rt.peers.borrow_mut().qr_revealed = true;
        let redeemed_grant = PeerPermissionGrant {
            peer_id: "peer-redeemed".to_owned(),
            grant_id: "g-redeemed".to_owned(),
            bound_fp: "b".repeat(64),
            version: 1,
            source_invite_id: Some("inv-5".to_owned()),
            allowed_workspace_ids: vec!["sws-alpha".to_owned()],
            allowed_harnesses: vec![HarnessKind::Codex],
            allowed_models: BTreeMap::new(),
            capabilities: PeerCapabilities::read_only(),
            expires_at_ms: None,
            revoked_at_ms: None,
            updated_at_ms: 1_700_000_002_000,
        };
        store
            .transient
            .borrow_mut()
            .peer_grants
            .push(redeemed_grant.clone());
        store.event_observers.notify(
            store,
            &CoreEvent::PeerGrantUpdated {
                grant: redeemed_grant.clone(),
            },
        );
        assert!(!rt.peers.borrow().qr_revealed);
        assert!(active_permissioned_invite(store, &rt.peers.borrow()).is_none());
        assert!(!should_run_any_pairing_countdown(
            true,
            SettingsSection::Peers,
            false,
            None,
            Some(&inv5),
            None,
            &[redeemed_grant],
            None,
            1_700_000_000_000,
        ));
    });
}

#[test]
fn p1_2_remote_access_toggle_starts_peer_server_restores_relay_and_guards_generation() {
    let mut model = store_with_shared_workspaces();
    model.peer_server_listen_addr = Some("100.64.10.25:41234".to_owned());
    model.peer_relay_url = Some("wss://relay.example.com".to_owned());

    let mut prefs = UiPreferences::default();
    prefs.remote_access_enabled = true;

    TestHarness::run_with_prefs(model, prefs, |h| {
        let store = &h.cx.store;
        let rt = runtime_for_store(store);
        let far_future = 4_102_444_800_000_i64;

        // Seed active invite & revealed QR, then disable Remote Access.
        store.transient.borrow_mut().last_permissioned_pairing_code =
            Some(sample_invite("inv-ra", far_future));
        rt.peers.borrow_mut().qr_revealed = true;

        assert!(!toggle_remote_access_enabled(&h.cx, &rt));
        let disable_cmds = h.take_commands();
        assert!(disable_cmds.contains(&UiCommand::StopPeerServer));
        assert!(disable_cmds.contains(&UiCommand::CancelPeerInvite {
            invite_id: "inv-ra".to_owned(),
        }));
        assert!(!rt.peers.borrow().qr_revealed);

        // P2-5: Generating pairing code while disabled MUST be rejected defensively.
        assert!(!generate_permissioned_pairing_code(&h.cx, &rt));
        assert!(h.take_commands().is_empty());

        // Re-enable Remote Access: MUST dispatch StartPeerServer + SetPeerRelayUrl.
        assert!(toggle_remote_access_enabled(&h.cx, &rt));
        let enable_cmds = h.take_commands();
        let expected_addr: SocketAddr = "100.64.10.25:41234".parse().expect("valid SocketAddr");
        assert!(enable_cmds.contains(&UiCommand::StartPeerServer {
            addr: expected_addr,
            allow_loopback_for_test: false,
        }));
        assert!(enable_cmds.contains(&UiCommand::SetPeerRelayUrl {
            relay_url: Some("wss://relay.example.com".to_owned()),
        }));

        // Fallback to detected Tailnet IP `:41234` when `peer_server_listen_addr` is absent.
        assert!(!toggle_remote_access_enabled(&h.cx, &rt));
        let _ = h.take_commands();
        {
            let mut m = store.model.borrow_mut();
            m.peer_server_listen_addr = None;
            m.peer_relay_url = None;
        }
        rt.peers.borrow_mut().tailnet_ips = vec!["100.88.1.2".to_owned()];
        assert!(toggle_remote_access_enabled(&h.cx, &rt));
        let tailnet_cmds = h.take_commands();
        let expected_tailnet: SocketAddr = "100.88.1.2:41234".parse().expect("valid Tailnet addr");
        assert!(tailnet_cmds.contains(&UiCommand::StartPeerServer {
            addr: expected_tailnet,
            allow_loopback_for_test: false,
        }));

        // Neither listen addr nor Tailnet IP nor Relay: warns truthfully via ToastTone::Warning.
        assert!(!toggle_remote_access_enabled(&h.cx, &rt));
        let _ = h.take_commands();
        rt.peers.borrow_mut().tailnet_ips.clear();
        assert!(toggle_remote_access_enabled(&h.cx, &rt));
        assert!(h.take_commands().is_empty());
        assert_eq!(
            store.toast.borrow().current().map(|t| t.tone),
            Some(ToastTone::Warning)
        );
    });
}

#[test]
fn p1_3_usage_quota_snapshot_updates_requery_and_reentry_refreshes() {
    TestHarness::run(store_with_shared_workspaces(), |h| {
        let store = &h.cx.store;
        let rt = runtime_for_store(store);

        // Entering Usage runs initial refresh & requery.
        batch(|| {
            store.signals.settings_open.set(true);
            store.signals.settings_section.set(SettingsSection::Usage);
        });
        assert!(rt.usage.borrow().active_in_usage_section);
        let c0 = rt.usage.borrow().quota_requery_count;
        assert!(c0 >= 1);

        // `AgyQuotaUpdated` while on Usage triggers `requery_usage_page`.
        store.event_observers.notify(
            store,
            &CoreEvent::AgyQuotaUpdated {
                quota: None,
                refreshing: false,
                error: None,
            },
        );
        let c1 = rt.usage.borrow().quota_requery_count;
        assert_eq!(c1, c0 + 1);

        // `CodexRateLimitsUpdated` while on Usage triggers `requery_usage_page`.
        store
            .event_observers
            .notify(store, &CoreEvent::CodexRateLimitsUpdated(None));
        let c2 = rt.usage.borrow().quota_requery_count;
        assert_eq!(c2, c1 + 1);

        // `InitialStateLoaded` (snapshot replace) while on Usage triggers `requery_usage_page`.
        store.event_observers.notify(
            store,
            &CoreEvent::InitialStateLoaded(empty_initial_snapshot()),
        );
        let c3 = rt.usage.borrow().quota_requery_count;
        assert_eq!(c3, c2 + 1);

        // Leaving Usage cancels work & resets `active_in_usage_section`; quota updates outside Usage do NOT requery.
        store.signals.settings_section.set(SettingsSection::Peers);
        assert!(!rt.usage.borrow().active_in_usage_section);
        store
            .event_observers
            .notify(store, &CoreEvent::CodexRateLimitsUpdated(None));
        assert_eq!(rt.usage.borrow().quota_requery_count, c3);

        // Re-entering Usage MUST auto-refresh again (no permanent `loaded_once` lock-out).
        store.signals.settings_section.set(SettingsSection::Usage);
        assert!(rt.usage.borrow().active_in_usage_section);
        assert!(rt.usage.borrow().quota_requery_count > c3);
    });
}

#[test]
fn p2_1_p2_3_p2_4_p2_6_countdown_guard_leave_cleanup_mcp_port_and_version_resync() {
    TestHarness::run(store_with_shared_workspaces(), |h| {
        let store = &h.cx.store;
        let rt = runtime_for_store(store);
        let far_future = 4_102_444_800_000_i64;

        // P2-1: Single-task pairing countdown guard prevents duplicate spawns across `transient_rev` updates.
        store.transient.borrow_mut().last_permissioned_pairing_code =
            Some(sample_invite("inv-cd", far_future));
        batch(|| {
            store.signals.settings_open.set(true);
            store.signals.settings_section.set(SettingsSection::Peers);
        });
        assert!(rt.peers.borrow().countdown_running);
        let gen1 = rt.peers.borrow().countdown_generation;
        for _ in 0..5 {
            let next = store
                .signals
                .transient_rev
                .get_untracked()
                .saturating_add(1);
            store.signals.transient_rev.set(next);
        }
        assert!(rt.peers.borrow().countdown_running);
        assert_eq!(rt.peers.borrow().countdown_generation, gen1);

        // Cancelling the invite stops the countdown & advances generation immediately.
        assert!(invalidate_active_permissioned_invite(&h.cx, &rt));
        assert!(!rt.peers.borrow().countdown_running);
        assert!(rt.peers.borrow().countdown_generation > gen1);

        // P2-4: Whitespace-padded MCP port normalizes before `begin_submit()` so server echo clears dirty/pending.
        rt.peers
            .borrow_mut()
            .mcp_port_guard
            .on_user_edit("  41236  ".to_owned());
        assert!(save_mcp_bridge_port(&h.cx, &rt));
        assert_eq!(rt.peers.borrow().mcp_port_guard.draft(), "41236");
        assert!(h.take_commands().contains(&UiCommand::ConfigureMcpBridge {
            enabled: None,
            port: Some(41236),
            allow_user_turn_trigger: None,
        }));
        let mut status = McpBridgeStatusSnapshot::default();
        status.port = 41236;
        store
            .event_observers
            .notify(store, &CoreEvent::McpBridgeStatusUpdated(status));
        assert!(!rt.peers.borrow().mcp_port_guard.has_pending_submit());
        assert!(!rt.peers.borrow().mcp_port_guard.is_dirty());

        // P2-6: Optimistic version conflict on `UpdatePeerGrant` triggers `ListPeerGrants` & resyncs draft/version.
        {
            let mut st = rt.peers.borrow_mut();
            st.editing_grant_peer_id = Some("peer-conflict".to_owned());
            st.editing_grant_expected_version = 1;
        }
        store.event_observers.notify(
            store,
            &CoreEvent::Error {
                operation: "UpdatePeerGrant".to_owned(),
                message: "version_conflict: expected 1 got 3".to_owned(),
            },
        );
        assert!(rt.peers.borrow().editing_grant_needs_version_resync);
        assert!(h.take_commands().contains(&UiCommand::ListPeerGrants));
        let fresh_grant = PeerPermissionGrant {
            peer_id: "peer-conflict".to_owned(),
            grant_id: "g-c".to_owned(),
            bound_fp: "c".repeat(64),
            version: 3,
            source_invite_id: None,
            allowed_workspace_ids: vec!["sws-alpha".to_owned()],
            allowed_harnesses: vec![HarnessKind::Codex],
            allowed_models: BTreeMap::new(),
            capabilities: PeerCapabilities::read_only(),
            expires_at_ms: None,
            revoked_at_ms: None,
            updated_at_ms: 1_700_000_010_000,
        };
        store.event_observers.notify(
            store,
            &CoreEvent::PeerGrantsLoaded {
                grants: vec![fresh_grant],
            },
        );
        assert_eq!(rt.peers.borrow().editing_grant_expected_version, 3);
        assert!(!rt.peers.borrow().editing_grant_needs_version_resync);

        // P2-3: Leaving/closing Peers clears pasted code, closes grant editor, and resets `allow_read_file_bytes`.
        {
            let mut st = rt.peers.borrow_mut();
            st.pairing_code_input = "sbpair2:secret-payload".to_owned();
            st.editing_grant_peer_id = Some("peer-conflict".to_owned());
            st.editing_grant_error = Some("stale err".to_owned());
            st.pairing_grant_draft.capabilities.allow_read_file_bytes = true;
            st.mcp_token_revealed = true;
            st.qr_revealed = true;
            st.on_leave_or_close();
        }
        let st = rt.peers.borrow();
        assert!(st.pairing_code_input.is_empty());
        assert!(st.editing_grant_peer_id.is_none());
        assert!(st.editing_grant_error.is_none());
        assert!(!st.pairing_grant_draft.capabilities.allow_read_file_bytes);
        assert!(!st.mcp_token_revealed);
        assert!(!st.qr_revealed);
    });
}

// =========================================================================
// 6. Static Hygiene Audits (`>= 15px` UI floor & zero unwrap/expect/panic/todo)
// =========================================================================

const PRODUCTION_FILES: [(&str, &str); 5] = [
    ("mod.rs", include_str!("mod.rs")),
    ("peers.rs", include_str!("peers.rs")),
    ("qr.rs", include_str!("qr.rs")),
    ("usage.rs", include_str!("usage.rs")),
    ("monitor.rs", include_str!("monitor.rs")),
];

/// Extracts production lines from a source file without truncating files that merely declare
/// an external `#[cfg(test)] mod tests;` near the top (`P2-7`).
fn extract_production_lines(src: &str) -> Vec<(usize, &str)> {
    let lines: Vec<&str> = src.lines().collect();
    let mut out = Vec::with_capacity(lines.len());
    let mut i = 0usize;
    while i < lines.len() {
        let trimmed = lines[i].trim();
        if trimmed == "#[cfg(test)]" {
            let next_trimmed = lines.get(i + 1).map(|l| l.trim()).unwrap_or("");
            if next_trimmed.starts_with("mod ") && next_trimmed.ends_with(';') {
                // External test module declaration (`#[cfg(test)] mod tests;`): skip only these 2 lines!
                i += 2;
                continue;
            }
            if next_trimmed.starts_with("mod ") && next_trimmed.contains('{') {
                // Inline `#[cfg(test)] mod ... { ... }` block: stop scanning here.
                break;
            }
        }
        out.push((i + 1, lines[i]));
        i += 1;
    }
    out
}

#[test]
fn static_font_floor_zero_sub_15px_ui_and_zero_sub_13px_mono() {
    let mut mod_rs_scanned_lines = 0usize;
    for (file, src) in PRODUCTION_FILES {
        let prod_lines = extract_production_lines(src);
        if file == "mod.rs" {
            mod_rs_scanned_lines = prod_lines.len();
        }
        for (line_no, line) in prod_lines {
            if let Some(pos) = line.find(".text_size(px(") {
                let rest = &line[pos + ".text_size(px(".len()..];
                if let Some(end) = rest.find(')') {
                    let arg = rest[..end].trim();
                    if let Ok(val) = arg.parse::<f32>() {
                        assert!(
                            val >= 15.0,
                            "{file}:{line_no} uses sub-15px literal font size: {line}"
                        );
                    }
                }
            }
            if line.contains(".max(") && line.contains("typo.") {
                if line.contains("code_size") {
                    assert!(
                        line.contains(".max(13.)") || line.contains(".max(13.0)"),
                        "{file}:{line_no} mono font must enforce >= 13px floor: {line}"
                    );
                } else if line.contains("ui_") {
                    assert!(
                        line.contains(".max(15.)") || line.contains(".max(15.0)"),
                        "{file}:{line_no} UI font must enforce >= 15px floor: {line}"
                    );
                }
            }
        }
    }
    // P2-7 guard: ensure `mod.rs` was NOT truncated at `#[cfg(test)] mod tests;`.
    assert!(
        mod_rs_scanned_lines > 200,
        "mod.rs static font audit only scanned {mod_rs_scanned_lines} lines — truncation regression!"
    );
}

#[test]
fn static_zero_unwrap_expect_panic_todo_in_production_code() {
    let mut mod_rs_scanned_lines = 0usize;
    for (file, src) in PRODUCTION_FILES {
        let prod_lines = extract_production_lines(src);
        if file == "mod.rs" {
            mod_rs_scanned_lines = prod_lines.len();
        }
        for (line_no, line) in prod_lines {
            let trimmed = line.trim();
            if trimmed.starts_with("//") {
                continue;
            }
            for forbidden in [".unwrap()", ".expect(", "panic!(", "todo!("] {
                assert!(
                    !trimmed.contains(forbidden),
                    "{file}:{line_no} contains forbidden `{forbidden}` in production code: {trimmed}"
                );
            }
        }
    }
    assert!(
        mod_rs_scanned_lines > 200,
        "mod.rs static panic audit only scanned {mod_rs_scanned_lines} lines — truncation regression!"
    );
}
