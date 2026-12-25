//! End-to-end Core SQLite persistence, atomic worktree/watch migration, round-trip episode
//! stitching, chain rename/cascade archive, Peer infectious least-privilege, and WorkbenchStore
//! projection verification for `WO-154` (Cross-Engine In-Place Seamless Handoff).

use std::collections::BTreeMap;

use crate::model::{
    HandoffMode, HandoffTriggerKind, HarnessKind, PayloadBlobKind, PayloadSlice, PayloadSliceRange,
    SubmitOrigin, ThinkingLevel, ToolCallRecord, ToolPayload, ToolStatus, TranscriptItem,
    WorkbenchStore,
};
use crate::theme::ToolCategory;
use crate::peer::{PairedPeerRecord, PeerCapabilities, PeerGrantDraft};
use crate::store::{
    CommitHandoffParams, HandoffUserPromptAppend, WorkbenchDb, schema, unix_epoch_ms,
};
use crate::watch::{RegisterWatchRequest, get_watch, register_watch};

fn temp_handoff_db(label: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "gpui-wb-wo154-{label}-{}-{}",
        std::process::id(),
        unix_epoch_ms()
    ));
    std::fs::create_dir_all(&dir).expect("create temp test dir");
    dir.join("workbench.db")
}

#[test]
fn wo_154_schema_v20_fresh_handoff_worktree_inheritance_and_watch_migration() {
    let db_path = temp_handoff_db("fresh-wt-watch");
    let ws_dir = db_path.parent().unwrap().join("ws-main");
    let wt_dir = db_path.parent().unwrap().join("ws-wt-154");
    std::fs::create_dir_all(&ws_dir).unwrap();
    std::fs::create_dir_all(&wt_dir).unwrap();
    let t0 = 1_770_000_000_000_i64;

    let mut db = WorkbenchDb::open(&db_path).expect("open Schema v20 db");
    assert_eq!(db.schema_version(), schema::CURRENT_SCHEMA_VERSION);
    assert!(db.schema_version() >= 20);

    let ws = db
        .open_or_create_project(&ws_dir.to_string_lossy(), t0)
        .unwrap();
    let t1 = db
        .create_thread(
            &ws.id,
            "跨引擎接力源会话",
            HarnessKind::Codex,
            Some("gpt-5.4"),
            Some(ThinkingLevel::High),
            Some("shared-sid-001"),
            t0,
        )
        .unwrap();
    db.set_thread_worktree(
        &t1.id,
        &wt_dir.to_string_lossy(),
        "feat/wo-154-wt",
        Some("main"),
        t0 + 10,
    )
    .unwrap();
    db.append_transcript_item(
        &t1.id,
        &TranscriptItem::user("u-1", "先分析架构边界", "10:00"),
        t0 + 20,
    )
    .unwrap();
    db.append_transcript_item(
        &t1.id,
        &TranscriptItem::assistant("a-1", "已完成边界分析。", "10:01", false),
        t0 + 30,
    )
    .unwrap();

    // Create a delegated child of T1 and an armed watch notifying T1.
    let child = db
        .create_thread(
            &ws.id,
            "Codex 委派子任务",
            HarnessKind::Codex,
            Some("gpt-5.4"),
            Some(ThinkingLevel::High),
            None,
            t0 + 40,
        )
        .unwrap();
    db.set_thread_lineage(&child.id, Some(&t1.id), Some("del-1"), t0 + 41)
        .unwrap();
    let watch_id = register_watch(
        &mut db,
        &RegisterWatchRequest {
            delegation_request_id: Some("del-1".into()),
            target_thread_id: child.id.clone(),
            target_host_id: None,
            notify_thread_id: t1.id.clone(),
            timeout_ms: Some(300_000),
        },
        None,
        t0 + 50,
    )
    .expect("arm watch on t1")
    .record()
    .id
    .clone();

    // Commit FreshThread handoff: T1(Codex) -> T2(Pi).
    let committed = db
        .commit_cross_harness_handoff(
            &CommitHandoffParams {
                source_thread_id: t1.id.clone(),
                target_harness: HarnessKind::Pi,
                target_model_id: Some("claude-sonnet-4".into()),
                target_thinking_level: Some(ThinkingLevel::High),
                trigger_kind: HandoffTriggerKind::ManualSwitch,
                handoff_mode: HandoffMode::FreshThread,
                resume_target_thread_id: None,
                source_user_item_id: None,
                from_cwd: Some(wt_dir.to_string_lossy().into_owned()),
                from_git_branch: Some("feat/wo-154-wt".into()),
                from_git_head_sha: Some("deadbeef".into()),
                carried_bytes: 512,
                omitted_turns: 0,
                drift_summary: None,
                carried_preview: Some("已完成边界分析".into()),
                append_user_message: Some(HandoffUserPromptAppend {
                    content: "切到 Pi 继续写测试".into(),
                    origin: SubmitOrigin::user(Some(&t1.id), 1),
                    references: Vec::new(),
                    annotations: Vec::new(),
                    images: Vec::new(),
                }),
            },
            t0 + 100,
        )
        .expect("commit T1 -> T2 handoff");

    let t2 = &committed.new_head_thread;
    assert_ne!(t2.id, t1.id);
    assert_eq!(t2.harness, HarnessKind::Pi);
    assert_eq!(t2.parent_thread_id, None, "handoff MUST NOT abuse parent_thread_id");

    // T1 MUST remain bound 1:1 to Codex and preserve its native session ID intact.
    let t1_after = db.get_thread_metadata(&t1.id, t0 + 120).unwrap().unwrap();
    assert_eq!(t1_after.harness, HarnessKind::Codex);
    assert_eq!(
        t1_after.native_session_id.as_deref(),
        Some("shared-sid-001")
    );

    // Cross-engine native_session_id lookup MUST isolate by harness.
    db.update_thread_native_session(&t2.id, Some("shared-sid-001"), t0 + 110)
        .unwrap();
    assert_eq!(
        db.find_thread_id_by_harness_and_native_session(HarnessKind::Codex, "shared-sid-001")
            .unwrap()
            .as_deref(),
        Some(t1.id.as_str())
    );
    assert_eq!(
        db.find_thread_id_by_harness_and_native_session(HarnessKind::Pi, "shared-sid-001")
            .unwrap()
            .as_deref(),
        Some(t2.id.as_str())
    );

    // Worktree inherited atomically onto T2.
    let t2_wt = committed
        .inherited_worktree
        .as_ref()
        .expect("T2 must inherit T1 worktree");
    assert_eq!(t2_wt.branch, "feat/wo-154-wt");
    assert_eq!(
        db.get_thread_worktree(&t2.id).unwrap().unwrap().branch,
        "feat/wo-154-wt"
    );

    // Armed delegation watch migrated atomically to T2.
    assert_eq!(committed.migrated_watch_count, 1);
    let watch_after = get_watch(&db, &watch_id).unwrap().unwrap();
    assert_eq!(watch_after.notify_thread_id, t2.id);

    // One-chain-one-row invariant in search_threads("") and workspace thread counts:
    // T1 is hidden (`is_handoff_head = 0`), only T2 counts as a root (+ child = 2 total).
    let search_page = db.search_threads("", false, 0, 50, t0 + 130).unwrap();
    assert!(search_page.threads.iter().any(|t| t.id == t2.id));
    assert!(!search_page.threads.iter().any(|t| t.id == t1.id));

    let counts = db.count_active_threads_by_workspace().unwrap();
    let ws_counts = counts.get(&ws.id).expect("workspace counts present");
    assert_eq!(ws_counts.root_threads, 1);
    assert_eq!(ws_counts.total_threads, 2);

    let _ = std::fs::remove_dir_all(db_path.parent().unwrap());
}

#[test]
fn wo_154_resume_existing_round_trip_preserves_native_session_and_non_overlapping_episodes() {
    let db_path = temp_handoff_db("resume-round-trip");
    let ws_dir = db_path.parent().unwrap().join("ws-rt");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let t0 = 1_770_000_100_000_i64;

    let mut db = WorkbenchDb::open(&db_path).unwrap();
    let ws = db
        .open_or_create_project(&ws_dir.to_string_lossy(), t0)
        .unwrap();
    let t1 = db
        .create_thread(
            &ws.id,
            "往返接力会话",
            HarnessKind::Codex,
            Some("gpt-5.4"),
            Some(ThinkingLevel::High),
            Some("codex-orig-sid"),
            t0,
        )
        .unwrap();
    db.append_transcript_item(
        &t1.id,
        &TranscriptItem::user("u1", "第一段 Codex 提问", "10:00"),
        t0 + 10,
    )
    .unwrap();
    db.append_transcript_item(
        &t1.id,
        &TranscriptItem::assistant("a1", "第一段 Codex 回复", "10:01", false),
        t0 + 20,
    )
    .unwrap();

    // Hop 1: T1(Codex) -> T2(Pi)
    let hop1 = db
        .commit_cross_harness_handoff(
            &CommitHandoffParams {
                source_thread_id: t1.id.clone(),
                target_harness: HarnessKind::Pi,
                target_model_id: Some("claude-sonnet-4".into()),
                target_thinking_level: Some(ThinkingLevel::High),
                trigger_kind: HandoffTriggerKind::RateLimitRetry,
                handoff_mode: HandoffMode::FreshThread,
                resume_target_thread_id: None,
                source_user_item_id: None,
                from_cwd: None,
                from_git_branch: None,
                from_git_head_sha: None,
                carried_bytes: 256,
                omitted_turns: 0,
                drift_summary: None,
                carried_preview: None,
                append_user_message: Some(HandoffUserPromptAppend {
                    content: "第二段 Pi 提问".into(),
                    origin: SubmitOrigin::user(Some(&t1.id), 1),
                    references: Vec::new(),
                    annotations: Vec::new(),
                    images: Vec::new(),
                }),
            },
            t0 + 100,
        )
        .unwrap();
    let t2_id = hop1.new_head_thread.id.clone();
    db.append_transcript_item(
        &t2_id,
        &TranscriptItem::assistant("a2", "第二段 Pi 回复", "10:02", false),
        t0 + 110,
    )
    .unwrap();

    // Hop 2: T2(Pi) -> T1(Codex, ResumeExisting)
    let hop2 = db
        .commit_cross_harness_handoff(
            &CommitHandoffParams {
                source_thread_id: t2_id.clone(),
                target_harness: HarnessKind::Codex,
                target_model_id: Some("gpt-5.4".into()),
                target_thinking_level: Some(ThinkingLevel::High),
                trigger_kind: HandoffTriggerKind::QuotaRecoveredReturn,
                handoff_mode: HandoffMode::ResumeExisting,
                resume_target_thread_id: Some(t1.id.clone()),
                source_user_item_id: None,
                from_cwd: None,
                from_git_branch: None,
                from_git_head_sha: None,
                carried_bytes: 384,
                omitted_turns: 0,
                drift_summary: None,
                carried_preview: None,
                append_user_message: Some(HandoffUserPromptAppend {
                    content: "第三段恢复原 Codex 续聊".into(),
                    origin: SubmitOrigin::user(Some(&t2_id), 1),
                    references: Vec::new(),
                    annotations: Vec::new(),
                    images: Vec::new(),
                }),
            },
            t0 + 200,
        )
        .unwrap();

    // MUST reactivate T1 in-place without spawning a T3.
    assert_eq!(hop2.new_head_thread.id, t1.id);
    assert_eq!(
        db.get_thread_metadata(&t1.id, t0 + 210)
            .unwrap()
            .unwrap()
            .native_session_id
            .as_deref(),
        Some("codex-orig-sid")
    );
    assert_eq!(hop2.chain.segments.len(), 2);
    assert_eq!(hop2.chain.episodes.len(), 3);
    assert_eq!(hop2.chain.compact_route_label().as_deref(), Some("⇄ 3"));

    // Stitched prefix holds Episode 0 (T1[1..=2]) + Episode 1 (T2[1..=2]);
    // Active tail page holds ONLY Episode 2 (T1[3..]) with zero duplication of Episode 0!
    assert_eq!(hop2.stitched_prefix_episodes.len(), 2);
    assert_eq!(hop2.stitched_prefix_episodes[0].items.len(), 2);
    assert_eq!(hop2.stitched_prefix_episodes[1].items.len(), 2);
    assert_eq!(hop2.tail_page.items.len(), 1);
    assert!(matches!(
        &hop2.tail_page.items[0].item,
        TranscriptItem::UserMessage { content, .. } if content.contains("第三段恢复原 Codex")
    ));

    let _ = std::fs::remove_dir_all(db_path.parent().unwrap());
}

#[test]
fn wo_154_chain_rename_syncs_all_members_and_cascade_archive_retires_all_segments_and_children() {
    let db_path = temp_handoff_db("rename-archive");
    let ws_dir = db_path.parent().unwrap().join("ws-ra");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let t0 = 1_770_000_200_000_i64;

    let mut db = WorkbenchDb::open(&db_path).unwrap();
    let ws = db
        .open_or_create_project(&ws_dir.to_string_lossy(), t0)
        .unwrap();
    let t1 = db
        .create_thread(&ws.id, "原标题", HarnessKind::Codex, None, None, None, t0)
        .unwrap();
    let c1 = db
        .create_thread(&ws.id, "T1 子代理", HarnessKind::Codex, None, None, None, t0 + 10)
        .unwrap();
    db.set_thread_lineage(&c1.id, Some(&t1.id), None, t0 + 11)
        .unwrap();

    let hop = db
        .commit_cross_harness_handoff(
            &CommitHandoffParams {
                source_thread_id: t1.id.clone(),
                target_harness: HarnessKind::Pi,
                target_model_id: None,
                target_thinking_level: None,
                trigger_kind: HandoffTriggerKind::ManualSwitch,
                handoff_mode: HandoffMode::FreshThread,
                resume_target_thread_id: None,
                source_user_item_id: None,
                from_cwd: None,
                from_git_branch: None,
                from_git_head_sha: None,
                carried_bytes: 0,
                omitted_turns: 0,
                drift_summary: None,
                carried_preview: None,
                append_user_message: None,
            },
            t0 + 20,
        )
        .unwrap();
    let t2_id = hop.new_head_thread.id;
    let c2 = db
        .create_thread(&ws.id, "T2 子代理", HarnessKind::Pi, None, None, None, t0 + 30)
        .unwrap();
    db.set_thread_lineage(&c2.id, Some(&t2_id), None, t0 + 31)
        .unwrap();

    // Chain-wide rename via head updates BOTH T1 and T2.
    db.rename_thread(&t2_id, "统一新标题", t0 + 40).unwrap();
    assert_eq!(
        db.get_thread_metadata(&t1.id, t0 + 45).unwrap().unwrap().title,
        "统一新标题"
    );
    assert_eq!(
        db.get_thread_metadata(&t2_id, t0 + 45).unwrap().unwrap().title,
        "统一新标题"
    );

    // Descendant count aggregates delegated children from BOTH T1 and T2.
    assert_eq!(db.count_active_descendant_threads(&t2_id).unwrap(), 2);

    // Cascade archive via head retires T1, T2, C1, and C2 together.
    let archived = db.archive_thread_cascade(&t2_id, t0 + 50).unwrap();
    let archived_ids: std::collections::BTreeSet<&str> =
        archived.iter().map(|t| t.id.as_str()).collect();
    assert!(archived_ids.contains(t1.id.as_str()));
    assert!(archived_ids.contains(t2_id.as_str()));
    assert!(archived_ids.contains(c1.id.as_str()));
    assert!(archived_ids.contains(c2.id.as_str()));

    let _ = std::fs::remove_dir_all(db_path.parent().unwrap());
}

#[test]
fn wo_154_peer_infectious_least_privilege_blocks_partial_harness_grant() {
    let db_path = temp_handoff_db("peer-infectious");
    let ws_dir = db_path.parent().unwrap().join("ws-peer");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let t0 = 1_770_000_300_000_i64;

    let mut db = WorkbenchDb::open(&db_path).unwrap();
    let ws = db
        .open_or_create_project(&ws_dir.to_string_lossy(), t0)
        .unwrap();
    let sw = db
        .upsert_shared_workspace(&ws.id, Some("sw-handoff"), true, t0 + 5)
        .unwrap();
    let t1 = db
        .create_thread(
            &ws.id,
            "敏感链会话",
            HarnessKind::Codex,
            Some("gpt-5.4"),
            None,
            None,
            t0 + 10,
        )
        .unwrap();
    let hop = db
        .commit_cross_harness_handoff(
            &CommitHandoffParams {
                source_thread_id: t1.id.clone(),
                target_harness: HarnessKind::Pi,
                target_model_id: Some("claude-sonnet-4".into()),
                target_thinking_level: None,
                trigger_kind: HandoffTriggerKind::ManualSwitch,
                handoff_mode: HandoffMode::FreshThread,
                resume_target_thread_id: None,
                source_user_item_id: None,
                from_cwd: None,
                from_git_branch: None,
                from_git_head_sha: None,
                carried_bytes: 128,
                omitted_turns: 0,
                drift_summary: None,
                carried_preview: None,
                append_user_message: None,
            },
            t0 + 20,
        )
        .unwrap();
    let t2_id = hop.new_head_thread.id;

    let chain_harnesses = db.list_chain_harnesses_up_to(&t2_id).unwrap();
    assert!(chain_harnesses.contains(&HarnessKind::Codex));
    assert!(chain_harnesses.contains(&HarnessKind::Pi));

    // Register paired peer and persist a real Pi-only Peer grant in SQLite (`peer_grant_workspaces`).
    db.upsert_paired_peer(&PairedPeerRecord {
        host_id: "peer-pi-only".into(),
        display_name: "Pi Only Peer".into(),
        cert_sha256: "a".repeat(64),
        endpoints: Vec::new(),
        relay_url: None,
        paired_at_ms: t0,
        revoked: false,
        updated_at_ms: t0,
    })
    .unwrap();
    let mut pi_models = BTreeMap::new();
    pi_models.insert(HarnessKind::Pi, vec!["claude-sonnet-4".into()]);
    let pi_only_grant = db
        .upsert_peer_grant_with_version(
            "peer-pi-only",
            0,
            &PeerGrantDraft {
                allowed_workspace_ids: vec![sw.shared_workspace_id.clone()],
                allowed_harnesses: vec![HarnessKind::Pi],
                allowed_models: pi_models.clone(),
                capabilities: PeerCapabilities::full_for_tests(),
                expires_at_ms: None,
            },
            t0 + 25,
        )
        .unwrap();
    let visible_pi_only = db.list_granted_visible_thread_ids(&pi_only_grant).unwrap();
    assert!(
        !visible_pi_only.contains(&t2_id),
        "Pi-only grant must not leak Codex->Pi handoff chain"
    );

    // Upgrading grant to allow BOTH Codex and Pi exposes the chain head cleanly (never hidden T1).
    let mut both_models = pi_models;
    both_models.insert(HarnessKind::Codex, vec!["gpt-5.4".into()]);
    let both_grant = db
        .upsert_peer_grant_with_version(
            "peer-pi-only",
            pi_only_grant.version,
            &PeerGrantDraft {
                allowed_workspace_ids: vec![sw.shared_workspace_id],
                allowed_harnesses: vec![HarnessKind::Codex, HarnessKind::Pi],
                allowed_models: both_models,
                capabilities: PeerCapabilities::full_for_tests(),
                expires_at_ms: None,
            },
            t0 + 30,
        )
        .unwrap();
    let visible_both = db.list_granted_visible_thread_ids(&both_grant).unwrap();
    assert!(visible_both.contains(&t2_id));
    assert!(!visible_both.contains(&t1.id));

    let _ = std::fs::remove_dir_all(db_path.parent().unwrap());
}

#[test]
fn wo_154_workbench_store_stitched_view_and_payload_target_routing() {
    let db_path = temp_handoff_db("store-stitched-payload");
    let ws_dir = db_path.parent().unwrap().join("ws-sp");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let t0 = 1_770_000_400_000_i64;

    let mut db = WorkbenchDb::open(&db_path).unwrap();
    let ws = db
        .open_or_create_project(&ws_dir.to_string_lossy(), t0)
        .unwrap();
    let t1 = db
        .create_thread(&ws.id, "工具接力", HarnessKind::Codex, None, None, None, t0)
        .unwrap();
    let tool_item = TranscriptItem::ToolCall(ToolCallRecord {
        id: "tool-1".into(),
        category: ToolCategory::Exec,
        tool_name: "run_cmd".into(),
        summary: "run build".into(),
        status: ToolStatus::Succeeded,
        line_count: Some(10),
        duration_ms: Some(120),
        payload: ToolPayload::Command {
            command: "echo hi".into(),
            output: "initial".into(),
            exit_code: Some(0),
            cwd: None,
        },
        expanded: false,
    });
    db.append_transcript_item(&t1.id, &tool_item, t0 + 10)
        .unwrap();

    let committed = db
        .commit_cross_harness_handoff(
            &CommitHandoffParams {
                source_thread_id: t1.id.clone(),
                target_harness: HarnessKind::Pi,
                target_model_id: Some("claude-sonnet-4".into()),
                target_thinking_level: Some(ThinkingLevel::High),
                trigger_kind: HandoffTriggerKind::ManualSwitch,
                handoff_mode: HandoffMode::FreshThread,
                resume_target_thread_id: None,
                source_user_item_id: None,
                from_cwd: None,
                from_git_branch: None,
                from_git_head_sha: None,
                carried_bytes: 128,
                omitted_turns: 0,
                drift_summary: None,
                carried_preview: None,
                append_user_message: Some(HandoffUserPromptAppend {
                    content: "Pi 继续".into(),
                    origin: SubmitOrigin::user(Some(&t1.id), 1),
                    references: Vec::new(),
                    annotations: Vec::new(),
                    images: Vec::new(),
                }),
            },
            t0 + 20,
        )
        .unwrap();

    let mut store = WorkbenchStore::empty_state();
    store.workspaces = vec![ws];
    store.threads = vec![t1.clone()];
    store.active_thread_id = Some(t1.id.clone());

    let new_head_id = committed.new_head_thread.id.clone();
    store.apply_thread_handoff_committed(
        &t1.id,
        committed.chain,
        committed.new_head_thread,
        committed.tail_page,
        committed.stitched_prefix_episodes,
        committed.inherited_worktree,
    );

    assert_eq!(store.active_thread_id.as_deref(), Some(new_head_id.as_str()));
    assert!(!store.threads.iter().any(|t| t.id == t1.id));

    let active = store.active_thread().expect("new head active");
    assert_eq!(active.transcript.len(), 2);
    let stitched_tool_display_id = active.transcript[0].id().to_string();
    assert_ne!(stitched_tool_display_id, "tool-1");

    // Payload target lookup routes the stitched display ID back to physical (T1, "tool-1").
    let (phys_tid, orig_iid) = store.resolve_payload_target(&new_head_id, &stitched_tool_display_id);
    assert_eq!(phys_tid, t1.id);
    assert_eq!(orig_iid, "tool-1");

    // Returning PayloadSlice keyed by physical (T1, "tool-1") updates the stitched active tool row.
    let remeasure = store.apply_payload_slice(PayloadSlice {
        item_id: "tool-1".into(),
        thread_id: t1.id.clone(),
        kind: PayloadBlobKind::CommandOutput,
        content: "loaded full log".into(),
        range: PayloadSliceRange::Bytes {
            offset: 0,
            limit: 1024,
        },
        next_cursor: 15,
        total_bytes: 15,
        total_lines: 1,
        has_more: false,
    });
    assert_eq!(remeasure, Some(0));

    let _ = std::fs::remove_dir_all(db_path.parent().unwrap());
}

#[test]
fn wo_154_p1_2_tail_over_40_items_older_page_inserts_after_stitched_prefix_and_moves_divider() {
    let db_path = temp_handoff_db("p1-2-older-page");
    let ws_dir = db_path.parent().unwrap().join("ws-p12");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let t0 = 1_770_000_500_000_i64;

    let mut db = WorkbenchDb::open(&db_path).unwrap();
    let ws = db
        .open_or_create_project(&ws_dir.to_string_lossy(), t0)
        .unwrap();
    let t1 = db
        .create_thread(
            &ws.id,
            "长尾翻页测试",
            HarnessKind::Codex,
            Some("gpt-5.4"),
            Some(ThinkingLevel::High),
            Some("codex-p12-sid"),
            t0,
        )
        .unwrap();
    // Episode 0 on T1: 2 items (seq 1..=2).
    db.append_transcript_item(
        &t1.id,
        &TranscriptItem::user("ep0-u1", "第一段 Codex 提问", "10:00"),
        t0 + 10,
    )
    .unwrap();
    db.append_transcript_item(
        &t1.id,
        &TranscriptItem::assistant("ep0-a1", "第一段 Codex 回复", "10:01", false),
        t0 + 20,
    )
    .unwrap();

    // Hop 1: T1(Codex) -> T2(Pi), Episode 1 has 2 items.
    let hop1 = db
        .commit_cross_harness_handoff(
            &CommitHandoffParams {
                source_thread_id: t1.id.clone(),
                target_harness: HarnessKind::Pi,
                target_model_id: Some("claude-sonnet-4".into()),
                target_thinking_level: Some(ThinkingLevel::High),
                trigger_kind: HandoffTriggerKind::ManualSwitch,
                handoff_mode: HandoffMode::FreshThread,
                resume_target_thread_id: None,
                source_user_item_id: None,
                from_cwd: None,
                from_git_branch: None,
                from_git_head_sha: None,
                carried_bytes: 128,
                omitted_turns: 0,
                drift_summary: None,
                carried_preview: None,
                append_user_message: Some(HandoffUserPromptAppend {
                    content: "第二段 Pi 提问".into(),
                    origin: SubmitOrigin::user(Some(&t1.id), 1),
                    references: Vec::new(),
                    annotations: Vec::new(),
                    images: Vec::new(),
                }),
            },
            t0 + 100,
        )
        .unwrap();
    let t2_id = hop1.new_head_thread.id.clone();
    db.append_transcript_item(
        &t2_id,
        &TranscriptItem::assistant("ep1-a1", "第二段 Pi 回复", "10:02", false),
        t0 + 110,
    )
    .unwrap();

    // Hop 2: ResumeExisting back to T1(Codex); Episode 2 starts at seq 3 (`to_start_item_seq = 3`).
    let hop2 = db
        .commit_cross_harness_handoff(
            &CommitHandoffParams {
                source_thread_id: t2_id,
                target_harness: HarnessKind::Codex,
                target_model_id: Some("gpt-5.4".into()),
                target_thinking_level: Some(ThinkingLevel::High),
                trigger_kind: HandoffTriggerKind::QuotaRecoveredReturn,
                handoff_mode: HandoffMode::ResumeExisting,
                resume_target_thread_id: Some(t1.id.clone()),
                source_user_item_id: None,
                from_cwd: None,
                from_git_branch: None,
                from_git_head_sha: None,
                carried_bytes: 256,
                omitted_turns: 0,
                drift_summary: None,
                carried_preview: None,
                append_user_message: Some(HandoffUserPromptAppend {
                    content: "第三段开篇消息".into(),
                    origin: SubmitOrigin::user(None, 0),
                    references: Vec::new(),
                    annotations: Vec::new(),
                    images: Vec::new(),
                }),
            },
            t0 + 200,
        )
        .unwrap();
    let ep2_first_id = hop2
        .user_item
        .as_ref()
        .expect("ep2 first item")
        .item
        .id()
        .to_string();

    // Append 49 more items into Episode 2 so Episode 2 has 50 items total (seq 3..=52, > 40).
    for i in 1..=49 {
        db.append_transcript_item(
            &t1.id,
            &TranscriptItem::assistant(
                format!("ep2-item-{i:02}"),
                format!("尾段第 {i} 条输出"),
                "10:05",
                false,
            ),
            t0 + 200 + i as i64 * 10,
        )
        .unwrap();
    }

    let chain = db.load_handoff_chain_snapshot(&t1.id).unwrap().unwrap();
    let tail_page = db
        .load_active_tail_episode_page(&chain, 40, t0 + 1000)
        .unwrap();
    assert_eq!(tail_page.items.len(), 40);
    assert_eq!(tail_page.earliest_seq, Some(13));
    assert!(tail_page.has_more);
    let initial_first_tail_id = tail_page.items[0].item.id().to_string();

    let prefix_episodes = db
        .load_stitched_prefix_episodes(&chain, t0 + 1000)
        .unwrap();
    let prefix_count: usize = prefix_episodes.iter().map(|e| e.items.len()).sum();
    assert_eq!(prefix_count, 4, "Episode 0 (2) + Episode 1 (2) = 4 prefix items");

    let head_meta = db.get_thread_metadata(&t1.id, t0 + 1000).unwrap().unwrap();
    let mut store = WorkbenchStore::empty_state();
    store.workspaces = vec![ws];
    store.threads = vec![head_meta.clone()];
    store.active_thread_id = Some(t1.id.clone());
    store.apply_thread_handoff_committed(
        &t1.id,
        chain.clone(),
        head_meta,
        tail_page,
        prefix_episodes,
        None,
    );

    assert!(
        store
            .stitched_divider_before_item
            .contains_key(&initial_first_tail_id),
        "tail-entry handoff divider initially anchors on seq 13 item"
    );

    // Upward pagination loads ONLY seq 3..=12 (10 items) and NEVER crosses into Episode 0 (seq 1..=2).
    let older_page = db
        .load_active_tail_episode_page_before(&chain, 13, 40, t0 + 1100)
        .unwrap();
    assert_eq!(older_page.items.len(), 10);
    assert_eq!(older_page.earliest_seq, Some(3));
    assert_eq!(older_page.latest_seq, Some(12));
    assert!(!older_page.has_more);
    assert_eq!(older_page.items[0].item.id(), ep2_first_id);

    let inserted = store.apply_older_transcript_page(older_page);
    assert_eq!(inserted, 10);

    let active = store.active_thread().unwrap();
    assert_eq!(active.transcript.len(), prefix_count + 50);
    // Prefix items (Episode 0 + Episode 1) MUST remain strictly at indices 0..4!
    assert!(active.transcript[0].id().starts_with("hoff-ep0::"));
    assert!(active.transcript[1].id().starts_with("hoff-ep0::"));
    assert!(active.transcript[2].id().starts_with("hoff-ep1::"));
    assert!(active.transcript[3].id().starts_with("hoff-ep1::"));
    // Newly loaded Episode 2 older items (seq 3..=12) MUST appear at indices 4..14,
    // immediately followed by the previously loaded seq 13 item at index 14!
    assert_eq!(active.transcript[4].id(), ep2_first_id);
    assert_eq!(active.transcript[14].id(), initial_first_tail_id);
    assert!(!active.has_older_history);

    // Tail-entry handoff divider MUST have shifted from seq 13 onto seq 3 (`ep2_first_id`).
    assert!(!store
        .stitched_divider_before_item
        .contains_key(&initial_first_tail_id));
    assert!(store
        .stitched_divider_before_item
        .contains_key(&ep2_first_id));

    let _ = std::fs::remove_dir_all(db_path.parent().unwrap());
}
