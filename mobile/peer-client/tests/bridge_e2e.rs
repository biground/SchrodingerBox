//! End-to-end tests for `sb-mobile-peer-client` (`WO-131`):
//! 1. `wo_131_mobile_bridge_enroll_connect_list_and_notify_e2e`:
//!    Boots a real desktop `CoreRuntime` + `PeerRpcServer`, issues an `sbpair2:` invite, and drives
//!    `init -> preview_invite -> enroll_invite -> list_shared_workspaces -> list_threads ->
//!    subscribe_thread -> poll_events -> disconnect_host` exclusively through
//!    `dispatch_command_json` (the exact same entry point used by Android JNI and C-ABI).
//! 2. `wo_131_notification_tracker_transitions_and_idempotency`:
//!    Verifies `NotificationTracker` state transitions (`Running -> Completed`, `NeedsAttention`,
//!    `InteractionRequested` for approval/question, and `on_remote_pending_interactions`) plus
//!    strict idempotent deduplication.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sb_mobile_peer_client::{
    BridgeCommand, MobileNotificationKind, MobilePeerBridge, NotificationTracker,
    dispatch_command_json,
};
use serde_json::{Value, json};
use workbench_core::command::{CoreEvent, CoreHandle, CoreRuntime, CoreRuntimeConfig, UiCommand};
use workbench_core::model::{
    ApprovalDetail, ApprovalTargetKind, HarnessKind, InteractionCard, InteractionPayload,
    PendingInteractionKind, PendingInteractionRef, QuestionDetail, SequencedTranscriptItem,
    ThinkingLevel, ThreadRunState, TranscriptItem, TurnMetrics,
};
use workbench_core::peer::{
    PeerCapabilities, PeerGrantDraft, RemotePendingInteraction, RemoteThreadViewUpdate,
    decode_pairing_v2_code, encode_pairing_v2_code,
};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_test_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "sb-wo131-{tag}-{}-{seq}-{nanos}",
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

fn spawn_desktop_node(dir: &Path) -> (CoreHandle, String, SocketAddr) {
    let node_dir = dir.join("desktop");
    std::fs::create_dir_all(&node_dir).expect("create desktop node dir");
    let db_path = node_dir.join("desktop.sqlite");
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

fn invoke(cmd: Value) -> (String, Value) {
    let raw = dispatch_command_json(&cmd.to_string());
    let parsed: Value = serde_json::from_str(&raw).expect("bridge must return valid JSON");
    (raw, parsed)
}

#[test]
fn wo_131_mobile_bridge_enroll_connect_list_and_notify_e2e() {
    let dir = temp_test_dir("e2e");
    let (server, server_id, server_addr) = spawn_desktop_node(&dir);

    // 1. Open and share a desktop workspace + create a thread inside it.
    let ws_dir = dir.join("shared-ws");
    std::fs::create_dir_all(&ws_dir).unwrap();
    server
        .try_send(UiCommand::OpenWorkspace {
            path: ws_dir.to_string_lossy().into_owned(),
        })
        .unwrap();
    let project = recv_matching(&server, Duration::from_secs(5), |ev| match ev {
        CoreEvent::WorkspaceOpened { project, .. } => Some(project),
        _ => None,
    });

    server
        .try_send(UiCommand::SetSharedWorkspaceEnabled {
            project_id: project.id.clone(),
            shared_workspace_id: Some("sws-mobile-e2e".into()),
            enabled: true,
        })
        .unwrap();
    recv_matching(&server, Duration::from_secs(5), |ev| match ev {
        CoreEvent::SharedWorkspaceUpdated { workspace, .. }
            if workspace.shared_workspace_id == "sws-mobile-e2e" && workspace.enabled =>
        {
            Some(())
        }
        _ => None,
    });

    server
        .try_send(UiCommand::CreateThread {
            workspace_id: project.id.clone(),
            title: "Mobile E2E Thread".into(),
            harness: HarnessKind::Codex,
            model_id: Some("gpt-5.4".into()),
            thinking_level: None,
            native_session_id: None,
        })
        .unwrap();
    let thread_id = recv_matching(&server, Duration::from_secs(5), |ev| match ev {
        CoreEvent::ThreadCreated { thread, .. } if thread.title == "Mobile E2E Thread" => {
            Some(thread.id)
        }
        _ => None,
    });

    // 2. Issue an `sbpair2:` invite code on the desktop host and point its endpoint to loopback.
    let mut allowed_models = BTreeMap::new();
    allowed_models.insert(HarnessKind::Codex, vec!["gpt-5.4".into()]);
    let draft = PeerGrantDraft {
        allowed_workspace_ids: vec!["sws-mobile-e2e".into()],
        allowed_harnesses: vec![HarnessKind::Codex],
        allowed_models,
        capabilities: PeerCapabilities::read_only(),
        expires_at_ms: None,
    };
    server
        .try_send(UiCommand::GeneratePermissionedPairingCode {
            draft,
            ttl_ms: Some(120_000),
            endpoints_override: None,
            relay_url_override: None,
        })
        .unwrap();
    let issued_code = recv_matching(&server, Duration::from_secs(5), |ev| match ev {
        CoreEvent::PermissionedPairingCodeGenerated { code, .. } => Some(code),
        _ => None,
    });
    let mut decoded_invite = decode_pairing_v2_code(&issued_code).expect("decode sbpair2");
    let invite_secret = decoded_invite.secret.clone();
    decoded_invite.endpoints = vec![server_addr.to_string()];
    let dialable_code = encode_pairing_v2_code(&decoded_invite).expect("re-encode sbpair2");

    // 3. Drive mobile client strictly through `dispatch_command_json` (JNI/C-ABI unified entry).
    let mobile_dir = dir.join("mobile-files");
    let (init_raw, init_resp) = invoke(json!({
        "cmd": "init",
        "data_dir": mobile_dir.to_string_lossy(),
    }));
    assert_eq!(init_resp["ok"], json!(true), "init failed: {init_raw}");
    let mobile_host_id = init_resp["data"]["mobile_host_id"]
        .as_str()
        .expect("mobile_host_id");
    let mobile_cert_fp = init_resp["data"]["mobile_cert_fp"]
        .as_str()
        .expect("mobile_cert_fp");
    assert!(mobile_host_id.starts_with("wb-"));
    assert_eq!(mobile_cert_fp.len(), 64);
    assert!(
        !init_raw.contains("BEGIN PRIVATE KEY"),
        "init response must never leak private key material"
    );

    let (preview_raw, preview_resp) = invoke(json!({
        "cmd": "preview_invite",
        "code": dialable_code,
    }));
    assert_eq!(
        preview_resp["ok"],
        json!(true),
        "preview_invite failed: {preview_raw}"
    );
    assert_eq!(preview_resp["data"]["issuer_host_id"], json!(server_id));
    assert_eq!(preview_resp["data"]["workspace_count"], json!(1));
    assert_eq!(preview_resp["data"]["harness_count"], json!(1));
    assert_eq!(preview_resp["data"]["model_count"], json!(1));
    assert_eq!(preview_resp["data"]["has_direct_endpoints"], json!(true));
    assert!(
        !preview_raw.contains(&invite_secret),
        "preview_invite must never leak sbpair2 secret"
    );

    let (enroll_raw, enroll_resp) = invoke(json!({
        "cmd": "enroll_invite",
        "code": dialable_code,
        "device_name": "Pixel 9 Pro",
    }));
    assert_eq!(
        enroll_resp["ok"],
        json!(true),
        "enroll_invite failed: {enroll_raw}"
    );
    assert_eq!(enroll_resp["data"]["host_id"], json!(server_id));
    assert_eq!(enroll_resp["data"]["grant_version"], json!(1));
    assert!(
        !enroll_raw.contains(&invite_secret) && !enroll_raw.contains("BEGIN PRIVATE KEY"),
        "enroll_invite response must never leak secret or private key"
    );

    let (status_raw, status_resp) = invoke(json!({
        "cmd": "host_connection_status",
        "host_id": server_id,
    }));
    assert_eq!(
        status_resp["ok"],
        json!(true),
        "host_connection_status failed: {status_raw}"
    );
    assert_eq!(status_resp["data"]["connected"], json!(true));

    let (ws_raw, ws_resp) = invoke(json!({
        "cmd": "list_shared_workspaces",
        "host_id": server_id,
    }));
    assert_eq!(
        ws_resp["ok"],
        json!(true),
        "list_shared_workspaces failed: {ws_raw}"
    );
    let workspaces = ws_resp["data"]["workspaces"]
        .as_array()
        .expect("workspaces array");
    assert_eq!(workspaces.len(), 1);
    assert_eq!(
        workspaces[0]["shared_workspace_id"],
        json!("sws-mobile-e2e")
    );

    let (threads_raw, threads_resp) = invoke(json!({
        "cmd": "list_threads",
        "host_id": server_id,
        "shared_workspace_id": "sws-mobile-e2e",
    }));
    assert_eq!(
        threads_resp["ok"],
        json!(true),
        "list_threads failed: {threads_raw}"
    );
    let threads = threads_resp["data"]["threads"]
        .as_array()
        .expect("threads array");
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0]["thread_id"], json!(thread_id));
    assert_eq!(threads[0]["title"], json!("Mobile E2E Thread"));

    let (sub_raw, sub_resp) = invoke(json!({
        "cmd": "subscribe_thread",
        "host_id": server_id,
        "thread_id": thread_id,
        "shared_workspace_id": "sws-mobile-e2e",
    }));
    assert_eq!(
        sub_resp["ok"],
        json!(true),
        "subscribe_thread failed: {sub_raw}"
    );
    let subscription_id = sub_resp["data"]["subscription_id"]
        .as_u64()
        .expect("subscription_id");

    // Append a transcript item on desktop and verify it streams into `poll_events`.
    server
        .try_send(UiCommand::AppendTranscriptItem {
            thread_id: thread_id.clone(),
            item: Box::new(TranscriptItem::assistant(
                "msg-mobile-1",
                "hello from desktop",
                "刚刚",
                false,
            )),
        })
        .unwrap();
    recv_matching(&server, Duration::from_secs(5), |ev| match ev {
        CoreEvent::TranscriptItemAppended {
            thread_id: tid, ..
        } if tid == thread_id => Some(()),
        _ => None,
    });

    let mut saw_connected = false;
    let mut saw_stream_event = false;
    let poll_deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < poll_deadline && (!saw_connected || !saw_stream_event) {
        let (_, poll_resp) = invoke(json!({
            "cmd": "poll_events",
            "timeout_ms": 200,
        }));
        assert_eq!(poll_resp["ok"], json!(true));
        if let Some(events) = poll_resp["data"]["events"].as_array() {
            for ev in events {
                match ev["type"].as_str() {
                    Some("host_state_changed")
                        if ev["host_id"] == json!(server_id)
                            && ev["connected"] == json!(true) =>
                    {
                        saw_connected = true;
                    }
                    Some("thread_stream_event")
                        if ev["host_id"] == json!(server_id)
                            && ev["subscription_id"] == json!(subscription_id)
                            && ev["thread_id"] == json!(thread_id) =>
                    {
                        saw_stream_event = true;
                    }
                    _ => {}
                }
            }
        }
    }
    assert!(saw_connected, "expected HostStateChanged(connected=true)");
    assert!(saw_stream_event, "expected ThreadStreamEvent from live push");

    let (_, unsub_resp) = invoke(json!({
        "cmd": "unsubscribe_thread",
        "host_id": server_id,
        "subscription_id": subscription_id,
    }));
    assert_eq!(unsub_resp["ok"], json!(true));

    let (_, disc_resp) = invoke(json!({
        "cmd": "disconnect_host",
        "host_id": server_id,
    }));
    assert_eq!(disc_resp["ok"], json!(true));
    assert_eq!(disc_resp["data"]["connected"], json!(false));

    server.shutdown_sync();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wo_131_notification_tracker_transitions_and_idempotency() {
    let mut tracker = NotificationTracker::new();
    let host_id = "wb-desktop001";
    let host_name = "Workstation";
    let thread_id = "thr-1";
    let title = "Fix build pipeline";

    // 1. Seed initial Idle state -> produces no notification.
    let seeded = tracker.seed_thread_state(
        host_id,
        host_name,
        thread_id,
        title,
        &ThreadRunState::Idle,
        &[],
        1_000,
    );
    assert!(seeded.is_empty());

    // 2. Idle -> Running -> Completed triggers exactly one TaskCompleted notification.
    let running_ev = tracker.on_thread_view_update(
        host_id,
        host_name,
        thread_id,
        title,
        &RemoteThreadViewUpdate::ThreadStateUpdated {
            state: ThreadRunState::Running {
                action_summary: "Running tests".into(),
            },
            turn_metrics: TurnMetrics::default(),
        },
        1_100,
    );
    assert!(running_ev.is_empty());

    let completed_ev = tracker.on_thread_view_update(
        host_id,
        host_name,
        thread_id,
        title,
        &RemoteThreadViewUpdate::ThreadStateUpdated {
            state: ThreadRunState::Completed,
            turn_metrics: TurnMetrics::default(),
        },
        1_200,
    );
    assert_eq!(completed_ev.len(), 1);
    assert_eq!(completed_ev[0].kind, MobileNotificationKind::TaskCompleted);
    assert_eq!(completed_ev[0].host_id, host_id);
    assert_eq!(completed_ev[0].host_name, host_name);
    assert_eq!(completed_ev[0].thread_id, thread_id);
    assert_eq!(completed_ev[0].thread_title, title);

    // Replaying Completed without a new Running epoch MUST be deduplicated.
    let dup_completed = tracker.on_thread_view_update(
        host_id,
        host_name,
        thread_id,
        title,
        &RemoteThreadViewUpdate::ThreadStateUpdated {
            state: ThreadRunState::Completed,
            turn_metrics: TurnMetrics::default(),
        },
        1_250,
    );
    assert!(dup_completed.is_empty());

    // 3. Order B: NeedsAttention arrives BEFORE InteractionRequested in the same approval turn
    //    -> emits exactly 1 ApprovalRequired notification total (mutually exclusive).
    let needs_attn = tracker.on_thread_view_update(
        host_id,
        host_name,
        thread_id,
        title,
        &RemoteThreadViewUpdate::ThreadStateUpdated {
            state: ThreadRunState::NeedsAttention,
            turn_metrics: TurnMetrics::default(),
        },
        1_300,
    );
    assert_eq!(needs_attn.len(), 1);
    assert_eq!(needs_attn[0].kind, MobileNotificationKind::ApprovalRequired);

    let dup_needs_attn = tracker.on_thread_view_update(
        host_id,
        host_name,
        thread_id,
        title,
        &RemoteThreadViewUpdate::ThreadStateUpdated {
            state: ThreadRunState::NeedsAttention,
            turn_metrics: TurnMetrics::default(),
        },
        1_350,
    );
    assert!(dup_needs_attn.is_empty());

    let approval_card_order_b = InteractionCard {
        id: "int-approve-order-b".into(),
        related_tool_id: None,
        title: "Run cargo release".into(),
        summary: "Execute shell command".into(),
        payload: InteractionPayload::Approval(ApprovalDetail {
            target: ApprovalTargetKind::Command,
            command: Some("cargo build --release".into()),
            cwd: None,
            diff_files: Vec::new(),
            reason: None,
        }),
        resolution: None,
    };
    let approval_after_needs_attn = tracker.on_thread_view_update(
        host_id,
        host_name,
        thread_id,
        title,
        &RemoteThreadViewUpdate::InteractionRequested {
            item: Box::new(SequencedTranscriptItem {
                item_seq: 9,
                item: TranscriptItem::interaction("item-approve-b", approval_card_order_b),
            }),
            state: ThreadRunState::NeedsAttention,
            pending_interactions: vec![PendingInteractionRef {
                id: "int-approve-order-b".into(),
                kind: PendingInteractionKind::Approval,
                summary: "Approve command execution".into(),
            }],
        },
        1_360,
    );
    assert!(
        approval_after_needs_attn.is_empty(),
        "same approval turn must not emit a second ApprovalRequired after NeedsAttention fallback"
    );

    // 4. Order A (fresh Running turn): InteractionRequested arrives BEFORE
    //    ThreadStateUpdated{NeedsAttention} -> emits exactly 1 ApprovalRequired total.
    assert!(
        tracker
            .on_thread_view_update(
                host_id,
                host_name,
                thread_id,
                title,
                &RemoteThreadViewUpdate::ThreadStateUpdated {
                    state: ThreadRunState::Running {
                        action_summary: "Preparing next tool call".into(),
                    },
                    turn_metrics: TurnMetrics::default(),
                },
                1_380,
            )
            .is_empty()
    );

    let approval_card = InteractionCard {
        id: "int-approve-1".into(),
        related_tool_id: None,
        title: "Run cargo release".into(),
        summary: "Execute shell command".into(),
        payload: InteractionPayload::Approval(ApprovalDetail {
            target: ApprovalTargetKind::Command,
            command: Some("cargo build --release".into()),
            cwd: None,
            diff_files: Vec::new(),
            reason: None,
        }),
        resolution: None,
    };
    let approval_update = RemoteThreadViewUpdate::InteractionRequested {
        item: Box::new(SequencedTranscriptItem {
            item_seq: 10,
            item: TranscriptItem::interaction("item-approve-1", approval_card),
        }),
        state: ThreadRunState::NeedsAttention,
        pending_interactions: vec![PendingInteractionRef {
            id: "int-approve-1".into(),
            kind: PendingInteractionKind::Approval,
            summary: "Approve command execution".into(),
        }],
    };
    let approval_notifs = tracker.on_thread_view_update(
        host_id,
        host_name,
        thread_id,
        title,
        &approval_update,
        1_400,
    );
    assert_eq!(approval_notifs.len(), 1);
    assert_eq!(
        approval_notifs[0].kind,
        MobileNotificationKind::ApprovalRequired
    );
    assert_eq!(approval_notifs[0].summary, "Approve command execution");

    // Trailing ThreadStateUpdated{NeedsAttention} for the same approval turn MUST be suppressed.
    let trailing_needs_attn = tracker.on_thread_view_update(
        host_id,
        host_name,
        thread_id,
        title,
        &RemoteThreadViewUpdate::ThreadStateUpdated {
            state: ThreadRunState::NeedsAttention,
            turn_metrics: TurnMetrics::default(),
        },
        1_410,
    );
    assert!(
        trailing_needs_attn.is_empty(),
        "NeedsAttention after InteractionRequested must not emit a duplicate ApprovalRequired"
    );

    // Duplicate InteractionRequested with same interaction_id is suppressed.
    let dup_approval = tracker.on_thread_view_update(
        host_id,
        host_name,
        thread_id,
        title,
        &approval_update,
        1_450,
    );
    assert!(dup_approval.is_empty());

    // 5. InteractionRequested (Question) triggers QuestionRequired once per interaction_id.
    let question_card = InteractionCard {
        id: "int-question-1".into(),
        related_tool_id: None,
        title: "Choose deployment target".into(),
        summary: "Staging or Production?".into(),
        payload: InteractionPayload::Question(QuestionDetail {
            prompt: "Staging or Production?".into(),
            multi_select: false,
            options: Vec::new(),
            allow_free_text: true,
            multiline: false,
            free_text_placeholder: None,
            draft_selected: Vec::new(),
            draft_free_text: String::new(),
            prompts: Vec::new(),
        }),
        resolution: None,
    };
    let question_update = RemoteThreadViewUpdate::InteractionRequested {
        item: Box::new(SequencedTranscriptItem {
            item_seq: 11,
            item: TranscriptItem::interaction("item-question-1", question_card),
        }),
        state: ThreadRunState::NeedsAttention,
        pending_interactions: Vec::new(),
    };
    let question_notifs = tracker.on_thread_view_update(
        host_id,
        host_name,
        thread_id,
        title,
        &question_update,
        1_500,
    );
    assert_eq!(question_notifs.len(), 1);
    assert_eq!(
        question_notifs[0].kind,
        MobileNotificationKind::QuestionRequired
    );
    assert_eq!(question_notifs[0].summary, "Staging or Production?");

    // Duplicate via `on_remote_pending_interactions` with same interaction_id is also suppressed.
    let dup_via_list = tracker.on_remote_pending_interactions(
        host_id,
        host_name,
        &[RemotePendingInteraction {
            host_id: host_id.into(),
            shared_workspace_id: "sws-1".into(),
            thread_id: thread_id.into(),
            thread_title: title.into(),
            harness: HarnessKind::Codex,
            interaction_id: "int-question-1".into(),
            kind: PendingInteractionKind::Question,
            summary: "Staging or Production?".into(),
            updated_at_ms: 1_550,
        }],
        1_550,
    );
    assert!(dup_via_list.is_empty());

    // A brand-new run epoch (`Running -> Completed`) emits a fresh `TaskCompleted`.
    assert!(
        tracker
            .on_thread_view_update(
                host_id,
                host_name,
                thread_id,
                title,
                &RemoteThreadViewUpdate::ThreadStateUpdated {
                    state: ThreadRunState::Running {
                        action_summary: "Second run".into(),
                    },
                    turn_metrics: TurnMetrics::default(),
                },
                1_600,
            )
            .is_empty()
    );
    let second_complete = tracker.on_thread_view_update(
        host_id,
        host_name,
        thread_id,
        title,
        &RemoteThreadViewUpdate::ThreadStateUpdated {
            state: ThreadRunState::Completed,
            turn_metrics: TurnMetrics::default(),
        },
        1_700,
    );
    assert_eq!(second_complete.len(), 1);
    assert_eq!(
        second_complete[0].kind,
        MobileNotificationKind::TaskCompleted
    );
}

#[test]
fn wo_131_bridge_command_case_insensitive_harness_and_thinking_level() {
    let lower_cmd: BridgeCommand = serde_json::from_value(json!({
        "cmd": "create_thread",
        "host_id": "wb-1",
        "shared_workspace_id": "sws-1",
        "harness": "codex",
        "first_prompt": "hello",
        "thinking_level": "xhigh",
    }))
    .expect("lowercase harness and thinking_level must parse");
    assert!(matches!(
        lower_cmd,
        BridgeCommand::CreateThread {
            harness: HarnessKind::Codex,
            thinking_level: Some(ThinkingLevel::XHigh),
            ..
        }
    ));

    let pascal_cmd: BridgeCommand = serde_json::from_value(json!({
        "cmd": "create_thread",
        "host_id": "wb-1",
        "shared_workspace_id": "sws-1",
        "harness": "Agy",
        "first_prompt": "hello",
        "thinking_level": "High",
    }))
    .expect("PascalCase harness and thinking_level must parse");
    assert!(matches!(
        pascal_cmd,
        BridgeCommand::CreateThread {
            harness: HarnessKind::Agy,
            thinking_level: Some(ThinkingLevel::High),
            ..
        }
    ));

    let update_cmd: BridgeCommand = serde_json::from_value(json!({
        "cmd": "update_thread_config",
        "host_id": "wb-1",
        "thread_id": "thr-1",
        "thinking_level": "medium",
    }))
    .expect("lowercase thinking_level in update_thread_config must parse");
    assert!(matches!(
        update_cmd,
        BridgeCommand::UpdateThreadConfig {
            thinking_level: Some(ThinkingLevel::Medium),
            ..
        }
    ));
}

#[test]
fn wo_142a_bridge_command_v2_parsing_and_case_insensitive_harness() {
    use workbench_core::peer::{ThreadIndexView, ThreadOriginGroup, ThreadStatusFilter};

    let idx_cmd: BridgeCommand = serde_json::from_value(json!({
        "cmd": "list_thread_index",
        "host_id": "wb-1",
        "view": "all",
        "origin_group": "automation",
        "status": "attention",
        "harness": "codex",
        "limit": 25,
    }))
    .expect("list_thread_index command must parse");
    assert!(matches!(
        idx_cmd,
        BridgeCommand::ListThreadIndex {
            view: ThreadIndexView::All,
            origin_group: Some(ThreadOriginGroup::Automation),
            status: Some(ThreadStatusFilter::Attention),
            harness: Some(HarnessKind::Codex),
            limit: Some(25),
            ..
        }
    ));

    let path_cmd: BridgeCommand = serde_json::from_value(json!({
        "cmd": "get_thread_path",
        "host_id": "wb-1",
        "thread_id": "thr-g",
    }))
    .expect("get_thread_path must parse");
    assert!(matches!(path_cmd, BridgeCommand::GetThreadPath { .. }));

    let sub_idx: BridgeCommand = serde_json::from_value(json!({
        "cmd": "subscribe_thread_index",
        "host_id": "wb-1",
    }))
    .expect("subscribe_thread_index must parse");
    assert!(matches!(sub_idx, BridgeCommand::SubscribeThreadIndex { .. }));

    let bytes_cmd: BridgeCommand = serde_json::from_value(json!({
        "cmd": "read_file_bytes",
        "host_id": "wb-1",
        "shared_workspace_id": "sws-1",
        "rel_path": "docs/diagram.png",
        "offset": 0,
        "length": 196608,
    }))
    .expect("read_file_bytes must parse");
    assert!(matches!(bytes_cmd, BridgeCommand::ReadFileBytes { offset: 0, .. }));

    let top_threads: BridgeCommand = serde_json::from_value(json!({
        "cmd": "list_threads",
        "host_id": "wb-1",
        "top_level_only": true,
    }))
    .expect("list_threads(top_level_only) must parse");
    assert!(matches!(
        top_threads,
        BridgeCommand::ListThreads {
            top_level_only: Some(true),
            ..
        }
    ));

    let create_intent: BridgeCommand = serde_json::from_value(json!({
        "cmd": "create_thread",
        "host_id": "wb-1",
        "shared_workspace_id": "sws-1",
        "harness": "codex",
        "first_prompt": "hi",
        "creation_intent": "interactive",
    }))
    .expect("create_thread(creation_intent) must parse");
    assert!(matches!(
        create_intent,
        BridgeCommand::CreateThread {
            creation_intent: Some(_),
            ..
        }
    ));

    let ack_snap: BridgeCommand = serde_json::from_value(json!({
        "cmd": "load_transcript_snapshot",
        "host_id": "wb-1",
        "thread_id": "thr-1",
        "ack_subscription_id": 7,
    }))
    .expect("load_transcript_snapshot(ack_subscription_id) must parse");
    assert!(matches!(
        ack_snap,
        BridgeCommand::LoadTranscriptSnapshot {
            ack_subscription_id: Some(7),
            ..
        }
    ));
}

#[test]
fn wo_142a_mobile_bridge_v2_thread_index_path_and_chunked_file_bytes_e2e() {
    use workbench_core::model::ThreadCreationOrigin;
    use workbench_core::peer::{
        FEATURE_CREATION_INTENT_V1, FEATURE_FILE_BYTES_V1, FEATURE_THREAD_INDEX_EVENTS_V1,
        FEATURE_THREAD_INDEX_V1, MAX_REMOTE_FILE_CHUNK_BYTES, sha256_hex,
    };
    use workbench_core::store::{ThreadCreationMeta, WorkbenchDb, unix_epoch_ms};

    let dir = temp_test_dir("wo142a-bridge");
    let desktop_dir = dir.join("desktop");
    std::fs::create_dir_all(&desktop_dir).unwrap();
    let db_path = desktop_dir.join("desktop.sqlite");
    let ws_dir = dir.join("shared-ws");
    std::fs::create_dir_all(ws_dir.join("assets")).unwrap();

    // Write a 240 KiB PNG fixture (> 192 KiB -> 2 chunks) and an outside secret file.
    let mut png_bytes = vec![0x89_u8, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
    while png_bytes.len() < 240 * 1024 {
        png_bytes.push((png_bytes.len() % 239) as u8);
    }
    let expected_sha = sha256_hex(&png_bytes);
    std::fs::write(ws_dir.join("assets").join("preview.png"), &png_bytes).unwrap();
    std::fs::write(dir.join("outside.txt"), b"FORBIDDEN").unwrap();

    let t0 = unix_epoch_ms() - 50_000;
    let p_id: String;
    let c_id: String;
    let g_id: String;
    let proj_id: String;

    {
        let mut db = WorkbenchDb::open(&db_path).expect("open desktop db");
        let proj = db
            .open_or_create_project(&ws_dir.to_string_lossy(), t0)
            .unwrap();
        proj_id = proj.id.clone();
        db.upsert_shared_workspace(&proj.id, Some("sws-v2"), true, t0 + 1)
            .unwrap();

        let p = db
            .create_thread(&proj.id, "Main Session P", HarnessKind::Codex, Some("gpt-5.4"), None, None, t0 + 10)
            .unwrap();
        let c = db
            .create_thread_with_meta(
                &proj.id,
                "Child Session C",
                HarnessKind::Codex,
                Some("gpt-5.4"),
                None,
                None,
                &ThreadCreationMeta::from_origin(ThreadCreationOrigin::Delegated),
                t0 + 20,
            )
            .unwrap();
        let g = db
            .create_thread_with_meta(
                &proj.id,
                "Grandchild Session G",
                HarnessKind::Codex,
                Some("gpt-5.4"),
                None,
                None,
                &ThreadCreationMeta::from_origin(ThreadCreationOrigin::Delegated),
                t0 + 30,
            )
            .unwrap();
        db.set_thread_lineage(&c.id, Some(&p.id), Some("del-c"), t0 + 20)
            .unwrap();
        db.set_thread_lineage(&g.id, Some(&c.id), Some("del-g"), t0 + 30)
            .unwrap();
        db.update_thread_state_and_metrics(&g.id, &ThreadRunState::NeedsAttention, &TurnMetrics::empty(), t0 + 30)
            .unwrap();
        p_id = p.id;
        c_id = c.id;
        g_id = g.id;
    }

    let cfg = CoreRuntimeConfig::default()
        .with_control_pipe(false)
        .with_peer_identity_dir(Some(desktop_dir.join("peer_identity")))
        .with_peer_listen_addr(
            Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)),
            true,
        );
    let server = CoreRuntime::spawn_file(db_path.clone(), cfg);
    let (server_id, server_addr) = recv_matching(&server, Duration::from_secs(5), |ev| match ev {
        CoreEvent::PeerServerStarted {
            host_id,
            listen_addr,
        } => Some((host_id, listen_addr.parse::<SocketAddr>().unwrap())),
        _ => None,
    });
    // Transition C to live `Running` AFTER cold-start crash recovery completes.
    {
        let mut db = WorkbenchDb::open(&db_path).expect("reopen desktop db for live running state");
        db.update_thread_state_and_metrics(
            &c_id,
            &ThreadRunState::Running {
                action_summary: "Working".into(),
            },
            &TurnMetrics::empty(),
            t0 + 20,
        )
        .unwrap();
    }

    let mut allowed_models = BTreeMap::new();
    allowed_models.insert(HarnessKind::Codex, vec!["gpt-5.4".into()]);
    let mut caps = PeerCapabilities::read_only();
    caps.allow_create_thread = true;
    caps.allow_send = true;
    let draft = PeerGrantDraft {
        allowed_workspace_ids: vec!["sws-v2".into()],
        allowed_harnesses: vec![HarnessKind::Codex],
        allowed_models,
        capabilities: caps,
        expires_at_ms: None,
    };
    server
        .try_send(UiCommand::GeneratePermissionedPairingCode {
            draft,
            ttl_ms: Some(120_000),
            endpoints_override: None,
            relay_url_override: None,
        })
        .unwrap();
    let issued_code = recv_matching(&server, Duration::from_secs(5), |ev| match ev {
        CoreEvent::PermissionedPairingCodeGenerated { code, .. } => Some(code),
        _ => None,
    });
    let mut decoded_invite = decode_pairing_v2_code(&issued_code).expect("decode sbpair2");
    decoded_invite.endpoints = vec![server_addr.to_string()];
    let dialable_code = encode_pairing_v2_code(&decoded_invite).expect("re-encode sbpair2");

    // Use an isolated MobilePeerBridge instance so tests can run concurrently without racing on GLOBAL_BRIDGE.
    let bridge = MobilePeerBridge::new().expect("create isolated bridge");
    let call = |cmd: Value| -> Value {
        let raw = bridge.dispatch_command_json(&cmd.to_string());
        serde_json::from_str(&raw).expect("valid bridge JSON")
    };

    let mobile_dir = dir.join("mobile-files");
    assert_eq!(
        call(json!({ "cmd": "init", "data_dir": mobile_dir.to_string_lossy() }))["ok"],
        json!(true)
    );
    let enroll = call(json!({
        "cmd": "enroll_invite",
        "code": dialable_code,
        "device_name": "Pixel 9 V2",
    }));
    assert_eq!(enroll["ok"], json!(true), "enroll failed: {enroll}");

    // 1. Capabilities expose all 4 v2 feature flags.
    let caps_resp = call(json!({
        "cmd": "get_capabilities",
        "host_id": server_id,
        "shared_workspace_id": "sws-v2",
    }));
    assert_eq!(caps_resp["ok"], json!(true));
    let features = caps_resp["data"]["features"]
        .as_array()
        .expect("features array");
    for expected in [
        FEATURE_THREAD_INDEX_V1,
        FEATURE_CREATION_INTENT_V1,
        FEATURE_THREAD_INDEX_EVENTS_V1,
        FEATURE_FILE_BYTES_V1,
    ] {
        assert!(
            features.iter().any(|f| f.as_str() == Some(expected)),
            "missing feature {expected} in {features:?}"
        );
    }

    // 2. list_threads(top_level_only=true) returns only P with accurate rollups.
    let top_resp = call(json!({
        "cmd": "list_threads",
        "host_id": server_id,
        "shared_workspace_id": "sws-v2",
        "top_level_only": true,
    }));
    assert_eq!(top_resp["ok"], json!(true), "top list_threads: {top_resp}");
    assert_eq!(top_resp["data"]["threads"].as_array().unwrap().len(), 1);
    assert_eq!(top_resp["data"]["threads"][0]["thread_id"], json!(p_id));
    assert_eq!(
        top_resp["data"]["thread_rollups"][&p_id]["child_count"],
        json!(2)
    );
    assert_eq!(
        top_resp["data"]["thread_rollups"][&p_id]["running_child_count"],
        json!(1)
    );
    assert_eq!(
        top_resp["data"]["thread_rollups"][&p_id]["attention_child_count"],
        json!(1)
    );

    // 3. list_thread_index(view=main / children / attention) + get_thread_path.
    let main_idx = call(json!({
        "cmd": "list_thread_index",
        "host_id": server_id,
        "view": "main",
        "shared_workspace_id": "sws-v2",
    }));
    assert_eq!(main_idx["ok"], json!(true));
    assert_eq!(main_idx["data"]["rows"].as_array().unwrap().len(), 1);
    assert_eq!(main_idx["data"]["rows"][0]["child_count"], json!(2));
    assert_eq!(main_idx["data"]["rows"][0]["running_child_count"], json!(1));
    assert_eq!(main_idx["data"]["rows"][0]["attention_child_count"], json!(1));
    assert_eq!(main_idx["data"]["attention_thread_count"], json!(1));

    let children_idx = call(json!({
        "cmd": "list_thread_index",
        "host_id": server_id,
        "view": "children",
        "parent_thread_id": p_id,
    }));
    assert_eq!(children_idx["ok"], json!(true));
    assert_eq!(children_idx["data"]["rows"].as_array().unwrap().len(), 1);
    assert_eq!(children_idx["data"]["rows"][0]["summary"]["thread_id"], json!(c_id));

    let path_resp = call(json!({
        "cmd": "get_thread_path",
        "host_id": server_id,
        "thread_id": g_id,
    }));
    assert_eq!(path_resp["ok"], json!(true));
    assert_eq!(path_resp["data"]["complete"], json!(true));
    let path_nodes = path_resp["data"]["nodes"].as_array().unwrap();
    assert_eq!(path_nodes.len(), 3);
    assert_eq!(path_nodes[0]["thread_id"], json!(p_id));
    assert_eq!(path_nodes[1]["thread_id"], json!(c_id));
    assert_eq!(path_nodes[2]["thread_id"], json!(g_id));

    // 4. subscribe_thread_index -> create authorized thread -> poll_events receives thread_index_invalidated.
    let sub_idx = call(json!({
        "cmd": "subscribe_thread_index",
        "host_id": server_id,
    }));
    assert_eq!(sub_idx["ok"], json!(true), "subscribe_thread_index: {sub_idx}");
    let idx_sub_id = sub_idx["data"]["subscription_id"].as_u64().unwrap();

    server
        .try_send(UiCommand::CreateThread {
            workspace_id: proj_id,
            title: "Trigger Index Invalidation".into(),
            harness: HarnessKind::Codex,
            model_id: Some("gpt-5.4".into()),
            thinking_level: None,
            native_session_id: None,
        })
        .unwrap();

    let mut saw_invalidated = false;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && !saw_invalidated {
        let polled = call(json!({ "cmd": "poll_events", "timeout_ms": 200 }));
        if let Some(events) = polled["data"]["events"].as_array() {
            for ev in events {
                if ev["type"] == json!("thread_index_invalidated")
                    && ev["host_id"] == json!(server_id)
                    && ev["subscription_id"] == json!(idx_sub_id)
                {
                    saw_invalidated = true;
                }
            }
        }
    }
    assert!(saw_invalidated, "expected thread_index_invalidated event in poll_events");

    let unsub_idx = call(json!({
        "cmd": "unsubscribe_thread_index",
        "host_id": server_id,
        "subscription_id": idx_sub_id,
    }));
    assert_eq!(unsub_idx["ok"], json!(true));
    assert_eq!(unsub_idx["data"]["unsubscribed"], json!(true));

    // 5. read_file_bytes over 2 chunks (192 KiB + 48 KiB) + path traversal rejection.
    let c0 = call(json!({
        "cmd": "read_file_bytes",
        "host_id": server_id,
        "shared_workspace_id": "sws-v2",
        "rel_path": "assets/preview.png",
        "offset": 0,
    }));
    assert_eq!(c0["ok"], json!(true), "chunk 0 failed: {c0}");
    assert_eq!(c0["data"]["mime_hint"], json!("image/png"));
    assert_eq!(c0["data"]["bytes_read"], json!(MAX_REMOTE_FILE_CHUNK_BYTES));
    assert_eq!(c0["data"]["eof"], json!(false));
    assert_eq!(c0["data"]["content_sha256"], json!(expected_sha));
    let rev = c0["data"]["revision"].as_str().unwrap().to_string();

    let c1 = call(json!({
        "cmd": "read_file_bytes",
        "host_id": server_id,
        "shared_workspace_id": "sws-v2",
        "rel_path": "assets/preview.png",
        "offset": MAX_REMOTE_FILE_CHUNK_BYTES,
        "expected_revision": rev,
    }));
    assert_eq!(c1["ok"], json!(true), "chunk 1 failed: {c1}");
    assert_eq!(c1["data"]["eof"], json!(true));
    assert_eq!(
        c1["data"]["bytes_read"],
        json!(png_bytes.len() - MAX_REMOTE_FILE_CHUNK_BYTES)
    );

    let traversal = call(json!({
        "cmd": "read_file_bytes",
        "host_id": server_id,
        "shared_workspace_id": "sws-v2",
        "rel_path": "../outside.txt",
        "offset": 0,
    }));
    assert_eq!(traversal["ok"], json!(false));
    assert_eq!(traversal["error_code"], json!("path_escapes_root"));

    let _ = call(json!({ "cmd": "disconnect_host", "host_id": server_id }));
    server.shutdown_sync();
    let _ = std::fs::remove_dir_all(&dir);
}
