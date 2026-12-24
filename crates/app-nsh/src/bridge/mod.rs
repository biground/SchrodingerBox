//! Core↔NSH 60 tok/s reactive bridge (`WO-200 §6.1–§6.3`).
//!
//! Architecture:
//! - Single explicit [`CoreIngress`] subscription established before startup commands.
//! - [`stream`]: 16 ms / 256 B local & 16 ms / 4096 B remote coalescers with channel isolation.
//! - [`recovery`]: sequence guard, forward-gap detection, and single-flight `Lagged` recovery.
//! - [`reducer`]: sole writer to `UiStore::model`, publishing dirty domains in one `batch`.
//! - [`dispatch`]: non-blocking command sender preserving backpressured payloads + `UiIntent` router.
//! - [`pump`]: zero-idle-redraw async event pump and live system tray command pump.

pub mod dispatch;
pub mod ingress;
pub mod pump;
pub mod recovery;
pub mod reducer;
pub mod stream;

pub use dispatch::{dispatch_core_command, handle_intent, retry_backpressured_commands};
pub use ingress::{CoreIngress, build_startup_commands, collect_local_hydration_ids};
pub use pump::{
    PUMP_BATCH_BUDGET, PUMP_MAX_BATCH_FRAMES, PUMP_YIELD_DELAY, PumpDriver, PumpStepOutcome,
    install_core_pump, spawn_event_pump, spawn_tray_pump,
};
pub use recovery::{PumpMetrics, RecoveryCoordinator, RecoveryStage, SeqCheck, SequenceTracker};
pub use reducer::{
    EffectRequest, apply_local_stream_flush, apply_remote_stream_flush, apply_ui_effect_immediate,
    reduce,
};
pub use stream::{
    LOCAL_STREAM_FLUSH_INTERVAL_MS, LOCAL_STREAM_MAX_BUFFERED_BYTES, LocalStreamCoalescer,
    LocalStreamFlush, REMOTE_STREAM_FLUSH_INTERVAL_MS, REMOTE_STREAM_MAX_BUFFERED_BYTES,
    RemoteStreamBatchState, RemoteStreamFlush, StreamDeltaKind,
};

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use nsh_core::element::create_root;
    use nsh_core::element::reactive::Runtime;
    use workbench_core::command::{CoreEvent, SequencedEvent, UiCommand};
    use workbench_core::control::SubscriberFrame;
    use workbench_core::layout::WindowChromeMode;
    use workbench_core::model::{
        DraftPayload, HarnessKind, InitialStoreSnapshot, SequencedTranscriptItem, StopTurnOutcome,
        ThreadRunState, ThreadSearchPage, ThreadSummary, ToolCallRecord, ToolPayload, ToolStatus,
        TranscriptItem, TranscriptPage, TurnMetrics, WorkbenchStore,
    };
    use workbench_core::theme::{ThemeMode, ToolCategory};

    use crate::store::UiStore;
    use crate::theme::UiPreferences;

    use super::*;

    fn make_test_ui_store(model: WorkbenchStore) -> UiStore {
        UiStore::new(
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
        )
    }

    fn make_active_thread_store(thread_id: &str) -> WorkbenchStore {
        let mut store = WorkbenchStore::empty_state();
        let mut thread = ThreadSummary {
            id: thread_id.to_owned(),
            workspace_id: "ws-1".to_owned(),
            title: "测试会话".to_owned(),
            harness: HarnessKind::Codex,
            native_session_id: None,
            model_id: None,
            thinking_level: None,
            state: ThreadRunState::Running {
                action_summary: "生成中".to_owned(),
            },
            updated_label: "刚刚".to_owned(),
            updated_at_ms: 1_700_000_000_000,
            turn_metrics: TurnMetrics::empty(),
            pending_interactions: Vec::new(),
            archived_history_pages: Vec::new(),
            transcript: vec![TranscriptItem::tool_call(ToolCallRecord {
                id: "tool-1".to_owned(),
                category: ToolCategory::Exec,
                tool_name: "shell".to_owned(),
                summary: "cargo check".to_owned(),
                status: ToolStatus::Running,
                line_count: None,
                duration_ms: None,
                payload: ToolPayload::Command {
                    command: "echo ok".to_owned(),
                    output: String::new(),
                    exit_code: None,
                    cwd: None,
                },
                expanded: false,
            })],
            total_transcript_items: 1,
            earliest_loaded_seq: Some(1),
            latest_loaded_seq: Some(1),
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
        thread
            .transcript
            .push(TranscriptItem::assistant("msg-stream-1", "", "刚刚", true));
        store.threads.push(thread);
        store.active_thread_id = Some(thread_id.to_owned());
        store
    }

    #[test]
    fn sixty_tps_stream_coalescing_matches_sync_reference_byte_for_byte() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        let thread_id = "thr-60tps";
        let ui_batched = make_test_ui_store(make_active_thread_store(thread_id));
        let ui_sync = make_test_ui_store(make_active_thread_store(thread_id));

        let mut events: Vec<CoreEvent> = Vec::with_capacity(1200);
        // 1) 400 mixed ASCII + CJK + emoji assistant deltas
        let chunks = ["你好", "world", "🚀", "，继续输出 ", "Rust/NSH ", "段落\n"];
        for i in 0..400usize {
            events.push(CoreEvent::StreamTextDelta {
                thread_id: thread_id.to_owned(),
                item_id: "msg-stream-1".to_owned(),
                delta: format!("{}#{i} ", chunks[i % chunks.len()]),
            });
        }
        // 2) 300 reasoning deltas (alternating summary & detail, must stay isolated from prose)
        for i in 0..300usize {
            events.push(CoreEvent::ReasoningDelta {
                thread_id: thread_id.to_owned(),
                item_id: "reason-1".to_owned(),
                delta: if i % 50 == 0 {
                    format!("阶段{i}\n")
                } else {
                    format!("推演{i} ")
                },
                is_summary: i % 50 == 0,
            });
        }
        // 3) 350 tool output deltas
        for i in 0..350usize {
            events.push(CoreEvent::ToolOutputDelta {
                thread_id: thread_id.to_owned(),
                item_id: "tool-1".to_owned(),
                delta: format!("line-{i}\n"),
            });
        }
        // 4) Final assistant deltas followed immediately by Upsert + TurnStopped (must flush first)
        for i in 0..50usize {
            events.push(CoreEvent::StreamTextDelta {
                thread_id: thread_id.to_owned(),
                item_id: "msg-stream-1".to_owned(),
                delta: format!("尾段{i}"),
            });
        }
        let mut final_thread = make_active_thread_store(thread_id).threads.remove(0);
        final_thread.state = ThreadRunState::Completed;
        events.push(CoreEvent::TurnStopped {
            updated_thread: final_thread,
            outcome: StopTurnOutcome {
                thread_id: thread_id.to_owned(),
                notice_index: 2,
                notice_id: "notice-stop".to_owned(),
                stopped_streaming_items: 1,
                interrupted_tool_indices: Vec::new(),
            },
            notice_item: SequencedTranscriptItem {
                item_seq: 999,
                item: TranscriptItem::assistant("notice-stop", "回合结束", "刚刚", false),
            },
        });

        // Reference: apply every event synchronously one by one without batching.
        {
            let mut dirty = crate::store::DirtyFlags::default();
            let mut effects = Vec::new();
            for ev in events.iter().cloned() {
                reduce(&ui_sync, ev, &mut dirty, &mut effects);
            }
        }

        // Subject under test: feed through PumpDriver at simulated 60 tok/s (16 ms ticks).
        let mut driver = PumpDriver::new();
        let mut now_ms = 0u64;
        for (idx, ev) in events.into_iter().enumerate() {
            let seq = (idx as u64) + 1;
            let _ = driver.process_frames(
                &ui_batched,
                vec![SubscriberFrame::Event(SequencedEvent { seq, event: ev })],
                now_ms,
            );
            now_ms += 4;
            if idx % 4 == 0 {
                let _ = driver.poll_tail_flush(&ui_batched, now_ms);
            }
        }
        // Final tail flush check: TurnStopped already flushed everything.
        assert!(!driver.has_pending_stream());

        let metrics = *ui_batched.metrics.borrow();
        assert_eq!(metrics.received, 1101);
        assert_eq!(metrics.accepted, 1101);
        assert_eq!(metrics.duplicate, 0);
        assert_eq!(metrics.gap, 0);
        assert_eq!(metrics.lagged, 0);
        assert_eq!(metrics.last_applied, 1101);
        assert_eq!(metrics.pending_bytes, 0);

        let batched_thread = &ui_batched.model.borrow().threads[0];
        let sync_thread = &ui_sync.model.borrow().threads[0];
        assert_eq!(
            batched_thread.transcript.len(),
            sync_thread.transcript.len()
        );
        for (a, b) in batched_thread
            .transcript
            .iter()
            .zip(sync_thread.transcript.iter())
        {
            assert_eq!(
                a, b,
                "batched transcript item must match sync reference byte-for-byte"
            );
        }

        owner.dispose();
    }

    #[test]
    fn lagged_recovery_flushes_prefix_requires_ack_before_commands_and_preserves_unsaved_draft() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        let thread_id = "thr-lag";
        let mut model = make_active_thread_store(thread_id);
        // Simulate local unsaved draft edit (version = 2) that MUST survive stale snapshot.
        let _ = model.set_draft_text(Some(thread_id), "未落库草稿 v1".to_owned());
        let local_draft =
            model.set_draft_text(Some(thread_id), "未落库草稿 v2（受保护）".to_owned());
        assert_eq!(local_draft.version, 2);

        let mut prefs = UiPreferences::default();
        prefs.pinned_threads.insert("local:thr-pin".to_owned());
        let ui = UiStore::new(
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
        );

        let mut driver = PumpDriver::new();

        // Prefix delta arrives before Lagged sentinel (buffered, not yet flushed by timer).
        let outcome = driver.process_frames(
            &ui,
            vec![
                SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::StreamTextDelta {
                        thread_id: thread_id.to_owned(),
                        item_id: "msg-stream-1".to_owned(),
                        delta: "前缀保留".to_owned(),
                    },
                }),
                SubscriberFrame::Lagged { missed_from_seq: 2 },
            ],
            0,
        );

        // Prefix MUST be flushed before handling Lagged.
        assert!(!driver.has_pending_stream());
        let assistant_text = match &ui.model.borrow().threads[0].transcript[1] {
            TranscriptItem::AssistantMessage { content, .. } => content.clone(),
            other => panic!("expected assistant message, got {other:?}"),
        };
        assert_eq!(assistant_text, "前缀保留");

        // Must request `ack_resync()` strictly before issuing `LoadInitialState`.
        assert!(outcome.needs_ack_resync);
        assert_eq!(outcome.post_ack_commands.len(), 1);
        assert!(matches!(
            outcome.post_ack_commands[0],
            UiCommand::LoadInitialState { .. }
        ));
        assert_eq!(ui.metrics.borrow().lagged, 1);
        assert_eq!(driver.recovery.last_missed_from_seq, Some(2));
        assert_eq!(ui.metrics.borrow().resync_generation, 1);

        // Snapshot arrives with STALE draft version = 1 -> local version = 2 MUST be preserved!
        let mut stale_drafts = BTreeMap::new();
        stale_drafts.insert(
            Some(thread_id.to_owned()),
            DraftPayload {
                draft_key: thread_id.to_owned(),
                text: "旧快照草稿 v1".to_owned(),
                references: Vec::new(),
                annotations: Vec::new(),
                images: Vec::new(),
                files: Vec::new(),
                version: 1,
            },
        );
        let snapshot = InitialStoreSnapshot {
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
            draft_payloads: stale_drafts,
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
        };

        let after_init = driver.process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 10,
                event: CoreEvent::InitialStateLoaded(snapshot),
            })],
            20,
        );
        // Local unsaved draft v2 MUST remain untouched.
        assert_eq!(
            ui.model.borrow().draft_payload_for(Some(thread_id)).text,
            "未落库草稿 v2（受保护）"
        );
        // Single-flight recovery next step: HydratePinnedThreads.
        assert!(!after_init.needs_ack_resync);
        assert!(
            after_init
                .commands
                .iter()
                .any(|c| matches!(c, UiCommand::HydratePinnedThreads { .. }))
        );

        // HydratePinnedThreads completes -> next step: SelectThread reload.
        let after_hydrate = driver.process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 11,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: Vec::new(),
                },
            })],
            30,
        );
        assert!(after_hydrate.commands.iter().any(|c| matches!(
            c,
            UiCommand::SelectThread { thread_id: t, .. } if t == thread_id
        )));

        // Forward seq jump without Lagged MUST NOT set `needs_ack_resync`!
        let gap_outcome = driver.process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 15,
                event: CoreEvent::ThreadSelected {
                    thread: make_active_thread_store(thread_id).threads.remove(0),
                    tail_page: TranscriptPage {
                        thread_id: thread_id.to_owned(),
                        items: Vec::new(),
                        total_items: 0,
                        earliest_seq: None,
                        latest_seq: None,
                        has_more: false,
                        has_newer: false,
                        payload_blobs: Vec::new(),
                    },
                    draft: None,
                    usage: None,
                },
            })],
            40,
        );
        assert!(!gap_outcome.needs_ack_resync);
        assert!(ui.metrics.borrow().gap >= 1);

        owner.dispose();
    }
}
