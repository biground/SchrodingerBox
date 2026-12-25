//! End-to-end integration tests for WO-142A (Android v2 core protocol):
//! 1. Schema v19 idempotent migration, safe historical `creation_origin` backfill, and write-path
//!    provenance + automation uniqueness guards.
//! 2. `list_threads(top_level_only=true)` + `list_thread_index` (`main` / `children` / `attention` / `all`),
//!    descendant rollup accuracy, pre-pagination filtering without short pages, and feature negotiation.
//! 3. `get_thread_path` contiguous ancestry reconstruction, broken-chain / cycle / cross-workspace
//!    handling, and strict authorization isolation.
//! 4. `subscribe_thread_index` real-time invalidation push without leaking unauthorized thread activity,
//!    plus wire rejection of internal `__*` methods.
//! 5. 192 KiB chunked binary `read_file_bytes` (PNG / PDF / HTML / fake-magic sniffing, multi-chunk
//!    SHA-256 assembly, >16 MiB rejection, `file_changed`, path traversal, and capability gating).

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use serde_json::json;
use workbench_core::command::{
    CoreEvent, CoreHandle, CoreRuntime, CoreRuntimeConfig, SequencedEvent, UiCommand,
};
use workbench_core::delegation::{
    DelegationPhase, NativeAcceptanceEvidence, RegisterDelegationOutcome,
    RegisterDelegationRequest, mark_accepted, mark_dispatching, mark_terminal,
    mark_unknown_dispatch, reconcile_in_flight_delegations, register_delegation,
};
use workbench_core::model::{
    ForkMode, HarnessKind, PendingInteractionKind, PendingInteractionRef, SubmitOrigin,
    ThreadCreationOrigin, ThreadForkInfo, ThreadRunState, TranscriptItem, TurnMetrics,
};
use workbench_core::peer::{
    FEATURE_CREATION_INTENT_V1, FEATURE_FILE_BYTES_V1, FEATURE_THREAD_INDEX_EVENTS_V1,
    FEATURE_THREAD_INDEX_V1, GetThreadPathParams, ListRemoteThreadsParams, ListThreadIndexParams,
    MAX_REMOTE_FILE_BYTES_TOTAL, MAX_REMOTE_FILE_CHUNK_BYTES,
    MAX_REMOTE_THREAD_INDEX_RESPONSE_BYTES, PeerCapabilities, PeerGrantDraft, PeerPermissionGrant,
    PeerPushEvent, PeerRpcClient, ReadRemoteThreadParams, RemoteCreateThreadParams,
    RemoteGetCapabilitiesParams, RemoteReadFileBytesParams, RemoteReadFileParams,
    SubscribeThreadViewParams, ThreadIndexView, ThreadOriginGroup, ThreadStatusFilter,
    ThreadTranscriptSnapshotParams, hash_pairing_secret_hex, sha256_hex,
};
use workbench_core::store::schema::{CURRENT_SCHEMA_VERSION, apply_migration_019_in_tx};
use workbench_core::store::{
    RedeemPeerInviteParams, StoreError, ThreadCreationMeta, WorkbenchDb, unix_epoch_ms,
};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_test_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "p4d-wo142a-{tag}-{}-{seq}-{nanos}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn recv_matching<F, T>(handle: &CoreHandle, timeout: Duration, mut pred: F) -> T
where
    F: FnMut(CoreEvent) -> Option<T>,
{
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if let Some(seq) = handle
            .receiver()
            .recv_timeout(remaining.min(Duration::from_millis(80)))
            && let Some(found) = pred(seq.event)
        {
            return found;
        }
    }
    panic!("timed out waiting for expected CoreEvent after {timeout:?}");
}

fn spawn_peer_node_with_db(
    dir: &Path,
    name: &str,
    db_path: PathBuf,
) -> (CoreHandle, String, SocketAddr) {
    let node_dir = dir.join(name);
    std::fs::create_dir_all(&node_dir).expect("create per-node dir");
    let cfg = CoreRuntimeConfig::default()
        .with_control_pipe(false)
        .with_peer_identity_dir(Some(node_dir.join("peer_identity")))
        .with_peer_listen_addr(
            Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)),
            true,
        );
    let handle = CoreRuntime::spawn_file(db_path, cfg);
    let (host_id, listen_addr) = recv_matching(&handle, Duration::from_secs(5), |ev| match ev {
        CoreEvent::PeerServerStarted {
            host_id,
            listen_addr,
        } => Some((host_id, listen_addr.parse::<SocketAddr>().unwrap())),
        _ => None,
    });
    (handle, host_id, listen_addr)
}

fn spawn_peer_node(dir: &Path, name: &str) -> (CoreHandle, String, SocketAddr) {
    let node_dir = dir.join(name);
    std::fs::create_dir_all(&node_dir).expect("create per-node dir");
    let db_path = node_dir.join(format!("{name}.sqlite"));
    spawn_peer_node_with_db(dir, name, db_path)
}

fn mutually_pair_nodes(
    a: (&CoreHandle, &str, SocketAddr),
    b: (&CoreHandle, &str, SocketAddr),
) {
    a.0.try_send(UiCommand::GeneratePairingCode {
        display_name: format!("Node {}", a.1),
        endpoints: vec![a.2.to_string()],
        relay_url: None,
        ttl_ms: Some(120_000),
    })
    .unwrap();
    let code_a = recv_matching(a.0, Duration::from_secs(5), |ev| match ev {
        CoreEvent::PairingCodeGenerated(i) => Some(i.code),
        _ => None,
    });
    b.0.try_send(UiCommand::ConsumePairingCode { code: code_a })
        .unwrap();
    recv_matching(b.0, Duration::from_secs(5), |ev| match ev {
        CoreEvent::PeerPaired { peer, .. } if peer.host_id == a.1 => Some(()),
        _ => None,
    });

    b.0.try_send(UiCommand::GeneratePairingCode {
        display_name: format!("Node {}", b.1),
        endpoints: vec![b.2.to_string()],
        relay_url: None,
        ttl_ms: Some(120_000),
    })
    .unwrap();
    let code_b = recv_matching(b.0, Duration::from_secs(5), |ev| match ev {
        CoreEvent::PairingCodeGenerated(i) => Some(i.code),
        _ => None,
    });
    a.0.try_send(UiCommand::ConsumePairingCode { code: code_b })
        .unwrap();
    recv_matching(a.0, Duration::from_secs(5), |ev| match ev {
        CoreEvent::PeerPaired { peer, .. } if peer.host_id == b.1 => Some(()),
        _ => None,
    });
}

fn make_draft(
    workspaces: &[&str],
    harnesses: &[(HarnessKind, &[&str])],
    capabilities: PeerCapabilities,
) -> PeerGrantDraft {
    let mut allowed_models = BTreeMap::new();
    let mut allowed_harnesses = Vec::new();
    for (h, models) in harnesses {
        allowed_harnesses.push(*h);
        allowed_models.insert(*h, models.iter().map(|m| (*m).to_string()).collect());
    }
    PeerGrantDraft {
        allowed_workspace_ids: workspaces.iter().map(|w| (*w).to_string()).collect(),
        allowed_harnesses,
        allowed_models,
        capabilities,
        expires_at_ms: None,
    }
}

fn update_grant(
    handle: &CoreHandle,
    peer_id: &str,
    expected_version: i64,
    draft: PeerGrantDraft,
) -> PeerPermissionGrant {
    handle
        .try_send(UiCommand::UpdatePeerGrant {
            peer_id: peer_id.to_string(),
            expected_version,
            draft,
        })
        .unwrap();
    recv_matching(handle, Duration::from_secs(5), |ev| match ev {
        CoreEvent::PeerGrantUpdated { grant } if grant.peer_id == peer_id => Some(grant),
        _ => None,
    })
}

fn open_and_share_workspace(
    handle: &CoreHandle,
    ws_dir: &Path,
    shared_ws_id: &str,
) -> String {
    std::fs::create_dir_all(ws_dir).unwrap();
    handle
        .try_send(UiCommand::OpenWorkspace {
            path: ws_dir.to_string_lossy().into_owned(),
        })
        .unwrap();
    let project = recv_matching(handle, Duration::from_secs(5), |ev| match ev {
        CoreEvent::WorkspaceOpened { project, .. } => Some(project),
        _ => None,
    });
    handle
        .try_send(UiCommand::SetSharedWorkspaceEnabled {
            project_id: project.id.clone(),
            shared_workspace_id: Some(shared_ws_id.to_string()),
            enabled: true,
        })
        .unwrap();
    recv_matching(handle, Duration::from_secs(5), |ev| match ev {
        CoreEvent::SharedWorkspaceUpdated { workspace, .. }
            if workspace.shared_workspace_id == shared_ws_id =>
        {
            Some(())
        }
        _ => None,
    });
    project.id
}

#[test]
fn wo_142a_schema_v19_idempotent_migration_and_historical_backfill() {
    let dir = temp_test_dir("schema-v19");
    let v1_path = dir.join("legacy-v1-to-v19.sqlite");
    let t0 = 1_770_000_000_000_i64;

    // 1a. Verify an authentic Schema v1 DB (lacking creation_origin / automation_* columns)
    //     upgrades cleanly all the way to Schema v19.
    {
        let conn = rusqlite::Connection::open(&v1_path).expect("open v1 db");
        conn.execute_batch(
            "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, name TEXT NOT NULL, applied_at_ms INTEGER NOT NULL);
             INSERT INTO schema_migrations VALUES (1, '001_initial_m1_schema', 1770000000000);
             CREATE TABLE projects (id TEXT PRIMARY KEY, name TEXT NOT NULL, path TEXT NOT NULL UNIQUE COLLATE NOCASE, short_badge TEXT NOT NULL, last_active_at_ms INTEGER NOT NULL);
             CREATE TABLE threads (id TEXT PRIMARY KEY, project_id TEXT NOT NULL, title TEXT NOT NULL, harness TEXT NOT NULL, native_session_id TEXT, model_id TEXT, thinking_level TEXT, status_kind TEXT NOT NULL, status_summary TEXT, pending_interactions_json TEXT NOT NULL DEFAULT '[]', pending_count INTEGER NOT NULL DEFAULT 0, elapsed_secs INTEGER, context_used_tokens INTEGER, context_window_tokens INTEGER, created_at_ms INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL);
             CREATE TABLE transcript_items (thread_id TEXT NOT NULL, item_seq INTEGER NOT NULL, item_id TEXT NOT NULL, item_kind TEXT NOT NULL, payload_json TEXT NOT NULL, created_at_ms INTEGER NOT NULL, PRIMARY KEY (thread_id, item_seq), UNIQUE (thread_id, item_id));
             CREATE TABLE payload_blobs (thread_id TEXT NOT NULL, item_id TEXT NOT NULL, kind TEXT NOT NULL, content TEXT NOT NULL, byte_len INTEGER NOT NULL, line_count INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL, PRIMARY KEY (thread_id, item_id));
             CREATE TABLE event_journal (seq INTEGER PRIMARY KEY AUTOINCREMENT, thread_id TEXT, event_type TEXT NOT NULL, payload_json TEXT NOT NULL, created_at_ms INTEGER NOT NULL);
             CREATE TABLE drafts (draft_key TEXT PRIMARY KEY, text TEXT NOT NULL, updated_at_ms INTEGER NOT NULL);
             INSERT INTO projects VALUES ('ws-v1', 'RepoV1', 'D:\\repo-v1', 'R', 1770000000000);
             INSERT INTO threads VALUES ('thr-v1-plain', 'ws-v1', 'Legacy v1 Thread', 'codex', NULL, NULL, NULL, 'idle', NULL, '[]', 0, NULL, NULL, NULL, 1770000000000, 1770000000000);",
        )
        .unwrap();
    }
    {
        let db = WorkbenchDb::open(&v1_path).expect("upgrade v1 -> latest");
        assert_eq!(db.schema_version(), CURRENT_SCHEMA_VERSION);
        assert!(CURRENT_SCHEMA_VERSION >= 19);
        assert_eq!(
            db.get_thread_creation_origin("thr-v1-plain").unwrap(),
            Some(ThreadCreationOrigin::Unknown)
        );
    }

    // 1b. Seed a v18-state DB with rich historical lineage & event_journal evidence to verify
    //     backfill rules and idempotency.
    let v18_path = dir.join("authentic-v18.sqlite");
    {
        let mut conn = rusqlite::Connection::open(&v18_path).expect("open raw sqlite");
        // Apply migrations up to v19 first, then reset creation_origin/version to verify
        // idempotent column checks + backfill behavior.
        let migrated = workbench_core::store::schema::migrate(&mut conn, t0).expect("migrate");
        assert_eq!(migrated, CURRENT_SCHEMA_VERSION);

        conn.execute(
            "INSERT INTO projects (id, name, path, short_badge, last_active_at_ms)
             VALUES ('ws-18', 'Repo18', 'D:\\repo-18', 'R', ?1)",
            rusqlite::params![t0],
        )
        .unwrap();

        // Reset schema_migrations to 18 and seed rows with `creation_origin = 'unknown'`.
        conn.execute("DELETE FROM schema_migrations WHERE version >= 19", [])
            .unwrap();

        let seed_thread = |id: &str,
                           title: &str,
                           parent: Option<&str>,
                           del_id: Option<&str>,
                           fork_from: Option<&str>,
                           fork_mode: Option<&str>| {
            conn.execute(
                "INSERT INTO threads (
                    id, project_id, title, harness, status_kind,
                    pending_interactions_json, pending_count,
                    created_at_ms, updated_at_ms,
                    parent_thread_id, delegation_request_id,
                    forked_from_thread_id, fork_mode,
                    creation_origin
                 ) VALUES (
                    ?1, 'ws-18', ?2, 'codex', 'idle',
                    '[]', 0,
                    ?3, ?3,
                    ?4, ?5,
                    ?6, ?7,
                    'unknown'
                 )",
                rusqlite::params![id, title, t0, parent, del_id, fork_from, fork_mode],
            )
            .unwrap();
        };

        seed_thread("thr-user-journal", "User Root", None, None, None, None);
        seed_thread(
            "thr-parent-only",
            "Parent Only Child",
            Some("thr-user-journal"),
            None,
            None,
            None,
        );
        seed_thread(
            "thr-del-only",
            "Remote Delegated Child",
            None,
            Some("del-remote-1"),
            None,
            None,
        );
        seed_thread("thr-local-dr", "Local DR Child", None, None, None, None);
        seed_thread(
            "thr-remote-dr-same-id",
            "Outbound Remote ID Collision",
            None,
            None,
            None,
            None,
        );
        seed_thread(
            "thr-legacy-remote-create",
            "Legacy Empty Delegation Create",
            None,
            None,
            None,
            None,
        );
        seed_thread(
            "thr-manual-fork",
            "Forked Root",
            None,
            None,
            Some("thr-user-journal"),
            Some("native"),
        );
        seed_thread("thr-corrupt-journal", "Corrupt Event", None, None, None, None);

        // Local delegation_requests row (target_host_id IS NULL) -> backfills `thr-local-dr`.
        conn.execute(
            "INSERT INTO delegation_requests (
                id, caller_principal, request_id, payload_hash,
                parent_thread_id, child_thread_id, target_host_id,
                workspace_id, harness, phase, created_at_ms, updated_at_ms
             ) VALUES (
                'dr-local-1', 'local', 'req-1', 'hash-1',
                'thr-user-journal', 'thr-local-dr', NULL,
                'ws-18', 'codex', 'succeeded', ?1, ?1
             )",
            rusqlite::params![t0],
        )
        .unwrap();

        // Outbound remote delegation_requests row (target_host_id IS NOT NULL) MUST NOT
        // misclassify an unrelated local thread with the same bare ID.
        conn.execute(
            "INSERT INTO delegation_requests (
                id, caller_principal, request_id, payload_hash,
                parent_thread_id, child_thread_id, target_host_id,
                workspace_id, harness, phase, created_at_ms, updated_at_ms
             ) VALUES (
                'dr-outbound-1', 'local', 'req-2', 'hash-2',
                'thr-user-journal', 'thr-remote-dr-same-id', 'wb-remote-host',
                'ws-18', 'codex', 'succeeded', ?1, ?1
             )",
            rusqlite::params![t0],
        )
        .unwrap();

        // Event journal evidence for `thr-user-journal` (created by user + follow-up watch_wake).
        conn.execute(
            "INSERT INTO event_journal (thread_id, event_type, payload_json, created_at_ms)
             VALUES ('thr-user-journal', 'prompt.submitted', ?1, ?2)",
            rusqlite::params![
                json!({
                    "item_id": "m1",
                    "item_seq": 1,
                    "created_new_thread": true,
                    "origin": { "kind": "user", "draft_key": "", "draft_version": 1 }
                })
                .to_string(),
                t0
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO event_journal (thread_id, event_type, payload_json, created_at_ms)
             VALUES ('thr-user-journal', 'prompt.submitted', ?1, ?2)",
            rusqlite::params![
                json!({
                    "item_id": "m2",
                    "item_seq": 2,
                    "created_new_thread": false,
                    "origin": { "kind": "watch_wake", "watch_ids": ["w1"] }
                })
                .to_string(),
                t0 + 10
            ],
        )
        .unwrap();

        // Legacy dual-empty Delegation creation event -> insufficient proof -> stays `unknown`.
        conn.execute(
            "INSERT INTO event_journal (thread_id, event_type, payload_json, created_at_ms)
             VALUES ('thr-legacy-remote-create', 'prompt.submitted', ?1, ?2)",
            rusqlite::params![
                json!({
                    "item_id": "m3",
                    "item_seq": 1,
                    "created_new_thread": true,
                    "origin": { "kind": "delegation", "request_id": "", "parent_thread_id": "" }
                })
                .to_string(),
                t0
            ],
        )
        .unwrap();

        // Malformed JSON in event_journal -> safely stays `unknown`.
        conn.execute(
            "INSERT INTO event_journal (thread_id, event_type, payload_json, created_at_ms)
             VALUES ('thr-corrupt-journal', 'prompt.submitted', '{not-valid-json', ?1)",
            rusqlite::params![t0],
        )
        .unwrap();

        // Run v19 migration idempotently on existing v19 columns.
        let tx = conn.transaction().unwrap();
        let first_pass = apply_migration_019_in_tx(&tx).expect("first v19 pass");
        assert!(first_pass >= 5, "expected backfill updates, got {first_pass}");
        let second_pass = apply_migration_019_in_tx(&tx).expect("second v19 idempotent pass");
        assert_eq!(second_pass, 0, "second v19 pass must be a strict no-op");
        tx.commit().unwrap();
    }

    // 2. Open with WorkbenchDb -> verify schema v19 + exact backfill results + write paths.
    {
        let mut db = WorkbenchDb::open(&v18_path).expect("reopen upgraded DB");
        assert_eq!(db.schema_version(), CURRENT_SCHEMA_VERSION);
        assert_eq!(
            db.get_thread_creation_origin("thr-user-journal").unwrap(),
            Some(ThreadCreationOrigin::UserLocal)
        );
        assert_eq!(
            db.get_thread_creation_origin("thr-parent-only").unwrap(),
            Some(ThreadCreationOrigin::Delegated)
        );
        assert_eq!(
            db.get_thread_creation_origin("thr-del-only").unwrap(),
            Some(ThreadCreationOrigin::Delegated)
        );
        assert_eq!(
            db.get_thread_creation_origin("thr-local-dr").unwrap(),
            Some(ThreadCreationOrigin::Delegated)
        );
        assert_eq!(
            db.get_thread_creation_origin("thr-remote-dr-same-id")
                .unwrap(),
            Some(ThreadCreationOrigin::Unknown)
        );
        assert_eq!(
            db.get_thread_creation_origin("thr-legacy-remote-create")
                .unwrap(),
            Some(ThreadCreationOrigin::Unknown)
        );
        assert_eq!(
            db.get_thread_creation_origin("thr-manual-fork").unwrap(),
            Some(ThreadCreationOrigin::UserFork)
        );
        assert_eq!(
            db.get_thread_creation_origin("thr-corrupt-journal")
                .unwrap(),
            Some(ThreadCreationOrigin::Unknown)
        );

        // Verify timestamps & titles were preserved untouched by backfill.
        let user_meta = db
            .get_thread_metadata("thr-user-journal", t0 + 100)
            .unwrap()
            .unwrap();
        assert_eq!(user_meta.title, "User Root");
        assert_eq!(user_meta.updated_at_ms, t0);

        // Verify new write paths record accurate provenance and never reset on follow-up turns.
        let created = db
            .create_thread("ws-18", "Fresh Local", HarnessKind::Codex, Some("M1"), None, None, t0 + 200)
            .expect("create_thread");
        assert_eq!(
            db.get_thread_creation_origin(&created.id).unwrap(),
            Some(ThreadCreationOrigin::UserLocal)
        );
        // Upsert on existing thread MUST NOT overwrite `user_local` with `unknown`.
        db.upsert_thread(&created, t0 + 210).expect("upsert existing");
        assert_eq!(
            db.get_thread_creation_origin(&created.id).unwrap(),
            Some(ThreadCreationOrigin::UserLocal)
        );

        // Forked thread writes `user_fork`.
        let forked = db
            .create_forked_thread(
                &created,
                &ThreadForkInfo {
                    forked_from_thread_id: Some(created.id.clone()),
                    forked_from_item_seq: None,
                    forked_from_title: created.title.clone(),
                    fork_mode: ForkMode::Native,
                    fallback_reason: None,
                },
                None,
                None,
                None,
                None,
                t0 + 220,
            )
            .expect("create_forked_thread");
        assert_eq!(
            db.get_thread_creation_origin(&forked.id).unwrap(),
            Some(ThreadCreationOrigin::UserFork)
        );

        // Follow-up WatchWake prompt on existing `user_local` thread preserves `user_local`.
        let (submitted_new, _, is_new) = db
            .submit_prompt(
                "ws-18",
                None,
                "first interactive prompt",
                HarnessKind::Codex,
                Some("M1"),
                None,
                &SubmitOrigin::user(None, 1),
                t0 + 230,
            )
            .expect("submit new user thread");
        assert!(is_new);
        assert_eq!(
            db.get_thread_creation_origin(&submitted_new.id).unwrap(),
            Some(ThreadCreationOrigin::UserLocal)
        );
        let _ = db
            .submit_prompt(
                "ws-18",
                Some(&submitted_new.id),
                "watch wake follow-up",
                HarnessKind::Codex,
                Some("M1"),
                None,
                &SubmitOrigin::WatchWake {
                    watch_ids: vec!["w-1".into()],
                },
                t0 + 240,
            )
            .expect("follow-up watch wake");
        assert_eq!(
            db.get_thread_creation_origin(&submitted_new.id).unwrap(),
            Some(ThreadCreationOrigin::UserLocal)
        );

        // Automation keys: paired validation + partial unique index on (project_id, automation_id, automation_run_id).
        let bad_meta = ThreadCreationMeta::automation(
            ThreadCreationOrigin::ScheduledRepeat,
            None,
            Some("run-without-task".into()),
        );
        assert!(matches!(
            db.create_thread_with_meta(
                "ws-18",
                "Bad Auto",
                HarnessKind::Codex,
                Some("M1"),
                None,
                None,
                &bad_meta,
                t0 + 250
            ),
            Err(StoreError::InvalidInput(_))
        ));

        let auto_run_1 = ThreadCreationMeta::automation(
            ThreadCreationOrigin::ScheduledRepeat,
            Some("task-nightly".into()),
            Some("run-001".into()),
        );
        let auto_thr_1 = db
            .create_thread_with_meta(
                "ws-18",
                "Nightly Run 1",
                HarnessKind::Codex,
                Some("M1"),
                None,
                None,
                &auto_run_1,
                t0 + 260,
            )
            .expect("create automation run 1");
        assert_eq!(
            db.get_thread_creation_meta(&auto_thr_1.id).unwrap(),
            Some(auto_run_1.clone())
        );

        // Duplicate (project_id, automation_id, automation_run_id) rejected by unique index.
        assert!(
            db.create_thread_with_meta(
                "ws-18",
                "Nightly Run 1 Duplicate",
                HarnessKind::Codex,
                Some("M1"),
                None,
                None,
                &auto_run_1,
                t0 + 261
            )
            .is_err(),
            "duplicate (project_id, automation_id, automation_run_id) must fail unique constraint"
        );

        // Different run_id for the same automation_id succeeds.
        let auto_run_2 = ThreadCreationMeta::automation(
            ThreadCreationOrigin::ScheduledRepeat,
            Some("task-nightly".into()),
            Some("run-002".into()),
        );
        let auto_thr_2 = db
            .create_thread_with_meta(
                "ws-18",
                "Nightly Run 2",
                HarnessKind::Codex,
                Some("M1"),
                None,
                None,
                &auto_run_2,
                t0 + 262,
            )
            .expect("create automation run 2");
        assert_eq!(
            db.get_thread_creation_origin(&auto_thr_2.id).unwrap(),
            Some(ThreadCreationOrigin::ScheduledRepeat)
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wo_142a_top_level_only_and_list_thread_index_rollups_pagination_and_attention() {
    let dir = temp_test_dir("index-rollup");
    let server_dir = dir.join("server");
    std::fs::create_dir_all(&server_dir).unwrap();
    let db_path = server_dir.join("server.sqlite");
    let ws_a_dir = dir.join("ws-a");
    std::fs::create_dir_all(&ws_a_dir).unwrap();

    let t0 = unix_epoch_ms() - 100_000;
    let p_id: String;
    let c_id: String;
    let g_id: String;
    let hidden_child_id: String;
    let archived_child_id: String;
    let orphan_attn_id: String;
    let unclassified_id: String;
    let auto1_id: String;
    let auto2_id: String;

    // Pre-seed deterministic multi-level hierarchy, unauthorized/archived nodes, automation runs,
    // and 35 newer child threads to stress pre-pagination filtering (zero short pages).
    {
        let mut db = WorkbenchDb::open(&db_path).expect("open server db");
        let proj = db
            .open_or_create_project(&ws_a_dir.to_string_lossy(), t0)
            .expect("open proj");
        db.upsert_shared_workspace(&proj.id, Some("sws-a"), true, t0 + 1)
            .expect("share sws-a");

        // Primary hierarchy P (Completed) -> C (Running) -> G (NeedsAttention with 2 questions)
        let p = db
            .create_thread(&proj.id, "Release Notes Main", HarnessKind::Codex, Some("M1"), None, None, t0 + 100)
            .unwrap();
        db.update_thread_state_and_metrics(&p.id, &ThreadRunState::Completed, &TurnMetrics::empty(), t0 + 100)
            .unwrap();
        p_id = p.id.clone();

        let c = db
            .create_thread_with_meta(
                &proj.id,
                "Child Worker L1",
                HarnessKind::Codex,
                Some("M1"),
                None,
                None,
                &ThreadCreationMeta::from_origin(ThreadCreationOrigin::Delegated),
                t0 + 110,
            )
            .unwrap();
        db.set_thread_lineage(&c.id, Some(&p_id), Some("del-c"), t0 + 110)
            .unwrap();
        c_id = c.id.clone();

        let g = db
            .create_thread_with_meta(
                &proj.id,
                "Grandchild Waiting Approval",
                HarnessKind::Codex,
                Some("M1"),
                None,
                None,
                &ThreadCreationMeta::from_origin(ThreadCreationOrigin::Delegated),
                t0 + 120,
            )
            .unwrap();
        db.set_thread_lineage(&g.id, Some(&c_id), Some("del-g"), t0 + 120)
            .unwrap();
        db.update_thread_state_and_metrics(&g.id, &ThreadRunState::NeedsAttention, &TurnMetrics::empty(), t0 + 120)
            .unwrap();
        let mut g_updated = db.get_thread_metadata(&g.id, t0 + 120).unwrap().unwrap();
        g_updated.pending_interactions = vec![
            PendingInteractionRef {
                id: "q-1".into(),
                kind: PendingInteractionKind::Question,
                summary: "Deploy staging?".into(),
            },
            PendingInteractionRef {
                id: "q-2".into(),
                kind: PendingInteractionKind::Question,
                summary: "Enable canary?".into(),
            },
        ];
        db.upsert_thread(&g_updated, t0 + 120).unwrap();
        g_id = g.id.clone();

        // Unauthorized-model child of P (must NEVER count in P's rollups or leak in children view).
        let hidden = db
            .create_thread_with_meta(
                &proj.id,
                "Hidden Unauthorized Child",
                HarnessKind::Codex,
                Some("M-FORBIDDEN"),
                None,
                None,
                &ThreadCreationMeta::from_origin(ThreadCreationOrigin::Delegated),
                t0 + 130,
            )
            .unwrap();
        db.set_thread_lineage(&hidden.id, Some(&p_id), Some("del-hidden"), t0 + 130)
            .unwrap();
        hidden_child_id = hidden.id.clone();

        // Archived child of P (must NEVER count in P's rollups).
        let archived = db
            .create_thread_with_meta(
                &proj.id,
                "Archived Child",
                HarnessKind::Codex,
                Some("M1"),
                None,
                None,
                &ThreadCreationMeta::from_origin(ThreadCreationOrigin::Delegated),
                t0 + 140,
            )
            .unwrap();
        db.set_thread_lineage(&archived.id, Some(&p_id), Some("del-arch"), t0 + 140)
            .unwrap();
        db.archive_thread_cascade(&archived.id, t0 + 145).unwrap();
        archived_child_id = archived.id.clone();

        // Orphaned delegated thread needing attention (must appear in view=attention, NOT view=main).
        let orphan = db
            .create_thread_with_meta(
                &proj.id,
                "Orphan Delegated Attention",
                HarnessKind::Codex,
                Some("M1"),
                None,
                None,
                &ThreadCreationMeta::from_origin(ThreadCreationOrigin::Delegated),
                t0 + 150,
            )
            .unwrap();
        db.set_thread_lineage(&orphan.id, None, Some("del-orphan"), t0 + 150)
            .unwrap();
        db.update_thread_state_and_metrics(&orphan.id, &ThreadRunState::NeedsAttention, &TurnMetrics::empty(), t0 + 150)
            .unwrap();
        orphan_attn_id = orphan.id.clone();

        // Unclassified thread (unknown origin).
        let uncl = db
            .create_thread_with_meta(
                &proj.id,
                "Legacy Unclassified",
                HarnessKind::Codex,
                Some("M1"),
                None,
                None,
                &ThreadCreationMeta::from_origin(ThreadCreationOrigin::Unknown),
                t0 + 160,
            )
            .unwrap();
        unclassified_id = uncl.id.clone();

        // Two recurring automation runs sharing automation_id="nightly-check".
        let a1 = db
            .create_thread_with_meta(
                &proj.id,
                "Nightly Check #1",
                HarnessKind::Codex,
                Some("M1"),
                None,
                None,
                &ThreadCreationMeta::automation(
                    ThreadCreationOrigin::ScheduledRepeat,
                    Some("nightly-check".into()),
                    Some("run-1".into()),
                ),
                t0 + 170,
            )
            .unwrap();
        auto1_id = a1.id.clone();
        let a2 = db
            .create_thread_with_meta(
                &proj.id,
                "Nightly Check #2",
                HarnessKind::Codex,
                Some("M1"),
                None,
                None,
                &ThreadCreationMeta::automation(
                    ThreadCreationOrigin::ScheduledRepeat,
                    Some("nightly-check".into()),
                    Some("run-2".into()),
                ),
                t0 + 180,
            )
            .unwrap();
        auto2_id = a2.id.clone();

        // 4 additional top-level user roots (so 5 total Main roots: P + R1..R4).
        for idx in 1..=4_i64 {
            let _ = db
                .create_thread(
                    &proj.id,
                    &format!("Main Root #{idx}"),
                    HarnessKind::Codex,
                    Some("M1"),
                    None,
                    None,
                    t0 + 200 + idx * 10,
                )
                .unwrap();
        }

        // 35 newer delegated noise threads (updated_at_ms > all Main roots!) to verify pre-pagination filtering.
        for idx in 1..=35_i64 {
            let noise = db
                .create_thread_with_meta(
                    &proj.id,
                    &format!("Noise Child #{idx}"),
                    HarnessKind::Codex,
                    Some("M1"),
                    None,
                    None,
                    &ThreadCreationMeta::from_origin(ThreadCreationOrigin::Delegated),
                    t0 + 1000 + idx,
                )
                .unwrap();
            db.set_thread_lineage(&noise.id, None, Some(&format!("del-noise-{idx}")), t0 + 1000 + idx)
                .unwrap();
        }
    }

    let (server, server_id, server_addr) = spawn_peer_node_with_db(&dir, "server", db_path.clone());
    // Set live `Running` states AFTER cold-start crash recovery (`reconcile_stale_running_threads_on_startup`)
    // has completed so the runtime does not reset them to `idle` and bump their `updated_at_ms`.
    {
        let mut db = WorkbenchDb::open(&db_path).expect("reopen server db for live running states");
        db.update_thread_state_and_metrics(
            &c_id,
            &ThreadRunState::Running {
                action_summary: "Building artifacts".into(),
            },
            &TurnMetrics::empty(),
            t0 + 110,
        )
        .unwrap();
        db.update_thread_state_and_metrics(
            &hidden_child_id,
            &ThreadRunState::Running {
                action_summary: "Secret".into(),
            },
            &TurnMetrics::empty(),
            t0 + 130,
        )
        .unwrap();
    }
    let (peer_a, peer_a_id, peer_a_addr) = spawn_peer_node(&dir, "peer-a");
    mutually_pair_nodes(
        (&server, &server_id, server_addr),
        (&peer_a, &peer_a_id, peer_a_addr),
    );
    let mut caps = PeerCapabilities::read_only();
    caps.allow_create_thread = true;
    caps.allow_send = true;
    update_grant(
        &server,
        &peer_a_id,
        0,
        make_draft(&["sws-a"], &[(HarnessKind::Codex, &["M1"])], caps),
    );

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let client = PeerRpcClient::connect_tcp(
            &peer_a.peer_mtls_connector().unwrap(),
            &server_id,
            &server_addr.to_string(),
        )
        .await
        .expect("connect peer_a -> server");

        // 1. Capabilities advertise v2 index/intent/event features; `file_bytes_v1` MUST stay off
        //    on default `read_only()` grants until `allow_read_file_bytes` is explicitly granted (`P0-02`).
        let caps_resp = client
            .get_capabilities(&RemoteGetCapabilitiesParams {
                shared_workspace_id: Some("sws-a".into()),
            })
            .await
            .expect("get_capabilities");
        assert!(caps_resp.features.iter().any(|f| f == FEATURE_THREAD_INDEX_V1));
        assert!(caps_resp.features.iter().any(|f| f == FEATURE_CREATION_INTENT_V1));
        assert!(caps_resp.features.iter().any(|f| f == FEATURE_THREAD_INDEX_EVENTS_V1));
        assert!(!caps_resp.features.iter().any(|f| f == FEATURE_FILE_BYTES_V1));
        assert!(!caps_resp.capabilities.allow_read_file_bytes);

        // 2. Legacy list_threads (top_level_only omitted) stays 100% backward compatible.
        let legacy = client
            .list_threads(&ListRemoteThreadsParams {
                shared_workspace_id: Some("sws-a".into()),
                search: None,
                cursor: None,
                limit: Some(5),
                top_level_only: None,
            })
            .await
            .expect("legacy list_threads");
        assert_eq!(legacy.threads.len(), 5);
        assert!(legacy.thread_rollups.is_empty());
        assert!(legacy.threads[0].title.starts_with("Noise Child"));

        // 3. list_threads(top_level_only=true, limit=3) fills full page 1 + page 2 without short pages.
        let top_p1 = client
            .list_threads(&ListRemoteThreadsParams {
                shared_workspace_id: Some("sws-a".into()),
                search: None,
                cursor: None,
                limit: Some(3),
                top_level_only: Some(true),
            })
            .await
            .expect("top_level_only page 1");
        assert_eq!(top_p1.threads.len(), 3, "page 1 must not suffer short page");
        assert!(top_p1.has_more);
        assert!(top_p1.next_cursor.is_some());

        let top_p2 = client
            .list_threads(&ListRemoteThreadsParams {
                shared_workspace_id: Some("sws-a".into()),
                search: None,
                cursor: top_p1.next_cursor.clone(),
                limit: Some(3),
                top_level_only: Some(true),
            })
            .await
            .expect("top_level_only page 2");
        assert_eq!(top_p2.threads.len(), 2, "remaining 2 of 5 main roots on page 2");
        assert!(!top_p2.has_more);

        // Verify P's rollup in top_level_only response matches exact T03 counts (1/2/1/1).
        let p_rollup = top_p2
            .thread_rollups
            .get(&p_id)
            .expect("P rollup present on page 2");
        assert_eq!(p_rollup.direct_child_count, 1);
        assert_eq!(p_rollup.child_count, 2);
        assert_eq!(p_rollup.running_child_count, 1);
        assert_eq!(p_rollup.attention_child_count, 1);
        assert_eq!(p_rollup.creation_origin, ThreadCreationOrigin::UserLocal);
        assert!(!p_rollup.is_delegated);
        // G's 2 questions are surfaced in pending_interactions attributed strictly to G (not P).
        assert_eq!(
            top_p2
                .pending_interactions
                .iter()
                .filter(|pi| pi.thread_id == g_id)
                .count(),
            2
        );

        // 4. list_thread_index(view=main) with global counts & status filters.
        let main_idx = client
            .list_thread_index(&ListThreadIndexParams {
                view: ThreadIndexView::Main,
                shared_workspace_id: Some("sws-a".into()),
                parent_thread_id: None,
                search: None,
                origin_group: None,
                status: None,
                harness: None,
                cursor: None,
                limit: Some(10),
                pending_cursor: None,
            })
            .await
            .expect("list_thread_index main");
        assert_eq!(main_idx.rows.len(), 5);
        assert!(!main_idx.has_more);
        assert_eq!(main_idx.attention_thread_count, Some(2)); // G + orphan_attn
        assert_eq!(main_idx.unclassified_count, Some(1));
        assert_eq!(main_idx.automation_count, Some(2));
        let p_row = main_idx
            .rows
            .iter()
            .find(|r| r.summary.thread_id == p_id)
            .expect("P in main index");
        assert_eq!(p_row.direct_child_count, 1);
        assert_eq!(p_row.child_count, 2);
        assert_eq!(p_row.running_child_count, 1);
        assert_eq!(p_row.attention_child_count, 1);
        assert_eq!(p_row.summary.pending_interaction_count, 0);

        let running_main = client
            .list_thread_index(&ListThreadIndexParams {
                view: ThreadIndexView::Main,
                shared_workspace_id: Some("sws-a".into()),
                parent_thread_id: None,
                search: None,
                origin_group: None,
                status: Some(ThreadStatusFilter::Running),
                harness: None,
                cursor: None,
                limit: Some(10),
                pending_cursor: None,
            })
            .await
            .expect("main status=running");
        assert_eq!(running_main.rows.len(), 1);
        assert_eq!(running_main.rows[0].summary.thread_id, p_id);

        let attn_main = client
            .list_thread_index(&ListThreadIndexParams {
                view: ThreadIndexView::Main,
                shared_workspace_id: Some("sws-a".into()),
                parent_thread_id: None,
                search: None,
                origin_group: None,
                status: Some(ThreadStatusFilter::Attention),
                harness: None,
                cursor: None,
                limit: Some(10),
                pending_cursor: None,
            })
            .await
            .expect("main status=attention");
        assert_eq!(attn_main.rows.len(), 1);
        assert_eq!(attn_main.rows[0].summary.thread_id, p_id);

        // 5. list_thread_index(view=children) traverses P -> C -> G while hiding unauthorized & archived children.
        let p_children = client
            .list_thread_index(&ListThreadIndexParams {
                view: ThreadIndexView::Children,
                shared_workspace_id: Some("sws-a".into()),
                parent_thread_id: Some(p_id.clone()),
                search: None,
                origin_group: None,
                status: None,
                harness: None,
                cursor: None,
                limit: Some(10),
                pending_cursor: None,
            })
            .await
            .expect("children of P");
        assert_eq!(p_children.rows.len(), 1);
        assert_eq!(p_children.rows[0].summary.thread_id, c_id);
        // P1-02: unverified `del-c` (no local `delegation_requests` row) MUST NOT leak into index summary.
        assert_eq!(p_children.rows[0].summary.delegation_request_id, None);
        assert_eq!(p_children.rows[0].summary.delegation_phase, None);
        assert!(p_children.rows[0].is_delegated);
        assert_eq!(p_children.rows[0].direct_child_count, 1);
        assert_eq!(p_children.rows[0].child_count, 1);
        assert_eq!(p_children.rows[0].attention_child_count, 1);

        let c_children = client
            .list_thread_index(&ListThreadIndexParams {
                view: ThreadIndexView::Children,
                shared_workspace_id: Some("sws-a".into()),
                parent_thread_id: Some(c_id.clone()),
                search: None,
                origin_group: None,
                status: None,
                harness: None,
                cursor: None,
                limit: Some(10),
                pending_cursor: None,
            })
            .await
            .expect("children of C");
        assert_eq!(c_children.rows.len(), 1);
        assert_eq!(c_children.rows[0].summary.thread_id, g_id);

        // Unauthorized & archived parent IDs return 404 not_found.
        let hidden_err = client
            .list_thread_index(&ListThreadIndexParams {
                view: ThreadIndexView::Children,
                shared_workspace_id: Some("sws-a".into()),
                parent_thread_id: Some(hidden_child_id.clone()),
                search: None,
                origin_group: None,
                status: None,
                harness: None,
                cursor: None,
                limit: Some(10),
                pending_cursor: None,
            })
            .await
            .expect_err("unauthorized parent must 404");
        assert_eq!(hidden_err.status_code, 404);

        let archived_err = client
            .list_thread_index(&ListThreadIndexParams {
                view: ThreadIndexView::Children,
                shared_workspace_id: Some("sws-a".into()),
                parent_thread_id: Some(archived_child_id.clone()),
                search: None,
                origin_group: None,
                status: None,
                harness: None,
                cursor: None,
                limit: Some(10),
                pending_cursor: None,
            })
            .await
            .expect_err("archived parent must 404");
        assert_eq!(archived_err.status_code, 404);

        // 6. list_thread_index(view=attention) includes both G (with 2 interactions) and orphan_attn.
        let attn = client
            .list_thread_index(&ListThreadIndexParams {
                view: ThreadIndexView::Attention,
                shared_workspace_id: None,
                parent_thread_id: None,
                search: None,
                origin_group: None,
                status: None,
                harness: None,
                cursor: None,
                limit: Some(10),
                pending_cursor: None,
            })
            .await
            .expect("attention view");
        assert_eq!(attn.rows.len(), 2);
        let g_attn = attn
            .rows
            .iter()
            .find(|r| r.summary.thread_id == g_id)
            .expect("G in attention");
        assert_eq!(g_attn.pending_interactions.len(), 2);
        assert!(attn.rows.iter().any(|r| r.summary.thread_id == orphan_attn_id));

        // 7. list_thread_index(view=all) origin groups: automation & unclassified.
        let auto_rows = client
            .list_thread_index(&ListThreadIndexParams {
                view: ThreadIndexView::All,
                shared_workspace_id: Some("sws-a".into()),
                parent_thread_id: None,
                search: None,
                origin_group: Some(ThreadOriginGroup::Automation),
                status: None,
                harness: None,
                cursor: None,
                limit: Some(10),
                pending_cursor: None,
            })
            .await
            .expect("automation bucket");
        assert_eq!(auto_rows.rows.len(), 2);
        assert!(auto_rows.rows.iter().any(|r| r.summary.thread_id == auto1_id));
        assert!(auto_rows.rows.iter().any(|r| r.summary.thread_id == auto2_id));
        assert_eq!(auto_rows.rows[0].automation_run_count, 2);
        assert!(auto_rows.rows[0].automation_group_key.is_some());
        assert_eq!(
            auto_rows.rows[0].automation_group_key,
            auto_rows.rows[1].automation_group_key
        );

        let uncl_rows = client
            .list_thread_index(&ListThreadIndexParams {
                view: ThreadIndexView::All,
                shared_workspace_id: Some("sws-a".into()),
                parent_thread_id: None,
                search: None,
                origin_group: Some(ThreadOriginGroup::Unclassified),
                status: None,
                harness: None,
                cursor: None,
                limit: Some(10),
                pending_cursor: None,
            })
            .await
            .expect("unclassified bucket");
        assert_eq!(uncl_rows.rows.len(), 1);
        assert_eq!(uncl_rows.rows[0].summary.thread_id, unclassified_id);

        // 8. Invalid view/param combinations and tampered cursors are strictly rejected.
        let bad_combo = client
            .list_thread_index(&ListThreadIndexParams {
                view: ThreadIndexView::Attention,
                shared_workspace_id: None,
                parent_thread_id: None,
                search: Some("forbidden".into()),
                origin_group: None,
                status: None,
                harness: None,
                cursor: None,
                limit: Some(10),
                pending_cursor: None,
            })
            .await
            .expect_err("attention + search must fail 400");
        assert_eq!(bad_combo.status_code, 400);
        assert_eq!(bad_combo.code, "invalid_payload");

        let bad_cursor = client
            .list_thread_index(&ListThreadIndexParams {
                view: ThreadIndexView::Main,
                shared_workspace_id: Some("sws-a".into()),
                parent_thread_id: None,
                search: None,
                origin_group: None,
                status: None,
                harness: None,
                cursor: Some("not-a-valid-cursor".into()),
                limit: Some(10),
                pending_cursor: None,
            })
            .await
            .expect_err("malformed cursor must fail 400 invalid_cursor");
        assert_eq!(bad_cursor.status_code, 400);
        assert_eq!(bad_cursor.code, "invalid_cursor");

        // 9. `create_thread` with `creation_intent="interactive"` -> user_peer (visible in view=main),
        //    whereas omitted `creation_intent` -> unknown (visible in origin_group=unclassified).
        let peer_created = client
            .create_thread(&RemoteCreateThreadParams {
                shared_workspace_id: "sws-a".into(),
                harness: HarnessKind::Codex,
                model_id: Some("M1".into()),
                thinking_level: None,
                first_prompt: "Interactive mobile thread".into(),
                client_op_id: None,
                annotations: Vec::new(),
                creation_intent: Some("interactive".into()),
            })
            .await
            .expect("create_thread with creation_intent=interactive");

        let legacy_created = client
            .create_thread(&RemoteCreateThreadParams {
                shared_workspace_id: "sws-a".into(),
                harness: HarnessKind::Codex,
                model_id: Some("M1".into()),
                thinking_level: None,
                first_prompt: "Legacy remote thread without intent".into(),
                client_op_id: None,
                annotations: Vec::new(),
                creation_intent: None,
            })
            .await
            .expect("create_thread without creation_intent");

        let main_after = client
            .list_thread_index(&ListThreadIndexParams {
                view: ThreadIndexView::Main,
                shared_workspace_id: Some("sws-a".into()),
                parent_thread_id: None,
                search: None,
                origin_group: None,
                status: None,
                harness: None,
                cursor: None,
                limit: Some(20),
                pending_cursor: None,
            })
            .await
            .expect("main after creates");
        let peer_row = main_after
            .rows
            .iter()
            .find(|r| r.summary.thread_id == peer_created.thread_id)
            .expect("interactive peer thread appears in main view");
        assert_eq!(peer_row.creation_origin, ThreadCreationOrigin::UserPeer);
        assert!(
            !main_after
                .rows
                .iter()
                .any(|r| r.summary.thread_id == legacy_created.thread_id),
            "legacy remote create without intent must stay in unclassified"
        );
    });

    peer_a.shutdown_sync();
    server.shutdown_sync();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wo_142a_get_thread_path_ancestry_broken_chain_cycle_and_auth_isolation() {
    let dir = temp_test_dir("thread-path");
    let server_dir = dir.join("server");
    std::fs::create_dir_all(&server_dir).unwrap();
    let db_path = server_dir.join("server.sqlite");
    let ws1_dir = dir.join("ws-1");
    let ws2_dir = dir.join("ws-2");
    std::fs::create_dir_all(&ws1_dir).unwrap();
    std::fs::create_dir_all(&ws2_dir).unwrap();

    let t0 = unix_epoch_ms() - 50_000;
    let p_id: String;
    let c_id: String;
    let g_id: String;
    let ws1_root_id: String;
    let ws2_child_id: String;
    let leaf_under_archived_id: String;
    let child_under_unauth_id: String;
    let unauth_parent_id: String;
    let cyc_a_id: String;
    let deleted_parent_id: String;
    let deleted_parent_child_id: String;

    {
        let mut db = WorkbenchDb::open(&db_path).expect("open db");
        let proj1 = db
            .open_or_create_project(&ws1_dir.to_string_lossy(), t0)
            .unwrap();
        let proj2 = db
            .open_or_create_project(&ws2_dir.to_string_lossy(), t0 + 1)
            .unwrap();
        db.upsert_shared_workspace(&proj1.id, Some("sws-1"), true, t0 + 2)
            .unwrap();
        db.upsert_shared_workspace(&proj2.id, Some("sws-2"), true, t0 + 3)
            .unwrap();

        // 1. Full 3-level visible chain: P -> C -> G
        let p = db
            .create_thread(&proj1.id, "Root P", HarnessKind::Codex, Some("M1"), None, None, t0 + 10)
            .unwrap();
        let c = db
            .create_thread(&proj1.id, "Child C", HarnessKind::Codex, Some("M1"), None, None, t0 + 11)
            .unwrap();
        let g = db
            .create_thread(&proj1.id, "Grandchild G", HarnessKind::Codex, Some("M1"), None, None, t0 + 12)
            .unwrap();
        db.set_thread_lineage(&c.id, Some(&p.id), Some("d1"), t0 + 11)
            .unwrap();
        db.set_thread_lineage(&g.id, Some(&c.id), Some("d2"), t0 + 12)
            .unwrap();
        p_id = p.id;
        c_id = c.id;
        g_id = g.id;

        // 2. Cross-workspace visible chain: ws1_root (sws-1) -> ws2_child (sws-2)
        let r1 = db
            .create_thread(&proj1.id, "WS1 Root", HarnessKind::Codex, Some("M1"), None, None, t0 + 20)
            .unwrap();
        let c2 = db
            .create_thread(&proj2.id, "WS2 Child", HarnessKind::Codex, Some("M1"), None, None, t0 + 21)
            .unwrap();
        db.set_thread_lineage(&c2.id, Some(&r1.id), Some("d-cross"), t0 + 21)
            .unwrap();
        ws1_root_id = r1.id;
        ws2_child_id = c2.id;

        // 3. Broken chain via archived middle node: RootA -> ArchivedMid -> Leaf
        let root_a = db
            .create_thread(&proj1.id, "RootA Hidden Above", HarnessKind::Codex, Some("M1"), None, None, t0 + 30)
            .unwrap();
        let arch_mid = db
            .create_thread(&proj1.id, "ArchivedMid Secret", HarnessKind::Codex, Some("M1"), None, None, t0 + 31)
            .unwrap();
        let leaf = db
            .create_thread(&proj1.id, "Visible Leaf", HarnessKind::Codex, Some("M1"), None, None, t0 + 32)
            .unwrap();
        db.set_thread_lineage(&arch_mid.id, Some(&root_a.id), Some("d-m"), t0 + 31)
            .unwrap();
        db.set_thread_lineage(&leaf.id, Some(&arch_mid.id), Some("d-l"), t0 + 32)
            .unwrap();
        // Archive arch_mid + leaf, then unarchive ONLY leaf so arch_mid remains archived.
        db.archive_thread_cascade(&arch_mid.id, t0 + 33).unwrap();
        db.unarchive_thread(&leaf.id, false, t0 + 34).unwrap();
        leaf_under_archived_id = leaf.id;

        // 4. Broken chain via unauthorized-model parent
        let unauth_p = db
            .create_thread(&proj1.id, "Secret Model Parent", HarnessKind::Codex, Some("M-SECRET"), None, None, t0 + 40)
            .unwrap();
        let vis_c = db
            .create_thread(&proj1.id, "Visible Child Of Secret", HarnessKind::Codex, Some("M1"), None, None, t0 + 41)
            .unwrap();
        db.set_thread_lineage(&vis_c.id, Some(&unauth_p.id), Some("d-unauth"), t0 + 41)
            .unwrap();
        unauth_parent_id = unauth_p.id;
        child_under_unauth_id = vis_c.id;

        // 5. Cycle: cyc_a <-> cyc_b
        let cyc_a = db
            .create_thread(&proj1.id, "Cycle A", HarnessKind::Codex, Some("M1"), None, None, t0 + 50)
            .unwrap();
        let cyc_b = db
            .create_thread(&proj1.id, "Cycle B", HarnessKind::Codex, Some("M1"), None, None, t0 + 51)
            .unwrap();
        db.set_thread_lineage(&cyc_a.id, Some(&cyc_b.id), Some("d-ca"), t0 + 50)
            .unwrap();
        db.set_thread_lineage(&cyc_b.id, Some(&cyc_a.id), Some("d-cb"), t0 + 51)
            .unwrap();
        cyc_a_id = cyc_a.id;

        // 6. Broken delegated chain after parent deletion (`ON DELETE SET NULL`, `P2-01`).
        let del_parent = db
            .create_thread(&proj1.id, "Soon Deleted Parent", HarnessKind::Codex, Some("M1"), None, None, t0 + 60)
            .unwrap();
        let del_child = db
            .create_thread_with_meta(
                &proj1.id,
                "Orphaned After Parent Delete",
                HarnessKind::Codex,
                Some("M1"),
                None,
                None,
                &ThreadCreationMeta::from_origin(ThreadCreationOrigin::Delegated),
                t0 + 61,
            )
            .unwrap();
        db.set_thread_lineage(&del_child.id, Some(&del_parent.id), Some("d-gone"), t0 + 61)
            .unwrap();
        deleted_parent_id = del_parent.id;
        deleted_parent_child_id = del_child.id;
    }
    {
        let raw = rusqlite::Connection::open(&db_path).expect("open raw sqlite for parent delete");
        raw.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        raw.execute(
            "DELETE FROM threads WHERE id = ?1",
            rusqlite::params![&deleted_parent_id],
        )
        .unwrap();
    }

    let (server, server_id, server_addr) = spawn_peer_node_with_db(&dir, "server", db_path);
    let (peer_a, peer_a_id, peer_a_addr) = spawn_peer_node(&dir, "peer-a");
    mutually_pair_nodes(
        (&server, &server_id, server_addr),
        (&peer_a, &peer_a_id, peer_a_addr),
    );
    update_grant(
        &server,
        &peer_a_id,
        0,
        make_draft(
            &["sws-1", "sws-2"],
            &[(HarnessKind::Codex, &["M1"])],
            PeerCapabilities::read_only(),
        ),
    );

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let client = PeerRpcClient::connect_tcp(
            &peer_a.peer_mtls_connector().unwrap(),
            &server_id,
            &server_addr.to_string(),
        )
        .await
        .expect("connect");

        // Full 3-level chain
        let path = client
            .get_thread_path(&GetThreadPathParams {
                thread_id: g_id.clone(),
                shared_workspace_id: None,
            })
            .await
            .expect("path for G");
        assert!(path.complete);
        let ids: Vec<&str> = path.nodes.iter().map(|n| n.thread_id.as_str()).collect();
        assert_eq!(ids, vec![p_id.as_str(), c_id.as_str(), g_id.as_str()]);

        // Cross-workspace chain without workspace filter returns both workspaces
        let cross = client
            .get_thread_path(&GetThreadPathParams {
                thread_id: ws2_child_id.clone(),
                shared_workspace_id: None,
            })
            .await
            .expect("cross-workspace path");
        assert!(cross.complete);
        assert_eq!(cross.nodes.len(), 2);
        assert_eq!(cross.nodes[0].thread_id, ws1_root_id);
        assert_eq!(cross.nodes[0].shared_workspace_id, "sws-1");
        assert_eq!(cross.nodes[1].thread_id, ws2_child_id);
        assert_eq!(cross.nodes[1].shared_workspace_id, "sws-2");

        // Cross-workspace chain constrained to sws-2 stops at sws-2 boundary
        let scoped = client
            .get_thread_path(&GetThreadPathParams {
                thread_id: ws2_child_id.clone(),
                shared_workspace_id: Some("sws-2".into()),
            })
            .await
            .expect("scoped path");
        assert!(!scoped.complete);
        assert_eq!(scoped.nodes.len(), 1);
        assert_eq!(scoped.nodes[0].thread_id, ws2_child_id);

        // Broken chain (archived middle node) stops cleanly and never bridges to RootA
        let broken_arch = client
            .get_thread_path(&GetThreadPathParams {
                thread_id: leaf_under_archived_id.clone(),
                shared_workspace_id: None,
            })
            .await
            .expect("broken archived chain");
        assert!(!broken_arch.complete);
        assert_eq!(broken_arch.nodes.len(), 1);
        assert_eq!(broken_arch.nodes[0].thread_id, leaf_under_archived_id);

        // Broken chain (unauthorized parent) stops cleanly without leaking parent ID/title
        let broken_unauth = client
            .get_thread_path(&GetThreadPathParams {
                thread_id: child_under_unauth_id.clone(),
                shared_workspace_id: None,
            })
            .await
            .expect("broken unauth chain");
        assert!(!broken_unauth.complete);
        assert_eq!(broken_unauth.nodes.len(), 1);
        assert_eq!(broken_unauth.nodes[0].thread_id, child_under_unauth_id);

        // Unauthorized target itself -> 404
        let unauth_target = client
            .get_thread_path(&GetThreadPathParams {
                thread_id: unauth_parent_id.clone(),
                shared_workspace_id: None,
            })
            .await
            .expect_err("unauthorized target must 404");
        assert_eq!(unauth_target.status_code, 404);

        // Cycle terminates cleanly with `complete = false`
        let cyc_path = client
            .get_thread_path(&GetThreadPathParams {
                thread_id: cyc_a_id.clone(),
                shared_workspace_id: None,
            })
            .await
            .expect("cycle must terminate safely");
        assert!(!cyc_path.complete);
        assert_eq!(cyc_path.nodes.len(), 2);
        assert_eq!(cyc_path.nodes.last().unwrap().thread_id, cyc_a_id);

        // P2-01: Real user root `P` returns `complete = true`, whereas a delegated child whose
        // parent was deleted (`parent_thread_id IS NULL`) MUST return `complete = false`.
        let root_path = client
            .get_thread_path(&GetThreadPathParams {
                thread_id: p_id.clone(),
                shared_workspace_id: None,
            })
            .await
            .expect("real root path");
        assert!(root_path.complete);
        assert_eq!(root_path.nodes.len(), 1);
        assert_eq!(root_path.nodes[0].thread_id, p_id);

        let broken_deleted_parent = client
            .get_thread_path(&GetThreadPathParams {
                thread_id: deleted_parent_child_id.clone(),
                shared_workspace_id: None,
            })
            .await
            .expect("deleted-parent delegated child path");
        assert!(
            !broken_deleted_parent.complete,
            "delegated child with deleted parent must report complete=false"
        );
        assert_eq!(broken_deleted_parent.nodes.len(), 1);
        assert_eq!(broken_deleted_parent.nodes[0].thread_id, deleted_parent_child_id);
    });

    peer_a.shutdown_sync();
    server.shutdown_sync();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wo_142a_subscribe_thread_index_pushes_for_visible_changes_and_blocks_internal_methods() {
    let dir = temp_test_dir("index-sub");
    let (server, server_id, server_addr) = spawn_peer_node(&dir, "server");
    let (peer_a, peer_a_id, peer_a_addr) = spawn_peer_node(&dir, "peer-a");
    mutually_pair_nodes(
        (&server, &server_id, server_addr),
        (&peer_a, &peer_a_id, peer_a_addr),
    );
    let proj_id = open_and_share_workspace(&server, &dir.join("ws-sub"), "sws-sub");
    let grant_v1 = update_grant(
        &server,
        &peer_a_id,
        0,
        make_draft(
            &["sws-sub"],
            &[(HarnessKind::Codex, &["M1"])],
            PeerCapabilities::read_only(),
        ),
    );

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let client = PeerRpcClient::connect_tcp(
            &peer_a.peer_mtls_connector().unwrap(),
            &server_id,
            &server_addr.to_string(),
        )
        .await
        .expect("connect");

        // Internal-only methods MUST return 404 unknown_method from the wire.
        for internal in [
            "__authorize_thread_view",
            "__authorize_thread_index",
            "__check_thread_index_visibility",
            "__authorize_file_bytes",
            "__verify_file_bytes_grant",
        ] {
            let err = client
                .call_raw(internal, json!({}))
                .await
                .expect_err("internal method must be rejected from wire");
            assert_eq!(err.status_code, 404, "expected 404 for {internal}");
            assert_eq!(err.code, "unknown_method");
        }

        let sub = client
            .subscribe_thread_index()
            .await
            .expect("subscribe_thread_index");
        assert_eq!(sub.host_id, server_id);
        assert!(sub.subscription_id >= 1);

        // Create an UNAUTHORIZED-model thread -> must NOT leak an invalidation push.
        server
            .try_send(UiCommand::CreateThread {
                workspace_id: proj_id.clone(),
                title: "Unauthorized Secret Thread".into(),
                harness: HarnessKind::Codex,
                model_id: Some("M-FORBIDDEN".into()),
                thinking_level: None,
                native_session_id: None,
            })
            .unwrap();
        let hidden_thread = recv_matching(&server, Duration::from_secs(5), |ev| match ev {
            CoreEvent::ThreadCreated { thread, .. }
                if thread.title == "Unauthorized Secret Thread" =>
            {
                Some(thread)
            }
            _ => None,
        });
        let no_leak = tokio::time::timeout(Duration::from_millis(450), client.recv_push_event()).await;
        assert!(
            no_leak.is_err(),
            "unauthorized thread creation must NOT emit ThreadIndexInvalidated: {no_leak:?}"
        );

        // P1-01: Deterministically overflow the 256-slot filtered index subscription queue with
        // 400 synchronous lifecycle events exclusively targeting the UNAUTHORIZED thread to force
        // `SubscriberFrame::Lagged`. Digest-backed recovery MUST confirm zero visible change and
        // emit ZERO push notifications (eliminating the Lagged side channel).
        let sub_reg = server
            .peer_rpc_backend()
            .expect("peer_rpc_backend")
            .subscriptions()
            .clone();
        for idx in 0..400u64 {
            let seq = 900_000 + idx;
            sub_reg.publish(
                seq,
                &SequencedEvent {
                    seq,
                    event: CoreEvent::ThreadTitleUpdated {
                        thread_id: hidden_thread.id.clone(),
                        title: format!("Hidden Burst #{idx}"),
                    },
                },
            );
        }
        let no_lag_leak =
            tokio::time::timeout(Duration::from_millis(750), client.recv_push_event()).await;
        assert!(
            no_lag_leak.is_err(),
            "Lagged recovery from unauthorized burst must NOT emit push event: {no_lag_leak:?}"
        );

        // Create an AUTHORIZED thread -> must emit ThreadIndexInvalidated after coalesce window.
        server
            .try_send(UiCommand::CreateThread {
                workspace_id: proj_id.clone(),
                title: "Authorized Visible Thread".into(),
                harness: HarnessKind::Codex,
                model_id: Some("M1".into()),
                thinking_level: None,
                native_session_id: None,
            })
            .unwrap();
        let visible_thread = recv_matching(&server, Duration::from_secs(5), |ev| match ev {
            CoreEvent::ThreadCreated { thread, .. }
                if thread.title == "Authorized Visible Thread" =>
            {
                Some(thread)
            }
            _ => None,
        });
        let pushed = tokio::time::timeout(Duration::from_secs(3), client.recv_push_event())
            .await
            .expect("expected ThreadIndexInvalidated before timeout")
            .expect("push stream open");
        assert_eq!(
            pushed,
            PeerPushEvent::ThreadIndexInvalidated {
                subscription_id: sub.subscription_id,
                host_id: server_id.clone(),
            }
        );

        // P1-01: In-place visible thread change + FullRefresh in the SAME 250 ms coalesce window
        // must preserve candidate visibility & digest diff and still push ThreadIndexInvalidated.
        server
            .try_send(UiCommand::RenameThread {
                thread_id: visible_thread.id.clone(),
                title: "Authorized Visible Thread Renamed".into(),
            })
            .unwrap();
        server.try_send(UiCommand::PurgeAllArchivedThreads).unwrap();
        let pushed_after_full = tokio::time::timeout(Duration::from_secs(3), client.recv_push_event())
            .await
            .expect("expected ThreadIndexInvalidated when candidate change shares window with FullRefresh")
            .expect("push stream open");
        assert_eq!(
            pushed_after_full,
            PeerPushEvent::ThreadIndexInvalidated {
                subscription_id: sub.subscription_id,
                host_id: server_id.clone(),
            }
        );

        // P1-01: Updating the caller's grant terminates the server-side subscription with an
        // explicit `ThreadIndexClosed { reason: "grant_changed" }` event so clients re-subscribe.
        let grant_v2 = update_grant(
            &server,
            &peer_a_id,
            grant_v1.version,
            make_draft(
                &["sws-sub"],
                &[(HarnessKind::Codex, &["M1"])],
                PeerCapabilities::read_only(),
            ),
        );
        let closed = tokio::time::timeout(Duration::from_secs(3), client.recv_push_event())
            .await
            .expect("expected ThreadIndexClosed on GrantChanged")
            .expect("push stream open");
        assert_eq!(
            closed,
            PeerPushEvent::ThreadIndexClosed {
                subscription_id: sub.subscription_id,
                host_id: server_id.clone(),
                reason: "grant_changed".into(),
            }
        );

        // P1-01b: Re-subscribe, deterministically overflow the filtered queue so `Lagged` drops a
        // concurrent `PeerGrantUpdated` event, and confirm `(grant_id, grant_version)` binding in
        // Lagged recovery STILL terminates the subscription with `ThreadIndexClosed(grant_changed)`.
        let sub2 = client
            .subscribe_thread_index()
            .await
            .expect("resubscribe after ThreadIndexClosed");
        assert!(sub2.subscription_id > sub.subscription_id);
        for idx in 0..400u64 {
            let seq = 950_000 + idx;
            sub_reg.publish(
                seq,
                &SequencedEvent {
                    seq,
                    event: CoreEvent::ThreadTitleUpdated {
                        thread_id: hidden_thread.id.clone(),
                        title: format!("Hidden Burst Before Grant Change #{idx}"),
                    },
                },
            );
        }
        // `sub2`'s channel is now lagged (`lagged_from_seq.is_some()`), so this `UpdatePeerGrant`
        // event is dropped by `EventSubscriptionRegistry::publish` and MUST be caught by version
        // check during Lagged recovery!
        let _grant_v3 = update_grant(
            &server,
            &peer_a_id,
            grant_v2.version,
            make_draft(
                &["sws-sub"],
                &[(HarnessKind::Codex, &["M1"])],
                PeerCapabilities::read_only(),
            ),
        );
        let closed_after_lag = tokio::time::timeout(Duration::from_secs(3), client.recv_push_event())
            .await
            .expect("expected ThreadIndexClosed after Lagged dropped PeerGrantUpdated")
            .expect("push stream open");
        assert_eq!(
            closed_after_lag,
            PeerPushEvent::ThreadIndexClosed {
                subscription_id: sub2.subscription_id,
                host_id: server_id.clone(),
                reason: "grant_changed".into(),
            }
        );

        // Re-subscribing a third time works cleanly and unsubscribes cleanly.
        let sub3 = client
            .subscribe_thread_index()
            .await
            .expect("resubscribe after lagged grant_changed close");
        assert!(sub3.subscription_id > sub2.subscription_id);
        let unsub = client
            .unsubscribe_thread_index(sub3.subscription_id)
            .await
            .expect("unsubscribe_thread_index");
        assert_eq!(unsub["unsubscribed"], json!(true));
    });

    peer_a.shutdown_sync();
    server.shutdown_sync();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wo_142a_read_file_bytes_chunks_magic_sniffing_limits_and_sandbox_security() {
    let dir = temp_test_dir("file-bytes");
    let (server, server_id, server_addr) = spawn_peer_node(&dir, "server");
    let (peer_a, peer_a_id, peer_a_addr) = spawn_peer_node(&dir, "peer-a");
    mutually_pair_nodes(
        (&server, &server_id, server_addr),
        (&peer_a, &peer_a_id, peer_a_addr),
    );

    let ws_dir = dir.join("ws-files");
    std::fs::create_dir_all(ws_dir.join("docs")).unwrap();
    let ws_dir_str = ws_dir.to_string_lossy().to_string();
    let dir_str = dir.to_string_lossy().to_string();

    // Seed test fixtures:
    // 1. Empty file
    std::fs::write(ws_dir.join("empty.txt"), b"").unwrap();
    // 2. Multi-chunk PNG (420 KiB -> 3 chunks at 192 KiB)
    let mut png_bytes = vec![0x89_u8, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
    let target_png_len = 420 * 1024;
    while png_bytes.len() < target_png_len {
        let b = (png_bytes.len() % 251) as u8;
        png_bytes.push(b);
    }
    let expected_png_sha = sha256_hex(&png_bytes);
    std::fs::write(ws_dir.join("docs").join("diagram.png"), &png_bytes).unwrap();

    // 3. PDF
    std::fs::write(
        ws_dir.join("docs").join("spec.pdf"),
        b"%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n",
    )
    .unwrap();
    // 4. HTML
    std::fs::write(
        ws_dir.join("docs").join("page.html"),
        b"<!DOCTYPE html><html><body><h1>Hello</h1></body></html>",
    )
    .unwrap();
    // 5. Spoofed `.png` extension with plain text bytes -> must sniff `application/octet-stream`
    std::fs::write(ws_dir.join("docs").join("fake.png"), b"not actually a png").unwrap();
    // 6. Oversized file (16 MiB + 1 byte)
    {
        let huge = std::fs::File::create(ws_dir.join("docs").join("huge.bin")).unwrap();
        huge.set_len(MAX_REMOTE_FILE_BYTES_TOTAL + 1).unwrap();
    }
    // 7. Mutable file for 409 file_changed test
    let mutable_path = ws_dir.join("docs").join("mutable.bin");
    std::fs::write(&mutable_path, vec![0xAB_u8; 250 * 1024]).unwrap();
    // 8. UTF-8 text file for legacy read_file regression check
    std::fs::write(ws_dir.join("README.md"), b"# Hello Legacy ReadFile\n").unwrap();
    // 9. Outside-root secret
    std::fs::write(dir.join("secret.txt"), b"OUTSIDE_SECRET").unwrap();

    let _proj_id = open_and_share_workspace(&server, &ws_dir, "sws-files");
    // P0-02: Start with legacy `PeerCapabilities::read_only()` (`allow_read_files=true`,
    // `allow_read_file_bytes=false`) to verify original-binary reads are strictly denied by default.
    let grant_v1 = update_grant(
        &server,
        &peer_a_id,
        0,
        make_draft(
            &["sws-files"],
            &[(HarnessKind::Codex, &["M1"])],
            PeerCapabilities::read_only(),
        ),
    );

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let client = PeerRpcClient::connect_tcp(
            &peer_a.peer_mtls_connector().unwrap(),
            &server_id,
            &server_addr.to_string(),
        )
        .await
        .expect("connect");

        // 0a. P0-02: Legacy `read_only()` grant omits `file_bytes_v1`, keeps legacy `read_file`
        //     working, and denies `read_file_bytes` with 403 `permission_denied`.
        let caps_ro = client
            .get_capabilities(&RemoteGetCapabilitiesParams {
                shared_workspace_id: Some("sws-files".into()),
            })
            .await
            .expect("get_capabilities read_only");
        assert!(!caps_ro.features.iter().any(|f| f == FEATURE_FILE_BYTES_V1));
        assert!(caps_ro.capabilities.allow_read_files);
        assert!(!caps_ro.capabilities.allow_read_file_bytes);
        let ro_denied = client
            .read_file_bytes(&RemoteReadFileBytesParams {
                shared_workspace_id: "sws-files".into(),
                relative_path: "docs/spec.pdf".into(),
                offset: 0,
                length: Some(64),
                expected_revision: None,
            })
            .await
            .expect_err("read_only grant without allow_read_file_bytes must fail 403");
        assert_eq!(ro_denied.status_code, 403);
        assert_eq!(ro_denied.code, "permission_denied");

        // 0b. P0-02: `allow_read_file_bytes=true` WITHOUT `allow_read_files` must ALSO fail 403.
        let mut bytes_only_caps = PeerCapabilities::read_only();
        bytes_only_caps.allow_read_files = false;
        bytes_only_caps.allow_read_file_bytes = true;
        let grant_v2 = update_grant(
            &server,
            &peer_a_id,
            grant_v1.version,
            make_draft(
                &["sws-files"],
                &[(HarnessKind::Codex, &["M1"])],
                bytes_only_caps,
            ),
        );
        let caps_bytes_only = client
            .get_capabilities(&RemoteGetCapabilitiesParams {
                shared_workspace_id: Some("sws-files".into()),
            })
            .await
            .expect("get_capabilities bytes_only");
        assert!(
            !caps_bytes_only
                .features
                .iter()
                .any(|f| f == FEATURE_FILE_BYTES_V1)
        );
        let bytes_only_denied = client
            .read_file_bytes(&RemoteReadFileBytesParams {
                shared_workspace_id: "sws-files".into(),
                relative_path: "docs/spec.pdf".into(),
                offset: 0,
                length: Some(64),
                expected_revision: None,
            })
            .await
            .expect_err("allow_read_file_bytes without allow_read_files must fail 403");
        assert_eq!(bytes_only_denied.status_code, 403);
        assert_eq!(bytes_only_denied.code, "permission_denied");

        // 0b2. P0-02: Default `PeerCapabilities::all()` (desktop unrestricted default) MUST ALSO
        //      keep `allow_read_file_bytes == false`, omit `file_bytes_v1`, and deny 403.
        let grant_v2b = update_grant(
            &server,
            &peer_a_id,
            grant_v2.version,
            make_draft(
                &["sws-files"],
                &[(HarnessKind::Codex, &["M1"])],
                PeerCapabilities::all(),
            ),
        );
        let caps_all_default = client
            .get_capabilities(&RemoteGetCapabilitiesParams {
                shared_workspace_id: Some("sws-files".into()),
            })
            .await
            .expect("get_capabilities all default");
        assert!(
            !caps_all_default
                .features
                .iter()
                .any(|f| f == FEATURE_FILE_BYTES_V1),
            "default PeerCapabilities::all() must NOT advertise file_bytes_v1"
        );
        let all_default_denied = client
            .read_file_bytes(&RemoteReadFileBytesParams {
                shared_workspace_id: "sws-files".into(),
                relative_path: "docs/spec.pdf".into(),
                offset: 0,
                length: Some(64),
                expected_revision: None,
            })
            .await
            .expect_err("default PeerCapabilities::all() must deny read_file_bytes with 403");
        assert_eq!(all_default_denied.status_code, 403);
        assert_eq!(all_default_denied.code, "permission_denied");

        // 0c. P0-02 + P1-A: Explicitly enabling BOTH `allow_read_files` and `allow_read_file_bytes`
        //     advertises `file_bytes_v1` in `features`, unlocks chunked binary reads, AND keeps the
        //     wire `capabilities` JSON strictly compatible with legacy 17-field `deny_unknown_fields` clients!
        let full_file_caps = PeerCapabilities::read_only().with_read_file_bytes(true);
        let grant_v3 = update_grant(
            &server,
            &peer_a_id,
            grant_v2b.version,
            make_draft(
                &["sws-files"],
                &[(HarnessKind::Codex, &["M1"])],
                full_file_caps,
            ),
        );
        let raw_caps_wire = client
            .call_raw(
                "get_capabilities",
                json!({ "shared_workspace_id": "sws-files" }),
            )
            .await
            .expect("raw get_capabilities with file_bytes enabled");
        assert!(
            raw_caps_wire["capabilities"]
                .as_object()
                .expect("capabilities object")
                .get("allow_read_file_bytes")
                .is_none(),
            "P1-A: wire capabilities JSON MUST omit allow_read_file_bytes for legacy clients: {raw_caps_wire}"
        );
        #[derive(Debug, serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        #[allow(dead_code)]
        struct Legacy17CapsWire {
            allow_list_threads: bool,
            allow_read_thread: bool,
            allow_create_thread: bool,
            allow_send: bool,
            allow_steer: bool,
            allow_stop: bool,
            allow_change_config: bool,
            allow_resolve_approval: bool,
            allow_answer_question: bool,
            allow_read_files: bool,
            allow_read_diff: bool,
            allow_upload: bool,
            allow_read_attachment: bool,
            allow_read_tool_output: bool,
            allow_view_usage: bool,
            allow_delegate: bool,
            allow_watch: bool,
        }
        let _: Legacy17CapsWire =
            serde_json::from_value(raw_caps_wire["capabilities"].clone())
                .expect("strict 17-field legacy client must deserialize get_capabilities wire JSON");
        let caps_enabled = client
            .get_capabilities(&RemoteGetCapabilitiesParams {
                shared_workspace_id: Some("sws-files".into()),
            })
            .await
            .expect("get_capabilities with file_bytes enabled");
        assert!(
            caps_enabled
                .features
                .iter()
                .any(|f| f == FEATURE_FILE_BYTES_V1)
        );

        // 1. Empty file returns EOF at offset=0 with empty base64 & sha256("").
        let empty = client
            .read_file_bytes(&RemoteReadFileBytesParams {
                shared_workspace_id: "sws-files".into(),
                relative_path: "empty.txt".into(),
                offset: 0,
                length: None,
                expected_revision: None,
            })
            .await
            .expect("read empty file");
        assert_eq!(empty.bytes_read, 0);
        assert_eq!(empty.total_bytes, 0);
        assert!(empty.eof);
        assert_eq!(empty.data_base64, "");
        assert_eq!(empty.content_sha256.as_deref(), Some(sha256_hex(b"").as_str()));

        // 2. Multi-chunk PNG assembly & SHA-256 verification.
        let mut assembled = Vec::new();
        let mut offset = 0u64;
        let mut revision: Option<String> = None;
        let mut first_sha: Option<String> = None;
        let mut chunk_count = 0usize;
        loop {
            let chunk = client
                .read_file_bytes(&RemoteReadFileBytesParams {
                    shared_workspace_id: "sws-files".into(),
                    relative_path: "docs/diagram.png".into(),
                    offset,
                    length: None,
                    expected_revision: revision.clone(),
                })
                .await
                .expect("read png chunk");
            assert_eq!(chunk.mime_hint, "image/png");
            assert_eq!(chunk.total_bytes, png_bytes.len() as u64);
            assert_eq!(chunk.offset, offset);
            assert!(chunk.bytes_read <= MAX_REMOTE_FILE_CHUNK_BYTES);
            if chunk_count == 0 {
                assert_eq!(chunk.bytes_read, MAX_REMOTE_FILE_CHUNK_BYTES);
                assert!(!chunk.eof);
                first_sha = chunk.content_sha256.clone();
                revision = Some(chunk.revision.clone());
            } else {
                assert_eq!(chunk.content_sha256, None);
                assert_eq!(Some(chunk.revision.as_str()), revision.as_deref());
            }
            let raw = BASE64_STANDARD
                .decode(&chunk.data_base64)
                .expect("valid base64");
            assert_eq!(raw.len(), chunk.bytes_read);
            assembled.extend_from_slice(&raw);
            offset += chunk.bytes_read as u64;
            chunk_count += 1;
            if chunk.eof {
                break;
            }
        }
        assert_eq!(chunk_count, 3);
        assert_eq!(assembled, png_bytes);
        assert_eq!(first_sha.as_deref(), Some(expected_png_sha.as_str()));
        assert_eq!(sha256_hex(&assembled), expected_png_sha);

        // 3. PDF, HTML, and spoofed `.png` magic checks.
        let pdf = client
            .read_file_bytes(&RemoteReadFileBytesParams {
                shared_workspace_id: "sws-files".into(),
                relative_path: "docs/spec.pdf".into(),
                offset: 0,
                length: None,
                expected_revision: None,
            })
            .await
            .expect("read pdf");
        assert_eq!(pdf.mime_hint, "application/pdf");
        assert!(pdf.eof);

        let html = client
            .read_file_bytes(&RemoteReadFileBytesParams {
                shared_workspace_id: "sws-files".into(),
                relative_path: "docs/page.html".into(),
                offset: 0,
                length: None,
                expected_revision: None,
            })
            .await
            .expect("read html");
        assert_eq!(html.mime_hint, "text/html");

        let fake_png = client
            .read_file_bytes(&RemoteReadFileBytesParams {
                shared_workspace_id: "sws-files".into(),
                relative_path: "docs/fake.png".into(),
                offset: 0,
                length: None,
                expected_revision: None,
            })
            .await
            .expect("read fake png");
        assert_eq!(fake_png.mime_hint, "application/octet-stream");

        // 4. >16 MiB file rejected with 413 file_too_large even when asking for 1 byte.
        let huge_err = client
            .read_file_bytes(&RemoteReadFileBytesParams {
                shared_workspace_id: "sws-files".into(),
                relative_path: "docs/huge.bin".into(),
                offset: 0,
                length: Some(1),
                expected_revision: None,
            })
            .await
            .expect_err(">16 MiB file must be rejected");
        assert_eq!(huge_err.status_code, 413);
        assert_eq!(huge_err.code, "file_too_large");

        // 5. Range & revision validation errors.
        let no_rev_err = client
            .read_file_bytes(&RemoteReadFileBytesParams {
                shared_workspace_id: "sws-files".into(),
                relative_path: "docs/diagram.png".into(),
                offset: 1024,
                length: Some(1024),
                expected_revision: None,
            })
            .await
            .expect_err("non-zero offset without revision must fail 400");
        assert_eq!(no_rev_err.status_code, 400);
        assert_eq!(no_rev_err.code, "invalid_payload");

        let over_chunk_err = client
            .read_file_bytes(&RemoteReadFileBytesParams {
                shared_workspace_id: "sws-files".into(),
                relative_path: "docs/diagram.png".into(),
                offset: 0,
                length: Some(MAX_REMOTE_FILE_CHUNK_BYTES + 1),
                expected_revision: None,
            })
            .await
            .expect_err("length > 192 KiB must fail 400 invalid_range");
        assert_eq!(over_chunk_err.status_code, 400);
        assert_eq!(over_chunk_err.code, "invalid_range");

        // 6. Mid-transfer file modification returns 409 file_changed.
        let mut_c0 = client
            .read_file_bytes(&RemoteReadFileBytesParams {
                shared_workspace_id: "sws-files".into(),
                relative_path: "docs/mutable.bin".into(),
                offset: 0,
                length: Some(MAX_REMOTE_FILE_CHUNK_BYTES),
                expected_revision: None,
            })
            .await
            .expect("read mutable chunk 0");
        std::fs::write(&mutable_path, vec![0xCD_u8; 260 * 1024]).unwrap();
        let changed_err = client
            .read_file_bytes(&RemoteReadFileBytesParams {
                shared_workspace_id: "sws-files".into(),
                relative_path: "docs/mutable.bin".into(),
                offset: mut_c0.bytes_read as u64,
                length: Some(MAX_REMOTE_FILE_CHUNK_BYTES),
                expected_revision: Some(mut_c0.revision),
            })
            .await
            .expect_err("modified file must fail 409 file_changed");
        assert_eq!(changed_err.status_code, 409);
        assert_eq!(changed_err.code, "file_changed");

        // 7. Path traversal & forbidden path syntaxes rejected without leaking host paths.
        for bad_rel in ["../secret.txt", "/etc/passwd", "docs/diagram.png:ads", "CON"] {
            let err = client
                .read_file_bytes(&RemoteReadFileBytesParams {
                    shared_workspace_id: "sws-files".into(),
                    relative_path: bad_rel.into(),
                    offset: 0,
                    length: Some(64),
                    expected_revision: None,
                })
                .await
                .expect_err(&format!("malicious path '{bad_rel}' must be rejected"));
            assert!(
                !err.message.contains(&ws_dir_str) && !err.message.contains(&dir_str),
                "error for '{bad_rel}' leaked host path: {}",
                err.message
            );
        }

        // 8. Legacy UTF-8 `read_file` stays 100% compatible.
        let legacy_text = client
            .read_file(&RemoteReadFileParams {
                shared_workspace_id: "sws-files".into(),
                relative_path: "README.md".into(),
                max_bytes: Some(1024),
            })
            .await
            .expect("legacy read_file unchanged");
        assert_eq!(legacy_text.content, "# Hello Legacy ReadFile\n");
        assert!(!legacy_text.is_binary);
        assert!(!legacy_text.truncated);

        // 9. P0-02: Revoking `allow_read_file_bytes` (while keeping `allow_read_files = true`)
        //    immediately drops `file_bytes_v1` and denies `read_file_bytes` with 403 while
        //    keeping legacy UTF-8 `read_file` working.
        let grant_v4 = update_grant(
            &server,
            &peer_a_id,
            grant_v3.version,
            make_draft(
                &["sws-files"],
                &[(HarnessKind::Codex, &["M1"])],
                PeerCapabilities::read_only(),
            ),
        );

        let caps_no_bytes = client
            .get_capabilities(&RemoteGetCapabilitiesParams {
                shared_workspace_id: Some("sws-files".into()),
            })
            .await
            .expect("get_capabilities without allow_read_file_bytes");
        assert!(!caps_no_bytes.features.iter().any(|f| f == FEATURE_FILE_BYTES_V1));

        let denied = client
            .read_file_bytes(&RemoteReadFileBytesParams {
                shared_workspace_id: "sws-files".into(),
                relative_path: "docs/spec.pdf".into(),
                offset: 0,
                length: Some(64),
                expected_revision: None,
            })
            .await
            .expect_err("read_file_bytes without allow_read_file_bytes must return 403");
        assert_eq!(denied.status_code, 403);
        assert_eq!(denied.code, "permission_denied");

        // 10. P0-01 via RPC: Re-enable `allow_read_file_bytes`, then replace `ws_dir` on disk with
        //     a brand-new directory at the exact same path -> real OS `root_identity` mismatch
        //     MUST deny `read_file_bytes` with 403 `permission_denied`.
        let mut reenabled = PeerCapabilities::read_only();
        reenabled.allow_read_file_bytes = true;
        let _grant_v5 = update_grant(
            &server,
            &peer_a_id,
            grant_v4.version,
            make_draft(
                &["sws-files"],
                &[(HarnessKind::Codex, &["M1"])],
                reenabled,
            ),
        );
        let ws_backup = dir.join("ws-files-backup");
        std::fs::rename(&ws_dir, &ws_backup).unwrap();
        std::fs::create_dir_all(ws_dir.join("docs")).unwrap();
        std::fs::write(ws_dir.join("docs").join("spec.pdf"), b"%PDF-1.7\n").unwrap();
        let replaced_root_err = client
            .read_file_bytes(&RemoteReadFileBytesParams {
                shared_workspace_id: "sws-files".into(),
                relative_path: "docs/spec.pdf".into(),
                offset: 0,
                length: Some(64),
                expected_revision: None,
            })
            .await
            .expect_err("replaced workspace root directory at same path must fail 403");
        assert_eq!(replaced_root_err.status_code, 403);
        assert_eq!(replaced_root_err.code, "permission_denied");
    });

    peer_a.shutdown_sync();
    server.shutdown_sync();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wo_142a_p1_02_03_04_and_p2_06_security_hardening_regressions() {
    let dir = temp_test_dir("hardening");
    let server_dir = dir.join("server");
    std::fs::create_dir_all(&server_dir).unwrap();
    let db_path = server_dir.join("server.sqlite");
    let ws_dir = dir.join("ws-hard");
    std::fs::create_dir_all(&ws_dir).unwrap();

    let t0 = unix_epoch_ms() - 60_000;
    let verified_parent_id: String;
    let verified_child_id: String;
    let verified_del_id: String;
    let colliding_local_id: String;
    let hidden_parent_child_id: String;
    let proj_id: String;
    let unknown_harness_tid = "thr-unknown-harness-1".to_string();
    let multi_pending_tid: String;
    let giant_pending_tid: String;
    let near_budget_tid: String;
    let forward_trim_tid: String;
    let single_giant_item_tid: String;
    let big_root_1_id: String;
    let big_root_2_id: String;

    {
        let mut db = WorkbenchDb::open(&db_path).expect("open db");
        let proj = db
            .open_or_create_project(&ws_dir.to_string_lossy(), t0)
            .unwrap();
        db.upsert_shared_workspace(&proj.id, Some("sws-hard"), true, t0 + 1)
            .unwrap();

        // 1. P1-02: Genuine local delegation projects verified `delegation_request_id` & `delegation_phase`.
        let vp = db
            .create_thread(&proj.id, "Verified Parent", HarnessKind::Codex, Some("M1"), None, None, t0 + 10)
            .unwrap();
        let vc = db
            .create_thread_with_meta(
                &proj.id,
                "Verified Delegated Child",
                HarnessKind::Codex,
                Some("M1"),
                None,
                None,
                &ThreadCreationMeta::from_origin(ThreadCreationOrigin::Delegated),
                t0 + 11,
            )
            .unwrap();
        let RegisterDelegationOutcome::Created(local_dr) = register_delegation(
            &mut db,
            &RegisterDelegationRequest {
                caller_principal: "codex:local".into(),
                request_id: "req-local-verified".into(),
                payload_hash: "h-local-1".into(),
                parent_thread_id: Some(vp.id.clone()),
                target_host_id: None,
                workspace_id: proj.id.clone(),
                harness: HarnessKind::Codex,
                worktree_branch: None,
                worktree_base_ref: None,
            },
            t0 + 11,
        )
        .unwrap() else {
            panic!("expected new local delegation");
        };
        mark_dispatching(&mut db, &local_dr.id, Some(&vc.id), t0 + 12).unwrap();
        mark_accepted(
            &mut db,
            &local_dr.id,
            Some(&vc.id),
            &NativeAcceptanceEvidence::Codex {
                native_thread_id: "codex-thr-1".into(),
                turn_id: "turn-1".into(),
                connection_generation: Some(1),
            },
            t0 + 13,
        )
        .unwrap();
        verified_parent_id = vp.id;
        verified_child_id = vc.id;
        verified_del_id = local_dr.id;

        // 2. P1-02: Outbound remote delegation (`target_host_id = Some(...)`) whose remote child ID
        //    collides with an unrelated local main thread MUST NEVER mutate local lineage!
        let colliding_local = db
            .create_thread(&proj.id, "Unrelated Local Root", HarnessKind::Codex, Some("M1"), None, None, t0 + 20)
            .unwrap();
        let RegisterDelegationOutcome::Created(outbound_dr) = register_delegation(
            &mut db,
            &RegisterDelegationRequest {
                caller_principal: "codex:local".into(),
                request_id: "req-outbound-remote".into(),
                payload_hash: "h-remote-1".into(),
                parent_thread_id: Some(verified_parent_id.clone()),
                target_host_id: Some("wb-remote-host".into()),
                workspace_id: proj.id.clone(),
                harness: HarnessKind::Codex,
                worktree_branch: None,
                worktree_base_ref: None,
            },
            t0 + 21,
        )
        .unwrap() else {
            panic!("expected new outbound delegation");
        };
        mark_dispatching(&mut db, &outbound_dr.id, Some(&colliding_local.id), t0 + 22).unwrap();
        mark_accepted(
            &mut db,
            &outbound_dr.id,
            Some(&colliding_local.id),
            &NativeAcceptanceEvidence::RemotePeer {
                target_host_id: "wb-remote-host".into(),
                remote_delegation_id: "rdel-99".into(),
                remote_child_thread_id: colliding_local.id.clone(),
            },
            t0 + 23,
        )
        .unwrap();
        let after_outbound = db
            .get_thread_metadata(&colliding_local.id, t0 + 24)
            .unwrap()
            .unwrap();
        assert_eq!(
            after_outbound.parent_thread_id, None,
            "outbound remote delegation must NEVER pollute colliding local parent_thread_id"
        );
        assert_eq!(
            after_outbound.delegation_request_id, None,
            "outbound remote delegation must NEVER pollute colliding local delegation_request_id"
        );
        assert_eq!(
            after_outbound.delegation_phase, None,
            "outbound remote delegation must NEVER pollute colliding local delegation_phase"
        );
        // P2 delegation journal isolation: terminal, unknown_dispatch, and reconcile_in_flight
        // phases on outbound remote delegations MUST NEVER attach journal entries to a colliding
        // local thread ID!
        mark_terminal(
            &mut db,
            &outbound_dr.id,
            DelegationPhase::Succeeded,
            Some(9),
            None,
            t0 + 25,
        )
        .unwrap();
        let RegisterDelegationOutcome::Created(outbound_dr_unk) = register_delegation(
            &mut db,
            &RegisterDelegationRequest {
                caller_principal: "codex:local".into(),
                request_id: "req-outbound-remote-unk".into(),
                payload_hash: "h-remote-unk".into(),
                parent_thread_id: Some(verified_parent_id.clone()),
                target_host_id: Some("wb-remote-host".into()),
                workspace_id: proj.id.clone(),
                harness: HarnessKind::Codex,
                worktree_branch: None,
                worktree_base_ref: None,
            },
            t0 + 26,
        )
        .unwrap() else {
            panic!("expected new outbound unknown delegation");
        };
        mark_dispatching(&mut db, &outbound_dr_unk.id, Some(&colliding_local.id), t0 + 26).unwrap();
        mark_unknown_dispatch(&mut db, &outbound_dr_unk.id, "simulated disconnect", t0 + 27).unwrap();

        let RegisterDelegationOutcome::Created(outbound_dr_rec) = register_delegation(
            &mut db,
            &RegisterDelegationRequest {
                caller_principal: "codex:local".into(),
                request_id: "req-outbound-remote-rec".into(),
                payload_hash: "h-remote-rec".into(),
                parent_thread_id: Some(verified_parent_id.clone()),
                target_host_id: Some("wb-remote-host".into()),
                workspace_id: proj.id.clone(),
                harness: HarnessKind::Codex,
                worktree_branch: None,
                worktree_base_ref: None,
            },
            t0 + 28,
        )
        .unwrap() else {
            panic!("expected new outbound reconcile delegation");
        };
        mark_dispatching(&mut db, &outbound_dr_rec.id, Some(&colliding_local.id), t0 + 28).unwrap();
        let reconciled = reconcile_in_flight_delegations(&mut db, "crash recovery", t0 + 29).unwrap();
        assert!(reconciled.iter().any(|r| r.id == outbound_dr_rec.id));
        colliding_local_id = colliding_local.id;

        // 2b. P1-02: Visible delegated child pointing to an UNAUTHORIZED parent + unverified raw
        //     `delegation_request_id` MUST have those hidden/unverified fields stripped in legacy
        //     `list_threads` AND `subscribe_thread_view` too.
        let hidden_p = db
            .create_thread(
                &proj.id,
                "Unauthorized Hidden Parent",
                HarnessKind::Codex,
                Some("M-FORBIDDEN"),
                None,
                None,
                t0 + 15,
            )
            .unwrap();
        let hp_child = db
            .create_thread_with_meta(
                &proj.id,
                "Hidden Parent Child",
                HarnessKind::Codex,
                Some("M1"),
                None,
                None,
                &ThreadCreationMeta::from_origin(ThreadCreationOrigin::Delegated),
                t0 + 16,
            )
            .unwrap();
        db.set_thread_lineage(&hp_child.id, Some(&hidden_p.id), Some("forged-raw-del"), t0 + 16)
            .unwrap();
        hidden_parent_child_id = hp_child.id;

        // Capture `proj_id` so the unknown-harness row (`P1-03`) can be seeded directly via
        // `rusqlite::Connection` immediately after `WorkbenchDb` drops.
        proj_id = proj.id.clone();

        // 4. P1-04: Thread with 6 pending interactions of ~650 KiB each (~3.9 MiB total) to test
        //    byte-budgeted `pending_cursor` pagination strictly <= 3 MiB per page.
        let mp = db
            .create_thread_with_meta(
                &proj.id,
                "Multi Pending Budget Thread",
                HarnessKind::Codex,
                Some("M1"),
                None,
                None,
                &ThreadCreationMeta::from_origin(ThreadCreationOrigin::Delegated),
                t0 + 40,
            )
            .unwrap();
        db.update_thread_state_and_metrics(&mp.id, &ThreadRunState::NeedsAttention, &TurnMetrics::empty(), t0 + 40)
            .unwrap();
        let mut mp_meta = db.get_thread_metadata(&mp.id, t0 + 40).unwrap().unwrap();
        mp_meta.pending_interactions = (1..=6)
            .map(|i| PendingInteractionRef {
                id: format!("pi-med-{i:02}"),
                kind: PendingInteractionKind::Question,
                summary: "X".repeat(650 * 1024),
            })
            .collect();
        db.upsert_thread(&mp_meta, t0 + 40).unwrap();
        multi_pending_tid = mp.id;

        // 5. P1-04: Two top-level roots each having ~1.8 MiB pending interactions (~3.6 MiB combined)
        //    to verify `list_threads(top_level_only=true)` splits cleanly across pages <= 3 MiB.
        let br1 = db
            .create_thread(&proj.id, "Heavy Root 1", HarnessKind::Codex, Some("M1"), None, None, t0 + 50)
            .unwrap();
        let mut br1_meta = db.get_thread_metadata(&br1.id, t0 + 50).unwrap().unwrap();
        br1_meta.pending_interactions = vec![PendingInteractionRef {
            id: "pi-br1".into(),
            kind: PendingInteractionKind::Approval,
            summary: "A".repeat(1800 * 1024),
        }];
        db.upsert_thread(&br1_meta, t0 + 50).unwrap();
        big_root_1_id = br1.id;

        let br2 = db
            .create_thread(&proj.id, "Heavy Root 2", HarnessKind::Codex, Some("M1"), None, None, t0 + 55)
            .unwrap();
        let mut br2_meta = db.get_thread_metadata(&br2.id, t0 + 55).unwrap().unwrap();
        br2_meta.pending_interactions = vec![PendingInteractionRef {
            id: "pi-br2".into(),
            kind: PendingInteractionKind::Approval,
            summary: "B".repeat(1800 * 1024),
        }];
        db.upsert_thread(&br2_meta, t0 + 55).unwrap();
        big_root_2_id = br2.id;

        // 6. P1-04: Single >3 MiB pending interaction (kept in a separate shared workspace so we can
        //    assert exact 413 `response_too_large` cleanly without blocking the other workspace!).
        let giant_ws_dir = dir.join("ws-giant");
        std::fs::create_dir_all(&giant_ws_dir).unwrap();
        let giant_proj = db
            .open_or_create_project(&giant_ws_dir.to_string_lossy(), t0 + 60)
            .unwrap();
        db.upsert_shared_workspace(&giant_proj.id, Some("sws-giant"), true, t0 + 61)
            .unwrap();
        let gp = db
            .create_thread(&giant_proj.id, "Giant Interaction Root", HarnessKind::Codex, Some("M1"), None, None, t0 + 62)
            .unwrap();
        let mut gp_meta = db.get_thread_metadata(&gp.id, t0 + 62).unwrap().unwrap();
        gp_meta.pending_interactions = vec![PendingInteractionRef {
            id: "pi-giant-1".into(),
            kind: PendingInteractionKind::Approval,
            summary: "G".repeat(MAX_REMOTE_THREAD_INDEX_RESPONSE_BYTES + 4096),
        }];
        db.upsert_thread(&gp_meta, t0 + 62).unwrap();
        giant_pending_tid = gp.id;

        // 7. P1-R3-03: Dedicated workspace `sws-page-budget` exercising:
        //    (a) near-budget pending (2.75 MiB) + 2x500 KiB items -> MUST return 413 (never an empty anchorless page);
        //    (b) 4x1.1 MiB items -> forward `after_seq` trimming sets `has_more && has_newer` and
        //        continues cleanly via `thread_transcript_snapshot`;
        //    (c) single 3.2 MiB item -> `thread_transcript_snapshot` returns 413 without dropping mTLS.
        let page_ws_dir = dir.join("ws-page-budget");
        std::fs::create_dir_all(&page_ws_dir).unwrap();
        let page_proj = db
            .open_or_create_project(&page_ws_dir.to_string_lossy(), t0 + 70)
            .unwrap();
        db.upsert_shared_workspace(&page_proj.id, Some("sws-page-budget"), true, t0 + 71)
            .unwrap();

        let nb = db
            .create_thread(
                &page_proj.id,
                "Near Budget Pending + Items",
                HarnessKind::Codex,
                Some("M1"),
                None,
                None,
                t0 + 72,
            )
            .unwrap();
        let mut nb_meta = db.get_thread_metadata(&nb.id, t0 + 72).unwrap().unwrap();
        nb_meta.pending_interactions = vec![PendingInteractionRef {
            id: "pi-near-budget".into(),
            kind: PendingInteractionKind::Approval,
            summary: "N".repeat(2816 * 1024), // 2.75 MiB pending
        }];
        db.upsert_thread(&nb_meta, t0 + 72).unwrap();
        for idx in 1..=2 {
            let item = TranscriptItem::user(
                format!("nb-item-{idx}"),
                "M".repeat(500 * 1024),
                "刚刚",
            );
            db.append_transcript_item(&nb.id, &item, t0 + 72 + idx).unwrap();
        }
        near_budget_tid = nb.id;

        let fwd = db
            .create_thread(
                &page_proj.id,
                "Forward Trim Transcript Thread",
                HarnessKind::Codex,
                Some("M1"),
                None,
                None,
                t0 + 80,
            )
            .unwrap();
        for idx in 1..=4 {
            let item = TranscriptItem::user(
                format!("fwd-item-{idx}"),
                format!("CHUNK-{idx}-{}", "F".repeat(1120 * 1024)),
                "刚刚",
            );
            db.append_transcript_item(&fwd.id, &item, t0 + 80 + idx).unwrap();
        }
        forward_trim_tid = fwd.id;

        let sgi = db
            .create_thread(
                &page_proj.id,
                "Single Giant Transcript Item",
                HarnessKind::Codex,
                Some("M1"),
                None,
                None,
                t0 + 90,
            )
            .unwrap();
        let giant_item = TranscriptItem::user(
            "sgi-item-1",
            "S".repeat(MAX_REMOTE_THREAD_INDEX_RESPONSE_BYTES + 128 * 1024),
            "刚刚",
        );
        db.append_transcript_item(&sgi.id, &giant_item, t0 + 91).unwrap();
        single_giant_item_tid = sgi.id;
    }
    {
        // 3. P1-03: Unknown harness row in SQLite inside an authorized workspace/model MUST be
        //    fail-closed denied everywhere (never coerced to Codex!).
        let raw = rusqlite::Connection::open(&db_path).expect("open raw sqlite for unknown harness");
        raw.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        raw.execute(
            "INSERT INTO threads (
                id, project_id, title, harness, model_id, status_kind,
                pending_interactions_json, pending_count,
                created_at_ms, updated_at_ms, creation_origin
             ) VALUES (
                ?1, ?2, 'Unknown Engine Thread', 'mystery_future_engine', 'M1', 'idle',
                '[]', 0, ?3, ?3, 'user_local'
             )",
            rusqlite::params![&unknown_harness_tid, &proj_id, t0 + 30],
        )
        .unwrap();
        // Verify P2 delegation journal isolation: ZERO event_journal rows attached to `colliding_local_id`.
        let colliding_journal_count: i64 = raw
            .query_row(
                "SELECT COUNT(*) FROM event_journal WHERE thread_id = ?1",
                rusqlite::params![&colliding_local_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            colliding_journal_count, 0,
            "outbound remote delegation lifecycle events must NEVER pollute colliding local thread journal"
        );
    }

    let (server, server_id, server_addr) = spawn_peer_node_with_db(&dir, "server", db_path);

    // P2-06: Direct and Relay backends produced by the same host runtime share ONE host-wide
    // `file_bytes_semaphore` (8 permits total, never doubled per backend).
    let b1 = server.peer_rpc_backend().expect("backend 1");
    let b2 = server.peer_rpc_backend().expect("backend 2");
    assert!(
        Arc::ptr_eq(b1.file_bytes_semaphore(), b2.file_bytes_semaphore()),
        "direct and relay backends must share one host-level file_bytes semaphore"
    );
    assert_eq!(b1.file_bytes_semaphore().available_permits(), 8);

    let (peer_a, peer_a_id, peer_a_addr) = spawn_peer_node(&dir, "peer-a");
    mutually_pair_nodes(
        (&server, &server_id, server_addr),
        (&peer_a, &peer_a_id, peer_a_addr),
    );
    update_grant(
        &server,
        &peer_a_id,
        0,
        make_draft(
            &["sws-hard", "sws-giant", "sws-page-budget"],
            &[(HarnessKind::Codex, &["M1"])],
            PeerCapabilities::read_only(),
        ),
    );

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let client = PeerRpcClient::connect_tcp(
            &peer_a.peer_mtls_connector().unwrap(),
            &server_id,
            &server_addr.to_string(),
        )
        .await
        .expect("connect");

        // P1-02: Verified local delegation projects `delegation_request_id` & `delegation_phase`,
        // while `colliding_local_id` remains an unpolluted Main root.
        let children = client
            .list_thread_index(&ListThreadIndexParams {
                view: ThreadIndexView::Children,
                shared_workspace_id: Some("sws-hard".into()),
                parent_thread_id: Some(verified_parent_id.clone()),
                search: None,
                origin_group: None,
                status: None,
                harness: None,
                cursor: None,
                limit: Some(10),
                pending_cursor: None,
            })
            .await
            .expect("children of verified parent");
        assert_eq!(children.rows.len(), 1);
        assert_eq!(children.rows[0].summary.thread_id, verified_child_id);
        assert_eq!(
            children.rows[0].summary.delegation_request_id.as_deref(),
            Some(verified_del_id.as_str())
        );
        assert_eq!(
            children.rows[0].summary.delegation_phase,
            Some(DelegationPhase::Accepted)
        );

        let main_hard = client
            .list_thread_index(&ListThreadIndexParams {
                view: ThreadIndexView::Main,
                shared_workspace_id: Some("sws-hard".into()),
                parent_thread_id: None,
                search: None,
                origin_group: None,
                status: None,
                harness: None,
                cursor: None,
                limit: Some(20),
                pending_cursor: None,
            })
            .await
            .expect("main view sws-hard");
        let col_row = main_hard
            .rows
            .iter()
            .find(|r| r.summary.thread_id == colliding_local_id)
            .expect("colliding local root must remain in main view");
        assert!(!col_row.is_delegated);
        assert_eq!(col_row.summary.delegation_request_id, None);
        assert_eq!(col_row.summary.delegation_phase, None);

        // P1-03: Unknown harness thread is fail-closed invisible across ALL endpoints.
        assert!(
            !main_hard
                .rows
                .iter()
                .any(|r| r.summary.thread_id == unknown_harness_tid)
        );
        let all_hard = client
            .list_thread_index(&ListThreadIndexParams {
                view: ThreadIndexView::All,
                shared_workspace_id: Some("sws-hard".into()),
                parent_thread_id: None,
                search: None,
                origin_group: None,
                status: None,
                harness: None,
                cursor: None,
                limit: Some(50),
                pending_cursor: None,
            })
            .await
            .expect("all view sws-hard");
        assert!(
            !all_hard
                .rows
                .iter()
                .any(|r| r.summary.thread_id == unknown_harness_tid)
        );
        let legacy_hard = client
            .list_threads(&ListRemoteThreadsParams {
                shared_workspace_id: Some("sws-hard".into()),
                search: None,
                cursor: None,
                limit: Some(50),
                top_level_only: None,
            })
            .await
            .expect("legacy list_threads sws-hard");
        assert!(
            serde_json::to_vec(&legacy_hard).unwrap().len()
                <= MAX_REMOTE_THREAD_INDEX_RESPONSE_BYTES,
            "legacy list_threads must also respect the 3 MiB response frame budget"
        );
        assert_eq!(legacy_hard.threads.len(), 1);
        assert_eq!(legacy_hard.threads[0].thread_id, big_root_2_id);
        assert!(legacy_hard.has_more);
        assert!(
            !legacy_hard
                .threads
                .iter()
                .any(|t| t.thread_id == unknown_harness_tid)
        );
        let legacy_search_unknown = client
            .list_threads(&ListRemoteThreadsParams {
                shared_workspace_id: Some("sws-hard".into()),
                search: Some("Unknown".into()),
                cursor: None,
                limit: Some(50),
                top_level_only: None,
            })
            .await
            .expect("legacy list_threads search unknown");
        assert!(
            legacy_search_unknown.threads.is_empty(),
            "unknown harness thread must remain invisible even under targeted legacy search"
        );

        // P1-02: Both legacy `list_threads` and `subscribe_thread_view` strip unauthorized
        // `parent_thread_id` and unverified `delegation_request_id` / `delegation_phase`.
        let legacy_hp_child = client
            .list_threads(&ListRemoteThreadsParams {
                shared_workspace_id: Some("sws-hard".into()),
                search: Some("Hidden Parent Child".into()),
                cursor: None,
                limit: Some(10),
                top_level_only: None,
            })
            .await
            .expect("legacy list_threads hidden parent child");
        assert_eq!(legacy_hp_child.threads.len(), 1);
        assert_eq!(legacy_hp_child.threads[0].thread_id, hidden_parent_child_id);
        assert_eq!(
            legacy_hp_child.threads[0].parent_thread_id, None,
            "legacy list_threads must strip unauthorized parent_thread_id"
        );
        assert_eq!(
            legacy_hp_child.threads[0].delegation_request_id, None,
            "legacy list_threads must strip unverified delegation_request_id"
        );
        assert_eq!(legacy_hp_child.threads[0].delegation_phase, None);

        let sub_hp_child = client
            .subscribe_thread_view(&SubscribeThreadViewParams {
                shared_workspace_id: Some("sws-hard".into()),
                thread_id: hidden_parent_child_id.clone(),
                after_seq: None,
                tail_limit: Some(20),
                queue_capacity: None,
            })
            .await
            .expect("subscribe_thread_view hidden parent child");
        assert_eq!(
            sub_hp_child.thread.parent_thread_id, None,
            "subscribe_thread_view must strip unauthorized parent_thread_id"
        );
        assert_eq!(
            sub_hp_child.thread.delegation_request_id, None,
            "subscribe_thread_view must strip unverified delegation_request_id"
        );
        assert_eq!(sub_hp_child.thread.delegation_phase, None);
        let _ = client
            .unsubscribe_thread_view(sub_hp_child.subscription_id)
            .await
            .expect("unsubscribe hidden parent child");
        let path_unknown = client
            .get_thread_path(&GetThreadPathParams {
                thread_id: unknown_harness_tid.clone(),
                shared_workspace_id: Some("sws-hard".into()),
            })
            .await
            .expect_err("unknown harness thread must 404 on get_thread_path");
        assert_eq!(path_unknown.status_code, 404);
        let read_unknown = client
            .read_thread(&ReadRemoteThreadParams {
                shared_workspace_id: Some("sws-hard".into()),
                thread_id: unknown_harness_tid.clone(),
                view: "result".into(),
                at_seq: None,
                cursor_seq: None,
                expected_sha256: None,
                before_seq: None,
                after_seq: None,
                limit: None,
                max_bytes: None,
            })
            .await
            .expect_err("unknown harness thread must 404 on read_thread");
        assert_eq!(read_unknown.status_code, 404);

        // P1-04: Byte-budgeted `pending_cursor` continuation on `view=attention` slices 6x650KiB
        // interactions across <= 3 MiB pages and recovers all 6 without breaking the connection.
        let mut seen_mp_ids = Vec::new();
        let attn_p1 = client
            .list_thread_index(&ListThreadIndexParams {
                view: ThreadIndexView::Attention,
                shared_workspace_id: Some("sws-hard".into()),
                parent_thread_id: None,
                search: None,
                origin_group: None,
                status: None,
                harness: None,
                cursor: None,
                limit: Some(10),
                pending_cursor: None,
            })
            .await
            .expect("attention page 1");
        assert!(
            serde_json::to_vec(&attn_p1).unwrap().len() <= MAX_REMOTE_THREAD_INDEX_RESPONSE_BYTES
        );
        // Locate `multi_pending_tid` across attention pages and drain its `pending_cursor`.
        let mut next_page_cursor = attn_p1.next_cursor.clone();
        let mut mp_row = attn_p1
            .rows
            .into_iter()
            .find(|r| r.summary.thread_id == multi_pending_tid);
        while mp_row.is_none()
            && let Some(cur) = next_page_cursor.take()
        {
            let next_p = client
                .list_thread_index(&ListThreadIndexParams {
                    view: ThreadIndexView::Attention,
                    shared_workspace_id: Some("sws-hard".into()),
                    parent_thread_id: None,
                    search: None,
                    origin_group: None,
                    status: None,
                    harness: None,
                    cursor: Some(cur),
                    limit: Some(10),
                    pending_cursor: None,
                })
                .await
                .expect("attention next page");
            assert!(
                serde_json::to_vec(&next_p).unwrap().len()
                    <= MAX_REMOTE_THREAD_INDEX_RESPONSE_BYTES
            );
            next_page_cursor = next_p.next_cursor;
            mp_row = next_p
                .rows
                .into_iter()
                .find(|r| r.summary.thread_id == multi_pending_tid);
        }
        let first_mp_row = mp_row.expect("multi_pending_tid present in attention view");
        assert!(
            first_mp_row.pending_interactions.len() < 6,
            "byte budget must slice 6x650KiB interactions across pages"
        );
        assert!(first_mp_row.pending_more);
        let mut pending_cur = first_mp_row.pending_cursor.clone();
        seen_mp_ids.extend(
            first_mp_row
                .pending_interactions
                .into_iter()
                .map(|i| i.interaction_id),
        );
        while let Some(pc) = pending_cur.take() {
            let cont = client
                .list_thread_index(&ListThreadIndexParams {
                    view: ThreadIndexView::Attention,
                    shared_workspace_id: Some("sws-hard".into()),
                    parent_thread_id: None,
                    search: None,
                    origin_group: None,
                    status: None,
                    harness: None,
                    cursor: None,
                    limit: Some(10),
                    pending_cursor: Some(pc),
                })
                .await
                .expect("pending_cursor continuation");
            assert!(
                serde_json::to_vec(&cont).unwrap().len() <= MAX_REMOTE_THREAD_INDEX_RESPONSE_BYTES
            );
            assert_eq!(cont.rows.len(), 1);
            let row = &cont.rows[0];
            seen_mp_ids.extend(
                row.pending_interactions
                    .iter()
                    .map(|i| i.interaction_id.clone()),
            );
            pending_cur = row.pending_cursor.clone();
        }
        assert_eq!(
            seen_mp_ids,
            vec![
                "pi-med-01",
                "pi-med-02",
                "pi-med-03",
                "pi-med-04",
                "pi-med-05",
                "pi-med-06"
            ]
        );

        // P1-04: `list_threads(top_level_only=true)` enforces the same 3 MiB response budget and
        // splits `Heavy Root 2` + `Heavy Root 1` cleanly across pages instead of overflowing 4 MiB.
        let top_p1 = client
            .list_threads(&ListRemoteThreadsParams {
                shared_workspace_id: Some("sws-hard".into()),
                search: None,
                cursor: None,
                limit: Some(10),
                top_level_only: Some(true),
            })
            .await
            .expect("top_level_only heavy page 1");
        assert!(
            serde_json::to_vec(&top_p1).unwrap().len() <= MAX_REMOTE_THREAD_INDEX_RESPONSE_BYTES
        );
        assert_eq!(top_p1.threads.len(), 1);
        assert_eq!(top_p1.threads[0].thread_id, big_root_2_id);
        assert!(top_p1.has_more);
        let top_p2 = client
            .list_threads(&ListRemoteThreadsParams {
                shared_workspace_id: Some("sws-hard".into()),
                search: None,
                cursor: top_p1.next_cursor,
                limit: Some(10),
                top_level_only: Some(true),
            })
            .await
            .expect("top_level_only heavy page 2");
        assert!(
            serde_json::to_vec(&top_p2).unwrap().len() <= MAX_REMOTE_THREAD_INDEX_RESPONSE_BYTES
        );
        assert!(top_p2.threads.iter().any(|t| t.thread_id == big_root_1_id));

        // P1-04: Single >3 MiB interaction returns explicit `413 response_too_large` on all list
        // RPCs (legacy `list_threads`, `top_level_only=true`, and `list_thread_index`) without
        // disconnecting the mTLS stream.
        let giant_legacy_err = client
            .list_threads(&ListRemoteThreadsParams {
                shared_workspace_id: Some("sws-giant".into()),
                search: None,
                cursor: None,
                limit: Some(10),
                top_level_only: None,
            })
            .await
            .expect_err("single >3 MiB pending interaction must return 413 on legacy list_threads");
        assert_eq!(giant_legacy_err.status_code, 413);
        assert_eq!(giant_legacy_err.code, "response_too_large");

        let giant_top_err = client
            .list_threads(&ListRemoteThreadsParams {
                shared_workspace_id: Some("sws-giant".into()),
                search: None,
                cursor: None,
                limit: Some(10),
                top_level_only: Some(true),
            })
            .await
            .expect_err("single >3 MiB pending interaction must return 413 response_too_large");
        assert_eq!(giant_top_err.status_code, 413);
        assert_eq!(giant_top_err.code, "response_too_large");

        let giant_attn_err = client
            .list_thread_index(&ListThreadIndexParams {
                view: ThreadIndexView::Attention,
                shared_workspace_id: Some("sws-giant".into()),
                parent_thread_id: None,
                search: None,
                origin_group: None,
                status: None,
                harness: None,
                cursor: None,
                limit: Some(10),
                pending_cursor: None,
            })
            .await
            .expect_err("single >3 MiB interaction in attention view must return 413");
        assert_eq!(giant_attn_err.status_code, 413);
        assert_eq!(giant_attn_err.code, "response_too_large");

        // P1-04 + P2-R3-01: `subscribe_thread_view` on a >3 MiB pending interaction returns 413
        // `response_too_large`, registers ZERO active view subscriptions on the REAL running peer
        // server metrics, and keeps mTLS alive.
        let active_subs_before = server
            .peer_server_metrics()
            .expect("real peer server metrics")
            .active_view_subscriptions();
        assert_eq!(active_subs_before, 0);
        let giant_sub_err = client
            .subscribe_thread_view(&SubscribeThreadViewParams {
                shared_workspace_id: Some("sws-giant".into()),
                thread_id: giant_pending_tid.clone(),
                after_seq: None,
                tail_limit: Some(20),
                queue_capacity: None,
            })
            .await
            .expect_err("oversized subscribe_thread_view must return 413 response_too_large");
        assert_eq!(giant_sub_err.status_code, 413);
        assert_eq!(giant_sub_err.code, "response_too_large");
        assert_eq!(
            server
                .peer_server_metrics()
                .expect("real peer server metrics")
                .active_view_subscriptions(),
            active_subs_before,
            "rejected oversized subscribe_thread_view must NOT leak an active view subscription"
        );

        // P1-R3-03 (1): Near-budget pending (2.75 MiB) + 500 KiB items cannot fit even 1 item
        // within 3 MiB -> MUST return 413 `response_too_large` (NEVER an empty anchorless page!).
        let near_budget_err = client
            .subscribe_thread_view(&SubscribeThreadViewParams {
                shared_workspace_id: Some("sws-page-budget".into()),
                thread_id: near_budget_tid.clone(),
                after_seq: None,
                tail_limit: Some(20),
                queue_capacity: None,
            })
            .await
            .expect_err("near-budget pending where not even 1 item fits must return 413");
        assert_eq!(near_budget_err.status_code, 413);
        assert_eq!(near_budget_err.code, "response_too_large");
        assert_eq!(
            server
                .peer_server_metrics()
                .expect("real peer server metrics")
                .active_view_subscriptions(),
            active_subs_before
        );

        // P1-R3-03 (2): Forward `after_seq` trimming on `subscribe_thread_view` sets BOTH
        // `has_more == true` and `has_newer == true` and advances cleanly to the next page!
        let sub_fwd = client
            .subscribe_thread_view(&SubscribeThreadViewParams {
                shared_workspace_id: Some("sws-page-budget".into()),
                thread_id: forward_trim_tid.clone(),
                after_seq: Some(0),
                tail_limit: Some(10),
                queue_capacity: None,
            })
            .await
            .expect("forward-trimmed subscribe_thread_view must succeed within 3 MiB");
        assert!(
            serde_json::to_vec(&sub_fwd).unwrap().len() <= MAX_REMOTE_THREAD_INDEX_RESPONSE_BYTES
        );
        assert_eq!(sub_fwd.snapshot.items.len(), 2);
        assert_eq!(sub_fwd.snapshot.earliest_seq, Some(1));
        assert_eq!(sub_fwd.snapshot.latest_seq, Some(2));
        assert!(sub_fwd.snapshot.has_more);
        assert!(sub_fwd.snapshot.has_newer);
        let _ = client
            .unsubscribe_thread_view(sub_fwd.subscription_id)
            .await
            .expect("unsubscribe forward_trim_tid");

        // P1-R3-03 (3): Ordinary continuation `thread_transcript_snapshot` reuses the exact same
        // 3 MiB budget trimming (forward, tail, and 413 on a single oversized item) without dropping mTLS!
        let cont_fwd = client
            .thread_transcript_snapshot(&ThreadTranscriptSnapshotParams {
                shared_workspace_id: Some("sws-page-budget".into()),
                thread_id: forward_trim_tid.clone(),
                after_seq: sub_fwd.snapshot.latest_seq,
                before_seq: None,
                limit: Some(10),
                ack_subscription_id: None,
            })
            .await
            .expect("forward continuation after_seq=2 must succeed");
        assert!(
            serde_json::to_vec(&cont_fwd).unwrap().len() <= MAX_REMOTE_THREAD_INDEX_RESPONSE_BYTES
        );
        assert_eq!(cont_fwd.items.len(), 2);
        assert_eq!(cont_fwd.earliest_seq, Some(3));
        assert_eq!(cont_fwd.latest_seq, Some(4));
        assert!(!cont_fwd.has_newer);

        let snap_fwd_trimmed = client
            .thread_transcript_snapshot(&ThreadTranscriptSnapshotParams {
                shared_workspace_id: Some("sws-page-budget".into()),
                thread_id: forward_trim_tid.clone(),
                after_seq: Some(0),
                before_seq: None,
                limit: Some(10),
                ack_subscription_id: None,
            })
            .await
            .expect("snapshot after_seq=0 must trim within 3 MiB");
        assert_eq!(snap_fwd_trimmed.items.len(), 2);
        assert!(snap_fwd_trimmed.has_more);
        assert!(snap_fwd_trimmed.has_newer);

        let snap_tail_trimmed = client
            .thread_transcript_snapshot(&ThreadTranscriptSnapshotParams {
                shared_workspace_id: Some("sws-page-budget".into()),
                thread_id: forward_trim_tid.clone(),
                after_seq: None,
                before_seq: None,
                limit: Some(10),
                ack_subscription_id: None,
            })
            .await
            .expect("snapshot tail must trim oldest from front within 3 MiB");
        assert_eq!(snap_tail_trimmed.items.len(), 2);
        assert_eq!(snap_tail_trimmed.earliest_seq, Some(3));
        assert_eq!(snap_tail_trimmed.latest_seq, Some(4));
        assert!(snap_tail_trimmed.has_more);

        let snap_giant_err = client
            .thread_transcript_snapshot(&ThreadTranscriptSnapshotParams {
                shared_workspace_id: Some("sws-page-budget".into()),
                thread_id: single_giant_item_tid.clone(),
                after_seq: None,
                before_seq: None,
                limit: Some(10),
                ack_subscription_id: None,
            })
            .await
            .expect_err("single >3 MiB transcript item must return 413 without dropping mTLS");
        assert_eq!(snap_giant_err.status_code, 413);
        assert_eq!(snap_giant_err.code, "response_too_large");

        // Confirm the connection is still completely alive after all 413 errors.
        let still_alive = client
            .get_thread_path(&GetThreadPathParams {
                thread_id: giant_pending_tid.clone(),
                shared_workspace_id: Some("sws-giant".into()),
            })
            .await
            .expect("connection must stay alive after 413 response_too_large");
        assert_eq!(still_alive.nodes.len(), 1);
    });

    peer_a.shutdown_sync();
    server.shutdown_sync();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wo_142a_p1_01a_sanitized_index_digest_and_p1_b_pre_upgrade_invite_redeem() {
    let dir = temp_test_dir("p1-01a-p1-b");
    let db_path = dir.join("store.sqlite");
    let ws_dir = dir.join("ws-compat");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let t0 = unix_epoch_ms() - 10_000;

    // 1. P1-B: Insert a hardcoded pre-upgrade 17-field invite (NO `allow_read_file_bytes` key)
    //    with its exact pre-upgrade SHA-256 `grant_digest`, then redeem via `redeem_peer_invite_tx`.
    let legacy_caps_json = json!({
        "allow_list_threads": true,
        "allow_read_thread": true,
        "allow_create_thread": false,
        "allow_send": false,
        "allow_steer": false,
        "allow_stop": false,
        "allow_change_config": false,
        "allow_resolve_approval": false,
        "allow_answer_question": false,
        "allow_read_files": true,
        "allow_read_diff": true,
        "allow_upload": false,
        "allow_read_attachment": true,
        "allow_read_tool_output": true,
        "allow_view_usage": true,
        "allow_delegate": false,
        "allow_watch": false,
    });
    let legacy_canonical = json!({
        "version": 1,
        "allowed_workspace_ids": ["sws-compat"],
        "allowed_harnesses": ["codex"],
        "allowed_models": { "codex": ["M1"] },
        "capabilities": legacy_caps_json,
        "expires_at_ms": serde_json::Value::Null,
    })
    .to_string();
    let pre_upgrade_digest = sha256_hex(legacy_canonical.as_bytes());
    let legacy_snapshot_json = json!({
        "allowed_workspace_ids": ["sws-compat"],
        "allowed_harnesses": ["Codex"],
        "allowed_models": { "Codex": ["M1"] },
        "capabilities": legacy_caps_json,
    })
    .to_string();
    let invite_secret = "a".repeat(64);
    let secret_hash = hash_pairing_secret_hex(&invite_secret);

    let proj_id: String;
    let hidden_parent_id: String;
    let visible_child_id: String;
    {
        let mut db = WorkbenchDb::open(&db_path).expect("open db");
        let proj = db
            .open_or_create_project(&ws_dir.to_string_lossy(), t0)
            .unwrap();
        db.upsert_shared_workspace(&proj.id, Some("sws-compat"), true, t0 + 1)
            .unwrap();
        proj_id = proj.id.clone();

        let hp = db
            .create_thread(
                &proj.id,
                "Hidden Unauthorized Parent",
                HarnessKind::Codex,
                Some("M-FORBIDDEN"),
                None,
                None,
                t0 + 2,
            )
            .unwrap();
        let vc = db
            .create_thread_with_meta(
                &proj.id,
                "Visible Delegated Child",
                HarnessKind::Codex,
                Some("M1"),
                None,
                None,
                &ThreadCreationMeta::from_origin(ThreadCreationOrigin::Delegated),
                t0 + 3,
            )
            .unwrap();
        db.set_thread_lineage(&vc.id, Some(&hp.id), Some("unverified-raw-a"), t0 + 3)
            .unwrap();
        hidden_parent_id = hp.id;
        visible_child_id = vc.id;
    }
    let _ = proj_id;

    {
        let raw = rusqlite::Connection::open(&db_path).expect("open raw sqlite for legacy invite");
        raw.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        raw.execute(
            "INSERT INTO peer_invites (
                invite_id, secret_hash, issuer_host_id, issuer_fp,
                grant_snapshot_json, grant_digest, expires_at_ms, status, created_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'active', ?8)",
            rusqlite::params![
                "inv-legacy-17",
                &secret_hash,
                "wb-issuer-1",
                "1".repeat(64),
                &legacy_snapshot_json,
                &pre_upgrade_digest,
                t0 + 600_000,
                t0 + 4,
            ],
        )
        .unwrap();
    }

    let grant: PeerPermissionGrant;
    let digest_before: String;
    {
        let mut db = WorkbenchDb::open(&db_path).expect("reopen db for redeem");
        grant = db
            .redeem_peer_invite_tx(
                &RedeemPeerInviteParams {
                    invite_id: "inv-legacy-17".into(),
                    secret: invite_secret,
                    grant_digest: pre_upgrade_digest,
                    peer_host_id: "wb-client-legacy".into(),
                    peer_display_name: "Legacy Mobile".into(),
                    peer_fp: "2".repeat(64),
                    peer_endpoints: Vec::new(),
                    peer_relay_url: None,
                },
                t0 + 5,
            )
            .expect("pre-upgrade 17-field invite MUST redeem without grant_digest_mismatch");
        assert_eq!(grant.capabilities, PeerCapabilities::read_only());
        assert!(!grant.capabilities.allow_read_file_bytes);

        let (ids_before, d_before) = db
            .compute_granted_thread_index_snapshot(&grant)
            .expect("digest before hidden mutation");
        assert_eq!(ids_before, vec![visible_child_id.clone()]);
        digest_before = d_before;
    }

    // 2. P1-01a: Delete the hidden unauthorized parent (`ON DELETE SET NULL` clears
    //    `visible_child.parent_thread_id`) AND mutate `visible_child`'s unverified
    //    `delegation_request_id` without changing anything visible to `grant` -> digest MUST NOT change!
    {
        let raw = rusqlite::Connection::open(&db_path).expect("open raw sqlite for hidden mutate");
        raw.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        raw.execute(
            "DELETE FROM threads WHERE id = ?1",
            rusqlite::params![&hidden_parent_id],
        )
        .unwrap();
        raw.execute(
            "UPDATE threads SET delegation_request_id = 'unverified-raw-b' WHERE id = ?1",
            rusqlite::params![&visible_child_id],
        )
        .unwrap();
    }

    {
        let db = WorkbenchDb::open(&db_path).expect("reopen db for digest after");
        let (ids_after, digest_after) = db
            .compute_granted_thread_index_snapshot(&grant)
            .expect("digest after hidden mutation");
        assert_eq!(ids_after, vec![visible_child_id]);
        assert_eq!(
            digest_before, digest_after,
            "P1-01a: hidden parent deletion and unverified delegation_request_id mutation must NOT change authorized visible digest"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}
