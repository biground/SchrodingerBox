use super::super::*;
use super::agy::{FixedAgyStatus, agy_worker_with_active_turn};
use crate::peer::{matches_remote_thread_index_filter, matches_remote_thread_view_filter};

fn exercise_turn(harness: HarnessKind, concurrent: bool) {
    let (mut worker, thread, now) = agy_worker_with_active_turn();
    let mut agy = worker.active_agy_turns.remove(&thread.id).unwrap();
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
    let req = worker
        .prediction_request(true, &thread, "原始问题", &user)
        .unwrap();
    let raw = format!("正文\n⟦SB1:{}⟧[\"查看详细日志\"]⟦/SB1⟧", req.nonce);
    let chunks = ["正文\n⟦S", raw.strip_prefix("正文\n⟦S").unwrap()];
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
            worker
                .native_to_local_thread
                .insert("native".into(), id.clone());
            worker.active_turns.insert(
                id.clone(),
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
                    last_elapsed_secs: 0,
                    last_action_summary: String::new(),
                    turn_metrics: TurnMetrics::empty(),
                    prediction,
                    in_flight_reasoning: HashMap::new(),
                    in_flight_tool_output: HashMap::new(),
                    pending_file_previews: HashMap::new(),
                    confirmed_file_changes: vec![],
                },
            );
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
    assert_eq!(streamed, "正文");
    assert_eq!(tails, [true, false]);
    assert_eq!(ready, if concurrent { 0 } else { 1 });
    let page = worker.db.load_transcript_tail(&id, 20).unwrap();
    let mut replies = 0;
    for entry in page.items {
        let json = serde_json::to_string(&entry.item).unwrap();
        assert!(!json.contains("SB1") && !json.contains("查看详细日志"));
        if let TranscriptItem::AssistantMessage { content, .. } = entry.item {
            assert_eq!(content, "正文");
            replies += 1;
        }
    }
    assert_eq!(replies, 1);
}

#[test]
fn codex_snapshot_and_deltas_remain_clean() {
    exercise_turn(HarnessKind::Codex, false);
}

#[test]
fn pi_snapshots_and_agent_end_remain_clean() {
    exercise_turn(HarnessKind::Pi, false);
}

#[test]
fn agy_only_publishes_for_a_single_settled_prompt() {
    exercise_turn(HarnessKind::Agy, false);
    exercise_turn(HarnessKind::Agy, true);
}
