//! End-to-end CoreRuntime verification for V3-19 (Schema v12 native thread forking across
//! Codex, Pi, and `agy`, explicit `ExcerptFallback` degradation, state/blob isolation, remote
//! refusal) and R-049 (`agy` worktree working directory inheritance).

use super::super::*;
use super::wait_event;
use crate::model::{
    FORK_DISK_DISCLAIMER, ForkMode, PayloadBlobKind, PayloadSliceRange, PendingInteractionKind,
    PendingInteractionRef, REMOTE_FORK_UNSUPPORTED_MESSAGE,
};

#[test]
fn v3_19_codex_native_fork_isolation_and_unsupported_excerpt_fallback() {
    use std::io::{BufRead, BufReader, Write};

    let dir = std::env::temp_dir().join(format!(
        "gpui-wb-v3-19-codex-fork-{}-{}",
        std::process::id(),
        unix_epoch_ms()
    ));
    let workspace = dir.join("ws-codex");
    std::fs::create_dir_all(&workspace).unwrap();
    let db_path = dir.join("workbench.db");

    let fail_fork = Arc::new(AtomicBool::new(false));
    let fail_fork_factory = Arc::clone(&fail_fork);

    let codex_factory: CodexClientFactory = Arc::new(move || {
        let (c2s_read, c2s_write) = std::io::pipe().unwrap();
        let (s2c_read, s2c_write) = std::io::pipe().unwrap();
        let fail_flag = Arc::clone(&fail_fork_factory);

        thread::spawn(move || {
            let mut br = BufReader::new(c2s_read);
            let mut w = s2c_write;
            let mut line = String::new();
            let send = |w: &mut std::io::PipeWriter, val: serde_json::Value| {
                let s = serde_json::to_string(&val).unwrap();
                let _ = w.write_all(s.as_bytes());
                let _ = w.write_all(b"\n");
                let _ = w.flush();
            };
            while br.read_line(&mut line).unwrap_or(0) > 0 {
                let msg: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
                let method = msg["method"].as_str().unwrap_or("");
                let id = msg.get("id").cloned();
                match method {
                    "initialize" => send(
                        &mut w,
                        serde_json::json!({
                            "id": id.unwrap(),
                            "result": {
                                "userAgent": "mock-codex/0.177.0",
                                "codexHome": "C:\\codex",
                                "platformFamily": "windows",
                                "platformOs": "windows"
                            }
                        }),
                    ),
                    "initialized" => {}
                    "model/list" => send(
                        &mut w,
                        serde_json::json!({
                            "id": id.unwrap(),
                            "result": {
                                "data": [{
                                    "id": "gpt-6-luna",
                                    "model": "gpt-6-luna",
                                    "displayName": "GPT-6-Luna",
                                    "isDefault": true,
                                    "supportedReasoningEfforts": [{ "reasoningEffort": "high" }]
                                }]
                            }
                        }),
                    ),
                    "thread/fork" => {
                        if fail_flag.load(Ordering::SeqCst) {
                            send(
                                &mut w,
                                serde_json::json!({
                                    "id": id.unwrap(),
                                    "error": { "code": -32601, "message": "Method not found: thread/fork" }
                                }),
                            );
                        } else {
                            send(
                                &mut w,
                                serde_json::json!({
                                    "id": id.unwrap(),
                                    "result": {
                                        "thread": { "id": "codex-forked-99" },
                                        "model": "gpt-6-luna",
                                        "cwd": "D:\\ws-codex"
                                    }
                                }),
                            );
                        }
                    }
                    _ => {}
                }
                line.clear();
            }
        });

        Ok(CodexClient::from_io(s2c_read, c2s_write, None))
    });

    // Seed a source Codex thread with native_session_id, messages, pending_interaction, and a payload_blob.
    let source_tid: String;
    let source_no_sid_tid: String;
    {
        let mut db = WorkbenchDb::open(&db_path).unwrap();
        let t0 = unix_epoch_ms();
        let ws = db
            .open_or_create_project(&workspace.to_string_lossy(), t0)
            .unwrap();
        let mut src = db
            .create_thread(
                &ws.id,
                "Codex 源会话",
                HarnessKind::Codex,
                Some("gpt-6-luna"),
                Some(ThinkingLevel::High),
                Some("codex-src-1"),
                t0,
            )
            .unwrap();
        src.pending_interactions.push(PendingInteractionRef {
            id: "pending-codex-1".into(),
            kind: PendingInteractionKind::Approval,
            summary: "待审批命令".into(),
        });
        src.state = ThreadRunState::NeedsAttention;
        db.upsert_thread(&src, t0 + 1).unwrap();
        db.append_transcript_item(
            &src.id,
            &TranscriptItem::user("u-1", "请排查登录鉴权", "刚刚"),
            t0 + 2,
        )
        .unwrap();
        db.append_transcript_item(
            &src.id,
            &TranscriptItem::assistant("a-1", "已定位 auth.rs 令牌校验问题", "刚刚", false),
            t0 + 3,
        )
        .unwrap();
        db.put_payload_blob(
            "tool-out-1",
            &src.id,
            PayloadBlobKind::CommandOutput,
            "SOURCE_CODEX_BLOB_PAYLOAD",
            t0 + 4,
        )
        .unwrap();
        source_tid = src.id;

        let no_sid = db
            .create_thread(
                &ws.id,
                "无原生ID的Codex会话",
                HarnessKind::Codex,
                Some("gpt-6-luna"),
                Some(ThinkingLevel::High),
                None,
                t0 + 5,
            )
            .unwrap();
        db.append_transcript_item(
            &no_sid.id,
            &TranscriptItem::user("u-ns-1", "本地草稿消息", "刚刚"),
            t0 + 6,
        )
        .unwrap();
        source_no_sid_tid = no_sid.id;
    }

    let handle = CoreRuntime::spawn_file_with_all_factories(
        db_path.clone(),
        CoreRuntimeConfig::default(),
        Some(codex_factory),
        None,
        None,
    );
    let mut guard = EventSeqGuard::new();

    // 1. Native Codex `thread/fork` succeeds with full isolation.
    handle
        .try_send(UiCommand::ForkThread {
            source_thread_id: source_tid.clone(),
            fork_from_item_seq: None,
            fork_from_item_id: Some("a-1".into()),
            remote_host_id: None,
        })
        .unwrap();
    let (native_fork_tid, native_info) = loop {
        match wait_event(&handle, &mut guard).event {
            CoreEvent::ThreadForked {
                thread,
                fork_info,
                excerpt_draft_text,
                ..
            } => {
                assert_eq!(thread.native_session_id.as_deref(), Some("codex-forked-99"));
                assert!(thread.parent_thread_id.is_none());
                assert!(thread.delegation_request_id.is_none());
                assert!(thread.pending_interactions.is_empty());
                assert!(thread.transcript.is_empty());
                assert_eq!(thread.total_transcript_items, 0);
                assert!(excerpt_draft_text.is_none());
                break (thread.id, fork_info);
            }
            CoreEvent::Error { operation, message } => {
                panic!("unexpected error in {operation}: {message}");
            }
            _ => continue,
        }
    };
    assert_eq!(native_info.fork_mode, ForkMode::Native);
    assert_eq!(native_info.forked_from_thread_id.as_deref(), Some(source_tid.as_str()));
    assert_eq!(native_info.forked_from_item_seq, Some(2));
    assert_eq!(native_info.forked_from_title, "Codex 源会话");

    // 2. When Codex returns `-32601 Method not found`, gracefully degrade to `ExcerptFallback`.
    fail_fork.store(true, Ordering::SeqCst);
    handle
        .try_send(UiCommand::ForkThread {
            source_thread_id: source_tid.clone(),
            fork_from_item_seq: Some(2),
            fork_from_item_id: None,
            remote_host_id: None,
        })
        .unwrap();
    loop {
        match wait_event(&handle, &mut guard).event {
            CoreEvent::ThreadForked {
                thread,
                fork_info,
                excerpt_draft_text,
                ..
            } => {
                assert_eq!(fork_info.fork_mode, ForkMode::ExcerptFallback);
                assert!(thread.native_session_id.is_none());
                assert!(thread.parent_thread_id.is_none());
                let draft = excerpt_draft_text.expect("fallback must prefill excerpt draft");
                assert!(draft.contains("摘录新建"));
                assert!(draft.contains("auth.rs 令牌校验问题"));
                assert!(draft.contains(FORK_DISK_DISCLAIMER));
                break;
            }
            CoreEvent::Error { operation, message } => {
                panic!("unexpected error in {operation}: {message}");
            }
            _ => continue,
        }
    }

    // 3. Source thread without `native_session_id` also degrades explicitly to `ExcerptFallback`.
    handle
        .try_send(UiCommand::ForkThread {
            source_thread_id: source_no_sid_tid.clone(),
            fork_from_item_seq: None,
            fork_from_item_id: None,
            remote_host_id: None,
        })
        .unwrap();
    loop {
        match wait_event(&handle, &mut guard).event {
            CoreEvent::ThreadForked {
                fork_info,
                excerpt_draft_text,
                ..
            } => {
                assert_eq!(fork_info.fork_mode, ForkMode::ExcerptFallback);
                assert!(excerpt_draft_text.unwrap().contains("本地草稿消息"));
                break;
            }
            _ => continue,
        }
    }

    handle.shutdown();

    // Verify source payload_blobs and messages remain untouched in SQLite.
    let db = WorkbenchDb::open(&db_path).unwrap();
    let src_blob = db
        .read_payload_slice(
            &source_tid,
            "tool-out-1",
            PayloadSliceRange::Bytes { offset: 0, limit: 128 },
        )
        .unwrap()
        .unwrap();
    assert_eq!(src_blob.content, "SOURCE_CODEX_BLOB_PAYLOAD");
    assert_eq!(db.get_latest_transcript_seq(&native_fork_tid).unwrap(), None);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn v3_19_pi_native_clone_preserves_source_jsonl_and_degrades_cleanly() {
    use std::io::{BufRead, BufReader, Write};

    let dir = std::env::temp_dir().join(format!(
        "gpui-wb-v3-19-pi-fork-{}-{}",
        std::process::id(),
        unix_epoch_ms()
    ));
    let workspace = dir.join("ws-pi");
    std::fs::create_dir_all(&workspace).unwrap();
    let db_path = dir.join("workbench.db");

    // Create a genuine Pi JSONL v3 source session file and snapshot its exact bytes.
    let source_jsonl = dir.join("pi-source-1.jsonl");
    let cloned_jsonl = dir.join("pi-cloned-2.jsonl");
    let source_jsonl_content = format!(
        "{{\"type\":\"session\",\"version\":3,\"id\":\"pi-src-sid-1\",\"timestamp\":\"2026-12-16T00:00:00Z\",\"cwd\":{}}}\n{{\"type\":\"message\",\"id\":\"e1\",\"parentId\":null,\"timestamp\":\"2026-12-16T00:00:01Z\",\"message\":{{\"role\":\"user\",\"content\":\"hello pi\"}}}}\n",
        serde_json::to_string(&workspace.to_string_lossy().to_string()).unwrap()
    );
    std::fs::write(&source_jsonl, &source_jsonl_content).unwrap();

    let reject_clone = Arc::new(AtomicBool::new(false));
    let reject_flag_factory = Arc::clone(&reject_clone);
    let cloned_jsonl_for_factory = cloned_jsonl.clone();
    let workspace_for_factory = workspace.clone();

    let pi_factory: PiClientFactory = Arc::new(move |_req: &PiSessionLaunchRequest| {
        let (c2s_read, c2s_write) = std::io::pipe().unwrap();
        let (s2c_read, s2c_write) = std::io::pipe().unwrap();
        let reject = Arc::clone(&reject_flag_factory);
        let cloned_path = cloned_jsonl_for_factory.clone();
        let ws_path = workspace_for_factory.clone();

        thread::spawn(move || {
            let mut br = BufReader::new(c2s_read);
            let mut w = s2c_write;
            let mut line = String::new();
            let send = |w: &mut std::io::PipeWriter, val: serde_json::Value| {
                let s = serde_json::to_string(&val).unwrap();
                let _ = w.write_all(s.as_bytes());
                let _ = w.write_all(b"\n");
                let _ = w.flush();
            };
            while br.read_line(&mut line).unwrap_or(0) > 0 {
                let msg: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
                let id = msg["id"].as_str().unwrap_or("").to_string();
                let cmd = msg["type"].as_str().unwrap_or("");
                match cmd {
                    "clone" => {
                        if reject.load(Ordering::SeqCst) {
                            send(
                                &mut w,
                                serde_json::json!({
                                    "id": id,
                                    "type": "response",
                                    "command": "clone",
                                    "success": false,
                                    "error": "Unknown command: clone"
                                }),
                            );
                        } else {
                            let new_hdr = format!(
                                "{{\"type\":\"session\",\"version\":3,\"id\":\"pi-cloned-sid-2\",\"timestamp\":\"2026-12-16T00:05:00Z\",\"cwd\":{}}}\n",
                                serde_json::to_string(&ws_path.to_string_lossy().to_string()).unwrap()
                            );
                            let _ = std::fs::write(&cloned_path, new_hdr);
                            send(
                                &mut w,
                                serde_json::json!({
                                    "id": id,
                                    "type": "response",
                                    "command": "clone",
                                    "success": true,
                                    "data": { "cancelled": false }
                                }),
                            );
                        }
                    }
                    "get_state" => send(
                        &mut w,
                        serde_json::json!({
                            "id": id,
                            "type": "response",
                            "command": "get_state",
                            "success": true,
                            "data": {
                                "sessionId": "pi-cloned-sid-2",
                                "sessionFile": cloned_path.to_string_lossy().to_string(),
                                "isStreaming": false,
                                "isCompacting": false
                            }
                        }),
                    ),
                    _ => {}
                }
                line.clear();
            }
        });

        Ok(PiClient::from_io(s2c_read, c2s_write))
    });

    let source_tid: String;
    {
        let mut db = WorkbenchDb::open(&db_path).unwrap();
        let t0 = unix_epoch_ms();
        let ws = db
            .open_or_create_project(&workspace.to_string_lossy(), t0)
            .unwrap();
        let src = db
            .create_thread(
                &ws.id,
                "Pi 源会话",
                HarnessKind::Pi,
                None,
                None,
                Some("pi-src-sid-1"),
                t0,
            )
            .unwrap();
        db.update_thread_native_session_file(&src.id, Some(&source_jsonl.to_string_lossy()), t0 + 1)
            .unwrap();
        db.append_transcript_item(
            &src.id,
            &TranscriptItem::user("pi-u1", "优化索引查询", "刚刚"),
            t0 + 2,
        )
        .unwrap();
        source_tid = src.id;
    }

    let handle = CoreRuntime::spawn_file_with_all_factories(
        db_path.clone(),
        CoreRuntimeConfig::default(),
        None,
        Some(pi_factory),
        None,
    );
    let mut guard = EventSeqGuard::new();

    // 1. Native Pi clone succeeds and binds the brand-new sessionFile without touching original JSONL.
    handle
        .try_send(UiCommand::ForkThread {
            source_thread_id: source_tid.clone(),
            fork_from_item_seq: None,
            fork_from_item_id: None,
            remote_host_id: None,
        })
        .unwrap();
    let forked_tid = loop {
        match wait_event(&handle, &mut guard).event {
            CoreEvent::ThreadForked {
                thread,
                fork_info,
                excerpt_draft_text,
                ..
            } => {
                assert_eq!(fork_info.fork_mode, ForkMode::Native);
                assert_eq!(thread.native_session_id.as_deref(), Some("pi-cloned-sid-2"));
                assert!(thread.parent_thread_id.is_none());
                assert!(excerpt_draft_text.is_none());
                break thread.id;
            }
            CoreEvent::Error { operation, message } => {
                panic!("unexpected error in {operation}: {message}");
            }
            _ => continue,
        }
    };

    // Original JSONL file MUST be byte-for-byte unchanged!
    assert_eq!(
        std::fs::read_to_string(&source_jsonl).unwrap(),
        source_jsonl_content
    );

    // 2. When Pi rejects `clone` with `Unknown command`, degrade explicitly to `ExcerptFallback`.
    reject_clone.store(true, Ordering::SeqCst);
    handle
        .try_send(UiCommand::ForkThread {
            source_thread_id: source_tid.clone(),
            fork_from_item_seq: None,
            fork_from_item_id: None,
            remote_host_id: None,
        })
        .unwrap();
    loop {
        match wait_event(&handle, &mut guard).event {
            CoreEvent::ThreadForked {
                thread,
                fork_info,
                excerpt_draft_text,
                ..
            } => {
                assert_eq!(fork_info.fork_mode, ForkMode::ExcerptFallback);
                assert!(thread.native_session_id.is_none());
                assert!(excerpt_draft_text.unwrap().contains("优化索引查询"));
                break;
            }
            _ => continue,
        }
    }

    handle.shutdown();

    let db = WorkbenchDb::open(&db_path).unwrap();
    assert_eq!(
        db.get_thread_native_session_file(&forked_tid).unwrap().as_deref(),
        Some(cloned_jsonl.to_string_lossy().as_ref())
    );
    assert_eq!(
        db.get_thread_native_session_file(&source_tid).unwrap().as_deref(),
        Some(source_jsonl.to_string_lossy().as_ref())
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn v3_19_agy_persists_message_id_forks_with_message_id_and_degrades_when_unsupported() {
    use std::io::{BufRead, BufReader, Write};

    let dir = std::env::temp_dir().join(format!(
        "gpui-wb-v3-19-agy-fork-{}-{}",
        std::process::id(),
        unix_epoch_ms()
    ));
    let workspace = dir.join("ws-agy");
    std::fs::create_dir_all(&workspace).unwrap();
    let db_path = dir.join("workbench.db");

    let seen_fork_calls = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let advertise_fork_false = Arc::new(AtomicBool::new(false));
    let seen_factory = Arc::clone(&seen_fork_calls);
    let cap_false_factory = Arc::clone(&advertise_fork_false);

    let agy_factory: AgyClientFactory = Arc::new(move |_req: &AgySessionLaunchRequest| {
        let (c2s_read, c2s_write) = std::io::pipe().unwrap();
        let (s2c_read, s2c_write) = std::io::pipe().unwrap();
        let seen = Arc::clone(&seen_factory);
        let cap_false = Arc::clone(&cap_false_factory);

        thread::spawn(move || {
            let mut br = BufReader::new(c2s_read);
            let mut w = s2c_write;
            let mut line = String::new();
            let send = |w: &mut std::io::PipeWriter, val: serde_json::Value| {
                let s = serde_json::to_string(&val).unwrap();
                let _ = w.write_all(s.as_bytes());
                let _ = w.write_all(b"\n");
                let _ = w.flush();
            };
            while br.read_line(&mut line).unwrap_or(0) > 0 {
                let msg: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
                let method = msg["method"].as_str().unwrap_or("");
                let id = msg.get("id").cloned();
                match method {
                    "initialize" => {
                        let fork_cap = if cap_false.load(Ordering::SeqCst) {
                            serde_json::Value::Bool(false)
                        } else {
                            serde_json::json!({})
                        };
                        send(
                            &mut w,
                            serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id.unwrap(),
                                "result": {
                                    "protocolVersion": 1,
                                    "agentInfo": { "name": "agy-mock", "version": "1.6.0" },
                                    "agentCapabilities": {
                                        "loadSession": true,
                                        "sessionCapabilities": { "fork": fork_cap }
                                    }
                                }
                            }),
                        );
                    }
                    "session/new" => send(
                        &mut w,
                        serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id.unwrap(),
                            "result": {
                                "sessionId": "agy-src-sid-10",
                                "models": {
                                    "currentModelId": "gemini-4-neon",
                                    "availableModels": [{ "modelId": "gemini-4-neon", "name": "Gemini 4 Neon" }]
                                },
                                "configOptions": [{
                                    "id": "model",
                                    "name": "Model",
                                    "category": "model",
                                    "type": "select",
                                    "currentValue": "gemini-4-neon",
                                    "options": [{ "value": "gemini-4-neon", "name": "Gemini 4 Neon" }]
                                }]
                            }
                        }),
                    ),
                    "session/prompt" => {
                        send(
                            &mut w,
                            serde_json::json!({
                                "jsonrpc": "2.0",
                                "method": "session/update",
                                "params": {
                                    "sessionId": "agy-src-sid-10",
                                    "update": {
                                        "sessionUpdate": "agent_message_chunk",
                                        "messageId": "agy-acp-msg-42",
                                        "content": { "type": "text", "text": "已排查完成，建议新建分叉验证重构方案" }
                                    }
                                }
                            }),
                        );
                        send(
                            &mut w,
                            serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id.unwrap(),
                                "result": {
                                    "stopReason": "end_turn",
                                    "messageId": "agy-acp-msg-42"
                                }
                            }),
                        );
                    }
                    "session/fork" => {
                        seen.lock().unwrap().push(msg["params"].clone());
                        send(
                            &mut w,
                            serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id.unwrap(),
                                "result": {
                                    "sessionId": "agy-forked-sid-77",
                                    "models": { "currentModelId": "gemini-4-neon", "availableModels": [] }
                                }
                            }),
                        );
                    }
                    _ => {}
                }
                line.clear();
            }
        });

        Ok(AgyClient::from_io(s2c_read, c2s_write))
    });

    let handle = CoreRuntime::spawn_file_with_all_factories(
        db_path.clone(),
        CoreRuntimeConfig::default(),
        None,
        None,
        Some(agy_factory),
    );
    let mut guard = EventSeqGuard::new();

    handle
        .try_send(UiCommand::OpenWorkspace {
            path: workspace.to_string_lossy().into_owned(),
        })
        .unwrap();
    let ws_id = match wait_event(&handle, &mut guard).event {
        CoreEvent::WorkspaceOpened { project, .. } => project.id,
        other => panic!("expected WorkspaceOpened, got {other:?}"),
    };

    // 1. Run one full agy prompt turn so `native_message_id` (`agy-acp-msg-42`) is persisted in SQLite.
    handle
        .try_send(UiCommand::SubmitPrompt {
            request_next_prompts: false,
            workspace_id: ws_id,
            thread_id: None,
            content: "先分析重构方案".into(),
            harness: HarnessKind::Agy,
            model_id: None,
            thinking_level: None,
            origin: SubmitOrigin::default(),
            references: Vec::new(),
        })
        .unwrap();

    let mut source_tid = String::new();
    let mut assistant_item_id = String::new();
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        match wait_event(&handle, &mut guard).event {
            CoreEvent::PromptSubmitted { thread, .. } => {
                source_tid = thread.id;
            }
            CoreEvent::TranscriptItemUpserted { item, .. } => {
                if matches!(
                    item.item,
                    TranscriptItem::AssistantMessage {
                        is_streaming: false,
                        ..
                    }
                ) {
                    assistant_item_id = item.item.id().to_string();
                }
            }
            CoreEvent::ThreadStateUpdated {
                state: ThreadRunState::Completed,
                ..
            } if !assistant_item_id.is_empty() => break,
            CoreEvent::Error { operation, message } => {
                panic!("unexpected error during agy prompt turn: {operation}: {message}");
            }
            _ => {}
        }
    }
    assert!(!source_tid.is_empty());
    assert!(!assistant_item_id.is_empty());

    // 2. Native agy `session/fork` sends persisted `messageId == "agy-acp-msg-42"`.
    handle
        .try_send(UiCommand::ForkThread {
            source_thread_id: source_tid.clone(),
            fork_from_item_seq: None,
            fork_from_item_id: Some(assistant_item_id.clone()),
            remote_host_id: None,
        })
        .unwrap();
    loop {
        match wait_event(&handle, &mut guard).event {
            CoreEvent::ThreadForked {
                thread,
                fork_info,
                excerpt_draft_text,
                ..
            } => {
                assert_eq!(fork_info.fork_mode, ForkMode::Native);
                assert_eq!(thread.native_session_id.as_deref(), Some("agy-forked-sid-77"));
                assert!(thread.parent_thread_id.is_none());
                assert!(excerpt_draft_text.is_none());
                break;
            }
            CoreEvent::Error { operation, message } => {
                panic!("unexpected error in {operation}: {message}");
            }
            _ => continue,
        }
    }

    let fork_calls = seen_fork_calls.lock().unwrap().clone();
    assert_eq!(fork_calls.len(), 1);
    assert_eq!(fork_calls[0]["sessionId"], "agy-src-sid-10");
    assert_eq!(fork_calls[0]["messageId"], "agy-acp-msg-42");

    // 3. When agy advertises `fork: false`, gracefully degrade to `ExcerptFallback`.
    advertise_fork_false.store(true, Ordering::SeqCst);
    handle
        .try_send(UiCommand::ForkThread {
            source_thread_id: source_tid.clone(),
            fork_from_item_seq: None,
            fork_from_item_id: None,
            remote_host_id: None,
        })
        .unwrap();
    loop {
        match wait_event(&handle, &mut guard).event {
            CoreEvent::ThreadForked {
                thread,
                fork_info,
                excerpt_draft_text,
                ..
            } => {
                assert_eq!(fork_info.fork_mode, ForkMode::ExcerptFallback);
                assert!(thread.native_session_id.is_none());
                let draft = excerpt_draft_text.expect("degraded draft");
                assert!(draft.contains("摘录新建"));
                assert!(draft.contains("建议新建分叉验证重构方案"));
                assert!(draft.contains(FORK_DISK_DISCLAIMER));
                break;
            }
            _ => continue,
        }
    }

    handle.shutdown();

    let db = WorkbenchDb::open(&db_path).unwrap();
    assert_eq!(
        db.get_transcript_item_native_message_id(&source_tid, None)
            .unwrap()
            .as_deref(),
        Some("agy-acp-msg-42")
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn v3_19_remote_thread_fork_is_explicitly_rejected_without_local_spoofing() {
    let dir = std::env::temp_dir().join(format!(
        "gpui-wb-v3-19-remote-reject-{}-{}",
        std::process::id(),
        unix_epoch_ms()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("workbench.db");

    let handle = CoreRuntime::spawn_file_with_all_factories(
        db_path.clone(),
        CoreRuntimeConfig::default(),
        None,
        None,
        None,
    );
    let mut guard = EventSeqGuard::new();

    handle
        .try_send(UiCommand::ForkThread {
            source_thread_id: "remote-thr-99".into(),
            fork_from_item_seq: None,
            fork_from_item_id: None,
            remote_host_id: Some("peer-host-alpha".into()),
        })
        .unwrap();

    match wait_event(&handle, &mut guard).event {
        CoreEvent::Error { operation, message } => {
            assert_eq!(operation, "ForkThread");
            assert_eq!(message, REMOTE_FORK_UNSUPPORTED_MESSAGE);
        }
        other => panic!("expected CoreEvent::Error rejecting remote fork, got {other:?}"),
    }

    handle.shutdown();

    let db = WorkbenchDb::open(&db_path).unwrap();
    assert!(db.list_thread_forks().unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn r_049_agy_worktree_thread_inherits_worktree_cwd_and_normal_thread_uses_project_path() {
    use std::io::{BufRead, BufReader, Write};

    let dir = std::env::temp_dir().join(format!(
        "gpui-wb-r049-agy-wt-cwd-{}-{}",
        std::process::id(),
        unix_epoch_ms()
    ));
    let project_dir = dir.join("main-repo");
    let worktree_dir = dir.join("wt-feature-x");
    std::fs::create_dir_all(&project_dir).unwrap();
    std::fs::create_dir_all(&worktree_dir).unwrap();
    let db_path = dir.join("workbench.db");

    let observed_cwds = Arc::new(Mutex::new(Vec::<(String, Option<PathBuf>)>::new()));
    let observed_session_new_cwds = Arc::new(Mutex::new(Vec::<String>::new()));
    let cwds_factory = Arc::clone(&observed_cwds);
    let rpc_cwds_factory = Arc::clone(&observed_session_new_cwds);

    let agy_factory: AgyClientFactory = Arc::new(move |req: &AgySessionLaunchRequest| {
        cwds_factory
            .lock()
            .unwrap()
            .push((req.local_thread_id.clone(), req.cwd.clone()));
        let (c2s_read, c2s_write) = std::io::pipe().unwrap();
        let (s2c_read, s2c_write) = std::io::pipe().unwrap();
        let rpc_cwds = Arc::clone(&rpc_cwds_factory);

        thread::spawn(move || {
            let mut br = BufReader::new(c2s_read);
            let mut w = s2c_write;
            let mut line = String::new();
            let send = |w: &mut std::io::PipeWriter, val: serde_json::Value| {
                let s = serde_json::to_string(&val).unwrap();
                let _ = w.write_all(s.as_bytes());
                let _ = w.write_all(b"\n");
                let _ = w.flush();
            };
            while br.read_line(&mut line).unwrap_or(0) > 0 {
                let msg: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
                let method = msg["method"].as_str().unwrap_or("");
                let id = msg.get("id").cloned();
                match method {
                    "initialize" => send(
                        &mut w,
                        serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id.unwrap(),
                            "result": {
                                "protocolVersion": 1,
                                "agentInfo": { "name": "agy-mock", "version": "1.6.0" },
                                "agentCapabilities": { "loadSession": true }
                            }
                        }),
                    ),
                    "session/new" => {
                        if let Some(c) = msg["params"]["cwd"].as_str() {
                            rpc_cwds.lock().unwrap().push(c.to_string());
                        }
                        send(
                            &mut w,
                            serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id.unwrap(),
                                "result": {
                                    "sessionId": format!("agy-sid-{}", rpc_cwds.lock().unwrap().len()),
                                    "models": {
                                        "currentModelId": "gemini-4-neon",
                                        "availableModels": [{ "modelId": "gemini-4-neon", "name": "Gemini 4 Neon" }]
                                    },
                                    "configOptions": [{
                                        "id": "model",
                                        "name": "Model",
                                        "category": "model",
                                        "type": "select",
                                        "currentValue": "gemini-4-neon",
                                        "options": [{ "value": "gemini-4-neon", "name": "Gemini 4 Neon" }]
                                    }]
                                }
                            }),
                        );
                    }
                    "session/prompt" => {
                        send(
                            &mut w,
                            serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id.unwrap(),
                                "result": { "stopReason": "end_turn" }
                            }),
                        );
                    }
                    _ => {}
                }
                line.clear();
            }
        });

        Ok(AgyClient::from_io(s2c_read, c2s_write))
    });

    let ws_id: String;
    let wt_tid: String;
    let normal_tid: String;
    {
        let mut db = WorkbenchDb::open(&db_path).unwrap();
        let t0 = unix_epoch_ms();
        let ws = db
            .open_or_create_project(&project_dir.to_string_lossy(), t0)
            .unwrap();
        ws_id = ws.id.clone();

        let t_wt = db
            .create_thread(&ws.id, "agy worktree 子会话", HarnessKind::Agy, None, None, None, t0 + 1)
            .unwrap();
        db.set_thread_worktree(
            &t_wt.id,
            &worktree_dir.to_string_lossy(),
            "feat/r049",
            Some("main"),
            t0 + 2,
        )
        .unwrap();
        wt_tid = t_wt.id;

        let t_norm = db
            .create_thread(&ws.id, "agy 普通会话", HarnessKind::Agy, None, None, None, t0 + 3)
            .unwrap();
        normal_tid = t_norm.id;
    }

    let handle = CoreRuntime::spawn_file_with_all_factories(
        db_path.clone(),
        CoreRuntimeConfig::default(),
        None,
        None,
        Some(agy_factory),
    );
    let mut guard = EventSeqGuard::new();

    for (tid, prompt) in [(wt_tid.clone(), "run in worktree"), (normal_tid.clone(), "run in main")] {
        handle
            .try_send(UiCommand::SubmitPrompt {
                request_next_prompts: false,
                workspace_id: ws_id.clone(),
                thread_id: Some(tid.clone()),
                content: prompt.into(),
                harness: HarnessKind::Agy,
                model_id: None,
                thinking_level: None,
                origin: SubmitOrigin::default(),
                references: Vec::new(),
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            match wait_event(&handle, &mut guard).event {
                CoreEvent::ThreadStateUpdated {
                    thread_id,
                    state: ThreadRunState::Completed,
                    ..
                } if thread_id == tid => break,
                CoreEvent::Error { operation, message } => {
                    panic!("unexpected error during r049 agy prompt: {operation}: {message}");
                }
                _ => {}
            }
        }
    }

    handle.shutdown();

    let seen = observed_cwds.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].0, wt_tid);
    assert_eq!(seen[0].1.as_deref(), Some(worktree_dir.as_path()));
    assert_eq!(seen[1].0, normal_tid);
    assert_eq!(seen[1].1.as_deref(), Some(project_dir.as_path()));

    let rpc_cwds = observed_session_new_cwds.lock().unwrap().clone();
    assert_eq!(rpc_cwds[0], worktree_dir.to_string_lossy());
    assert_eq!(rpc_cwds[1], project_dir.to_string_lossy());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wo_153_codex_fork_from_here_truncates_via_last_turn_id_revert_rollback_and_mid_turn_fallback() {
    use std::io::{BufRead, BufReader, Write};
    use std::sync::atomic::AtomicUsize;

    let dir = std::env::temp_dir().join(format!(
        "gpui-wb-wo153-codex-trunc-{}-{}",
        std::process::id(),
        unix_epoch_ms()
    ));
    let workspace = dir.join("ws-codex");
    std::fs::create_dir_all(&workspace).unwrap();
    let db_path = dir.join("workbench.db");

    // 0: native lastTurnId supported
    // 1: lastTurnId rejected (-32602), fallback to full fork + thread/revert(beforeTurnId)
    // 2: lastTurnId silently ignored + thread/revert -32601, fallback to thread/rollback(numTurns)
    // 3: lastTurnId ignored + thread/revert -32601 + thread/rollback -32601 -> archive & ExcerptFallback
    let server_mode = Arc::new(AtomicUsize::new(0));
    let server_mode_factory = Arc::clone(&server_mode);
    let recorded_calls = Arc::new(Mutex::new(Vec::<(String, serde_json::Value)>::new()));
    let recorded_calls_factory = Arc::clone(&recorded_calls);
    let thread_turns_store: Arc<Mutex<HashMap<String, Vec<serde_json::Value>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let thread_turns_factory = Arc::clone(&thread_turns_store);

    let make_source_turns = || {
        vec![
            serde_json::json!({
                "id": "turn-1",
                "status": "completed",
                "items": [
                    { "id": "u-1", "type": "userMessage", "content": [{ "type": "text", "text": "第一轮：排查登录" }] },
                    { "id": "cmd-1", "type": "commandExecution", "command": "rg auth", "status": "completed", "aggregatedOutput": "auth.rs:10" },
                    { "id": "a-1", "type": "agentMessage", "text": "第一轮结论：auth.rs 缺少过期校验" }
                ]
            }),
            serde_json::json!({
                "id": "turn-2",
                "status": "completed",
                "items": [
                    { "id": "u-2", "type": "userMessage", "content": [{ "type": "text", "text": "第二轮：绝不能泄漏的后续提问" }] },
                    { "id": "cmd-2", "type": "commandExecution", "command": "rm -rf cache", "status": "completed", "aggregatedOutput": "done" },
                    { "id": "a-2", "type": "agentMessage", "text": "第二轮：绝不能泄漏的后续回复" }
                ]
            }),
            serde_json::json!({
                "id": "turn-3",
                "status": "completed",
                "items": [
                    { "id": "u-3", "type": "userMessage", "content": [{ "type": "text", "text": "第三轮：末尾提问" }] },
                    { "id": "a-3", "type": "agentMessage", "text": "第三轮：末尾回复" }
                ]
            }),
        ]
    };
    thread_turns_store
        .lock()
        .unwrap()
        .insert("codex-src-3turns".to_string(), make_source_turns());

    let codex_factory: CodexClientFactory = Arc::new(move || {
        let (c2s_read, c2s_write) = std::io::pipe().unwrap();
        let (s2c_read, s2c_write) = std::io::pipe().unwrap();
        let mode_ref = Arc::clone(&server_mode_factory);
        let calls_ref = Arc::clone(&recorded_calls_factory);
        let store_ref = Arc::clone(&thread_turns_factory);

        thread::spawn(move || {
            let mut br = BufReader::new(c2s_read);
            let mut w = s2c_write;
            let mut line = String::new();
            let mut fork_counter = 0usize;
            let send = |w: &mut std::io::PipeWriter, val: serde_json::Value| {
                let s = serde_json::to_string(&val).unwrap();
                let _ = w.write_all(s.as_bytes());
                let _ = w.write_all(b"\n");
                let _ = w.flush();
            };
            while br.read_line(&mut line).unwrap_or(0) > 0 {
                let msg: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
                let method = msg["method"].as_str().unwrap_or("").to_string();
                let id = msg.get("id").cloned();
                let params = msg["params"].clone();
                if method != "initialize" && method != "initialized" && method != "model/list" {
                    calls_ref
                        .lock()
                        .unwrap()
                        .push((method.clone(), params.clone()));
                }
                match method.as_str() {
                    "initialize" => send(
                        &mut w,
                        serde_json::json!({
                            "id": id.unwrap(),
                            "result": {
                                "userAgent": "mock-codex/0.177.4",
                                "codexHome": "C:\\codex",
                                "platformFamily": "windows",
                                "platformOs": "windows"
                            }
                        }),
                    ),
                    "initialized" => {}
                    "model/list" => send(
                        &mut w,
                        serde_json::json!({
                            "id": id.unwrap(),
                            "result": {
                                "data": [{
                                    "id": "gpt-6-luna",
                                    "model": "gpt-6-luna",
                                    "displayName": "GPT-6-Luna",
                                    "isDefault": true,
                                    "supportedReasoningEfforts": [{ "reasoningEffort": "high" }]
                                }]
                            }
                        }),
                    ),
                    "thread/read" => {
                        let tid = params["threadId"].as_str().unwrap_or("");
                        let turns = store_ref
                            .lock()
                            .unwrap()
                            .get(tid)
                            .cloned()
                            .unwrap_or_default();
                        send(
                            &mut w,
                            serde_json::json!({
                                "id": id.unwrap(),
                                "result": {
                                    "thread": {
                                        "id": tid,
                                        "turns": turns
                                    }
                                }
                            }),
                        );
                    }
                    "thread/fork" => {
                        let mode = mode_ref.load(Ordering::SeqCst);
                        let src_tid = params["threadId"].as_str().unwrap_or("");
                        let last_turn = params.get("lastTurnId").and_then(|v| v.as_str());
                        if mode == 1 && last_turn.is_some() {
                            send(
                                &mut w,
                                serde_json::json!({
                                    "id": id.unwrap(),
                                    "error": {
                                        "code": -32602,
                                        "message": "Invalid params: unknown field `lastTurnId`"
                                    }
                                }),
                            );
                        } else {
                            fork_counter += 1;
                            let new_tid = format!("codex-forked-m{mode}-{fork_counter}");
                            let src_turns = store_ref
                                .lock()
                                .unwrap()
                                .get(src_tid)
                                .cloned()
                                .unwrap_or_default();
                            let forked_turns = if mode == 0
                                && let Some(lt) = last_turn
                                && let Some(pos) = src_turns
                                    .iter()
                                    .position(|t| t["id"].as_str() == Some(lt))
                            {
                                src_turns[..=pos].to_vec()
                            } else {
                                src_turns
                            };
                            store_ref
                                .lock()
                                .unwrap()
                                .insert(new_tid.clone(), forked_turns.clone());
                            send(
                                &mut w,
                                serde_json::json!({
                                    "id": id.unwrap(),
                                    "result": {
                                        "thread": {
                                            "id": new_tid,
                                            "turns": forked_turns
                                        },
                                        "model": "gpt-6-luna",
                                        "cwd": "D:\\ws-codex"
                                    }
                                }),
                            );
                        }
                    }
                    "thread/revert" => {
                        let mode = mode_ref.load(Ordering::SeqCst);
                        if mode >= 2 {
                            send(
                                &mut w,
                                serde_json::json!({
                                    "id": id.unwrap(),
                                    "error": { "code": -32601, "message": "Method not found: thread/revert" }
                                }),
                            );
                        } else {
                            let tid = params["threadId"].as_str().unwrap_or("");
                            let before_tid = params["beforeTurnId"].as_str().unwrap_or("");
                            let mut guard = store_ref.lock().unwrap();
                            let entry = guard.entry(tid.to_string()).or_default();
                            if let Some(pos) =
                                entry.iter().position(|t| t["id"].as_str() == Some(before_tid))
                            {
                                entry.truncate(pos);
                            }
                            let kept = entry.clone();
                            send(
                                &mut w,
                                serde_json::json!({
                                    "id": id.unwrap(),
                                    "result": {
                                        "thread": {
                                            "id": tid,
                                            "turns": kept
                                        }
                                    }
                                }),
                            );
                        }
                    }
                    "thread/rollback" => {
                        let mode = mode_ref.load(Ordering::SeqCst);
                        if mode >= 3 {
                            send(
                                &mut w,
                                serde_json::json!({
                                    "id": id.unwrap(),
                                    "error": { "code": -32601, "message": "Method not found: thread/rollback" }
                                }),
                            );
                        } else {
                            let tid = params["threadId"].as_str().unwrap_or("");
                            let num_turns = params["numTurns"].as_u64().unwrap_or(0) as usize;
                            let mut guard = store_ref.lock().unwrap();
                            let entry = guard.entry(tid.to_string()).or_default();
                            let new_len = entry.len().saturating_sub(num_turns);
                            entry.truncate(new_len);
                            let kept = entry.clone();
                            send(
                                &mut w,
                                serde_json::json!({
                                    "id": id.unwrap(),
                                    "result": {
                                        "thread": {
                                            "id": tid,
                                            "turns": kept
                                        }
                                    }
                                }),
                            );
                        }
                    }
                    "thread/archive" => send(
                        &mut w,
                        serde_json::json!({
                            "id": id.unwrap(),
                            "result": {}
                        }),
                    ),
                    _ => {}
                }
                line.clear();
            }
        });

        Ok(CodexClient::from_io(s2c_read, c2s_write, None))
    });

    let source_tid: String;
    {
        let mut db = WorkbenchDb::open(&db_path).unwrap();
        let t0 = unix_epoch_ms();
        let ws = db
            .open_or_create_project(&workspace.to_string_lossy(), t0)
            .unwrap();
        let src = db
            .create_thread(
                &ws.id,
                "Codex 多轮源会话",
                HarnessKind::Codex,
                Some("gpt-6-luna"),
                Some(ThinkingLevel::High),
                Some("codex-src-3turns"),
                t0,
            )
            .unwrap();
        // Turn 1 (seq 1..=3)
        db.append_transcript_item(
            &src.id,
            &TranscriptItem::user("u-1", "第一轮：排查登录", "刚刚"),
            t0 + 1,
        )
        .unwrap();
        db.append_transcript_item(
            &src.id,
            &TranscriptItem::tool_call(ToolCallRecord {
                id: "cmd-1".into(),
                category: ToolCategory::Agent,
                tool_name: "commandExecution".into(),
                summary: "rg auth".into(),
                status: ToolStatus::Succeeded,
                line_count: Some(1),
                duration_ms: Some(12),
                payload: ToolPayload::Text {
                    detail: "auth.rs:10".into(),
                },
                expanded: false,
            }),
            t0 + 2,
        )
        .unwrap();
        db.append_transcript_item(
            &src.id,
            &TranscriptItem::assistant(
                "a-1",
                "第一轮结论：auth.rs 缺少过期校验",
                "刚刚",
                false,
            ),
            t0 + 3,
        )
        .unwrap();
        // Turn 2 (seq 4..=6)
        db.append_transcript_item(
            &src.id,
            &TranscriptItem::user("u-2", "第二轮：绝不能泄漏的后续提问", "刚刚"),
            t0 + 4,
        )
        .unwrap();
        db.append_transcript_item(
            &src.id,
            &TranscriptItem::tool_call(ToolCallRecord {
                id: "cmd-2".into(),
                category: ToolCategory::Agent,
                tool_name: "commandExecution".into(),
                summary: "rm -rf cache".into(),
                status: ToolStatus::Succeeded,
                line_count: Some(1),
                duration_ms: Some(10),
                payload: ToolPayload::Text {
                    detail: "done".into(),
                },
                expanded: false,
            }),
            t0 + 5,
        )
        .unwrap();
        db.append_transcript_item(
            &src.id,
            &TranscriptItem::assistant("a-2", "第二轮：绝不能泄漏的后续回复", "刚刚", false),
            t0 + 6,
        )
        .unwrap();
        // Turn 3 (seq 7..=8)
        db.append_transcript_item(
            &src.id,
            &TranscriptItem::user("u-3", "第三轮：末尾提问", "刚刚"),
            t0 + 7,
        )
        .unwrap();
        db.append_transcript_item(
            &src.id,
            &TranscriptItem::assistant("a-3", "第三轮：末尾回复", "刚刚", false),
            t0 + 8,
        )
        .unwrap();
        source_tid = src.id;
    }

    let handle = CoreRuntime::spawn_file_with_all_factories(
        db_path.clone(),
        CoreRuntimeConfig::default(),
        Some(codex_factory),
        None,
        None,
    );
    let mut guard = EventSeqGuard::new();

    // 1. Primary path: `thread/fork` honors `lastTurnId = "turn-1"` and strictly drops turn-2 & turn-3.
    server_mode.store(0, Ordering::SeqCst);
    handle
        .try_send(UiCommand::ForkThread {
            source_thread_id: source_tid.clone(),
            fork_from_item_seq: None,
            fork_from_item_id: Some("a-1".into()),
            remote_host_id: None,
        })
        .unwrap();
    let forked_m0 = loop {
        match wait_event(&handle, &mut guard).event {
            CoreEvent::ThreadForked {
                thread,
                fork_info,
                excerpt_draft_text,
                ..
            } => {
                assert_eq!(fork_info.fork_mode, ForkMode::Native);
                assert_eq!(fork_info.forked_from_item_seq, Some(3));
                assert!(excerpt_draft_text.is_none());
                break thread.native_session_id.expect("native sid");
            }
            CoreEvent::Error { operation, message } => panic!("{operation}: {message}"),
            _ => continue,
        }
    };
    {
        let turns = thread_turns_store.lock().unwrap().get(&forked_m0).cloned().unwrap();
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0]["id"], "turn-1");
        let calls = recorded_calls.lock().unwrap();
        assert!(calls.iter().any(|(m, p)| m == "thread/fork" && p["lastTurnId"] == "turn-1"));
    }

    // 2. Fallback path A: server rejects `lastTurnId` (-32602), client retries full fork + `thread/revert(beforeTurnId="turn-2")`.
    recorded_calls.lock().unwrap().clear();
    server_mode.store(1, Ordering::SeqCst);
    handle
        .try_send(UiCommand::ForkThread {
            source_thread_id: source_tid.clone(),
            fork_from_item_seq: Some(3),
            fork_from_item_id: None,
            remote_host_id: None,
        })
        .unwrap();
    let forked_m1 = loop {
        match wait_event(&handle, &mut guard).event {
            CoreEvent::ThreadForked {
                thread, fork_info, ..
            } => {
                assert_eq!(fork_info.fork_mode, ForkMode::Native);
                break thread.native_session_id.expect("native sid");
            }
            CoreEvent::Error { operation, message } => panic!("{operation}: {message}"),
            _ => continue,
        }
    };
    {
        let turns = thread_turns_store.lock().unwrap().get(&forked_m1).cloned().unwrap();
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0]["id"], "turn-1");
        let calls = recorded_calls.lock().unwrap();
        assert!(calls.iter().any(|(m, p)| m == "thread/revert" && p["beforeTurnId"] == "turn-2"));
    }

    // 3. Fallback path B: server ignores `lastTurnId` and rejects `thread/revert` (-32601), client uses `thread/rollback(numTurns=2)`.
    recorded_calls.lock().unwrap().clear();
    server_mode.store(2, Ordering::SeqCst);
    handle
        .try_send(UiCommand::ForkThread {
            source_thread_id: source_tid.clone(),
            fork_from_item_seq: Some(3),
            fork_from_item_id: None,
            remote_host_id: None,
        })
        .unwrap();
    let forked_m2 = loop {
        match wait_event(&handle, &mut guard).event {
            CoreEvent::ThreadForked {
                thread, fork_info, ..
            } => {
                assert_eq!(fork_info.fork_mode, ForkMode::Native);
                break thread.native_session_id.expect("native sid");
            }
            CoreEvent::Error { operation, message } => panic!("{operation}: {message}"),
            _ => continue,
        }
    };
    {
        let turns = thread_turns_store.lock().unwrap().get(&forked_m2).cloned().unwrap();
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0]["id"], "turn-1");
        let calls = recorded_calls.lock().unwrap();
        assert!(calls.iter().any(|(m, p)| m == "thread/rollback" && p["numTurns"] == 2));
    }

    // 4. Fail-closed path: server ignores `lastTurnId` and lacks both `thread/revert` & `thread/rollback`
    // -> archives leaked forked thread and degrades to `ExcerptFallback` strictly capped at seq 3.
    recorded_calls.lock().unwrap().clear();
    server_mode.store(3, Ordering::SeqCst);
    handle
        .try_send(UiCommand::ForkThread {
            source_thread_id: source_tid.clone(),
            fork_from_item_seq: Some(3),
            fork_from_item_id: None,
            remote_host_id: None,
        })
        .unwrap();
    loop {
        match wait_event(&handle, &mut guard).event {
            CoreEvent::ThreadForked {
                thread,
                fork_info,
                excerpt_draft_text,
                ..
            } => {
                assert_eq!(fork_info.fork_mode, ForkMode::ExcerptFallback);
                assert!(thread.native_session_id.is_none());
                let draft = excerpt_draft_text.expect("excerpt draft");
                assert!(draft.contains("第一轮结论：auth.rs 缺少过期校验"));
                assert!(!draft.contains("第二轮：绝不能泄漏"));
                assert!(!draft.contains("第三轮：末尾"));
                break;
            }
            CoreEvent::Error { operation, message } => panic!("{operation}: {message}"),
            _ => continue,
        }
    }
    assert!(
        recorded_calls
            .lock()
            .unwrap()
            .iter()
            .any(|(m, _)| m == "thread/archive"),
        "leaked untruncated codex fork must be archived when degrading to ExcerptFallback"
    );

    // 5. Mid-turn cutoff (`u-1` at seq 1, before `cmd-1`/`a-1` in Turn 1): refuses turn-level fork
    // without issuing `thread/fork`, degrading cleanly to `ExcerptFallback` with zero Turn 1 reply leak.
    recorded_calls.lock().unwrap().clear();
    server_mode.store(0, Ordering::SeqCst);
    handle
        .try_send(UiCommand::ForkThread {
            source_thread_id: source_tid.clone(),
            fork_from_item_seq: None,
            fork_from_item_id: Some("u-1".into()),
            remote_host_id: None,
        })
        .unwrap();
    loop {
        match wait_event(&handle, &mut guard).event {
            CoreEvent::ThreadForked {
                thread,
                fork_info,
                excerpt_draft_text,
                ..
            } => {
                assert_eq!(fork_info.fork_mode, ForkMode::ExcerptFallback);
                assert!(thread.native_session_id.is_none());
                assert_eq!(fork_info.forked_from_item_seq, Some(1));
                let draft = excerpt_draft_text.expect("mid-turn excerpt draft");
                assert!(draft.contains("第一轮：排查登录"));
                assert!(!draft.contains("第一轮结论：auth.rs 缺少过期校验"));
                assert!(!draft.contains("第二轮：绝不能泄漏"));
                break;
            }
            CoreEvent::Error { operation, message } => panic!("{operation}: {message}"),
            _ => continue,
        }
    }
    assert!(
        !recorded_calls
            .lock()
            .unwrap()
            .iter()
            .any(|(m, _)| m == "thread/fork"),
        "mid-turn Codex cutoff must not issue turn-level thread/fork that would leak intra-turn items"
    );

    // Source thread's native turns were never mutated.
    assert_eq!(
        thread_turns_store
            .lock()
            .unwrap()
            .get("codex-src-3turns")
            .unwrap()
            .len(),
        3
    );

    handle.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wo_153_pi_fork_from_here_truncates_via_rpc_fork_and_jsonl_v3_rebuild_without_leaking_later_messages()
{
    use std::io::{BufRead, BufReader, Write};
    use std::path::Path;
    use std::sync::atomic::AtomicUsize;

    let dir = std::env::temp_dir().join(format!(
        "gpui-wb-wo153-pi-trunc-{}-{}",
        std::process::id(),
        unix_epoch_ms()
    ));
    let workspace = dir.join("ws-pi");
    std::fs::create_dir_all(&workspace).unwrap();
    let ws_str = workspace.to_string_lossy().to_string();
    let db_path = dir.join("workbench.db");

    let source_jsonl = dir.join("pi-multi-turn-src.jsonl");
    let source_lines = [
        serde_json::json!({
            "type": "session",
            "version": 3,
            "id": "pi-src-wo153",
            "timestamp": "2026-12-25T00:00:00.000Z",
            "cwd": ws_str,
        }),
        serde_json::json!({
            "type": "model_change",
            "id": "mc-0",
            "parentId": null,
            "timestamp": "2026-12-25T00:00:00.500Z",
            "provider": "anthropic",
            "modelId": "claude-sonnet-4"
        }),
        serde_json::json!({
            "type": "message",
            "id": "e-u1",
            "parentId": "mc-0",
            "timestamp": "2026-12-25T00:00:01.000Z",
            "message": { "role": "user", "content": "第一轮：分析索引" }
        }),
        // Abandoned sibling branch off e-u1 (must never appear on forked active branch)
        serde_json::json!({
            "type": "message",
            "id": "e-abandoned",
            "parentId": "e-u1",
            "timestamp": "2026-12-25T00:00:01.500Z",
            "message": { "role": "assistant", "content": [{ "type": "text", "text": "废弃分支绝不能泄漏" }] }
        }),
        serde_json::json!({
            "type": "message",
            "id": "e-a1a",
            "parentId": "e-u1",
            "timestamp": "2026-12-25T00:00:02.000Z",
            "message": {
                "role": "assistant",
                "content": [
                    { "type": "text", "text": "第一轮中间进度：开始查索引" },
                    { "type": "toolCall", "id": "tc-1", "name": "read", "arguments": { "path": "index.sql" } }
                ]
            }
        }),
        serde_json::json!({
            "type": "message",
            "id": "e-tr1",
            "parentId": "e-a1a",
            "timestamp": "2026-12-25T00:00:03.000Z",
            "message": {
                "role": "toolResult",
                "toolCallId": "tc-1",
                "toolName": "read",
                "content": [{ "type": "text", "text": "CREATE INDEX idx_a" }],
                "isError": false
            }
        }),
        serde_json::json!({
            "type": "message",
            "id": "e-a1b",
            "parentId": "e-tr1",
            "timestamp": "2026-12-25T00:00:04.000Z",
            "message": {
                "role": "assistant",
                "content": [{ "type": "text", "text": "第一轮最终回答：建议加复合索引" }]
            }
        }),
        serde_json::json!({
            "type": "message",
            "id": "e-u2",
            "parentId": "e-a1b",
            "timestamp": "2026-12-25T00:00:05.000Z",
            "message": { "role": "user", "content": "第二轮：绝不能泄漏的后续问题" }
        }),
        serde_json::json!({
            "type": "message",
            "id": "e-a2",
            "parentId": "e-u2",
            "timestamp": "2026-12-25T00:00:06.000Z",
            "message": {
                "role": "assistant",
                "content": [{ "type": "text", "text": "第二轮：绝不能泄漏的后续回答" }]
            }
        }),
    ];
    let source_jsonl_content = source_lines
        .iter()
        .map(|v| serde_json::to_string(v).unwrap())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    std::fs::write(&source_jsonl, &source_jsonl_content).unwrap();

    // 0: Pi RPC `fork(entryId="e-u2")` succeeds and writes truncated JSONL
    // 1: Pi RPC rejects `fork` with `Unknown command: fork` -> local JSONL v3 rebuild
    // 2: Pi RPC `fork` leaks full untruncated JSONL -> verification catches leak, deletes it, rebuilds locally
    let pi_mode = Arc::new(AtomicUsize::new(0));
    let pi_mode_factory = Arc::clone(&pi_mode);
    let seen_rpc_cmds = Arc::new(Mutex::new(Vec::<(String, Option<String>)>::new()));
    let seen_rpc_factory = Arc::clone(&seen_rpc_cmds);
    let rpc_forked_file = dir.join("pi-rpc-forked-good.jsonl");
    let rpc_leaked_file = dir.join("pi-rpc-forked-leaked.jsonl");
    let good_file_factory = rpc_forked_file.clone();
    let leaked_file_factory = rpc_leaked_file.clone();
    let ws_for_factory = ws_str.clone();
    let source_content_for_factory = source_jsonl_content.clone();

    let pi_factory: PiClientFactory = Arc::new(move |_req: &PiSessionLaunchRequest| {
        let (c2s_read, c2s_write) = std::io::pipe().unwrap();
        let (s2c_read, s2c_write) = std::io::pipe().unwrap();
        let mode_ref = Arc::clone(&pi_mode_factory);
        let cmds_ref = Arc::clone(&seen_rpc_factory);
        let good_path = good_file_factory.clone();
        let leaked_path = leaked_file_factory.clone();
        let ws_val = ws_for_factory.clone();
        let full_src_content = source_content_for_factory.clone();

        thread::spawn(move || {
            let mut br = BufReader::new(c2s_read);
            let mut w = s2c_write;
            let mut line = String::new();
            let mut state_sid = String::new();
            let mut state_file = String::new();
            let send = |w: &mut std::io::PipeWriter, val: serde_json::Value| {
                let s = serde_json::to_string(&val).unwrap();
                let _ = w.write_all(s.as_bytes());
                let _ = w.write_all(b"\n");
                let _ = w.flush();
            };
            while br.read_line(&mut line).unwrap_or(0) > 0 {
                let msg: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
                let id = msg["id"].as_str().unwrap_or("").to_string();
                let cmd = msg["type"].as_str().unwrap_or("").to_string();
                let entry_id = msg.get("entryId").and_then(|v| v.as_str()).map(str::to_string);
                cmds_ref.lock().unwrap().push((cmd.clone(), entry_id));
                match cmd.as_str() {
                    "fork" => {
                        let mode = mode_ref.load(Ordering::SeqCst);
                        if mode == 1 {
                            send(
                                &mut w,
                                serde_json::json!({
                                    "id": id,
                                    "type": "response",
                                    "command": "fork",
                                    "success": false,
                                    "error": "Unknown command: fork"
                                }),
                            );
                        } else if mode == 2 {
                            // Deliberately write an UNTRUNCATED copy (still containing e-u2 & e-a2)
                            state_sid = "pi-leaked-rpc-sid".to_string();
                            state_file = leaked_path.to_string_lossy().to_string();
                            let replaced = full_src_content.replace("pi-src-wo153", &state_sid);
                            let _ = std::fs::write(&leaked_path, replaced);
                            send(
                                &mut w,
                                serde_json::json!({
                                    "id": id,
                                    "type": "response",
                                    "command": "fork",
                                    "success": true,
                                    "data": { "text": "第二轮：绝不能泄漏的后续问题", "cancelled": false }
                                }),
                            );
                        } else {
                            // Properly truncated JSONL v3 up to e-a1b (parent of e-u2)
                            state_sid = "pi-rpc-fork-sid-1".to_string();
                            state_file = good_path.to_string_lossy().to_string();
                            let kept_lines = [
                                serde_json::json!({
                                    "type": "session",
                                    "version": 3,
                                    "id": state_sid,
                                    "timestamp": "2026-12-25T00:05:00.000Z",
                                    "cwd": ws_val
                                }),
                                serde_json::json!({
                                    "type": "model_change",
                                    "id": "mc-0",
                                    "parentId": null,
                                    "timestamp": "2026-12-25T00:00:00.500Z",
                                    "provider": "anthropic",
                                    "modelId": "claude-sonnet-4"
                                }),
                                serde_json::json!({
                                    "type": "message",
                                    "id": "e-u1",
                                    "parentId": "mc-0",
                                    "timestamp": "2026-12-25T00:00:01.000Z",
                                    "message": { "role": "user", "content": "第一轮：分析索引" }
                                }),
                                serde_json::json!({
                                    "type": "message",
                                    "id": "e-a1a",
                                    "parentId": "e-u1",
                                    "timestamp": "2026-12-25T00:00:02.000Z",
                                    "message": {
                                        "role": "assistant",
                                        "content": [
                                            { "type": "text", "text": "第一轮中间进度：开始查索引" },
                                            { "type": "toolCall", "id": "tc-1", "name": "read", "arguments": {} }
                                        ]
                                    }
                                }),
                                serde_json::json!({
                                    "type": "message",
                                    "id": "e-tr1",
                                    "parentId": "e-a1a",
                                    "timestamp": "2026-12-25T00:00:03.000Z",
                                    "message": {
                                        "role": "toolResult",
                                        "toolCallId": "tc-1",
                                        "toolName": "read",
                                        "content": [{ "type": "text", "text": "CREATE INDEX idx_a" }],
                                        "isError": false
                                    }
                                }),
                                serde_json::json!({
                                    "type": "message",
                                    "id": "e-a1b",
                                    "parentId": "e-tr1",
                                    "timestamp": "2026-12-25T00:00:04.000Z",
                                    "message": {
                                        "role": "assistant",
                                        "content": [{ "type": "text", "text": "第一轮最终回答：建议加复合索引" }]
                                    }
                                }),
                            ];
                            let body = kept_lines
                                .iter()
                                .map(|v| serde_json::to_string(v).unwrap())
                                .collect::<Vec<_>>()
                                .join("\n")
                                + "\n";
                            let _ = std::fs::write(&good_path, body);
                            send(
                                &mut w,
                                serde_json::json!({
                                    "id": id,
                                    "type": "response",
                                    "command": "fork",
                                    "success": true,
                                    "data": { "text": "第二轮：绝不能泄漏的后续问题", "cancelled": false }
                                }),
                            );
                        }
                    }
                    "get_state" => send(
                        &mut w,
                        serde_json::json!({
                            "id": id,
                            "type": "response",
                            "command": "get_state",
                            "success": true,
                            "data": {
                                "sessionId": state_sid,
                                "sessionFile": state_file,
                                "isStreaming": false,
                                "isCompacting": false
                            }
                        }),
                    ),
                    _ => {}
                }
                line.clear();
            }
        });

        Ok(PiClient::from_io(s2c_read, c2s_write))
    });

    let source_tid: String;
    {
        let mut db = WorkbenchDb::open(&db_path).unwrap();
        let t0 = unix_epoch_ms();
        let ws = db.open_or_create_project(&ws_str, t0).unwrap();
        let src = db
            .create_thread(
                &ws.id,
                "Pi 多轮源会话",
                HarnessKind::Pi,
                None,
                None,
                Some("pi-src-wo153"),
                t0,
            )
            .unwrap();
        db.update_thread_native_session_file(&src.id, Some(&source_jsonl.to_string_lossy()), t0 + 1)
            .unwrap();
        // Turn 1: u-1(1), a-1a(2), tc-1(3), a-1b(4)
        db.append_transcript_item(
            &src.id,
            &TranscriptItem::user("u-1", "第一轮：分析索引", "刚刚"),
            t0 + 2,
        )
        .unwrap();
        db.append_transcript_item(
            &src.id,
            &TranscriptItem::assistant("pi-msg-1", "第一轮中间进度：开始查索引", "刚刚", false),
            t0 + 3,
        )
        .unwrap();
        db.append_transcript_item(
            &src.id,
            &TranscriptItem::tool_call(ToolCallRecord {
                id: "tc-1".into(),
                category: ToolCategory::Agent,
                tool_name: "read".into(),
                summary: "index.sql".into(),
                status: ToolStatus::Succeeded,
                line_count: Some(1),
                duration_ms: Some(5),
                payload: ToolPayload::Text {
                    detail: "CREATE INDEX idx_a".into(),
                },
                expanded: false,
            }),
            t0 + 4,
        )
        .unwrap();
        db.append_transcript_item(
            &src.id,
            &TranscriptItem::assistant("pi-msg-2", "第一轮最终回答：建议加复合索引", "刚刚", false),
            t0 + 5,
        )
        .unwrap();
        // Turn 2: u-2(5), a-2(6)
        db.append_transcript_item(
            &src.id,
            &TranscriptItem::user("u-2", "第二轮：绝不能泄漏的后续问题", "刚刚"),
            t0 + 6,
        )
        .unwrap();
        db.append_transcript_item(
            &src.id,
            &TranscriptItem::assistant("pi-msg-3", "第二轮：绝不能泄漏的后续回答", "刚刚", false),
            t0 + 7,
        )
        .unwrap();
        source_tid = src.id;
    }

    let handle = CoreRuntime::spawn_file_with_all_factories(
        db_path.clone(),
        CoreRuntimeConfig::default(),
        None,
        Some(pi_factory),
        None,
    );
    let mut guard = EventSeqGuard::new();

    // 1. Fork at `pi-msg-2` (Turn 1 final answer) via native Pi RPC `fork(entryId="e-u2")`.
    pi_mode.store(0, Ordering::SeqCst);
    handle
        .try_send(UiCommand::ForkThread {
            source_thread_id: source_tid.clone(),
            fork_from_item_seq: None,
            fork_from_item_id: Some("pi-msg-2".into()),
            remote_host_id: None,
        })
        .unwrap();
    let tid_rpc = loop {
        match wait_event(&handle, &mut guard).event {
            CoreEvent::ThreadForked {
                thread, fork_info, ..
            } => {
                assert_eq!(fork_info.fork_mode, ForkMode::Native);
                assert_eq!(fork_info.forked_from_item_seq, Some(4));
                assert_eq!(thread.native_session_id.as_deref(), Some("pi-rpc-fork-sid-1"));
                break thread.id;
            }
            CoreEvent::Error { operation, message } => panic!("{operation}: {message}"),
            _ => continue,
        }
    };
    {
        let cmds = seen_rpc_cmds.lock().unwrap();
        assert!(cmds.iter().any(|(c, eid)| c == "fork" && eid.as_deref() == Some("e-u2")));
        assert!(!cmds.iter().any(|(c, _)| c == "clone"));
    }

    // 2. When Pi RPC does NOT support `fork` (`Unknown command: fork`), locally rebuild a valid
    // truncated JSONL v3 file up to `e-a1b` inclusive with zero Turn 2 / abandoned-branch leakage.
    seen_rpc_cmds.lock().unwrap().clear();
    pi_mode.store(1, Ordering::SeqCst);
    handle
        .try_send(UiCommand::ForkThread {
            source_thread_id: source_tid.clone(),
            fork_from_item_seq: Some(4),
            fork_from_item_id: None,
            remote_host_id: None,
        })
        .unwrap();
    let (tid_rebuild, sid_rebuild) = loop {
        match wait_event(&handle, &mut guard).event {
            CoreEvent::ThreadForked {
                thread, fork_info, ..
            } => {
                assert_eq!(fork_info.fork_mode, ForkMode::Native);
                break (thread.id, thread.native_session_id.expect("rebuilt sid"));
            }
            CoreEvent::Error { operation, message } => panic!("{operation}: {message}"),
            _ => continue,
        }
    };

    // 3. When Pi RPC `fork` leaks untruncated entries, verification deletes the leaked file and
    // falls back to local JSONL v3 truncation.
    pi_mode.store(2, Ordering::SeqCst);
    handle
        .try_send(UiCommand::ForkThread {
            source_thread_id: source_tid.clone(),
            fork_from_item_seq: Some(4),
            fork_from_item_id: None,
            remote_host_id: None,
        })
        .unwrap();
    let (tid_leak_fixed, sid_leak_fixed) = loop {
        match wait_event(&handle, &mut guard).event {
            CoreEvent::ThreadForked {
                thread, fork_info, ..
            } => {
                assert_eq!(fork_info.fork_mode, ForkMode::Native);
                assert_ne!(thread.native_session_id.as_deref(), Some("pi-leaked-rpc-sid"));
                break (thread.id, thread.native_session_id.expect("fixed sid"));
            }
            CoreEvent::Error { operation, message } => panic!("{operation}: {message}"),
            _ => continue,
        }
    };
    assert!(!rpc_leaked_file.exists(), "leaked RPC fork file must be removed");

    // 4. Mid-turn fork at intermediate assistant message `pi-msg-1` (seq 2): strips cut-off `tc-1`
    // toolCall and drops `e-tr1`, `e-a1b`, `e-u2`, `e-a2`.
    handle
        .try_send(UiCommand::ForkThread {
            source_thread_id: source_tid.clone(),
            fork_from_item_seq: None,
            fork_from_item_id: Some("pi-msg-1".into()),
            remote_host_id: None,
        })
        .unwrap();
    let (tid_mid, sid_mid) = loop {
        match wait_event(&handle, &mut guard).event {
            CoreEvent::ThreadForked {
                thread, fork_info, ..
            } => {
                assert_eq!(fork_info.fork_mode, ForkMode::Native);
                assert_eq!(fork_info.forked_from_item_seq, Some(2));
                break (thread.id, thread.native_session_id.expect("mid sid"));
            }
            CoreEvent::Error { operation, message } => panic!("{operation}: {message}"),
            _ => continue,
        }
    };

    // 5. Fork at `ToolCall("tc-1")` (seq 3): keeps `e-a1a` (with `tc-1`) + `e-tr1`, drops `e-a1b` & Turn 2.
    handle
        .try_send(UiCommand::ForkThread {
            source_thread_id: source_tid.clone(),
            fork_from_item_seq: None,
            fork_from_item_id: Some("tc-1".into()),
            remote_host_id: None,
        })
        .unwrap();
    let (tid_tool, sid_tool) = loop {
        match wait_event(&handle, &mut guard).event {
            CoreEvent::ThreadForked {
                thread, fork_info, ..
            } => {
                assert_eq!(fork_info.fork_mode, ForkMode::Native);
                assert_eq!(fork_info.forked_from_item_seq, Some(3));
                break (thread.id, thread.native_session_id.expect("tool sid"));
            }
            CoreEvent::Error { operation, message } => panic!("{operation}: {message}"),
            _ => continue,
        }
    };

    // 6. Fork at `UserMessage("u-1")` (seq 1): keeps only `mc-0` + `e-u1`, drops all replies & Turn 2.
    handle
        .try_send(UiCommand::ForkThread {
            source_thread_id: source_tid.clone(),
            fork_from_item_seq: None,
            fork_from_item_id: Some("u-1".into()),
            remote_host_id: None,
        })
        .unwrap();
    let (tid_user, sid_user) = loop {
        match wait_event(&handle, &mut guard).event {
            CoreEvent::ThreadForked {
                thread, fork_info, ..
            } => {
                assert_eq!(fork_info.fork_mode, ForkMode::Native);
                assert_eq!(fork_info.forked_from_item_seq, Some(1));
                break (thread.id, thread.native_session_id.expect("user sid"));
            }
            CoreEvent::Error { operation, message } => panic!("{operation}: {message}"),
            _ => continue,
        }
    };

    handle.shutdown();

    // Original source JSONL MUST remain byte-for-byte untouched!
    assert_eq!(
        std::fs::read_to_string(&source_jsonl).unwrap(),
        source_jsonl_content
    );

    let db = WorkbenchDb::open(&db_path).unwrap();

    // Verify RPC-forked file
    let rpc_file = db.get_thread_native_session_file(&tid_rpc).unwrap().unwrap();
    assert_eq!(Path::new(&rpc_file), rpc_forked_file.as_path());
    let rpc_branch = read_pi_active_branch(Path::new(&rpc_file)).unwrap();
    let rpc_ids: Vec<&str> = rpc_branch.active_branch.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(rpc_ids, vec!["mc-0", "e-u1", "e-a1a", "e-tr1", "e-a1b"]);

    // Verify locally rebuilt files (both mode 1 and mode 2)
    for (tid, sid) in [(&tid_rebuild, &sid_rebuild), (&tid_leak_fixed, &sid_leak_fixed)] {
        let fpath = db.get_thread_native_session_file(tid).unwrap().unwrap();
        assert_ne!(Path::new(&fpath), source_jsonl.as_path());
        inspect_pi_session_file(Path::new(&fpath), Some(sid.as_str()), Some(&ws_str)).unwrap();
        let raw = std::fs::read_to_string(&fpath).unwrap();
        assert!(!raw.contains("第二轮：绝不能泄漏"));
        assert!(!raw.contains("废弃分支绝不能泄漏"));
        let branch = read_pi_active_branch(Path::new(&fpath)).unwrap();
        let ids: Vec<&str> = branch.active_branch.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["mc-0", "e-u1", "e-a1a", "e-tr1", "e-a1b"]);
    }

    // Verify mid-turn assistant cutoff (`pi-msg-1` -> `e-a1a`, stripped `tc-1`)
    let mid_file = db.get_thread_native_session_file(&tid_mid).unwrap().unwrap();
    inspect_pi_session_file(Path::new(&mid_file), Some(&sid_mid), Some(&ws_str)).unwrap();
    let mid_raw = std::fs::read_to_string(&mid_file).unwrap();
    assert!(mid_raw.contains("第一轮中间进度：开始查索引"));
    assert!(!mid_raw.contains("tc-1"));
    assert!(!mid_raw.contains("第一轮最终回答"));
    assert!(!mid_raw.contains("第二轮：绝不能泄漏"));
    let mid_branch = read_pi_active_branch(Path::new(&mid_file)).unwrap();
    let mid_ids: Vec<&str> = mid_branch.active_branch.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(mid_ids, vec!["mc-0", "e-u1", "e-a1a"]);

    // Verify tool-call cutoff (`tc-1` -> `e-tr1`, keeping `tc-1` + result, dropping `e-a1b` & Turn 2)
    let tool_file = db.get_thread_native_session_file(&tid_tool).unwrap().unwrap();
    inspect_pi_session_file(Path::new(&tool_file), Some(&sid_tool), Some(&ws_str)).unwrap();
    let tool_raw = std::fs::read_to_string(&tool_file).unwrap();
    assert!(tool_raw.contains("tc-1"));
    assert!(tool_raw.contains("CREATE INDEX idx_a"));
    assert!(!tool_raw.contains("第一轮最终回答"));
    assert!(!tool_raw.contains("第二轮：绝不能泄漏"));
    let tool_branch = read_pi_active_branch(Path::new(&tool_file)).unwrap();
    let tool_ids: Vec<&str> = tool_branch.active_branch.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(tool_ids, vec!["mc-0", "e-u1", "e-a1a", "e-tr1"]);

    // Verify user-message cutoff (`u-1` -> `e-u1`)
    let user_file = db.get_thread_native_session_file(&tid_user).unwrap().unwrap();
    inspect_pi_session_file(Path::new(&user_file), Some(&sid_user), Some(&ws_str)).unwrap();
    let user_raw = std::fs::read_to_string(&user_file).unwrap();
    assert!(user_raw.contains("第一轮：分析索引"));
    assert!(!user_raw.contains("第一轮中间进度"));
    assert!(!user_raw.contains("第二轮：绝不能泄漏"));
    let user_branch = read_pi_active_branch(Path::new(&user_file)).unwrap();
    let user_ids: Vec<&str> = user_branch.active_branch.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(user_ids, vec!["mc-0", "e-u1"]);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wo_153_agy_fork_from_here_truncates_to_selected_message_id_and_blocks_missing_id_tip_leak() {
    use std::io::{BufRead, BufReader, Write};

    let dir = std::env::temp_dir().join(format!(
        "gpui-wb-wo153-agy-trunc-{}-{}",
        std::process::id(),
        unix_epoch_ms()
    ));
    let workspace = dir.join("ws-agy");
    std::fs::create_dir_all(&workspace).unwrap();
    let db_path = dir.join("workbench.db");

    let seen_fork_calls = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let seen_factory = Arc::clone(&seen_fork_calls);

    let agy_factory: AgyClientFactory = Arc::new(move |_req: &AgySessionLaunchRequest| {
        let (c2s_read, c2s_write) = std::io::pipe().unwrap();
        let (s2c_read, s2c_write) = std::io::pipe().unwrap();
        let seen = Arc::clone(&seen_factory);

        thread::spawn(move || {
            let mut br = BufReader::new(c2s_read);
            let mut w = s2c_write;
            let mut line = String::new();
            let send = |w: &mut std::io::PipeWriter, val: serde_json::Value| {
                let s = serde_json::to_string(&val).unwrap();
                let _ = w.write_all(s.as_bytes());
                let _ = w.write_all(b"\n");
                let _ = w.flush();
            };
            while br.read_line(&mut line).unwrap_or(0) > 0 {
                let msg: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
                let method = msg["method"].as_str().unwrap_or("");
                let id = msg.get("id").cloned();
                match method {
                    "initialize" => send(
                        &mut w,
                        serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id.unwrap(),
                            "result": {
                                "protocolVersion": 1,
                                "agentInfo": { "name": "agy-mock", "version": "1.6.0" },
                                "agentCapabilities": {
                                    "loadSession": true,
                                    "sessionCapabilities": { "fork": {} }
                                }
                            }
                        }),
                    ),
                    "session/fork" => {
                        seen.lock().unwrap().push(msg["params"].clone());
                        send(
                            &mut w,
                            serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id.unwrap(),
                                "result": {
                                    "sessionId": "agy-forked-turn1",
                                    "models": { "currentModelId": "gemini-4-neon", "availableModels": [] }
                                }
                            }),
                        );
                    }
                    _ => {}
                }
                line.clear();
            }
        });

        Ok(AgyClient::from_io(s2c_read, c2s_write))
    });

    let tagged_source_tid: String;
    let untagged_source_tid: String;
    {
        let mut db = WorkbenchDb::open(&db_path).unwrap();
        let t0 = unix_epoch_ms();
        let ws = db
            .open_or_create_project(&workspace.to_string_lossy(), t0)
            .unwrap();

        // Thread A: both turns have persisted native_message_id.
        let src_a = db
            .create_thread(
                &ws.id,
                "Agy 多轮已标注会话",
                HarnessKind::Agy,
                Some("gemini-4-neon"),
                None,
                Some("agy-src-tagged"),
                t0,
            )
            .unwrap();
        db.append_transcript_item(
            &src_a.id,
            &TranscriptItem::user("u-1", "第一轮问题", "刚刚"),
            t0 + 1,
        )
        .unwrap();
        db.append_transcript_item(
            &src_a.id,
            &TranscriptItem::assistant("a-1", "第一轮回答", "刚刚", false),
            t0 + 2,
        )
        .unwrap();
        db.set_transcript_item_native_message_id(&src_a.id, "a-1", "agy-msg-turn-1")
            .unwrap();
        db.append_transcript_item(
            &src_a.id,
            &TranscriptItem::user("u-2", "第二轮问题", "刚刚"),
            t0 + 3,
        )
        .unwrap();
        db.append_transcript_item(
            &src_a.id,
            &TranscriptItem::assistant("a-2", "第二轮绝不能泄漏回答", "刚刚", false),
            t0 + 4,
        )
        .unwrap();
        db.set_transcript_item_native_message_id(&src_a.id, "a-2", "agy-msg-turn-2")
            .unwrap();
        tagged_source_tid = src_a.id;

        // Thread B: Turn 1 lacks native_message_id while Turn 2 has one.
        let src_b = db
            .create_thread(
                &ws.id,
                "Agy 缺少早轮消息ID会话",
                HarnessKind::Agy,
                Some("gemini-4-neon"),
                None,
                Some("agy-src-untagged"),
                t0 + 10,
            )
            .unwrap();
        db.append_transcript_item(
            &src_b.id,
            &TranscriptItem::user("ub-1", "早轮问题", "刚刚"),
            t0 + 11,
        )
        .unwrap();
        db.append_transcript_item(
            &src_b.id,
            &TranscriptItem::assistant("ab-1", "早轮无ID回答", "刚刚", false),
            t0 + 12,
        )
        .unwrap();
        db.append_transcript_item(
            &src_b.id,
            &TranscriptItem::user("ub-2", "晚轮绝不能泄漏问题", "刚刚"),
            t0 + 13,
        )
        .unwrap();
        db.append_transcript_item(
            &src_b.id,
            &TranscriptItem::assistant("ab-2", "晚轮绝不能泄漏回答", "刚刚", false),
            t0 + 14,
        )
        .unwrap();
        db.set_transcript_item_native_message_id(&src_b.id, "ab-2", "agy-msg-late-only")
            .unwrap();
        untagged_source_tid = src_b.id;
    }

    let handle = CoreRuntime::spawn_file_with_all_factories(
        db_path.clone(),
        CoreRuntimeConfig::default(),
        None,
        None,
        Some(agy_factory),
    );
    let mut guard = EventSeqGuard::new();

    // 1. Fork from `a-1` (seq 2): strictly passes `messageId = "agy-msg-turn-1"` (NOT turn-2).
    handle
        .try_send(UiCommand::ForkThread {
            source_thread_id: tagged_source_tid.clone(),
            fork_from_item_seq: None,
            fork_from_item_id: Some("a-1".into()),
            remote_host_id: None,
        })
        .unwrap();
    loop {
        match wait_event(&handle, &mut guard).event {
            CoreEvent::ThreadForked {
                thread,
                fork_info,
                excerpt_draft_text,
                ..
            } => {
                assert_eq!(fork_info.fork_mode, ForkMode::Native);
                assert_eq!(fork_info.forked_from_item_seq, Some(2));
                assert_eq!(thread.native_session_id.as_deref(), Some("agy-forked-turn1"));
                assert!(excerpt_draft_text.is_none());
                break;
            }
            CoreEvent::Error { operation, message } => panic!("{operation}: {message}"),
            _ => continue,
        }
    }
    {
        let calls = seen_fork_calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["sessionId"], "agy-src-tagged");
        assert_eq!(calls[0]["messageId"], "agy-msg-turn-1");
    }

    // 2. Fork from `u-2` (seq 3, before `a-2`): does NOT leak `a-2` and preserves `u-2` in ExcerptFallback.
    handle
        .try_send(UiCommand::ForkThread {
            source_thread_id: tagged_source_tid.clone(),
            fork_from_item_seq: None,
            fork_from_item_id: Some("u-2".into()),
            remote_host_id: None,
        })
        .unwrap();
    loop {
        match wait_event(&handle, &mut guard).event {
            CoreEvent::ThreadForked {
                thread,
                fork_info,
                excerpt_draft_text,
                ..
            } => {
                assert_eq!(fork_info.fork_mode, ForkMode::ExcerptFallback);
                assert!(thread.native_session_id.is_none());
                assert_eq!(fork_info.forked_from_item_seq, Some(3));
                let draft = excerpt_draft_text.expect("excerpt draft");
                assert!(draft.contains("第一轮回答"));
                assert!(draft.contains("第二轮问题"));
                assert!(!draft.contains("第二轮绝不能泄漏回答"));
                break;
            }
            CoreEvent::Error { operation, message } => panic!("{operation}: {message}"),
            _ => continue,
        }
    }
    assert_eq!(seen_fork_calls.lock().unwrap().len(), 1);

    // 3. Fork from legacy untagged `ab-1` (seq 2 < latest seq 4): MUST NOT call `session/fork`
    // with `messageId: None` (which would leak Turn 2); degrades cleanly to `ExcerptFallback`.
    handle
        .try_send(UiCommand::ForkThread {
            source_thread_id: untagged_source_tid.clone(),
            fork_from_item_seq: None,
            fork_from_item_id: Some("ab-1".into()),
            remote_host_id: None,
        })
        .unwrap();
    loop {
        match wait_event(&handle, &mut guard).event {
            CoreEvent::ThreadForked {
                thread,
                fork_info,
                excerpt_draft_text,
                ..
            } => {
                assert_eq!(fork_info.fork_mode, ForkMode::ExcerptFallback);
                assert!(thread.native_session_id.is_none());
                assert_eq!(fork_info.forked_from_item_seq, Some(2));
                let draft = excerpt_draft_text.expect("excerpt draft");
                assert!(draft.contains("早轮无ID回答"));
                assert!(!draft.contains("晚轮绝不能泄漏"));
                break;
            }
            CoreEvent::Error { operation, message } => panic!("{operation}: {message}"),
            _ => continue,
        }
    }
    assert_eq!(
        seen_fork_calls.lock().unwrap().len(),
        1,
        "missing native_message_id on mid-thread Agy fork must never fall through to tip session/fork"
    );

    handle.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wo_153_r1_pi_tier4_drift_never_leaks_later_turn_and_cleans_orphan_rpc_files() {
    use std::io::{BufRead, BufReader, Write};
    use std::path::Path;
    use std::sync::atomic::AtomicUsize;

    let dir = std::env::temp_dir().join(format!(
        "gpui-wb-wo153-r1-pi-drift-{}-{}",
        std::process::id(),
        unix_epoch_ms()
    ));
    let workspace = dir.join("ws-pi");
    std::fs::create_dir_all(&workspace).unwrap();
    let ws_str = workspace.to_string_lossy().to_string();
    let db_path = dir.join("workbench.db");

    // Pi JSONL has 3 turns: A/reply A, C/reply C, D/reply D (turn B failed dispatch and never hit disk).
    let source_jsonl = dir.join("pi-drifted-src.jsonl");
    let source_lines = [
        serde_json::json!({
            "type": "session",
            "version": 3,
            "id": "pi-src-drift",
            "timestamp": "2026-12-25T00:00:00.000Z",
            "cwd": ws_str,
        }),
        serde_json::json!({
            "type": "message",
            "id": "e-uA",
            "parentId": null,
            "timestamp": "2026-12-25T00:00:01.000Z",
            "message": { "role": "user", "content": "问题 A" }
        }),
        serde_json::json!({
            "type": "message",
            "id": "e-aA",
            "parentId": "e-uA",
            "timestamp": "2026-12-25T00:00:02.000Z",
            "message": { "role": "assistant", "content": [{ "type": "text", "text": "回复 A" }] }
        }),
        serde_json::json!({
            "type": "message",
            "id": "e-uC",
            "parentId": "e-aA",
            "timestamp": "2026-12-25T00:00:03.000Z",
            "message": { "role": "user", "content": "问题 C" }
        }),
        serde_json::json!({
            "type": "message",
            "id": "e-aC",
            "parentId": "e-uC",
            "timestamp": "2026-12-25T00:00:04.000Z",
            "message": { "role": "assistant", "content": [{ "type": "text", "text": "回复 C" }] }
        }),
        serde_json::json!({
            "type": "message",
            "id": "e-uD",
            "parentId": "e-aC",
            "timestamp": "2026-12-25T00:00:05.000Z",
            "message": { "role": "user", "content": "问题 D 绝不能泄漏" }
        }),
        serde_json::json!({
            "type": "message",
            "id": "e-aD",
            "parentId": "e-uD",
            "timestamp": "2026-12-25T00:00:06.000Z",
            "message": { "role": "assistant", "content": [{ "type": "text", "text": "回复 D 绝不能泄漏" }] }
        }),
    ];
    let source_content = source_lines
        .iter()
        .map(|v| serde_json::to_string(v).unwrap())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    std::fs::write(&source_jsonl, &source_content).unwrap();

    // mode 0: RPC fork rejects with Unknown command -> local JSONL v3 rebuild
    // mode 1: RPC fork writes an orphan file on disk but get_state returns empty sessionId -> must delete orphan & rebuild
    let rpc_mode = Arc::new(AtomicUsize::new(0));
    let rpc_mode_factory = Arc::clone(&rpc_mode);
    let orphan_rpc_file = dir.join("pi-orphan-empty-sid.jsonl");
    let orphan_file_factory = orphan_rpc_file.clone();

    let pi_factory: PiClientFactory = Arc::new(move |_req: &PiSessionLaunchRequest| {
        let (c2s_read, c2s_write) = std::io::pipe().unwrap();
        let (s2c_read, s2c_write) = std::io::pipe().unwrap();
        let mode_ref = Arc::clone(&rpc_mode_factory);
        let orphan_path = orphan_file_factory.clone();

        thread::spawn(move || {
            let mut br = BufReader::new(c2s_read);
            let mut w = s2c_write;
            let mut line = String::new();
            let send = |w: &mut std::io::PipeWriter, val: serde_json::Value| {
                let s = serde_json::to_string(&val).unwrap();
                let _ = w.write_all(s.as_bytes());
                let _ = w.write_all(b"\n");
                let _ = w.flush();
            };
            while br.read_line(&mut line).unwrap_or(0) > 0 {
                let msg: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
                let id = msg["id"].as_str().unwrap_or("").to_string();
                let cmd = msg["type"].as_str().unwrap_or("");
                match cmd {
                    "fork" => {
                        if mode_ref.load(Ordering::SeqCst) == 1 {
                            let _ = std::fs::write(&orphan_path, "{\"orphan\":true}\n");
                            send(
                                &mut w,
                                serde_json::json!({
                                    "id": id,
                                    "type": "response",
                                    "command": "fork",
                                    "success": true,
                                    "data": { "text": "问题 D 绝不能泄漏", "cancelled": false }
                                }),
                            );
                        } else {
                            send(
                                &mut w,
                                serde_json::json!({
                                    "id": id,
                                    "type": "response",
                                    "command": "fork",
                                    "success": false,
                                    "error": "Unknown command: fork"
                                }),
                            );
                        }
                    }
                    "get_state" => send(
                        &mut w,
                        serde_json::json!({
                            "id": id,
                            "type": "response",
                            "command": "get_state",
                            "success": true,
                            "data": {
                                "sessionId": "",
                                "sessionFile": orphan_path.to_string_lossy().to_string(),
                                "isStreaming": false,
                                "isCompacting": false
                            }
                        }),
                    ),
                    _ => {}
                }
                line.clear();
            }
        });

        Ok(PiClient::from_io(s2c_read, c2s_write))
    });

    let drifted_tid: String;
    let mismatch_tid: String;
    {
        let mut db = WorkbenchDb::open(&db_path).unwrap();
        let t0 = unix_epoch_ms();
        let ws = db.open_or_create_project(&ws_str, t0).unwrap();

        // Thread 1 (R-1 exact P1 repro): 4 SQLite user turns (B failed dispatch) vs 3 Pi JSONL turns (A, C, D).
        let src = db
            .create_thread(
                &ws.id,
                "Pi 计数漂移会话",
                HarnessKind::Pi,
                None,
                None,
                Some("pi-src-drift"),
                t0,
            )
            .unwrap();
        db.update_thread_native_session_file(&src.id, Some(&source_jsonl.to_string_lossy()), t0 + 1)
            .unwrap();
        db.append_transcript_item(&src.id, &TranscriptItem::user("msg-u1", "问题 A", "刚刚"), t0 + 2).unwrap();
        db.append_transcript_item(&src.id, &TranscriptItem::assistant("pi-m1", "回复 A", "刚刚", false), t0 + 3).unwrap();
        db.append_transcript_item(&src.id, &TranscriptItem::user("msg-u2", "问题 B 派发失败", "刚刚"), t0 + 4).unwrap();
        db.append_transcript_item(&src.id, &TranscriptItem::user("msg-u3", "问题 C", "刚刚"), t0 + 5).unwrap();
        db.append_transcript_item(&src.id, &TranscriptItem::assistant("pi-m3", "回复 C", "刚刚", false), t0 + 6).unwrap();
        db.append_transcript_item(&src.id, &TranscriptItem::user("msg-u4", "问题 D 绝不能泄漏", "刚刚"), t0 + 7).unwrap();
        db.append_transcript_item(&src.id, &TranscriptItem::assistant("pi-m4", "回复 D 绝不能泄漏", "刚刚", false), t0 + 8).unwrap();
        drifted_tid = src.id;

        // Thread 2: 3 SQLite user turns (same count as JSONL's 3 turns!) but assistant text at turn 3 mismatches.
        let src2 = db
            .create_thread(
                &ws.id,
                "Pi 同计数错位会话",
                HarnessKind::Pi,
                None,
                None,
                Some("pi-src-drift"),
                t0 + 20,
            )
            .unwrap();
        db.update_thread_native_session_file(&src2.id, Some(&source_jsonl.to_string_lossy()), t0 + 21)
            .unwrap();
        db.append_transcript_item(&src2.id, &TranscriptItem::user("m2-u1", "问题 A", "刚刚"), t0 + 22).unwrap();
        db.append_transcript_item(&src2.id, &TranscriptItem::assistant("m2-a1", "回复 A", "刚刚", false), t0 + 23).unwrap();
        db.append_transcript_item(&src2.id, &TranscriptItem::user("m2-u2", "问题 B 派发失败", "刚刚"), t0 + 24).unwrap();
        db.append_transcript_item(&src2.id, &TranscriptItem::user("m2-u3", "问题 C", "刚刚"), t0 + 25).unwrap();
        db.append_transcript_item(&src2.id, &TranscriptItem::assistant("m2-a3", "未匹配文本", "刚刚", false), t0 + 26).unwrap();
        db.append_transcript_item(&src2.id, &TranscriptItem::assistant("m2-a4", "后续条目触发截断", "刚刚", false), t0 + 27).unwrap();
        mismatch_tid = src2.id;
    }

    let handle = CoreRuntime::spawn_file_with_all_factories(
        db_path.clone(),
        CoreRuntimeConfig::default(),
        None,
        Some(pi_factory),
        None,
    );
    let mut guard = EventSeqGuard::new();

    // 1. Fork from `pi-m3` ("回复 C") under count drift (with orphan RPC cleanup mode enabled):
    //    MUST align to `e-aC` (NOT `e-aD`!), clean up orphan RPC file, and strictly drop D/reply D!
    rpc_mode.store(1, Ordering::SeqCst);
    handle
        .try_send(UiCommand::ForkThread {
            source_thread_id: drifted_tid.clone(),
            fork_from_item_seq: None,
            fork_from_item_id: Some("pi-m3".into()),
            remote_host_id: None,
        })
        .unwrap();
    let (fork_c_tid, fork_c_sid) = loop {
        match wait_event(&handle, &mut guard).event {
            CoreEvent::ThreadForked {
                thread, fork_info, ..
            } => {
                assert_eq!(fork_info.fork_mode, ForkMode::Native);
                assert_eq!(fork_info.forked_from_item_seq, Some(5));
                break (thread.id, thread.native_session_id.expect("rebuilt sid"));
            }
            CoreEvent::Error { operation, message } => panic!("{operation}: {message}"),
            _ => continue,
        }
    };
    assert!(
        !orphan_rpc_file.exists(),
        "orphan file from incomplete RPC fork response (empty sessionId) must be removed"
    );

    // 2. Fork from failed dispatch `msg-u2` ("问题 B 派发失败", absent in Pi JSONL):
    //    MUST fail closed to ExcerptFallback with ZERO C/D leakage!
    rpc_mode.store(0, Ordering::SeqCst);
    handle
        .try_send(UiCommand::ForkThread {
            source_thread_id: drifted_tid.clone(),
            fork_from_item_seq: None,
            fork_from_item_id: Some("msg-u2".into()),
            remote_host_id: None,
        })
        .unwrap();
    loop {
        match wait_event(&handle, &mut guard).event {
            CoreEvent::ThreadForked {
                thread,
                fork_info,
                excerpt_draft_text,
                ..
            } => {
                assert_eq!(fork_info.fork_mode, ForkMode::ExcerptFallback);
                assert!(thread.native_session_id.is_none());
                let draft = excerpt_draft_text.expect("excerpt draft");
                assert!(draft.contains("问题 B 派发失败"));
                assert!(!draft.contains("问题 C"));
                assert!(!draft.contains("问题 D 绝不能泄漏"));
                break;
            }
            CoreEvent::Error { operation, message } => panic!("{operation}: {message}"),
            _ => continue,
        }
    }

    // 3. Coincidental same user count (3 == 3) with mismatched user/assistant text at `m2-a3`:
    //    MUST NOT fall back positionally to `e-aD`; degrades cleanly to ExcerptFallback!
    handle
        .try_send(UiCommand::ForkThread {
            source_thread_id: mismatch_tid,
            fork_from_item_seq: None,
            fork_from_item_id: Some("m2-a3".into()),
            remote_host_id: None,
        })
        .unwrap();
    loop {
        match wait_event(&handle, &mut guard).event {
            CoreEvent::ThreadForked {
                thread,
                fork_info,
                excerpt_draft_text,
                ..
            } => {
                assert_eq!(fork_info.fork_mode, ForkMode::ExcerptFallback);
                assert!(thread.native_session_id.is_none());
                let draft = excerpt_draft_text.expect("excerpt draft");
                assert!(draft.contains("未匹配文本"));
                assert!(!draft.contains("回复 D 绝不能泄漏"));
                break;
            }
            CoreEvent::Error { operation, message } => panic!("{operation}: {message}"),
            _ => continue,
        }
    }

    handle.shutdown();

    let db = WorkbenchDb::open(&db_path).unwrap();
    let fork_c_file = db.get_thread_native_session_file(&fork_c_tid).unwrap().unwrap();
    inspect_pi_session_file(Path::new(&fork_c_file), Some(&fork_c_sid), Some(&ws_str)).unwrap();
    let fork_c_raw = std::fs::read_to_string(&fork_c_file).unwrap();
    assert!(fork_c_raw.contains("回复 C"));
    assert!(!fork_c_raw.contains("问题 D 绝不能泄漏"));
    assert!(!fork_c_raw.contains("回复 D 绝不能泄漏"));
    let branch = read_pi_active_branch(Path::new(&fork_c_file)).unwrap();
    let ids: Vec<&str> = branch.active_branch.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, vec!["e-uA", "e-aA", "e-uC", "e-aC"]);

    assert_eq!(std::fs::read_to_string(&source_jsonl).unwrap(), source_content);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wo_153_r1_codex_tier3_rejects_substring_false_match_and_validates_item_id_with_seq() {
    use std::io::{BufRead, BufReader, Write};

    let dir = std::env::temp_dir().join(format!(
        "gpui-wb-wo153-r1-codex-tier3-{}-{}",
        std::process::id(),
        unix_epoch_ms()
    ));
    let workspace = dir.join("ws-codex");
    std::fs::create_dir_all(&workspace).unwrap();
    let db_path = dir.join("workbench.db");

    let recorded_methods = Arc::new(Mutex::new(Vec::<String>::new()));
    let recorded_factory = Arc::clone(&recorded_methods);

    let codex_factory: CodexClientFactory = Arc::new(move || {
        let (c2s_read, c2s_write) = std::io::pipe().unwrap();
        let (s2c_read, s2c_write) = std::io::pipe().unwrap();
        let methods_ref = Arc::clone(&recorded_factory);

        thread::spawn(move || {
            let mut br = BufReader::new(c2s_read);
            let mut w = s2c_write;
            let mut line = String::new();
            let send = |w: &mut std::io::PipeWriter, val: serde_json::Value| {
                let s = serde_json::to_string(&val).unwrap();
                let _ = w.write_all(s.as_bytes());
                let _ = w.write_all(b"\n");
                let _ = w.flush();
            };
            while br.read_line(&mut line).unwrap_or(0) > 0 {
                let msg: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
                let method = msg["method"].as_str().unwrap_or("").to_string();
                let id = msg.get("id").cloned();
                if method != "initialize" && method != "initialized" && method != "model/list" {
                    methods_ref.lock().unwrap().push(method.clone());
                }
                match method.as_str() {
                    "initialize" => send(
                        &mut w,
                        serde_json::json!({
                            "id": id.unwrap(),
                            "result": {
                                "userAgent": "mock-codex/0.177.4",
                                "codexHome": "C:\\codex",
                                "platformFamily": "windows",
                                "platformOs": "windows"
                            }
                        }),
                    ),
                    "initialized" => {}
                    "model/list" => send(
                        &mut w,
                        serde_json::json!({
                            "id": id.unwrap(),
                            "result": {
                                "data": [{
                                    "id": "gpt-6-luna",
                                    "model": "gpt-6-luna",
                                    "displayName": "GPT-6-Luna",
                                    "isDefault": true,
                                    "supportedReasoningEfforts": [{ "reasoningEffort": "high" }]
                                }]
                            }
                        }),
                    ),
                    "thread/read" => send(
                        &mut w,
                        serde_json::json!({
                            "id": id.unwrap(),
                            "result": {
                                "thread": {
                                    "id": "codex-src-substr",
                                    "turns": [
                                        {
                                            "id": "turn-1",
                                            "status": "completed",
                                            "items": [
                                                { "id": "native-u1", "type": "userMessage", "content": [{ "type": "text", "text": "第一轮" }] },
                                                { "id": "native-a1", "type": "agentMessage", "text": "第一轮回复" }
                                            ]
                                        },
                                        {
                                            "id": "turn-2",
                                            "status": "completed",
                                            "items": [
                                                { "id": "native-u2", "type": "userMessage", "content": [{ "type": "text", "text": "继续执行任务" }] },
                                                { "id": "native-a2", "type": "agentMessage", "text": "绝不能泄漏的后续回复" }
                                            ]
                                        }
                                    ]
                                }
                            }
                        }),
                    ),
                    _ => {}
                }
                line.clear();
            }
        });

        Ok(CodexClient::from_io(s2c_read, c2s_write, None))
    });

    let source_tid: String;
    {
        let mut db = WorkbenchDb::open(&db_path).unwrap();
        let t0 = unix_epoch_ms();
        let ws = db
            .open_or_create_project(&workspace.to_string_lossy(), t0)
            .unwrap();
        let src = db
            .create_thread(
                &ws.id,
                "Codex 幻影消息子串防误判",
                HarnessKind::Codex,
                Some("gpt-6-luna"),
                Some(ThinkingLevel::High),
                Some("codex-src-substr"),
                t0,
            )
            .unwrap();
        // Turn 1
        db.append_transcript_item(&src.id, &TranscriptItem::user("local-u1", "第一轮", "刚刚"), t0 + 1).unwrap();
        db.append_transcript_item(&src.id, &TranscriptItem::assistant("local-a1", "第一轮回复", "刚刚", false), t0 + 2).unwrap();
        // Phantom failed user message whose short text "继续" is a substring of real Turn 2 "继续执行任务".
        db.append_transcript_item(&src.id, &TranscriptItem::user("local-u-phantom", "继续", "刚刚"), t0 + 3).unwrap();
        // Real Turn 2
        db.append_transcript_item(&src.id, &TranscriptItem::user("local-u2", "继续执行任务", "刚刚"), t0 + 4).unwrap();
        db.append_transcript_item(&src.id, &TranscriptItem::assistant("local-a2", "绝不能泄漏的后续回复", "刚刚", false), t0 + 5).unwrap();
        source_tid = src.id;
    }

    let handle = CoreRuntime::spawn_file_with_all_factories(
        db_path.clone(),
        CoreRuntimeConfig::default(),
        Some(codex_factory),
        None,
        None,
    );
    let mut guard = EventSeqGuard::new();

    // 1. Fork at phantom user message `"继续"` (seq 3): Tier 3 must NOT match `"继续执行任务"` via
    //    loose substring `.contains()`, must not call `thread/fork`, and degrades to `ExcerptFallback`.
    handle
        .try_send(UiCommand::ForkThread {
            source_thread_id: source_tid.clone(),
            fork_from_item_seq: None,
            fork_from_item_id: Some("local-u-phantom".into()),
            remote_host_id: None,
        })
        .unwrap();
    loop {
        match wait_event(&handle, &mut guard).event {
            CoreEvent::ThreadForked {
                thread,
                fork_info,
                excerpt_draft_text,
                ..
            } => {
                assert_eq!(fork_info.fork_mode, ForkMode::ExcerptFallback);
                assert!(thread.native_session_id.is_none());
                let draft = excerpt_draft_text.expect("excerpt draft");
                assert!(draft.contains("第一轮回复"));
                assert!(draft.contains("继续"));
                assert!(!draft.contains("继续执行任务"));
                assert!(!draft.contains("绝不能泄漏的后续回复"));
                break;
            }
            CoreEvent::Error { operation, message } => panic!("{operation}: {message}"),
            _ => continue,
        }
    }
    assert!(
        !recorded_methods.lock().unwrap().iter().any(|m| m == "thread/fork"),
        "phantom user message must never falsely match later Codex turn via substring"
    );

    // 2. Passing BOTH `fork_from_item_seq > 0` AND a nonexistent `fork_from_item_id` MUST fail
    //    explicitly rather than bypassing item_id validation.
    handle
        .try_send(UiCommand::ForkThread {
            source_thread_id: source_tid,
            fork_from_item_seq: Some(2),
            fork_from_item_id: Some("does-not-exist-item".into()),
            remote_host_id: None,
        })
        .unwrap();
    match wait_event(&handle, &mut guard).event {
        CoreEvent::Error { operation, message } => {
            assert_eq!(operation, "ForkThread");
            assert!(message.contains("does-not-exist-item"));
        }
        other => panic!("expected ForkThread Error for unknown item_id, got {other:?}"),
    }

    handle.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wo_153_r1_agy_same_turn_unanchored_node_degrades_and_in_memory_fork_rejects_unknown_id() {
    use std::io::{BufRead, BufReader, Write};
    use crate::model::WorkbenchStore;

    let dir = std::env::temp_dir().join(format!(
        "gpui-wb-wo153-r1-agy-unanchored-{}-{}",
        std::process::id(),
        unix_epoch_ms()
    ));
    let workspace = dir.join("ws-agy");
    std::fs::create_dir_all(&workspace).unwrap();
    let db_path = dir.join("workbench.db");

    let seen_fork_calls = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let seen_factory = Arc::clone(&seen_fork_calls);

    let agy_factory: AgyClientFactory = Arc::new(move |_req: &AgySessionLaunchRequest| {
        let (c2s_read, c2s_write) = std::io::pipe().unwrap();
        let (s2c_read, s2c_write) = std::io::pipe().unwrap();
        let seen = Arc::clone(&seen_factory);

        thread::spawn(move || {
            let mut br = BufReader::new(c2s_read);
            let mut w = s2c_write;
            let mut line = String::new();
            let send = |w: &mut std::io::PipeWriter, val: serde_json::Value| {
                let s = serde_json::to_string(&val).unwrap();
                let _ = w.write_all(s.as_bytes());
                let _ = w.write_all(b"\n");
                let _ = w.flush();
            };
            while br.read_line(&mut line).unwrap_or(0) > 0 {
                let msg: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
                let method = msg["method"].as_str().unwrap_or("");
                let id = msg.get("id").cloned();
                match method {
                    "initialize" => send(
                        &mut w,
                        serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id.unwrap(),
                            "result": {
                                "protocolVersion": 1,
                                "agentInfo": { "name": "agy-mock", "version": "1.6.0" },
                                "agentCapabilities": {
                                    "loadSession": true,
                                    "sessionCapabilities": { "fork": {} }
                                }
                            }
                        }),
                    ),
                    "session/fork" => {
                        seen.lock().unwrap().push(msg["params"].clone());
                        send(
                            &mut w,
                            serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id.unwrap(),
                                "result": {
                                    "sessionId": "agy-should-not-run",
                                    "models": { "currentModelId": "gemini-4-neon", "availableModels": [] }
                                }
                            }),
                        );
                    }
                    _ => {}
                }
                line.clear();
            }
        });

        Ok(AgyClient::from_io(s2c_read, c2s_write))
    });

    let source_tid: String;
    {
        let mut db = WorkbenchDb::open(&db_path).unwrap();
        let t0 = unix_epoch_ms();
        let ws = db
            .open_or_create_project(&workspace.to_string_lossy(), t0)
            .unwrap();
        let src = db
            .create_thread(
                &ws.id,
                "Agy 同回合尾部无锚点会话",
                HarnessKind::Agy,
                Some("gemini-4-neon"),
                None,
                Some("agy-src-unanchored"),
                t0,
            )
            .unwrap();
        // Turn 1: u-1(1), a-1a(2, has messageId), tool-1(3, no ID), a-1b(4, no ID)
        db.append_transcript_item(&src.id, &TranscriptItem::user("u-1", "第一轮提问", "刚刚"), t0 + 1).unwrap();
        db.append_transcript_item(&src.id, &TranscriptItem::assistant("a-1a", "第一轮中间说明", "刚刚", false), t0 + 2).unwrap();
        db.set_transcript_item_native_message_id(&src.id, "a-1a", "agy-msg-1a").unwrap();
        db.append_transcript_item(
            &src.id,
            &TranscriptItem::tool_call(ToolCallRecord {
                id: "tool-1".into(),
                category: ToolCategory::Agent,
                tool_name: "read".into(),
                summary: "lib.rs".into(),
                status: ToolStatus::Succeeded,
                line_count: Some(1),
                duration_ms: Some(4),
                payload: ToolPayload::Text { detail: "ok".into() },
                expanded: false,
            }),
            t0 + 3,
        )
        .unwrap();
        db.append_transcript_item(&src.id, &TranscriptItem::assistant("a-1b", "第一轮最终结论（无原生ID）", "刚刚", false), t0 + 4).unwrap();
        // Turn 2: u-2(5), a-2(6, has messageId)
        db.append_transcript_item(&src.id, &TranscriptItem::user("u-2", "第二轮绝不能泄漏提问", "刚刚"), t0 + 5).unwrap();
        db.append_transcript_item(&src.id, &TranscriptItem::assistant("a-2", "第二轮绝不能泄漏回答", "刚刚", false), t0 + 6).unwrap();
        db.set_transcript_item_native_message_id(&src.id, "a-2", "agy-msg-2").unwrap();
        source_tid = src.id;
    }

    let handle = CoreRuntime::spawn_file_with_all_factories(
        db_path.clone(),
        CoreRuntimeConfig::default(),
        None,
        None,
        Some(agy_factory),
    );
    let mut guard = EventSeqGuard::new();

    // 1. Fork from `a-1b` (seq 4, missing native_message_id while earlier `a-1a` has one):
    //    MUST NOT silently over-truncate back to `agy-msg-1a`; degrades cleanly to ExcerptFallback
    //    retaining `a-1b` and strictly excluding Turn 2.
    handle
        .try_send(UiCommand::ForkThread {
            source_thread_id: source_tid,
            fork_from_item_seq: None,
            fork_from_item_id: Some("a-1b".into()),
            remote_host_id: None,
        })
        .unwrap();
    loop {
        match wait_event(&handle, &mut guard).event {
            CoreEvent::ThreadForked {
                thread,
                fork_info,
                excerpt_draft_text,
                ..
            } => {
                assert_eq!(fork_info.fork_mode, ForkMode::ExcerptFallback);
                assert!(thread.native_session_id.is_none());
                assert_eq!(fork_info.forked_from_item_seq, Some(4));
                let draft = excerpt_draft_text.expect("excerpt draft");
                assert!(draft.contains("第一轮最终结论（无原生ID）"));
                assert!(!draft.contains("第二轮绝不能泄漏"));
                break;
            }
            CoreEvent::Error { operation, message } => panic!("{operation}: {message}"),
            _ => continue,
        }
    }
    assert!(
        seen_fork_calls.lock().unwrap().is_empty(),
        "unanchored same-turn Agy cutoff must not silently over-truncate to earlier messageId"
    );

    handle.shutdown();

    // 2. Offline in-memory fork (`WorkbenchStore::fork_thread_in_memory`) MUST also reject an
    //    unknown `fork_from_item_id` instead of silently falling back to the transcript tip.
    let mut store = WorkbenchStore::empty_state();
    let ws_id = store.active_workspace_id.clone();
    let src_mem = ThreadSummary {
        id: "thr-mem-src".into(),
        workspace_id: ws_id,
        title: "内存会话".into(),
        harness: HarnessKind::Codex,
        native_session_id: None,
        model_id: None,
        thinking_level: None,
        state: ThreadRunState::Idle,
        updated_label: "刚刚".into(),
        updated_at_ms: 100,
        turn_metrics: TurnMetrics::empty(),
        pending_interactions: Vec::new(),
        transcript: vec![
            TranscriptItem::user("mem-u1", "第一问", "刚刚"),
            TranscriptItem::assistant("mem-a1", "第一答", "刚刚", false),
        ],
        archived_history_pages: Vec::new(),
        total_transcript_items: 2,
        earliest_loaded_seq: Some(1),
        latest_loaded_seq: Some(2),
        has_older_history: false,
        has_newer_history: false,
        transcript_loaded: true,
        turn_changes: Vec::new(),
        has_unread_changes: false,
        parent_thread_id: None,
        delegation_request_id: None,
        delegation_phase: None,
        permission_mode: None,
    };
    store.threads.push(src_mem);
    let thread_count_before = store.threads.len();
    let err = store
        .fork_thread_in_memory("thr-mem-src", Some("missing-mem-item"))
        .expect_err("unknown fork_from_item_id must fail in memory too");
    assert!(err.contains("missing-mem-item"));
    assert_eq!(store.threads.len(), thread_count_before);

    let _ = std::fs::remove_dir_all(&dir);
}
