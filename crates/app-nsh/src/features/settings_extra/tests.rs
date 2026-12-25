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
use std::rc::Rc;
use std::time::Duration;

use nsh_core::element::create_root;
use nsh_core::element::reactive::Runtime;
use nsh_core::prelude::*;
use workbench_core::command::{SendDisposition, UiCommand};
use workbench_core::layout::WindowChromeMode;
use workbench_core::model::{
    AgyQuotaSnapshot, CodexRateLimitWindow, CodexRateLimitsSnapshot, HarnessKind, QuotaBucket,
    QuotaPeriodKind, WorkbenchStore,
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
use crate::contracts::{FeatureCtx, SettingsExtraSection, UiIntent, WindowScope};
use crate::features::build_feature_ports;
use crate::features::composer::{QuotaWindowUsageSample, estimate_quota};
use crate::platform_open::LocalDateTime;
use crate::shell::should_poll_topbar_memory;
use crate::store::UiStore;
use crate::theme::UiPreferences;
use crate::window::SettingsSection;

use super::monitor::{
    MONITOR_POLL_INTERVAL, MonitorLiveCoordinator, cancel_and_reset_monitor_live,
    effective_monitor_live_enabled, format_local_hms, should_poll_monitor_live,
    toggle_monitor_live,
};
use super::peers::{
    DraftFieldGuard, PairingCodePreview, PeerGrantDraftState, PeerGrantPreset, PeerShareChannel,
    PeersPageState, build_mcp_dot_subscription_prompt, build_mcp_generic_client_json,
    confirm_revoke_peer, confirm_unpair_peer, format_mcp_endpoint_url,
    format_mcp_tailscale_funnel_command, mask_mcp_bearer_token, parse_pairing_code_preview,
    resolve_channel_pairing_transport, restore_revoked_peer, validate_custom_public_addr,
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
        let rt = Runtime::default();
        let _entered = rt.enter();
        let mut store_opt: Option<Rc<UiStore>> = None;
        let (owner, ()) = create_root(|| {
            let store = Rc::new(UiStore::new(
                model,
                None,
                UiPreferences::default(),
                ThemeMode::Dark,
                WindowChromeMode::Native,
                1440.0,
                900.0,
                false,
                None,
                false,
                false,
            ));
            store_opt = Some(store);
        });
        let store = store_opt.expect("test UiStore created");
        let sent_commands = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
        let sent_clone = Rc::clone(&sent_commands);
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
            emit: Rc::new(move |intent: UiIntent| {
                handle_intent(&store_emit, intent);
            }),
            ports,
            window_scope: WindowScope::Settings,
        };
        install(&cx);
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
// 5. Static Hygiene Audits (`>= 15px` UI floor & zero unwrap/expect/panic/todo)
// =========================================================================

const PRODUCTION_FILES: [(&str, &str); 5] = [
    ("mod.rs", include_str!("mod.rs")),
    ("peers.rs", include_str!("peers.rs")),
    ("qr.rs", include_str!("qr.rs")),
    ("usage.rs", include_str!("usage.rs")),
    ("monitor.rs", include_str!("monitor.rs")),
];

#[test]
fn static_font_floor_zero_sub_15px_ui_and_zero_sub_13px_mono() {
    for (file, src) in PRODUCTION_FILES {
        let prod = src.split("#[cfg(test)]").next().unwrap_or(src);
        for (idx, line) in prod.lines().enumerate() {
            let line_no = idx + 1;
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
}

#[test]
fn static_zero_unwrap_expect_panic_todo_in_production_code() {
    for (file, src) in PRODUCTION_FILES {
        let prod = src.split("#[cfg(test)]").next().unwrap_or(src);
        for (idx, line) in prod.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.starts_with("//") {
                continue;
            }
            let line_no = idx + 1;
            for forbidden in [".unwrap()", ".expect(", "panic!(", "todo!("] {
                assert!(
                    !trimmed.contains(forbidden),
                    "{file}:{line_no} contains forbidden `{forbidden}` in production code: {trimmed}"
                );
            }
        }
    }
}
