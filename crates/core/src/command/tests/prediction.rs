use super::super::*;
use super::agy::{FixedAgyStatus, agy_worker_with_active_turn};
use crate::peer::{matches_remote_thread_index_filter, matches_remote_thread_view_filter};

pub(super) fn user_turn(
    harness: HarnessKind,
) -> (
    CoreWorker,
    ThreadSummary,
    SequencedTranscriptItem,
    ActiveAgyTurn,
    i64,
) {
    let (mut worker, thread, now) = agy_worker_with_active_turn();
    let agy = worker.active_agy_turns.remove(&thread.id).unwrap();
    let (thread, user, _) = worker
        .db
        .submit_prompt_with_attachments(
            &thread.workspace_id,
            None,
            "原始问题",
            harness,
            None,
            None,
            &SubmitOrigin::default(),
            &[],
            &[],
            &[],
            now,
        )
        .unwrap();
    (worker, thread, user, agy, now)
}

pub(super) fn register_codex(worker: &mut CoreWorker, id: &str, prediction: TurnPrediction) {
    worker
        .native_to_local_thread
        .insert("native".into(), id.to_owned());
    worker.active_turns.insert(
        id.to_owned(),
        ActiveCodexTurn {
            connection_generation: 1,
            launch_id: 1,
            native_thread_id: "native".into(),
            turn_id: "t".into(),
            prompt_text: "原始问题".into(),
            images: vec![],
            image_sha256s: vec![],
            model_id: None,
            thinking_level: None,
            started_at: Instant::now(),
            first_output_at: None,
            stream_meter: StreamGenerationMeter::new(),
            last_elapsed_secs: 0,
            last_action_summary: String::new(),
            turn_metrics: TurnMetrics::empty(),
            prediction,
            early_events: Vec::new(),
            in_flight_reasoning: HashMap::new(),
            in_flight_tool_output: HashMap::new(),
            pending_file_previews: HashMap::new(),
            confirmed_file_changes: vec![],
        },
    );
}

fn exercise_turn(harness: HarnessKind, concurrent: bool, pure: bool) {
    let (mut worker, thread, user, mut agy, now) = user_turn(harness);
    worker
        .db
        .upsert_transcript_item(
            &thread.id,
            &TranscriptItem::assistant("previous", "前次结果", "刚刚", false),
            now,
        )
        .unwrap();
    let previous = worker
        .db
        .read_thread_result(&thread.id, 4096)
        .unwrap()
        .result
        .unwrap();
    let req = worker
        .prediction_request(true, &thread, "原始问题", &user)
        .unwrap();
    let body = if pure { "" } else { "正文\n" };
    let raw = format!("{body}⟦SB1:{}⟧[\"查看详细日志\"]⟦/SB1⟧", req.nonce);
    let (first, last) = raw.split_at(body.len() + "⟦S".len());
    let chunks = [first, last];
    let prediction = TurnPrediction::new(Some(req));
    let id = thread.id;
    let events = CoreEventReceiver {
        subscription: worker.subscriptions.subscribe(128),
    };
    match harness {
        HarnessKind::Agy => {
            worker.agy_native_reader = Arc::new(FixedAgyStatus(AgyNativeStatus::Idle));
            agy.prediction = prediction;
            if concurrent {
                agy.in_flight_prompt_ids.insert(2);
            }
            worker.active_agy_turns.insert(id.clone(), agy);
            for chunk in chunks {
                worker.handle_agy_event(
                    id.clone(),
                    AgyEvent::SessionUpdate {
                        session_id: "native".into(),
                        update: AgySessionUpdate::AgentText {
                            text: chunk.into(),
                            message_id: None,
                        },
                    },
                );
            }
            for request_id in 1..=if concurrent { 2 } else { 1 } {
                worker.handle_agy_event(
                    id.clone(),
                    AgyEvent::PromptCompleted {
                        request_id,
                        session_id: "native".into(),
                        stop_reason: "end_turn".into(),
                        message_id: None,
                        usage: None,
                        error: None,
                    },
                );
            }
        }
        HarnessKind::Pi => {
            worker.handle_pi_event(id.clone(), PiEvent::AgentStart);
            worker.active_pi_turns.get_mut(&id).unwrap().prediction = prediction;
            worker.handle_pi_event(
                id.clone(),
                PiEvent::MessageStart {
                    message_id: "a".into(),
                },
            );
            for chunk in chunks {
                worker.handle_pi_event(
                    id.clone(),
                    PiEvent::TextDelta {
                        message_id: "a".into(),
                        delta: chunk.into(),
                    },
                );
            }
            worker.handle_pi_event(
                id.clone(),
                PiEvent::TextEnd {
                    message_id: "a".into(),
                    content: Some(raw.clone()),
                },
            );
            worker.handle_pi_event(
                id.clone(),
                PiEvent::MessageEnd {
                    message_id: "a".into(),
                    text: Some(raw.clone()),
                    thinking: None,
                    stop_reason: Some("stop".into()),
                    error_message: None,
                },
            );
            worker.handle_pi_event(
                id.clone(),
                PiEvent::AgentEnd {
                    authoritative_text: Some(raw.clone()),
                    authoritative_thinking: None,
                    stop_reason: Some("stop".into()),
                    error_message: None,
                },
            );
        }
        HarnessKind::Codex => {
            register_codex(&mut worker, &id, prediction);
            let item = |text: String| CodexThreadItem::AgentMessage {
                id: "a".into(),
                text,
                phase: Some("final_answer".into()),
            };
            worker.handle_codex_event(CodexEvent::ItemStarted {
                thread_id: "native".into(),
                turn_id: "t".into(),
                item: item(String::new()),
            });
            for chunk in chunks {
                worker.handle_codex_event(CodexEvent::AgentMessageDelta {
                    thread_id: "native".into(),
                    turn_id: "t".into(),
                    item_id: "a".into(),
                    delta: chunk.into(),
                });
            }
            worker.handle_codex_event(CodexEvent::ItemCompleted {
                thread_id: "native".into(),
                turn_id: "t".into(),
                item: item(raw.clone()),
            });
            worker.handle_codex_event(CodexEvent::TurnCompleted {
                thread_id: "native".into(),
                turn_id: "t".into(),
                status: CodexTurnStatus::Completed,
                duration_ms: None,
                error_message: None,
            });
        }
    }

    let mut streamed = String::new();
    let mut tails = Vec::new();
    let mut ready = 0;
    for seq in events.drain_ready() {
        if matches!(
            &seq.event,
            CoreEvent::NextPromptsReady { .. } | CoreEvent::PredictionTailPending { .. }
        ) {
            assert!(!matches_remote_thread_view_filter(&id, "peer", &seq));
            assert!(!matches_remote_thread_index_filter("peer", &seq));
        }
        match seq.event {
            CoreEvent::StreamTextDelta { delta, .. } => streamed.push_str(&delta),
            CoreEvent::PredictionTailPending { pending, .. } => tails.push(pending),
            CoreEvent::NextPromptsReady {
                thread_id,
                user_item_id,
                user_item_seq,
                candidates,
            } => {
                assert_eq!(thread_id, id);
                assert_eq!(user_item_id, user.item.id());
                assert_eq!(user_item_seq, user.item_seq);
                assert_eq!(candidates, ["查看详细日志"]);
                ready += 1;
            }
            _ => {}
        }
    }
    assert_eq!(streamed, if pure { "" } else { "正文" });
    assert_eq!(tails, [true, false]);
    assert_eq!(ready, if concurrent || pure { 0 } else { 1 });
    if pure {
        let result = worker
            .db
            .read_thread_result(&id, 4096)
            .unwrap()
            .result
            .unwrap();
        assert_eq!(result.item_seq, previous.item_seq);
        assert_eq!(result.content_sha256, previous.content_sha256);
    }
    let page = worker.db.load_transcript_tail(&id, 20).unwrap();
    let mut replies = 0;
    for entry in page.items {
        let json = serde_json::to_string(&entry.item).unwrap();
        assert!(!json.contains("SB1") && !json.contains("查看详细日志"));
        if let TranscriptItem::AssistantMessage { id, content, .. } = entry.item {
            assert_eq!(
                content,
                if id == "previous" {
                    "前次结果"
                } else {
                    "正文"
                }
            );
            replies += 1;
        }
    }
    assert_eq!(replies, if pure { 1 } else { 2 });
}

#[test]
fn codex_snapshot_and_deltas_remain_clean() {
    exercise_turn(HarnessKind::Codex, false, false);
}

#[test]
fn pi_snapshots_and_agent_end_remain_clean() {
    exercise_turn(HarnessKind::Pi, false, false);
}

#[test]
fn agy_only_publishes_for_a_single_settled_prompt() {
    exercise_turn(HarnessKind::Agy, false, false);
    exercise_turn(HarnessKind::Agy, true, false);
}

#[test]
fn pure_prediction_preserves_previous_result_for_all_engines() {
    for harness in [HarnessKind::Codex, HarnessKind::Pi, HarnessKind::Agy] {
        exercise_turn(harness, false, true);
    }
}

#[test]
fn slash_commands_with_punctuation_leave_wire_unchanged() {
    use crate::harness::pi::test_fixture::create_fake_pi_launch_config;
    let (mut worker, thread, _, _, now) = user_turn(HarnessKind::Pi);
    let dir = std::env::temp_dir().join(format!(
        "sb1-wire-{}-{}",
        std::process::id(),
        unix_epoch_ms()
    ));
    let (mut cfg, log) = create_fake_pi_launch_config(&dir, &dir, None, false);
    // Reject each RPC with its actual prompt, returning the worker to Idle.
    cfg.env
        .push(("FAKE_PI_ECHO_PROMPT_ERROR".into(), "1".into()));
    worker.pi_factory = Some(Arc::new(|_| panic!("expected existing client")));
    worker
        .pi_clients
        .insert(thread.id.clone(), PiClient::spawn(&cfg).unwrap());
    worker
        .db
        .update_thread_state_and_metrics(
            &thread.id,
            &ThreadRunState::Idle,
            &thread.turn_metrics,
            now,
        )
        .unwrap();
    let events = CoreEventReceiver {
        subscription: worker.subscriptions.subscribe(128),
    };
    let commands = [
        "/skill:review.v2 检查改动",
        "/review.v2",
        "/plan+ ",
        "  /plan+ test",
        "/tmp/log",
    ];
    for content in commands {
        worker.handle_command(UiCommand::SubmitPrompt {
            request_next_prompts: true,
            workspace_id: thread.workspace_id.clone(),
            thread_id: Some(thread.id.clone()),
            content: content.into(),
            harness: HarnessKind::Pi,
            model_id: None,
            thinking_level: None,
            origin: SubmitOrigin::default(),
            references: vec![],
        });
    }
    let prompts: Vec<_> = std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|row| row["type"] == "prompt")
        .map(|row| row["message"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(prompts.len(), commands.len());
    for (wire, command) in prompts.iter().zip(commands) {
        assert!(
            strip_prediction_instruction(wire)
                .trim()
                .ends_with(command.trim()),
            "{wire}"
        );
        assert_eq!(wire.contains("[SB1]"), command == "/tmp/log");
    }
    for seq in events.drain_ready() {
        assert_clean(&format!("{:?}", seq.event));
    }
    assert_clean(&journal(&worker, &thread.id, "%").join("\n"));
    let _ = worker
        .pi_clients
        .remove(&thread.id)
        .unwrap()
        .shutdown(Duration::from_secs(2));
    let _ = std::fs::remove_dir_all(&dir);
}

const HIDDEN: &str = "⟦SB1:17d4f30ac8ab0123⟧[\"隐藏候选\"]⟦/SB1⟧";
fn assert_clean(text: &str) {
    for private in ["SB1", "隐藏候选", "仅本轮预测", "17d4f30ac8ab0123"] {
        assert!(!text.contains(private), "{text:?}");
    }
}

fn journal(worker: &CoreWorker, id: &str, pattern: &str) -> Vec<String> {
    let mut stmt = worker
        .db
        .conn()
        .prepare(
            "SELECT payload_json FROM event_journal
         WHERE thread_id = ?1 AND event_type LIKE ?2 ORDER BY seq",
        )
        .unwrap();
    stmt.query_map([id, pattern], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

#[test]
fn pi_compaction_sanitizes_journal_and_notices_before_formatting() {
    let (mut worker, thread, _, _, _) = user_turn(HarnessKind::Pi);
    let id = thread.id;
    worker.handle_pi_event(
        id.clone(),
        PiEvent::CompactionStarted {
            reason: Some(format!("压缩原因\n{HIDDEN}")),
        },
    );
    for outcome in [PiCompactionOutcome::Completed, PiCompactionOutcome::Failed] {
        worker.handle_pi_event(
            id.clone(),
            PiEvent::CompactionCompleted {
                outcome,
                summary: Some(format!("已压缩上下文\n{HIDDEN}")),
                error_message: Some(format!("压缩异常\n{HIDDEN}")),
                tokens_before: None,
                estimated_tokens_after: None,
            },
        );
    }
    let rows = journal(&worker, &id, "pi.compaction.%");
    assert_eq!(rows.len(), 3);
    for (row, expected) in rows.iter().zip(["压缩原因", "已压缩上下文", "压缩异常"]) {
        assert!(row.contains(expected));
        assert_clean(row);
    }
    let notices = format!(
        "{:?}",
        worker.db.load_transcript_tail(&id, 20).unwrap().items
    );
    assert_clean(&notices);
    assert!(notices.contains("已压缩上下文") && notices.contains("压缩异常"));
}

#[test]
fn rpc_echoes_never_reach_errors_notices_or_journal() {
    for harness in [HarnessKind::Codex, HarnessKind::Pi, HarnessKind::Agy] {
        let (mut worker, thread, _, _, now) = user_turn(harness);
        let id = &thread.id;
        let events = CoreEventReceiver {
            subscription: worker.subscriptions.subscribe(128),
        };
        let echo = format!(
            "派发错误 问题{} (rpc)\n{HIDDEN}",
            crate::model::next_prompts::build_prediction_instruction("17d4f30ac8ab0123")
        );
        let err = HarnessError::rpc(-32000, echo);
        match harness {
            HarnessKind::Codex => {
                worker.handle_codex_steer_error(&thread, err.clone(), now);
                worker.handle_codex_dispatch_error(
                    &thread,
                    "问题",
                    &[],
                    None,
                    None,
                    None,
                    true,
                    err,
                    now,
                );
                let disconnect = format!(
                    "codex transport closed while awaiting 'turn/start' | stderr: 原因 ; {HIDDEN}"
                );
                worker.handle_codex_dispatch_error(
                    &thread,
                    "问题",
                    &[],
                    None,
                    None,
                    Some("native".into()),
                    true,
                    HarnessError::new(disconnect),
                    now,
                );
                assert_clean(&worker.pending_disconnect_checks[id].disconnect_reason);
                assert_eq!(journal(&worker, id, "codex.turn.steer_error").len(), 1);
                assert_eq!(
                    journal(&worker, id, "codex.disconnect.check_pending").len(),
                    1
                );
            }
            HarnessKind::Pi => {
                worker.pi_factory = Some(Arc::new(move |_| Err(err.clone())));
                worker.dispatch_pi_prompt(
                    &thread,
                    "问题",
                    vec![],
                    None,
                    None,
                    Instant::now(),
                    None,
                );
            }
            HarnessKind::Agy => {
                worker.agy_factory = Some(Arc::new(move |_| Err(err.clone())));
                worker.dispatch_agy_prompt(
                    &thread,
                    "问题",
                    vec![],
                    None,
                    None,
                    Instant::now(),
                    None,
                );
            }
        }
        let mut errors = 0;
        for seq in events.drain_ready() {
            assert_clean(&format!("{:?}", seq.event));
            if let CoreEvent::Error { message, .. } = seq.event {
                assert!(message.contains("派发错误"), "{message}");
                errors += 1;
            }
        }
        assert_eq!(errors, if harness == HarnessKind::Codex { 2 } else { 1 });
        let notices = format!(
            "{:?}",
            worker.db.load_transcript_tail(id, 20).unwrap().items
        );
        assert!(notices.contains("派发错误"), "{notices}");
        assert_clean(&notices);
        assert_clean(&journal(&worker, id, "%").join("\n"));
    }
}

#[test]
fn pi_idle_retries_exhausted_fail_the_turn_without_publication() {
    use crate::harness::pi::{
        PI_IDLE_CHECK_MAX_RETRIES, PiIdleCheckOutcome, test_fixture::create_fake_pi_launch_config,
    };
    let (mut worker, thread, user, _, now) = user_turn(HarnessKind::Pi);
    let req = worker
        .prediction_request(true, &thread, "原始问题", &user)
        .unwrap();
    let raw = format!("正文\n⟦SB1:{}⟧[\"查看日志\"]⟦/SB1⟧", req.nonce);
    let id = thread.id;
    let dir = std::env::temp_dir().join(format!(
        "sb1-idle-{}-{}",
        std::process::id(),
        unix_epoch_ms()
    ));
    let (mut cfg, log) = create_fake_pi_launch_config(&dir, &dir, None, false);
    cfg.env.push(("FAKE_PI_FAIL_GET_STATE".into(), "1".into()));
    worker
        .pi_clients
        .insert(id.clone(), PiClient::spawn(&cfg).unwrap());
    let events = CoreEventReceiver {
        subscription: worker.subscriptions.subscribe(128),
    };
    worker.handle_pi_event(id.clone(), PiEvent::AgentStart);
    worker.active_pi_turns.get_mut(&id).unwrap().prediction = TurnPrediction::new(Some(req));
    worker.handle_pi_event(
        id.clone(),
        PiEvent::MessageStart {
            message_id: "a".into(),
        },
    );
    worker.handle_pi_event(
        id.clone(),
        PiEvent::TextDelta {
            message_id: "a".into(),
            delta: raw.clone(),
        },
    );
    assert!(worker.prediction_tails.contains(&id));
    worker.handle_pi_event(
        id.clone(),
        PiEvent::AgentEnd {
            authoritative_text: Some(raw),
            authoritative_thinking: None,
            stop_reason: Some("stop".into()),
            error_message: None,
        },
    );
    let event = worker.pi_clients[&id]
        .event_receiver()
        .recv_timeout(Duration::from_secs(10))
        .unwrap();
    assert!(
        matches!(
            &event,
            PiEvent::IdleCheckResolved {
                outcome: PiIdleCheckOutcome::Failed(_),
                ..
            }
        ),
        "{event:?}"
    );
    let attempts = std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .filter(|line| {
            serde_json::from_str::<serde_json::Value>(line).unwrap()["type"] == "get_state"
        })
        .count();
    assert_eq!(attempts, PI_IDLE_CHECK_MAX_RETRIES + 1);
    worker.handle_pi_event(id.clone(), event);
    assert!(!worker.prediction_tails.contains(&id));
    assert!(!worker.active_pi_turns.contains_key(&id));
    assert_eq!(
        worker
            .db
            .get_thread_metadata(&id, now)
            .unwrap()
            .unwrap()
            .state,
        ThreadRunState::Idle
    );
    for seq in events.drain_ready() {
        assert!(!matches!(
            seq.event,
            CoreEvent::NextPromptsReady { .. }
                | CoreEvent::ThreadStateUpdated {
                    state: ThreadRunState::Completed,
                    ..
                }
        ));
    }
    let _ = worker
        .pi_clients
        .remove(&id)
        .unwrap()
        .shutdown(Duration::from_secs(2));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn agy_steer_during_probe_hidden_and_oversize_consumes_old_tail() {
    exercise_agy_steer(false, Some("new"));
}

#[test]
fn agy_anonymous_steer_preserves_new_reply_before_old_tail_or_cancel() {
    exercise_agy_steer(true, Some("new"));
}

#[test]
fn agy_anonymous_steer_waits_for_owner_and_preserves_anonymous_reply() {
    exercise_agy_steer(false, None);
}

#[test]
fn agy_identified_frame_defers_steer_and_preserves_anonymous_reply() {
    exercise_agy_steer(true, None);
}

fn exercise_agy_steer(new_first: bool, reply_id: Option<&str>) {
    use crate::harness::agy::test_fixture::create_fake_agy_launch_config;
    let dir = std::env::temp_dir().join(format!(
        "sb1-steer-{new_first}-{}-{}-{}",
        reply_id.unwrap_or("anonymous"),
        std::process::id(),
        unix_epoch_ms()
    ));
    let (cfg, _) = create_fake_agy_launch_config(&dir, &dir, false);
    let mut client = AgyClient::spawn(&cfg).unwrap();
    for (prefix, suffix) in [
        (HIDDEN.to_owned(), ""),
        ("⟦SB".to_string(), "1:17d4f30ac8ab0123⟧[\"隐藏候选\"]⟦/SB1⟧"),
        ("⟦SB1:17d4f30ac8ab0123⟧[\"隐藏".to_string(), "候选\"]⟦/SB1⟧"),
        (
            format!("⟦SB1:17d4f30ac8ab0123⟧[\"{}", "长".repeat(1024)),
            "候选\"]⟦/SB1⟧",
        ),
    ] {
        for (first, last, cancel_old) in [
            (Some("old"), Some("old"), false),
            (None, None, false),
            (Some("old"), None, false),
            (Some("old"), None, true),
            (None, Some("old"), false),
            (None, None, true),
            (None, Some("old"), true),
        ] {
            if suffix.is_empty() && (last.is_some() || cancel_old) {
                continue;
            }
            let (mut worker, thread, user, mut agy, _) = user_turn(HarnessKind::Agy);
            let id = thread.id.clone();
            let mut req = worker
                .prediction_request(true, &thread, "原始问题", &user)
                .unwrap();
            req.nonce = "17d4f30ac8ab0123".into();
            agy.prediction = TurnPrediction::new(Some(req));
            agy.in_flight_prompt_ids = HashSet::from([999]);
            worker.active_agy_turns.insert(id.clone(), agy);
            worker.agy_native_reader = Arc::new(FixedAgyStatus(AgyNativeStatus::Idle));
            worker.agy_factory = Some(Arc::new(|_| panic!("expected existing ACP session")));
            worker.agy_clients.insert(id.clone(), client);
            worker.agy_session_ids.insert(id.clone(), "native".into());
            let events = CoreEventReceiver {
                subscription: worker.subscriptions.subscribe(128),
            };
            let send = |worker: &mut CoreWorker, text: &str, msg: Option<&str>| {
                worker.handle_agy_event(
                    id.clone(),
                    AgyEvent::SessionUpdate {
                        session_id: "native".into(),
                        update: AgySessionUpdate::AgentText {
                            text: text.into(),
                            message_id: msg.map(str::to_owned),
                        },
                    },
                )
            };
            send(&mut worker, &format!("正文\n{prefix}"), first);
            assert_eq!(worker.prediction_tails.contains(&id), prefix != "⟦SB");
            worker.handle_command(UiCommand::SubmitPrompt {
                workspace_id: thread.workspace_id,
                thread_id: Some(id.clone()),
                content: "追加问题".into(),
                harness: HarnessKind::Agy,
                model_id: None,
                thinking_level: None,
                origin: SubmitOrigin::default(),
                references: vec![],
                request_next_prompts: true,
            });
            let delayed = !suffix.is_empty();
            let turn = &worker.active_agy_turns[&id];
            assert!(!worker.prediction_tails.contains(&id));
            if delayed {
                assert_eq!(turn.in_flight_prompt_ids, HashSet::from([999]));
                let (owner, waiting) = turn.deferred_steers.as_ref().unwrap();
                assert_eq!(*owner, 999);
                assert_eq!(waiting.len(), 1);
                assert!(waiting[0].prediction.is_none());
                assert!(journal(&worker, &id, "agy.turn.steered").is_empty());
            } else {
                // A frame already closed before submission permits concurrent steering.
                assert!(turn.deferred_steers.is_none());
                assert_eq!(turn.in_flight_prompt_ids.len(), 2);
                assert_eq!(journal(&worker, &id, "agy.turn.steered").len(), 1);
                if new_first {
                    send(&mut worker, "新回答", reply_id);
                }
            }
            if !cancel_old {
                for c in suffix.chars() {
                    send(&mut worker, &c.to_string(), last);
                }
            } else if last.is_some() {
                // The anonymous owner acquires an ID but is interrupted mid-close.
                send(&mut worker, suffix.strip_suffix("1⟧").unwrap(), last);
            }
            if delayed {
                // Even a complete closing tag cannot substitute for the owner's RPC result.
                assert!(journal(&worker, &id, "agy.turn.steered").is_empty());
                worker.handle_agy_event(
                    id.clone(),
                    AgyEvent::PromptCompleted {
                        request_id: 999,
                        session_id: "native".into(),
                        stop_reason: if cancel_old { "cancelled" } else { "end_turn" }.into(),
                        message_id: None,
                        usage: None,
                        error: None,
                    },
                );
                let turn = &worker.active_agy_turns[&id];
                assert!(turn.unfinished_frames.is_empty());
                assert!(turn.deferred_steers.is_none());
                assert!(journal(&worker, &id, "agy.turn.completed").is_empty());
                assert_eq!(turn.in_flight_prompt_ids.len(), 1);
                assert!(!turn.in_flight_prompt_ids.contains(&999));
                assert_eq!(journal(&worker, &id, "agy.turn.steered").len(), 1);
            }
            if delayed || !new_first {
                send(&mut worker, "新回答", reply_id);
            }
            if new_first {
                send(&mut worker, "仍在继续", reply_id);
            }
            assert!(!worker.prediction_tails.contains(&id));
            client = worker.agy_clients.remove(&id).unwrap();
            for request_id in worker.active_agy_turns[&id].in_flight_prompt_ids.clone() {
                worker.handle_agy_event(
                    id.clone(),
                    AgyEvent::PromptCompleted {
                        request_id,
                        session_id: "native".into(),
                        stop_reason: "end_turn".into(),
                        message_id: None,
                        usage: None,
                        error: None,
                    },
                );
            }
            assert!(!worker.active_agy_turns.contains_key(&id));
            assert!(!worker.prediction_tails.contains(&id));
            let mut streamed = String::new();
            let mut tails = Vec::new();
            for seq in events.drain_ready() {
                match seq.event {
                    CoreEvent::NextPromptsReady { .. } => panic!("steer published a prediction"),
                    CoreEvent::StreamTextDelta { delta, .. } => streamed.push_str(&delta),
                    CoreEvent::PredictionTailPending { pending, .. } => tails.push(pending),
                    _ => {}
                }
            }
            if prefix == "⟦SB" {
                assert!(tails.is_empty());
            } else {
                assert_eq!(tails, [true, false]);
            }
            let expected = if new_first {
                "新回答仍在继续"
            } else {
                "新回答"
            };
            assert_eq!(streamed, format!("正文{expected}"));
            let page = worker.db.load_transcript_tail(&id, 20).unwrap();
            let replies = page
                .items
                .iter()
                .filter_map(|row| match &row.item {
                    TranscriptItem::AssistantMessage { content, .. } => Some(content.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(replies, ["正文", expected]);
            assert_clean(&format!("{:?}", page.items));
            assert_eq!(
                worker
                    .db
                    .read_thread_result(&id, 4096)
                    .unwrap()
                    .result
                    .unwrap()
                    .content,
                expected
            );
        }
    }
    let _ = client.shutdown(Duration::from_secs(2));
    let _ = std::fs::remove_dir_all(&dir);
}

fn codex_answer(text: &str) -> CodexThreadItem {
    CodexThreadItem::AgentMessage {
        id: "a".into(),
        text: text.into(),
        phase: Some("final_answer".into()),
    }
}

#[test]
fn unconfirmed_cancel_cannot_deliver_old_events_to_new_codex_launch() {
    let (mut worker, thread, _, _, now) = user_turn(HarnessKind::Codex);
    let id = thread.id;
    let a = worker.pending_turn_launches.begin_launch(&id, 1).unwrap();
    register_codex(&mut worker, &id, TurnPrediction::default());
    let active = worker.active_turns.get_mut(&id).unwrap();
    active.turn_id.clear();
    active.launch_id = a.launch_id;
    worker.handle_command(UiCommand::StopTurn {
        thread_id: id.clone(),
    });
    assert_eq!(worker.codex_cancelled_unconfirmed_launches[&id], 1);
    let (second, user, _) = worker
        .db
        .submit_prompt_with_attachments(
            &thread.workspace_id,
            Some(&id),
            "第二问",
            HarnessKind::Codex,
            None,
            None,
            &SubmitOrigin::default(),
            &[],
            &[],
            &[],
            now + 1,
        )
        .unwrap();
    let req = worker
        .prediction_request(true, &second, "第二问", &user)
        .unwrap();
    let prefix = format!("新正文\n⟦SB1:{}⟧[", req.nonce);
    let b = worker.pending_turn_launches.begin_launch(&id, 1).unwrap();
    register_codex(&mut worker, &id, TurnPrediction::new(Some(req)));
    let active = worker.active_turns.get_mut(&id).unwrap();
    active.turn_id.clear();
    active.launch_id = b.launch_id;
    active.prediction.start("b", true);
    let (body, pending) = active.prediction.push("b", &prefix);
    assert_eq!(body, "新正文");
    assert!(pending);
    worker.set_prediction_tail(&id, pending);
    let events = CoreEventReceiver {
        subscription: worker.subscriptions.subscribe(128),
    };
    let completed = |turn: &str| CodexEvent::TurnCompleted {
        thread_id: "native".into(),
        turn_id: turn.into(),
        status: CodexTurnStatus::Completed,
        duration_ms: None,
        error_message: None,
    };
    for turn in ["A", ""] {
        for event in [
            CodexEvent::TurnStarted {
                thread_id: "native".into(),
                turn_id: turn.into(),
                started_at: None,
            },
            CodexEvent::ItemStarted {
                thread_id: "native".into(),
                turn_id: turn.into(),
                item: codex_answer("旧消息"),
            },
            CodexEvent::AgentMessageDelta {
                thread_id: "native".into(),
                turn_id: turn.into(),
                item_id: "b".into(),
                delta: "旧内容".into(),
            },
            CodexEvent::ReasoningTextDelta {
                thread_id: "native".into(),
                turn_id: turn.into(),
                item_id: "r".into(),
                content_index: 0,
                delta: "旧推理".into(),
            },
            CodexEvent::CommandOutputDelta {
                thread_id: "native".into(),
                turn_id: turn.into(),
                item_id: "cmd".into(),
                delta: "旧输出".into(),
            },
            CodexEvent::ItemCompleted {
                thread_id: "native".into(),
                turn_id: turn.into(),
                item: codex_answer("旧消息"),
            },
            completed(turn),
        ] {
            worker.handle_codex_event(event);
        }
    }
    assert!(worker.pending_turn_launches.is_current(&id, b, 1));
    assert!(worker.prediction_tails.contains(&id));
    let active = &worker.active_turns[&id];
    assert_eq!(active.launch_id, b.launch_id);
    assert!(
        active.turn_id.is_empty()
            && active.in_flight_reasoning.is_empty()
            && active.in_flight_tool_output.is_empty()
    );
    assert_eq!(active.prediction.messages.len(), 1);
    assert_eq!(active.prediction.messages["b"].visible, "新正文");
    assert!(events.drain_ready().is_empty());
    assert!(journal(&worker, &id, "codex.turn.completed").is_empty());
    assert_ne!(
        worker
            .db
            .get_thread_metadata(&id, now)
            .unwrap()
            .unwrap()
            .state,
        ThreadRunState::Completed
    );
    assert!(
        !format!(
            "{:?}",
            worker.db.load_transcript_tail(&id, 20).unwrap().items
        )
        .contains("旧消息")
    );
    // A's RPC is still unresolved. A confirmed B may now finish normally.
    assert!(worker.pending_turn_launches.complete(&id, b, 1));
    worker.active_turns.get_mut(&id).unwrap().turn_id = "B".into();
    worker.handle_codex_event(completed("A"));
    assert!(worker.prediction_tails.contains(&id));
    worker.handle_codex_event(CodexEvent::AgentMessageDelta {
        thread_id: "native".into(),
        turn_id: "B".into(),
        item_id: "b".into(),
        delta: "\"只看第二问\"]⟦/SB1⟧".into(),
    });
    worker.handle_codex_event(completed("B"));
    let published: Vec<_> = events
        .drain_ready()
        .into_iter()
        .filter_map(|s| match s.event {
            CoreEvent::NextPromptsReady {
                user_item_seq,
                candidates,
                ..
            } => Some((user_item_seq, candidates)),
            _ => None,
        })
        .collect();
    assert_eq!(published, [(user.item_seq, vec!["只看第二问".to_string()])]);
    assert!(!worker.active_turns.contains_key(&id));
    assert!(!worker.prediction_tails.contains(&id));
    assert_eq!(
        worker
            .db
            .get_thread_metadata(&id, now)
            .unwrap()
            .unwrap()
            .state,
        ThreadRunState::Completed
    );
}

#[test]
fn peer_sees_first_visible_codex_delta_once_after_empty_start() {
    use crate::peer::{
        ActiveRemoteThreadView, RemoteThreadSummary, RemoteThreadViewUpdate,
        SubscribeThreadViewResponse,
    };
    let (mut worker, thread, _, _, _) = user_turn(HarnessKind::Codex);
    let id = &thread.id;
    register_codex(&mut worker, id, TurnPrediction::default());
    let mut peer = ActiveRemoteThreadView::from_subscribe_response(SubscribeThreadViewResponse {
        host_id: "host".into(),
        subscription_id: 1,
        thread: RemoteThreadSummary::from_local_summary("host", "space", &thread),
        snapshot: worker.db.load_transcript_tail(id, 20).unwrap(),
        pending_interactions: vec![],
    });
    let events = CoreEventReceiver {
        subscription: worker.subscriptions.subscribe(128),
    };
    let update = |peer: &mut ActiveRemoteThreadView| {
        for seq in events.drain_ready() {
            if !matches_remote_thread_view_filter(id, "peer", &seq) {
                continue;
            }
            match seq.event {
                CoreEvent::TranscriptItemUpserted { item, .. } => {
                    peer.apply_update(&RemoteThreadViewUpdate::TranscriptItemUpserted {
                        item: Box::new(item),
                    })
                }
                CoreEvent::StreamTextDelta { item_id, delta, .. } => {
                    peer.apply_update(&RemoteThreadViewUpdate::StreamTextDelta { item_id, delta })
                }
                _ => {}
            }
        }
    };
    worker.handle_codex_event(CodexEvent::ItemStarted {
        thread_id: "native".into(),
        turn_id: "t".into(),
        item: codex_answer(""),
    });
    update(&mut peer);
    assert_eq!(peer.cached_item_count(), 1);
    for (delta, expected) in [("正在分析", "正在分析"), ("具体原因", "正在分析具体原因")]
    {
        worker.handle_codex_event(CodexEvent::AgentMessageDelta {
            thread_id: "native".into(),
            turn_id: "t".into(),
            item_id: "a".into(),
            delta: delta.into(),
        });
        update(&mut peer);
        assert_eq!(peer.cached_item_count(), 2);
        assert!(
            matches!(&peer.items()[1].item, TranscriptItem::AssistantMessage { content, is_streaming: true, .. } if content == expected)
        );
    }
    let first_seq = peer.max_item_seq();
    worker.handle_codex_event(CodexEvent::ItemCompleted {
        thread_id: "native".into(),
        turn_id: "t".into(),
        item: codex_answer("正在分析具体原因"),
    });
    update(&mut peer);
    assert_eq!(peer.cached_item_count(), 2);
    assert_eq!(peer.max_item_seq(), first_seq);
    assert!(
        matches!(&peer.items()[1].item, TranscriptItem::AssistantMessage { content, is_streaming: false, .. } if content == "正在分析具体原因")
    );
}

#[test]
fn reasoning_filters_are_independent_per_channel_and_index() {
    let (mut worker, thread, _, _, _) = user_turn(HarnessKind::Codex);
    register_codex(&mut worker, &thread.id, TurnPrediction::default());
    let events = CoreEventReceiver {
        subscription: worker.subscriptions.subscribe(128),
    };
    for (summary, index, delta) in [
        (true, 0, "摘要"),
        (false, 0, HIDDEN),
        (true, 1, HIDDEN),
        (false, 1, "正文"),
        (false, 2, HIDDEN),
    ] {
        worker.handle_codex_event(if summary {
            CodexEvent::ReasoningSummaryTextDelta {
                thread_id: "native".into(),
                turn_id: "t".into(),
                item_id: "r".into(),
                summary_index: index,
                delta: delta.into(),
            }
        } else {
            CodexEvent::ReasoningTextDelta {
                thread_id: "native".into(),
                turn_id: "t".into(),
                item_id: "r".into(),
                content_index: index,
                delta: delta.into(),
            }
        });
    }
    worker.handle_codex_event(CodexEvent::ItemCompleted {
        thread_id: "native".into(),
        turn_id: "t".into(),
        item: CodexThreadItem::Reasoning {
            id: "r".into(),
            summary: vec![],
            content: vec![],
        },
    });
    let mut deltas = vec![];
    for seq in events.drain_ready() {
        assert_clean(&format!("{:?}", seq.event));
        if let CoreEvent::ReasoningDelta { delta, .. } = seq.event {
            deltas.push(delta);
        }
    }
    assert_eq!(deltas, ["摘要", "正文"]);
    let saved = format!(
        "{:?}",
        worker
            .db
            .load_transcript_tail(&thread.id, 20)
            .unwrap()
            .items
    );
    assert!(saved.contains("摘要") && saved.contains("正文"));
    assert_clean(&saved);
    let snapshot = CodexThreadItem::Reasoning {
        id: "r".into(),
        summary: vec!["~~~".into()],
        content: vec![HIDDEN.into()],
    };
    assert_clean(&format!("{:?}", snapshot.to_transcript_item(true, None)));
}

#[test]
fn confirmed_codex_interrupt_still_settles_without_a_replacement_turn() {
    let (mut worker, thread, _, _, _) = user_turn(HarnessKind::Codex);
    let id = thread.id;
    worker
        .native_to_local_thread
        .insert("native".into(), id.clone());
    worker.interrupting_turns.insert(id.clone(), "A".into());
    worker
        .cancelled_codex_turns
        .entry(id.clone())
        .or_default()
        .insert("A".into());
    let events = CoreEventReceiver {
        subscription: worker.subscriptions.subscribe(64),
    };
    worker.handle_codex_event(CodexEvent::TurnCompleted {
        thread_id: "native".into(),
        turn_id: "A".into(),
        status: CodexTurnStatus::Interrupted,
        duration_ms: None,
        error_message: None,
    });
    assert!(!worker.interrupting_turns.contains_key(&id));
    assert!(events.drain_ready().iter().any(|s| {
        matches!(&s.event, CoreEvent::ThreadStateUpdated {
            thread_id, state: ThreadRunState::Idle, ..
        } if thread_id == &id)
    }));
}

#[test]
fn malformed_multiline_frame_never_reaches_pi_journal() {
    let (mut worker, thread, _, _, _) = user_turn(HarnessKind::Pi);
    for eol in ["\n", "\r\n"] {
        let frame = HIDDEN.replacen("⟧[", &format!("⟧{eol}["), 1);
        worker.handle_pi_event(
            thread.id.clone(),
            PiEvent::CompactionCompleted {
                outcome: PiCompactionOutcome::Completed,
                summary: Some(format!("摘要{eol}{frame}")),
                error_message: None,
                tokens_before: None,
                estimated_tokens_after: None,
            },
        );
    }
    let rows = journal(&worker, &thread.id, "pi.compaction.completed");
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert!(row.contains("摘要"));
        assert_clean(&row);
    }
}

#[test]
fn codex_replays_only_new_turn_when_completion_precedes_start_result() {
    // No attached client in this fixture: worker async results use generation zero.
    for old_reply_first in [false, true] {
        let (mut worker, thread, _, _, now) = user_turn(HarnessKind::Codex);
        let id = &thread.id;
        let start = |worker: &mut CoreWorker, prediction| {
            let launch = worker.pending_turn_launches.begin_launch(id, 0).unwrap();
            register_codex(worker, id, prediction);
            let active = worker.active_turns.get_mut(id).unwrap();
            active.turn_id.clear();
            active.connection_generation = launch.connection_generation;
            active.launch_id = launch.launch_id;
            launch
        };
        let reply = |launch, turn: &str| WorkerAsyncResult::CodexTurnStarted {
            thread: thread.clone(),
            native_tid: "native".into(),
            content: turn.into(),
            images: vec![],
            effective_model: None,
            effective_thinking: None,
            launch,
            result: Ok(TurnStartResult {
                turn_id: turn.into(),
                status: "inProgress".into(),
                raw: serde_json::Value::Null,
            }),
        };
        let a = start(&mut worker, TurnPrediction::default());
        worker.handle_command(UiCommand::StopTurn {
            thread_id: id.clone(),
        });
        let (next, user, _) = worker
            .db
            .submit_prompt_with_attachments(
                &thread.workspace_id,
                Some(id),
                "第二问",
                HarnessKind::Codex,
                None,
                None,
                &SubmitOrigin::default(),
                &[],
                &[],
                &[],
                now + 1,
            )
            .unwrap();
        let req = worker
            .prediction_request(true, &next, "第二问", &user)
            .unwrap();
        let answer = format!("第二问的答案\n⟦SB1:{}⟧[\"看第二问日志\"]⟦/SB1⟧", req.nonce);
        let b = start(&mut worker, TurnPrediction::new(Some(req)));
        let events = CoreEventReceiver {
            subscription: worker.subscriptions.subscribe(128),
        };
        let completed = |turn: &str| CodexEvent::TurnCompleted {
            thread_id: "native".into(),
            turn_id: turn.into(),
            status: CodexTurnStatus::Completed,
            duration_ms: None,
            error_message: None,
        };
        for turn in ["A", "B"] {
            worker.handle_codex_event(CodexEvent::TurnStarted {
                thread_id: "native".into(),
                turn_id: turn.into(),
                started_at: None,
            });
            worker.handle_codex_event(CodexEvent::ItemStarted {
                thread_id: "native".into(),
                turn_id: turn.into(),
                item: codex_answer(""),
            });
            worker.handle_codex_event(CodexEvent::AgentMessageDelta {
                thread_id: "native".into(),
                turn_id: turn.into(),
                item_id: "a".into(),
                delta: if turn == "A" {
                    "旧内容".into()
                } else {
                    answer.clone()
                },
            });
        }
        worker.handle_codex_event(CodexEvent::ItemCompleted {
            thread_id: "native".into(),
            turn_id: "A".into(),
            item: codex_answer("旧内容"),
        });
        worker.handle_codex_event(completed("A"));
        if old_reply_first {
            worker.handle_worker_async_result(reply(a, "A"), now + 2);
        }
        worker.handle_codex_event(CodexEvent::ItemCompleted {
            thread_id: "native".into(),
            turn_id: "B".into(),
            item: codex_answer(&answer),
        });
        worker.handle_codex_event(completed("B"));
        assert!(events.drain_ready().is_empty());
        assert!(worker.pending_turn_launches.is_current(id, b, 0));
        worker.handle_worker_async_result(reply(b, "B"), now + 3);
        if !old_reply_first {
            worker.handle_worker_async_result(reply(a, "A"), now + 4);
        }
        assert!(!worker.active_turns.contains_key(id));
        assert!(!worker.pending_turn_launches.has_pending(id));
        assert!(!worker.prediction_tails.contains(id));
        assert_eq!(
            worker
                .db
                .get_thread_metadata(id, now)
                .unwrap()
                .unwrap()
                .state,
            ThreadRunState::Completed
        );
        let page = worker.db.load_transcript_tail(id, 20).unwrap();
        assert!(!format!("{:?}", page.items).contains("旧内容"));
        assert_eq!(
            worker
                .db
                .read_thread_result(id, 4096)
                .unwrap()
                .result
                .unwrap()
                .content,
            "第二问的答案"
        );
        let mut deltas = String::new();
        let mut ready = 0;
        for seq in events.drain_ready() {
            assert!(!format!("{:?}", seq.event).contains("旧内容"));
            match seq.event {
                CoreEvent::StreamTextDelta { delta, .. } => deltas.push_str(&delta),
                CoreEvent::NextPromptsReady {
                    user_item_seq,
                    candidates,
                    ..
                } => {
                    assert_eq!(user_item_seq, user.item_seq);
                    assert_eq!(candidates, ["看第二问日志"]);
                    ready += 1;
                }
                _ => {}
            }
        }
        assert_eq!(deltas, "第二问的答案");
        assert_eq!(ready, 1);
        let completed = journal(&worker, id, "codex.turn.completed");
        assert_eq!(completed.len(), 1);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&completed[0]).unwrap()["turn_id"],
            "B"
        );
    }
}

#[test]
fn codex_stop_persists_all_visible_deltas_without_publishing() {
    for suffix in [
        "",
        "\n⟦SB",
        "\n⟦SB1:17d4f30ac8ab0123⟧[\"隐藏候选",
        "\n⟦SB1:17d4f30ac8ab0123⟧[\"隐藏候选\"]⟦/SB1⟧",
    ] {
        let (mut worker, thread, user, _, _) = user_turn(HarnessKind::Codex);
        let id = &thread.id;
        let mut req = worker
            .prediction_request(true, &thread, "原始问题", &user)
            .unwrap();
        req.nonce = "17d4f30ac8ab0123".into();
        register_codex(&mut worker, id, TurnPrediction::new(Some(req)));
        let events = CoreEventReceiver {
            subscription: worker.subscriptions.subscribe(128),
        };
        worker.handle_codex_event(CodexEvent::ItemStarted {
            thread_id: "native".into(),
            turn_id: "t".into(),
            item: codex_answer(""),
        });
        for delta in ["正在", "分析具体原因", "，已找到三个问题", suffix] {
            worker.handle_codex_event(CodexEvent::AgentMessageDelta {
                thread_id: "native".into(),
                turn_id: "t".into(),
                item_id: "a".into(),
                delta: delta.into(),
            });
        }
        let seq = worker.db.get_latest_transcript_seq(id).unwrap().unwrap();
        worker.handle_command(UiCommand::StopTurn {
            thread_id: id.clone(),
        });
        assert!(!worker.prediction_tails.contains(id));
        let expected = "正在分析具体原因，已找到三个问题";
        let saved: String = worker
            .db
            .conn()
            .query_row(
                "SELECT payload_json FROM transcript_items WHERE thread_id=?1 AND item_seq=?2",
                rusqlite::params![id, seq],
                |row| row.get(0),
            )
            .unwrap();
        assert_clean(&saved);
        assert!(saved.contains(expected));
        let page = worker.db.load_transcript_tail(id, 20).unwrap();
        let replies: Vec<_> = page
            .items
            .iter()
            .filter(|row| matches!(&row.item, TranscriptItem::AssistantMessage { .. }))
            .collect();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].item_seq, seq);
        assert!(
            matches!(&replies[0].item, TranscriptItem::AssistantMessage {
                id, content, is_streaming: false, ..
            } if id == "a" && content == expected)
        );
        let result = worker
            .db
            .read_thread_result(id, 4096)
            .unwrap()
            .result
            .unwrap();
        assert_eq!(result.item_seq, seq);
        assert_eq!(result.content, expected);
        let mut visible = String::new();
        for event in events.drain_ready() {
            assert!(!matches!(event.event, CoreEvent::NextPromptsReady { .. }));
            if let CoreEvent::StreamTextDelta { delta, .. } = event.event {
                visible.push_str(&delta);
            }
        }
        assert_eq!(visible, expected);
    }
}

#[test]
fn agy_new_completion_identifies_reply_before_anonymous_owner_cancels() {
    exercise_agy_anonymous_owner_cancel(Some("old"));
}

#[test]
fn agy_anonymous_cancel_mid_json_drops_unconfirmed_candidate_after_new_completion() {
    exercise_agy_anonymous_owner_cancel(None);
}

fn exercise_agy_anonymous_owner_cancel(owner_id: Option<&str>) {
    let (mut worker, thread, _, agy, now) = user_turn(HarnessKind::Agy);
    let id = thread.id;
    worker.active_agy_turns.insert(id.clone(), agy);
    let events = CoreEventReceiver {
        subscription: worker.subscriptions.subscribe(128),
    };
    let text = |s: &str, message_id: Option<&str>| AgyEvent::SessionUpdate {
        session_id: "native".into(),
        update: AgySessionUpdate::AgentText {
            text: s.into(),
            message_id: message_id.map(str::to_owned),
        },
    };
    let done =
        |request_id, message_id: Option<&str>, stop_reason: &str| AgyEvent::PromptCompleted {
            request_id,
            session_id: "native".into(),
            stop_reason: stop_reason.into(),
            message_id: message_id.map(str::to_owned),
            usage: None,
            error: None,
        };
    worker.handle_agy_event(
        id.clone(),
        text("正文\n⟦SB1:17d4f30ac8ab0123⟧[\"隐藏", None),
    );
    worker.flush_agy_text_block(&id, now);
    worker
        .active_agy_turns
        .get_mut(&id)
        .unwrap()
        .in_flight_prompt_ids
        .insert(2);
    // Exercise an already concurrent pair, independently of dispatch serialization.
    worker.handle_agy_event(id.clone(), text("新回答", Some("new")));
    worker.handle_agy_event(id.clone(), text("候选", Some("old")));
    worker.handle_agy_event(id.clone(), done(2, Some("new"), "end_turn"));
    let mut streamed = String::new();
    for seq in events.drain_ready() {
        assert!(!matches!(seq.event, CoreEvent::NextPromptsReady { .. }));
        if let CoreEvent::StreamTextDelta { delta, .. } = seq.event {
            streamed.push_str(&delta);
        }
    }
    assert_eq!(streamed, "正文新回答");
    assert_eq!(worker.active_agy_turns[&id].unfinished_frames.len(), 1);
    worker.handle_agy_event(id.clone(), done(1, owner_id, "cancelled"));
    assert!(!worker.prediction_tails.contains(&id));
    let page = worker.db.load_transcript_tail(&id, 20).unwrap();
    let replies: Vec<_> = page
        .items
        .iter()
        .filter_map(|row| match &row.item {
            TranscriptItem::AssistantMessage { content, .. } => Some(content.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(replies, ["正文", "新回答"]);
    assert!(!worker.active_agy_turns.contains_key(&id));
    assert_eq!(
        worker
            .db
            .read_thread_result(&id, 4096)
            .unwrap()
            .result
            .unwrap()
            .content,
        "新回答"
    );
    assert_eq!(
        worker
            .db
            .get_transcript_item_native_message_id(&id, None)
            .unwrap()
            .as_deref(),
        Some("new")
    );
    assert!(!events.drain_ready().iter().any(|e| matches!(
        e.event,
        CoreEvent::StreamTextDelta { .. } | CoreEvent::NextPromptsReady { .. }
    )));
}
