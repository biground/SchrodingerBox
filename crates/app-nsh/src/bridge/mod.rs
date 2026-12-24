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

pub use dispatch::{
    GRACEFUL_EXIT_CORE_JOIN_WAIT_MS, GRACEFUL_EXIT_DRAFT_WAIT_MS,
    MAX_IDEMPOTENT_BACKPRESSURE_RETRIES, MAX_MUTATING_BACKPRESSURE_RETRIES, apply_draft_mutation,
    begin_graceful_quit, dispatch_core_command, flush_all_dirty_drafts, handle_intent,
    is_idempotent_command, retry_backpressured_commands, retry_exhausted_commands,
};
pub use ingress::{
    CoreIngress, INITIAL_SNAPSHOT_TIMEOUT, build_startup_commands, collect_local_hydration_ids,
};
pub use pump::{
    BACKPRESSURE_RETRY_DELAY, PUMP_BATCH_BUDGET, PUMP_MAX_BATCH_FRAMES, PUMP_YIELD_DELAY,
    PumpDriver, PumpStepOutcome, evaluate_initial_snapshot_watchdog, install_core_pump,
    spawn_event_pump, spawn_tray_pump,
};
pub use recovery::{
    PumpMetrics, RecoveryCommand, RecoveryCoordinator, RecoveryStage, RecoveryTarget, SeqCheck,
    SequenceTracker,
};
pub use reducer::{
    EffectRequest, StreamFlushOutcome, apply_local_stream_flush, apply_remote_stream_flush,
    apply_ui_effect_immediate, reduce,
};
pub use stream::{
    LOCAL_STREAM_FLUSH_INTERVAL_MS, LOCAL_STREAM_MAX_BUFFERED_BYTES, LocalStreamCoalescer,
    LocalStreamFlush, REMOTE_STREAM_FLUSH_INTERVAL_MS, REMOTE_STREAM_MAX_BUFFERED_BYTES,
    RemoteStreamBatchState, RemoteStreamFlush, StreamDeltaKind,
};

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::rc::Rc;
    use std::sync::{Mutex, MutexGuard};

    use nsh_core::element::create_root;
    use nsh_core::element::reactive::Runtime;
    use nsh_core::prelude::effect;
    use workbench_core::command::{
        CommandSendError, CoreEvent, SendDisposition, SequencedEvent, UiCommand,
    };
    use workbench_core::control::SubscriberFrame;
    use workbench_core::layout::WindowChromeMode;
    use workbench_core::model::{
        ApprovalDetail, ApprovalTargetKind, DraftAnnotation, DraftPayload, FilePathAttachment,
        HarnessKind, InitialStoreSnapshot, InteractionCard, InteractionPayload,
        InteractionResolution, LocalSessionImportOutcome, LocalSessionScanSummary,
        PendingInteractionKind, PendingInteractionRef, SequencedTranscriptItem, StopTurnOutcome,
        ThreadReference, ThreadRunState, ThreadSearchPage, ThreadSummary, ToolCallRecord,
        ToolPayload, ToolStatus, TranscriptItem, TranscriptPage, TurnMetrics, WorkbenchStore,
    };
    use workbench_core::peer::{
        IssuedPairingCode, PairingPayload, PeerCapabilities, PeerPermissionGrant, RemoteDirEntry,
        RemoteThreadSummary, RemoteThreadViewUpdate,
    };
    use workbench_core::process::ProcessTreeTelemetry;
    use workbench_core::theme::{ThemeMode, ToolCategory};

    use crate::contracts::{
        DraftMutation, DraftSubmitSource, LatencyFlushKind, OverlayDismissTarget, PageConsumer,
        QUEUED_SUBMIT_ORIGIN_PREFIX, ReviewSubTab, RightPanelRoute, SearchConsumer,
        SendDraftPayload, ToastActionIntent, UiIntent, UiPreferencePatch,
        reset_render_latency_telemetry, take_render_latency_samples,
    };
    use crate::store::{BackpressuredCommand, Origin, RowKey, UiStore};
    use crate::theme::{UiPreferences, current_ui_preferences, preferences::update_ui_preferences};

    use super::dispatch::{
        build_submit_command, dispatch_core_command_with, retry_backpressured_with,
    };
    use super::*;

    static PREFS_TEST_LOCK: Mutex<()> = Mutex::new(());

    struct PrefsTestGuard {
        _lock: MutexGuard<'static, ()>,
        saved: UiPreferences,
    }

    impl PrefsTestGuard {
        fn with_prefs(prefs: UiPreferences) -> Self {
            let lock = PREFS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let saved = current_ui_preferences();
            update_ui_preferences(|slot| *slot = prefs);
            Self { _lock: lock, saved }
        }
    }

    impl Drop for PrefsTestGuard {
        fn drop(&mut self) {
            let restore = self.saved.clone();
            update_ui_preferences(|slot| *slot = restore);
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
        let _prefs_guard = PrefsTestGuard::with_prefs(prefs.clone());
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
            outcome.post_ack_commands[0].command,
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
                .recovery_commands
                .iter()
                .any(|c| matches!(c.command, UiCommand::HydratePinnedThreads { .. }))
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
        assert!(after_hydrate.recovery_commands.iter().any(|c| matches!(
            &c.command,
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

    #[test]
    fn p1_1_background_mode_workbench_open_toggles_cleanly_on_hide_and_reopen() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        let ui = UiStore::new(
            WorkbenchStore::empty_state(),
            None,
            UiPreferences::default(),
            ThemeMode::Dark,
            WindowChromeMode::Native,
            1440.0,
            900.0,
            false,
            None,
            true,
            false,
        );
        assert!(ui.signals.workbench_open.get_untracked());
        assert!(!ui.signals.main_window_hidden.get_untracked());

        // Simulating background-mode close hides workbench without setting explicit quit.
        ui.signals.workbench_open.set(false);
        ui.signals.main_window_hidden.set(true);
        assert!(!ui.signals.workbench_open.get_untracked());
        assert!(ui.signals.main_window_hidden.get_untracked());

        // Simulating tray OpenWorkbench restores `workbench_open = true`.
        ui.signals.main_window_hidden.set(false);
        ui.signals.workbench_open.set(true);
        assert!(ui.signals.workbench_open.get_untracked());
        assert!(!ui.signals.main_window_hidden.get_untracked());

        owner.dispose();
    }

    #[test]
    fn p1_2_remote_open_and_stream_deltas_in_same_batch_preserve_all_tokens() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        let ui = make_test_ui_store(WorkbenchStore::empty_state());
        let mut driver = PumpDriver::new();

        let host_id = "peer-a".to_owned();
        let thread_id = "rem-thr-1".to_owned();
        let summary = RemoteThreadSummary {
            host_id: host_id.clone(),
            shared_workspace_id: "sw-1".to_owned(),
            thread_id: thread_id.clone(),
            title: "远程会话".to_owned(),
            harness: HarnessKind::Codex,
            model_id: None,
            thinking_level: None,
            state: ThreadRunState::Running {
                action_summary: "输出中".to_owned(),
            },
            updated_label: "刚刚".to_owned(),
            updated_at_ms: 1_700_000_000_000,
            total_transcript_items: 1,
            parent_thread_id: None,
            delegation_request_id: None,
            delegation_phase: None,
            pending_interaction_count: 0,
        };
        let snapshot = TranscriptPage {
            thread_id: thread_id.clone(),
            items: vec![SequencedTranscriptItem {
                item_seq: 1,
                item: TranscriptItem::assistant("rem-msg-1", "", "刚刚", true),
            }],
            total_items: 1,
            earliest_seq: Some(1),
            latest_seq: Some(1),
            has_more: false,
            has_newer: false,
            payload_blobs: Vec::new(),
        };

        // Feed RemoteThreadOpened + StreamTextDelta + ReasoningDelta in the EXACT same batch!
        let _ = driver.process_frames(
            &ui,
            vec![
                SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host_id.clone(),
                        thread: summary,
                        snapshot,
                        pending_interactions: Vec::new(),
                        subscription_id: 7,
                    },
                }),
                SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::RemoteThreadUpdated {
                        host_id: host_id.clone(),
                        thread_id: thread_id.clone(),
                        update: RemoteThreadViewUpdate::StreamTextDelta {
                            item_id: "rem-msg-1".to_owned(),
                            delta: "同批第1段 ".to_owned(),
                        },
                        latest_seq: Some(1),
                    },
                }),
                SubscriberFrame::Event(SequencedEvent {
                    seq: 3,
                    event: CoreEvent::RemoteThreadUpdated {
                        host_id: host_id.clone(),
                        thread_id: thread_id.clone(),
                        update: RemoteThreadViewUpdate::StreamTextDelta {
                            item_id: "rem-msg-1".to_owned(),
                            delta: "同批第2段".to_owned(),
                        },
                        latest_seq: Some(1),
                    },
                }),
            ],
            0,
        );
        // Trigger 16ms tail flush.
        assert!(driver.poll_tail_flush(&ui, 20));
        assert!(!driver.has_pending_stream());

        let model = ui.model.borrow();
        let remote = model
            .active_remote_thread
            .as_ref()
            .expect("remote view must be open");
        let text = match &remote.thread.transcript[0] {
            TranscriptItem::AssistantMessage { content, .. } => content.as_str(),
            other => panic!("expected remote assistant item, got {other:?}"),
        };
        assert_eq!(text, "同批第1段 同批第2段");
        assert_eq!(ui.metrics.borrow().last_applied, 3);

        owner.dispose();
    }

    #[test]
    fn p1_3_non_resident_stream_flush_marks_needs_page_reload_without_advancing_last_applied() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        let ui = make_test_ui_store(WorkbenchStore::empty_state());
        let mut driver = PumpDriver::new();

        // Stream delta arrives for a local thread that is NOT resident in WorkbenchStore.
        let _ = driver.process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 1,
                event: CoreEvent::StreamTextDelta {
                    thread_id: "non-resident-thr".to_owned(),
                    item_id: "msg-x".to_owned(),
                    delta: "x".repeat(300), // exceeds 256B threshold -> immediate flush attempt
                },
            })],
            0,
        );

        assert!(
            ui.needs_page_reload
                .borrow()
                .contains(&(Origin::Local, "non-resident-thr".to_owned()))
        );
        assert_eq!(ui.metrics.borrow().last_applied, 0);
        assert_eq!(ui.metrics.borrow().committed_chunks, 0);

        owner.dispose();
    }

    #[test]
    fn p1_4_lagged_isolates_affected_domain_deltas_and_unblocks_on_thread_switch() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());
        let ui = make_test_ui_store(make_active_thread_store("thr-a"));
        let mut driver = PumpDriver::new();

        // Lagged enters AwaitingInitialState and isolates post-lag deltas on `thr-a`.
        let lag_out =
            driver.process_frames(&ui, vec![SubscriberFrame::Lagged { missed_from_seq: 5 }], 0);
        assert!(lag_out.needs_ack_resync);
        assert!(matches!(
            driver.recovery.stage,
            RecoveryStage::AwaitingInitialState {
                missed_from_seq: Some(5),
                ..
            }
        ));

        // Delta arriving before InitialStateLoaded MUST be isolated (not stacked onto stale text).
        let _ = driver.process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 10,
                event: CoreEvent::StreamTextDelta {
                    thread_id: "thr-a".to_owned(),
                    item_id: "msg-stream-1".to_owned(),
                    delta: "stale-delta".to_owned(),
                },
            })],
            5,
        );
        assert_eq!(ui.metrics.borrow().isolated_during_recovery, 1);
        // Post-lag baseline accepted seq=10 without a false forward gap.
        assert_eq!(ui.metrics.borrow().gap, 0);

        // InitialStateLoaded advances straight to AwaitingActiveThreadReload (no pinned threads).
        let _ = driver.process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 11,
                event: CoreEvent::InitialStateLoaded(empty_initial_snapshot()),
            })],
            10,
        );
        assert!(matches!(
            driver.recovery.stage,
            RecoveryStage::AwaitingActiveThreadReload { .. }
        ));

        // User switches to a DIFFERENT thread `thr-b` while awaiting `thr-a`:
        // 1. A stale snapshot for `thr-a` AFTER updating user target to `thr-b` must NOT unblock.
        driver
            .recovery
            .update_user_target(Some("thr-b".to_owned()), None);
        let _ = driver.process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 12,
                event: CoreEvent::ThreadSelected {
                    thread: make_active_thread_store("thr-a").threads.remove(0),
                    tail_page: TranscriptPage {
                        thread_id: "thr-a".to_owned(),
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
            14,
        );
        assert!(driver.recovery.is_recovering());

        // 2. Snapshot for the NEW user target `thr-b` lifts isolation cleanly (`F4`).
        let _ = driver.process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 13,
                event: CoreEvent::ThreadSelected {
                    thread: make_active_thread_store("thr-b").threads.remove(0),
                    tail_page: TranscriptPage {
                        thread_id: "thr-b".to_owned(),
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
            15,
        );
        assert_eq!(driver.recovery.stage, RecoveryStage::Idle);

        owner.dispose();
    }

    #[test]
    fn p1_5_graceful_quit_seals_new_commands_and_flushes_buffered_streams() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        let ui = Rc::new(make_test_ui_store(make_active_thread_store("thr-quit")));
        let driver = Rc::new(RefCell::new(PumpDriver::new()));

        // Buffer a short delta (<256B, not yet flushed).
        let _ = driver.borrow_mut().process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 1,
                event: CoreEvent::StreamTextDelta {
                    thread_id: "thr-quit".to_owned(),
                    item_id: "msg-stream-1".to_owned(),
                    delta: "退出前尾段".to_owned(),
                },
            })],
            0,
        );
        assert!(driver.borrow().has_pending_stream());

        {
            let drv_c = Rc::clone(&driver);
            let ui_c = Rc::clone(&ui);
            *ui.pump_flush_hook.borrow_mut() = Some(Rc::new(move || {
                let mut dirty = crate::store::DirtyFlags::default();
                drv_c.borrow_mut().flush_all_streams(&ui_c, &mut dirty);
                ui_c.commit_dirty(&dirty);
            }));
        }

        begin_graceful_quit(&ui, false);
        assert!(*ui.shutdown_closing.borrow());
        assert!(!driver.borrow().has_pending_stream());
        let text = match &ui.model.borrow().threads[0].transcript[1] {
            TranscriptItem::AssistantMessage { content, .. } => content.clone(),
            other => panic!("expected assistant item, got {other:?}"),
        };
        assert_eq!(text, "退出前尾段");

        // Subsequent non-save commands are rejected once closing has begun.
        let res = dispatch_core_command(&ui, UiCommand::SampleMemoryTelemetry);
        assert!(matches!(res, Err(CommandSendError::Disconnected)));

        owner.dispose();
    }

    #[test]
    fn p1_6_backpressure_retry_respects_idempotent_vs_mutating_bounds_in_fifo_order() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        assert!(is_idempotent_command(&UiCommand::SampleMemoryTelemetry));
        assert!(!is_idempotent_command(&UiCommand::SetBackgroundHostMode {
            enabled: true
        }));

        let ui = make_test_ui_store(WorkbenchStore::empty_state());
        ui.pending_backpressure
            .borrow_mut()
            .push(BackpressuredCommand {
                command: UiCommand::SampleMemoryTelemetry,
                idempotent: true,
                attempts: MAX_IDEMPOTENT_BACKPRESSURE_RETRIES,
            });
        ui.pending_backpressure
            .borrow_mut()
            .push(BackpressuredCommand {
                command: UiCommand::SetBackgroundHostMode { enabled: true },
                idempotent: false,
                attempts: 0,
            });

        // First retry drops the already-exhausted idempotent command and delivers the mutating one.
        let mut delivered = Vec::new();
        let sent = retry_backpressured_with(&ui, |cmd| {
            delivered.push(cmd.kind_name());
            Ok(SendDisposition::Queued)
        });
        assert_eq!(sent, 1);
        assert_eq!(delivered, vec!["SetBackgroundHostMode"]);
        assert!(ui.pending_backpressure.borrow().is_empty());

        // Exhausting a mutating command surfaces an error Toast.
        ui.pending_backpressure
            .borrow_mut()
            .push(BackpressuredCommand {
                command: UiCommand::SetBackgroundHostMode { enabled: false },
                idempotent: false,
                attempts: MAX_MUTATING_BACKPRESSURE_RETRIES,
            });
        let sent2 = retry_backpressured_with(&ui, |_| Ok(SendDisposition::Queued));
        assert_eq!(sent2, 0);
        assert!(ui.toast.borrow().is_visible());

        owner.dispose();
    }

    #[test]
    fn p1_7_update_preferences_syncs_authoritative_store_and_survives_initial_state_loaded() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());
        let ui = make_test_ui_store(WorkbenchStore::empty_state());

        let mut updated = UiPreferences::default();
        updated.humorous_process_copy = false;
        updated.pinned_threads.insert("local:thr-keep".to_owned());
        handle_intent(&ui, UiIntent::UpdatePreferences(Box::new(updated)));

        // Single authoritative store in `theme/preferences.rs` MUST reflect the update immediately.
        assert!(!current_ui_preferences().humorous_process_copy);
        assert!(
            current_ui_preferences()
                .pinned_threads
                .contains("local:thr-keep")
        );

        // Subsequent `InitialStateLoaded` MUST NOT clobber the authoritative preferences.
        let mut driver = PumpDriver::new();
        let _ = driver.process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 1,
                event: CoreEvent::InitialStateLoaded(empty_initial_snapshot()),
            })],
            0,
        );
        assert!(!ui.preferences.get_untracked().humorous_process_copy);
        assert!(
            ui.preferences
                .get_untracked()
                .pinned_threads
                .contains("local:thr-keep")
        );

        owner.dispose();
    }

    #[test]
    fn p1_8_transient_payloads_reveal_annotation_observers_and_row_disposal() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        let ui = make_test_ui_store(make_active_thread_store("thr-obs"));

        // Lazy RowSlot creation: unvisited history row has no eager slot until `ensure_slot`.
        assert!(
            ui.rows
                .borrow()
                .get_slot(&RowKey::local("thr-obs", "msg-stream-1"))
                .is_none()
        );
        let _ = ui
            .rows
            .borrow_mut()
            .ensure_slot(RowKey::local("thr-obs", "msg-stream-1"));
        assert!(
            ui.rows
                .borrow()
                .get_slot(&RowKey::local("thr-obs", "msg-stream-1"))
                .is_some()
        );

        // Register Stage 2 event observer and intent handler without modifying 205 parent files.
        let observed_events = Rc::new(RefCell::new(0usize));
        let obs_c = Rc::clone(&observed_events);
        ui.event_observers
            .register("test_observer", move |_ui, _ev| {
                *obs_c.borrow_mut() += 1;
            });
        let custom_hits = Rc::new(RefCell::new(Vec::<String>::new()));
        let hits_c = Rc::clone(&custom_hits);
        ui.intent_handlers
            .register("test_handler", move |_ui, intent| {
                if let UiIntent::Custom { action, .. } = intent {
                    hits_c.borrow_mut().push(action.clone());
                    true
                } else {
                    false
                }
            });

        let mut driver = PumpDriver::new();
        let _ = driver.process_frames(
            &ui,
            vec![
                SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::PairingCodeGenerated(IssuedPairingCode {
                        code: "wbpair1:demo".to_owned(),
                        payload: PairingPayload {
                            version: 1,
                            host_id: "h1".to_owned(),
                            display_name: "Host".to_owned(),
                            cert_sha256: "abc".to_owned(),
                            endpoints: vec!["127.0.0.1:1".to_owned()],
                            relay_url: None,
                            expires_at_ms: 999,
                            nonce: "n1".to_owned(),
                        },
                    }),
                }),
                SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::PermissionedPairingCodeGenerated {
                        invite_id: "inv-1".to_owned(),
                        code: "wbpair2:demo".to_owned(),
                        expires_at_ms: 1234,
                        grant_digest: "sha256:x".to_owned(),
                    },
                }),
                SubscriberFrame::Event(SequencedEvent {
                    seq: 3,
                    event: CoreEvent::PeerGrantsLoaded {
                        grants: vec![PeerPermissionGrant {
                            peer_id: "p1".to_owned(),
                            grant_id: "g1".to_owned(),
                            bound_fp: "fp".to_owned(),
                            version: 1,
                            source_invite_id: None,
                            allowed_workspace_ids: Vec::new(),
                            allowed_harnesses: Vec::new(),
                            allowed_models: BTreeMap::new(),
                            capabilities: PeerCapabilities::default(),
                            expires_at_ms: None,
                            revoked_at_ms: None,
                            updated_at_ms: 100,
                        }],
                    },
                }),
                SubscriberFrame::Event(SequencedEvent {
                    seq: 4,
                    event: CoreEvent::RemoteWorkspaceDirLoaded {
                        host_id: "h1".to_owned(),
                        shared_workspace_id: "sw-1".to_owned(),
                        relative_path: "src".to_owned(),
                        entries: vec![RemoteDirEntry {
                            name: "main.rs".to_owned(),
                            relative_path: "src/main.rs".to_owned(),
                            is_dir: false,
                            size_bytes: Some(42),
                        }],
                    },
                }),
                SubscriberFrame::Event(SequencedEvent {
                    seq: 5,
                    event: CoreEvent::RemoteWorkspaceFileLoaded {
                        host_id: "h1".to_owned(),
                        shared_workspace_id: "sw-1".to_owned(),
                        relative_path: "src/main.rs".to_owned(),
                        content: "fn main() {}".to_owned(),
                        total_bytes: 12,
                        truncated: false,
                        is_binary: false,
                    },
                }),
                SubscriberFrame::Event(SequencedEvent {
                    seq: 6,
                    event: CoreEvent::ThreadDescendantCount {
                        thread_id: "thr-obs".to_owned(),
                        active_descendant_count: 3,
                    },
                }),
                SubscriberFrame::Event(SequencedEvent {
                    seq: 7,
                    event: CoreEvent::LocalSessionsScanned(LocalSessionScanSummary {
                        sessions: Vec::new(),
                        skipped_count: 1,
                        skipped_samples: vec!["bad.jsonl".to_owned()],
                    }),
                }),
                SubscriberFrame::Event(SequencedEvent {
                    seq: 8,
                    event: CoreEvent::NextPromptsReady {
                        thread_id: "thr-obs".to_owned(),
                        user_item_id: "u1".to_owned(),
                        user_item_seq: 1,
                        candidates: vec!["继续".to_owned()],
                    },
                }),
                SubscriberFrame::Event(SequencedEvent {
                    seq: 9,
                    event: CoreEvent::PredictionTailPending {
                        thread_id: "thr-obs".to_owned(),
                        pending: true,
                    },
                }),
                SubscriberFrame::Event(SequencedEvent {
                    seq: 10,
                    event: CoreEvent::ThreadArchived {
                        root_thread_id: "thr-obs".to_owned(),
                        archived_thread_ids: vec!["thr-obs".to_owned()],
                        archived_threads: Vec::new(),
                        native_archive_synced_count: 1,
                    },
                }),
            ],
            0,
        );

        let tr = ui.transient.borrow();
        assert_eq!(
            tr.last_pairing_code.as_ref().map(|c| c.code.as_str()),
            Some("wbpair1:demo")
        );
        assert_eq!(
            tr.last_permissioned_pairing_code
                .as_ref()
                .map(|c| c.invite_id.as_str()),
            Some("inv-1")
        );
        assert_eq!(tr.peer_grants.len(), 1);
        assert_eq!(
            tr.remote_workspace_dir.as_ref().map(|d| d.entries.len()),
            Some(1)
        );
        assert_eq!(
            tr.remote_workspace_file
                .as_ref()
                .map(|f| f.content.as_str()),
            Some("fn main() {}")
        );
        assert_eq!(tr.thread_descendant_counts.get("thr-obs"), Some(&3));
        assert_eq!(
            tr.last_local_sessions_scan
                .as_ref()
                .map(|s| s.skipped_count),
            Some(1)
        );
        assert_eq!(
            tr.next_prompts.as_ref().map(|n| n.candidates.len()),
            Some(1)
        );
        assert_eq!(tr.prediction_tail_pending.get("thr-obs"), Some(&true));
        drop(tr);

        assert_eq!(*observed_events.borrow(), 10);
        // ThreadArchived MUST dispose the archived thread's RowSlot (`P2`).
        assert!(
            ui.rows
                .borrow()
                .get_slot(&RowKey::local("thr-obs", "msg-stream-1"))
                .is_none()
        );

        // RevealAnnotation preserves full payload in `pending_reveal_annotation` (`P1-8`, `F5`).
        handle_intent(
            &ui,
            UiIntent::RevealAnnotation {
                host_id: Some("peer-1".to_owned()),
                thread_id: "thr-obs".to_owned(),
                item_id: "msg-1".to_owned(),
                annotation_id: "ann-42".to_owned(),
            },
        );
        let req = ui
            .signals
            .pending_reveal_annotation
            .get_untracked()
            .expect("pending reveal annotation must be populated");
        assert_eq!(req.host_id.as_deref(), Some("peer-1"));
        assert_eq!(req.thread_id, "thr-obs");
        assert_eq!(req.item_id, "msg-1");
        assert_eq!(req.annotation_id, "ann-42");

        // Typed ToastActionIntent + Custom intent dispatch (`P1-8` + `P2`).
        ui.signals.toast_action.set(Some(ToastActionIntent::Custom {
            domain: "annotations",
            action: "jump-next".to_owned(),
        }));
        handle_intent(&ui, UiIntent::InvokeToastAction);
        assert_eq!(custom_hits.borrow().as_slice(), &["jump-next"]);

        owner.dispose();
    }

    #[test]
    fn p1_r2_1_same_batch_snapshot_and_trailing_deltas_are_not_isolated_and_preserve_generations() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());
        let thread_id = "thr-same-batch";
        let ui = make_test_ui_store(make_active_thread_store(thread_id));
        let mut driver = PumpDriver::new();

        // Enter Lagged recovery (generation 1, active thread `thr-same-batch` isolated).
        let lag_out =
            driver.process_frames(&ui, vec![SubscriberFrame::Lagged { missed_from_seq: 3 }], 0);
        assert!(lag_out.needs_ack_resync);

        // Single batch delivers InitialStateLoaded -> ThreadSelected -> live StreamTextDelta &
        // ReasoningDelta right behind the snapshot. None of the trailing deltas may be isolated!
        let snapshot_thread = make_active_thread_store(thread_id).threads.remove(0);
        let tail_items: Vec<SequencedTranscriptItem> = snapshot_thread
            .transcript
            .iter()
            .enumerate()
            .map(|(i, item)| SequencedTranscriptItem {
                item_seq: (i as i64) + 1,
                item: item.clone(),
            })
            .collect();
        let _ = driver.process_frames(
            &ui,
            vec![
                SubscriberFrame::Event(SequencedEvent {
                    seq: 10,
                    event: CoreEvent::InitialStateLoaded(empty_initial_snapshot()),
                }),
                SubscriberFrame::Event(SequencedEvent {
                    seq: 11,
                    event: CoreEvent::ThreadSelected {
                        thread: snapshot_thread,
                        tail_page: TranscriptPage {
                            thread_id: thread_id.to_owned(),
                            items: tail_items,
                            total_items: 2,
                            earliest_seq: Some(1),
                            latest_seq: Some(2),
                            has_more: false,
                            has_newer: false,
                            payload_blobs: Vec::new(),
                        },
                        draft: None,
                        usage: None,
                    },
                }),
                SubscriberFrame::Event(SequencedEvent {
                    seq: 12,
                    event: CoreEvent::StreamTextDelta {
                        thread_id: thread_id.to_owned(),
                        item_id: "msg-stream-1".to_owned(),
                        delta: "快照后第1段 ".to_owned(),
                    },
                }),
                SubscriberFrame::Event(SequencedEvent {
                    seq: 13,
                    event: CoreEvent::StreamTextDelta {
                        thread_id: thread_id.to_owned(),
                        item_id: "msg-stream-1".to_owned(),
                        delta: "快照后第2段".to_owned(),
                    },
                }),
                SubscriberFrame::Event(SequencedEvent {
                    seq: 14,
                    event: CoreEvent::ReasoningDelta {
                        thread_id: thread_id.to_owned(),
                        item_id: "reason-after-snap".to_owned(),
                        delta: "同批思考增量".to_owned(),
                        is_summary: false,
                    },
                }),
            ],
            5,
        );

        assert_eq!(driver.recovery.stage, RecoveryStage::Idle);
        assert_eq!(ui.metrics.borrow().isolated_during_recovery, 0);
        assert!(driver.poll_tail_flush(&ui, 25));
        assert!(!driver.has_pending_stream());

        {
            let model = ui.model.borrow();
            let transcript = &model.threads[0].transcript;
            let assistant_text = match &transcript[1] {
                TranscriptItem::AssistantMessage { content, .. } => content.as_str(),
                other => panic!("expected assistant message, got {other:?}"),
            };
            assert_eq!(assistant_text, "快照后第1段 快照后第2段");
            assert!(transcript.iter().any(|item| matches!(
                item,
                TranscriptItem::ToolCall(rec)
                    if rec.id == "reason-after-snap"
                        && matches!(&rec.payload, ToolPayload::Text { detail } if detail == "同批思考增量")
            )));
        }
        assert_eq!(ui.metrics.borrow().last_applied, 14);

        // P2-10: Same-batch [InitialStateLoaded (old gen) -> Lagged (new gen)] must NOT let
        // the earlier snapshot advance the newly created Lagged generation.
        let _ = driver.process_frames(
            &ui,
            vec![SubscriberFrame::Lagged {
                missed_from_seq: 15,
            }],
            30,
        );
        assert!(matches!(
            driver.recovery.stage,
            RecoveryStage::AwaitingInitialState { generation: 2, .. }
        ));
        let same_batch_lag = driver.process_frames(
            &ui,
            vec![
                SubscriberFrame::Event(SequencedEvent {
                    seq: 20,
                    event: CoreEvent::InitialStateLoaded(empty_initial_snapshot()),
                }),
                SubscriberFrame::Lagged {
                    missed_from_seq: 21,
                },
            ],
            35,
        );
        assert!(matches!(
            driver.recovery.stage,
            RecoveryStage::AwaitingInitialState {
                generation: 3,
                missed_from_seq: Some(21),
            }
        ));
        // F4: stale gen-2 hydrate/select recovery commands MUST be discarded on gen-3 Lagged!
        assert!(
            same_batch_lag.recovery_commands.is_empty(),
            "old-generation recovery commands must be cancelled by same-batch Lagged"
        );
        assert_eq!(same_batch_lag.post_ack_commands.len(), 1);
        assert_eq!(same_batch_lag.post_ack_commands[0].generation, 3);
        assert!(matches!(
            same_batch_lag.post_ack_commands[0].command,
            UiCommand::LoadInitialState { .. }
        ));

        owner.dispose();
    }

    #[test]
    fn p2_2_p2_4_p2_8_retry_rearm_transient_import_and_drawer_dismiss_reentrancy() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        let ui = Rc::new(make_test_ui_store(WorkbenchStore::empty_state()));

        // P2-2: remaining backpressured commands after retry MUST re-arm `backpressure_retry_hook`.
        let hook_hits = Rc::new(RefCell::new(0usize));
        {
            let hits_c = Rc::clone(&hook_hits);
            *ui.backpressure_retry_hook.borrow_mut() = Some(Rc::new(move || {
                *hits_c.borrow_mut() += 1;
            }));
        }
        ui.pending_backpressure
            .borrow_mut()
            .push(BackpressuredCommand {
                command: UiCommand::SetBackgroundHostMode { enabled: true },
                idempotent: false,
                attempts: 0,
            });
        let sent = retry_backpressured_with(&ui, |cmd| {
            Err(CommandSendError::Backpressure {
                command: Box::new(cmd),
                capacity: 1,
            })
        });
        assert_eq!(sent, 0);
        assert_eq!(ui.pending_backpressure.borrow().len(), 1);
        assert_eq!(*hook_hits.borrow(), 1);

        // P2-4: `LocalSessionsImported` and `RemoteDelegationsReconciled` preserve summaries.
        let mut driver = PumpDriver::new();
        let _ = driver.process_frames(
            &ui,
            vec![
                SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::LocalSessionsImported(LocalSessionImportOutcome {
                        imported_count: 2,
                        skipped_duplicate_count: 1,
                        failed_count: 1,
                        created_workspaces: Vec::new(),
                        workspaces: Vec::new(),
                        imported_threads: Vec::new(),
                        errors: vec!["corrupt.jsonl".to_owned()],
                    }),
                }),
                SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::RemoteDelegationsReconciled {
                        host_id: "peer-z".to_owned(),
                        updated: Vec::new(),
                    },
                }),
            ],
            0,
        );
        {
            let tr = ui.transient.borrow();
            let imp = tr
                .last_local_sessions_import
                .as_ref()
                .expect("import summary must be preserved");
            assert_eq!(imp.imported_count, 2);
            assert_eq!(imp.skipped_duplicate_count, 1);
            assert_eq!(imp.failed_count, 1);
            assert_eq!(imp.errors, vec!["corrupt.jsonl"]);
            let rec = tr
                .last_remote_delegations_reconciled
                .as_ref()
                .expect("remote delegation reconciliation must be preserved");
            assert_eq!(rec.host_id, "peer-z");
        }

        // P2-8: `DismissOverlay(ResponsiveDrawer)` must not hold `ui.overlays.borrow_mut()`
        // across `right_panel_open.set(false)` so reactive readers borrowing `ui.overlays`
        // cannot panic with RefCell reentrancy.
        ui.signals.right_panel_open.set(true);
        let ui_eff = Rc::clone(&ui);
        let observed_close = Rc::new(RefCell::new(false));
        let obs_c = Rc::clone(&observed_close);
        let (eff_owner, ()) = create_root(|| {
            effect(move || {
                let open = ui_eff.signals.right_panel_open.get();
                let _ = ui_eff.overlays.borrow().palette_open;
                if !open {
                    *obs_c.borrow_mut() = true;
                }
            });
        });
        handle_intent(
            &ui,
            UiIntent::DismissOverlay(OverlayDismissTarget::ResponsiveDrawer),
        );
        assert!(!ui.signals.right_panel_open.get_untracked());
        assert!(*observed_close.borrow());

        eff_owner.dispose();
        owner.dispose();
    }

    #[test]
    fn f1_disabling_background_mode_while_hidden_restores_workbench_window() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        let ui = make_test_ui_store(WorkbenchStore::empty_state());
        ui.signals.background_host_mode.set(true);
        ui.signals.workbench_open.set(false);
        ui.signals.main_window_hidden.set(true);

        let restored = Rc::new(RefCell::new(false));
        {
            let restored_c = Rc::clone(&restored);
            *ui.restore_workbench_hook.borrow_mut() = Some(Rc::new(move || {
                *restored_c.borrow_mut() = true;
            }));
        }

        handle_intent(&ui, UiIntent::ToggleBackgroundMode);
        assert!(!ui.signals.background_host_mode.get_untracked());
        assert!(
            ui.signals.workbench_open.get_untracked(),
            "disabling BackgroundHost while hidden must reopen main window before removing tray"
        );
        assert!(!ui.signals.main_window_hidden.get_untracked());
        assert!(*restored.borrow());

        owner.dispose();
    }

    #[test]
    fn f2_single_writer_draft_remote_create_queued_receipt_and_annotation_preflight_block() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        let ui = make_test_ui_store(make_active_thread_store("thr-draft"));

        // 1. Typed single-writer mutations: text -> reference -> BTW -> DraftSaved ack.
        handle_intent(
            &ui,
            UiIntent::MutateDraft {
                target_owner: Some("thr-draft".to_owned()),
                expected_version: Some(0),
                mutation: DraftMutation::SetText("输入中文草稿".to_owned()),
            },
        );
        assert_eq!(ui.model.borrow().draft_version_for(Some("thr-draft")), 1);
        assert_eq!(ui.dirty_draft_owners.borrow().get("thr-draft"), Some(&1));

        handle_intent(
            &ui,
            UiIntent::MutateDraft {
                target_owner: Some("thr-draft".to_owned()),
                expected_version: Some(1),
                mutation: DraftMutation::AttachReference(ThreadReference {
                    uri: "thread://thr-ref".to_owned(),
                    thread_id: "thr-ref".to_owned(),
                    host_id: None,
                    title: "引用会话".to_owned(),
                    harness: HarnessKind::Codex,
                    pinned_item_seq: None,
                }),
            },
        );
        assert_eq!(ui.model.borrow().draft_version_for(Some("thr-draft")), 2);

        handle_intent(
            &ui,
            UiIntent::CiteBtwConclusion {
                thread_id: Some("thr-draft".to_owned()),
                conclusion_markdown: "BTW 结论".to_owned(),
            },
        );
        assert_eq!(ui.model.borrow().draft_version_for(Some("thr-draft")), 3);
        assert!(
            ui.model
                .borrow()
                .draft_payload_for(Some("thr-draft"))
                .text
                .contains("BTW 结论")
        );

        // `DraftSaved { applied: true }` confirms persistence and clears dirty tracking.
        let mut driver = PumpDriver::new();
        let waiter = ui.register_draft_save_waiter("thr-draft".to_owned(), 3);
        let _ = driver.process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 1,
                event: CoreEvent::DraftSaved {
                    draft_key: "thr-draft".to_owned(),
                    version: 3,
                    saved_len: 32,
                    applied: true,
                },
            })],
            0,
        );
        assert_eq!(waiter.try_recv(), Ok(true));
        assert!(!ui.dirty_draft_owners.borrow().contains_key("thr-draft"));

        // 2. Remote new-thread creation requires `shared_workspace_id` and routes to `CreateRemoteThread`.
        let missing_sw = SendDraftPayload {
            workspace_id: "ws-1".to_owned(),
            thread_id: None,
            remote_host_id: Some("peer-1".to_owned()),
            remote_shared_workspace_id: None,
            content: "hello".to_owned(),
            harness: HarnessKind::Codex,
            model_id: None,
            thinking_level: None,
            references: Vec::new(),
            annotations: Vec::new(),
            images: Vec::new(),
            files: Vec::new(),
            request_next_prompts: false,
            draft_key: "remote_new::peer-1::".to_owned(),
            draft_version: 1,
            submit_source: DraftSubmitSource::Direct,
        };
        assert!(build_submit_command(missing_sw).is_err());

        let valid_remote_create = SendDraftPayload {
            workspace_id: "ws-1".to_owned(),
            thread_id: None,
            remote_host_id: Some("peer-1".to_owned()),
            remote_shared_workspace_id: Some("sw-shared".to_owned()),
            content: "创建远端会话".to_owned(),
            harness: HarnessKind::Codex,
            model_id: None,
            thinking_level: None,
            references: Vec::new(),
            annotations: Vec::new(),
            images: Vec::new(),
            files: vec![FilePathAttachment {
                path: r"C:\repo\a.rs".to_owned(),
                is_dir: false,
            }],
            request_next_prompts: false,
            draft_key: "remote_new::peer-1::sw-shared".to_owned(),
            draft_version: 1,
            submit_source: DraftSubmitSource::Direct,
        };
        let cmd = build_submit_command(valid_remote_create).expect("valid remote creation");
        match cmd {
            UiCommand::CreateRemoteThread {
                host_id,
                shared_workspace_id,
                first_prompt,
                ..
            } => {
                assert_eq!(host_id, "peer-1");
                assert_eq!(shared_workspace_id, "sw-shared");
                assert!(first_prompt.contains(r"C:\repo\a.rs"));
            }
            other => panic!("expected CreateRemoteThread, got {other:?}"),
        }

        // 3. Default preflight reviewer blocks annotated drafts while keeping full draft intact.
        let annotated_payload = SendDraftPayload {
            workspace_id: "ws-1".to_owned(),
            thread_id: Some("thr-draft".to_owned()),
            remote_host_id: None,
            remote_shared_workspace_id: None,
            content: "带批注发送".to_owned(),
            harness: HarnessKind::Codex,
            model_id: None,
            thinking_level: None,
            references: Vec::new(),
            annotations: vec![DraftAnnotation::new(
                "ann-1",
                "msg-stream-1",
                0..4,
                "quote",
                "note",
            )],
            images: Vec::new(),
            files: Vec::new(),
            request_next_prompts: false,
            draft_key: "thr-draft".to_owned(),
            draft_version: 3,
            submit_source: DraftSubmitSource::Direct,
        };
        handle_intent(&ui, UiIntent::SendDraft(annotated_payload));
        assert!(ui.transient.borrow().last_submit_rejection.is_some());
        assert!(
            ui.model
                .borrow()
                .draft_payload_for(Some("thr-draft"))
                .text
                .contains("输入中文草稿")
        );

        // 4. Queued remote submit receipt MUST NOT clear user's newer live draft edits.
        let remote_key = WorkbenchStore::remote_draft_key("peer-1", "r-1");
        let _ = ui
            .model
            .borrow_mut()
            .set_draft_text(Some(&remote_key), "用户新草稿".to_owned());
        let _ = driver.process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 2,
                event: CoreEvent::RemotePromptSubmitted {
                    host_id: "peer-1".to_owned(),
                    thread_id: "r-1".to_owned(),
                    draft_key: format!("{QUEUED_SUBMIT_ORIGIN_PREFIX}q1:{remote_key}"),
                    draft_version: 99,
                },
            })],
            5,
        );
        assert_eq!(
            ui.model.borrow().draft_payload_for(Some(&remote_key)).text,
            "用户新草稿"
        );

        owner.dispose();
    }

    #[test]
    fn f3_backpressure_preserves_causal_order_and_retains_exhausted_payload() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        let ui = make_test_ui_store(WorkbenchStore::empty_state());

        // Write A hits backpressure -> queued in pending_backpressure.
        let res_a = dispatch_core_command_with(
            &ui,
            UiCommand::SetBackgroundHostMode { enabled: true },
            |cmd| {
                Err(CommandSendError::Backpressure {
                    command: Box::new(cmd),
                    capacity: 1,
                })
            },
        );
        assert!(matches!(res_a, Err(CommandSendError::Backpressure { .. })));

        // Write B arrives while A is still pending: even if channel just freed up, B MUST NOT
        // jump ahead of A!
        let mut jumped = false;
        let res_b = dispatch_core_command_with(
            &ui,
            UiCommand::SetBackgroundHostMode { enabled: false },
            |_| {
                jumped = true;
                Ok(SendDisposition::Queued)
            },
        );
        assert!(matches!(res_b, Err(CommandSendError::Backpressure { .. })));
        assert!(!jumped, "write B must never overtake pending write A");
        assert_eq!(ui.pending_backpressure.borrow().len(), 2);

        // Toast carries BOTH text action button and typed `ToastActionIntent`.
        assert_eq!(
            ui.toast.borrow().current().and_then(|t| t.action_label()),
            Some("重试")
        );
        assert_eq!(
            ui.signals.toast_action.get_untracked(),
            Some(ToastActionIntent::RetryBackpressuredCommands)
        );

        // Exhausting write A preserves its FULL original UiCommand in `exhausted_backpressure`.
        ui.pending_backpressure.borrow_mut()[0].attempts = MAX_MUTATING_BACKPRESSURE_RETRIES;
        let sent = retry_backpressured_with(&ui, |cmd| {
            Err(CommandSendError::Backpressure {
                command: Box::new(cmd),
                capacity: 1,
            })
        });
        assert_eq!(sent, 0);
        assert_eq!(ui.exhausted_backpressure.borrow().len(), 1);
        assert!(matches!(
            ui.exhausted_backpressure.borrow()[0].command,
            UiCommand::SetBackgroundHostMode { enabled: true }
        ));

        // Cancelling the exhausted command removes it cleanly.
        handle_intent(&ui, UiIntent::CancelBackpressuredCommand { index: 0 });
        assert!(ui.exhausted_backpressure.borrow().is_empty());

        owner.dispose();
    }

    #[test]
    fn f4_search_palette_isolation_and_non_active_tail_page_never_steal_focus() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        let mut model = make_active_thread_store("thr-a");
        model
            .threads
            .push(make_active_thread_store("thr-b").threads.remove(0));
        model.active_thread_id = Some("thr-b".to_owned());
        let ui = make_test_ui_store(model);

        // Open palette and trigger Palette search B -> must NOT pollute WorkbenchStore sidebar search!
        handle_intent(
            &ui,
            UiIntent::OpenPalette {
                initial_query: Some("beta".to_owned()),
            },
        );
        handle_intent(
            &ui,
            UiIntent::SearchThreads {
                consumer: SearchConsumer::Palette,
                query: "beta".to_owned(),
                inbox_only: false,
                page: 0,
                page_size: 20,
            },
        );

        let mut driver = PumpDriver::new();
        let _ = driver.process_frames(
            &ui,
            vec![
                // Stale search A arrives -> discarded.
                SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::SearchResults(ThreadSearchPage {
                        query: "alpha".to_owned(),
                        inbox_only: false,
                        threads: Vec::new(),
                        results: Vec::new(),
                        total_matches: 1,
                        page: 0,
                        page_size: 20,
                        has_more: false,
                    }),
                }),
                // Active Palette search B arrives -> lands ONLY in transient.palette_search_results.
                SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::SearchResults(ThreadSearchPage {
                        query: "beta".to_owned(),
                        inbox_only: false,
                        threads: Vec::new(),
                        results: Vec::new(),
                        total_matches: 3,
                        page: 0,
                        page_size: 20,
                        has_more: false,
                    }),
                }),
            ],
            0,
        );
        assert_eq!(
            ui.transient
                .borrow()
                .palette_search_results
                .as_ref()
                .map(|p| p.total_matches),
            Some(3)
        );
        assert_eq!(ui.model.borrow().search_total_matches, 0);

        // LibraryInspector page request isolates OlderTranscriptPageLoaded from main transcript.
        handle_intent(
            &ui,
            UiIntent::LoadOlderTranscript {
                consumer: PageConsumer::LibraryInspector,
                thread_id: "thr-a".to_owned(),
                before_seq: 10,
                limit: 20,
            },
        );
        let _ = driver.process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 3,
                event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                    thread_id: "thr-a".to_owned(),
                    items: vec![SequencedTranscriptItem {
                        item_seq: 1,
                        item: TranscriptItem::assistant("lib-old", "历史", "刚刚", false),
                    }],
                    total_items: 1,
                    earliest_seq: Some(1),
                    latest_seq: Some(1),
                    has_more: false,
                    has_newer: false,
                    payload_blobs: Vec::new(),
                }),
            })],
            5,
        );
        assert!(ui.transient.borrow().library_inspector_page.is_some());

        // Late ThreadTailPageLoaded for non-active thread A MUST NOT steal active_thread_id from B!
        let _ = driver.process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 4,
                event: CoreEvent::ThreadTailPageLoaded {
                    thread: make_active_thread_store("thr-a").threads.remove(0),
                    tail_page: TranscriptPage {
                        thread_id: "thr-a".to_owned(),
                        items: Vec::new(),
                        total_items: 0,
                        earliest_seq: None,
                        latest_seq: None,
                        has_more: false,
                        has_newer: false,
                        payload_blobs: Vec::new(),
                    },
                },
            })],
            10,
        );
        assert_eq!(ui.model.borrow().active_thread_id.as_deref(), Some("thr-b"));
        assert!(
            ui.needs_page_reload
                .borrow()
                .contains(&(Origin::Local, "thr-a".to_owned()))
        );

        owner.dispose();
    }

    #[test]
    fn f5_interaction_resolved_bumps_real_transcript_item_meta_rev_without_rebuilding_keys() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        let mut model = make_active_thread_store("thr-card");
        let card = InteractionCard {
            id: "inter-99".to_owned(),
            related_tool_id: None,
            title: "执行命令审批".to_owned(),
            summary: "echo hi".to_owned(),
            payload: InteractionPayload::Approval(ApprovalDetail {
                target: ApprovalTargetKind::Command,
                command: Some("echo hi".to_owned()),
                cwd: None,
                diff_files: Vec::new(),
                reason: None,
            }),
            resolution: None,
        };
        // Transcript item_id ("item-card-row") intentionally differs from interaction_id ("inter-99")!
        model.threads[0]
            .transcript
            .push(TranscriptItem::interaction("item-card-row", card));

        let ui = make_test_ui_store(model);
        let card_row_key = RowKey::local("thr-card", "item-card-row");
        let other_row_key = RowKey::local("thr-card", "msg-stream-1");
        let card_slot = ui.rows.borrow_mut().ensure_slot(card_row_key);
        let other_slot = ui.rows.borrow_mut().ensure_slot(other_row_key);

        let updated_thread = ui.model.borrow().threads[0].clone();
        let mut driver = PumpDriver::new();
        let _ = driver.process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 1,
                event: CoreEvent::InteractionResolved {
                    updated_thread,
                    interaction_id: "inter-99".to_owned(),
                    resolution: InteractionResolution::Approved { note: None },
                },
            })],
            0,
        );

        assert_eq!(
            card_slot.meta_rev.get_untracked(),
            1,
            "approval resolution must bump the real transcript item's meta_rev"
        );
        assert_eq!(
            other_slot.meta_rev.get_untracked(),
            0,
            "unrelated rows must not refresh"
        );

        owner.dispose();
    }

    #[test]
    fn f6_tabs_deferred_reconcile_field_level_patch_and_identical_memory_suppression() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        let mut prefs = UiPreferences::default();
        prefs.session_tabs.push("local:thr-offpage".to_owned());
        prefs.session_tab_active = Some("local:thr-offpage".to_owned());
        let _prefs_guard = PrefsTestGuard::with_prefs(prefs.clone());

        let ui = UiStore::new(
            WorkbenchStore::empty_for_persistence(),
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
        assert!(*ui.pending_initial_hydration.borrow());

        // 1. InitialStateLoaded without `thr-offpage` MUST NOT prune `local:thr-offpage` prematurely.
        let mut driver = PumpDriver::new();
        let _ = driver.process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 1,
                event: CoreEvent::InitialStateLoaded(empty_initial_snapshot()),
            })],
            0,
        );
        assert!(
            ui.session_tabs
                .borrow()
                .tabs
                .contains(&"local:thr-offpage".to_owned())
        );

        // 2. PinnedThreadsHydrated delivers `thr-offpage` -> tab survives reconciliation!
        let offpage_thread = make_active_thread_store("thr-offpage").threads.remove(0);
        let _ = driver.process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 2,
                event: CoreEvent::PinnedThreadsHydrated {
                    threads: vec![offpage_thread],
                },
            })],
            5,
        );
        assert!(!*ui.pending_initial_hydration.borrow());
        assert!(
            ui.session_tabs
                .borrow()
                .tabs
                .contains(&"local:thr-offpage".to_owned())
        );

        // 3. Field-level preference patch preserves concurrent main-window tab additions!
        handle_intent(
            &ui,
            UiIntent::UpdatePreferencePatch(UiPreferencePatch::HumorousProcessCopy(false)),
        );
        assert!(!ui.preferences.get_untracked().humorous_process_copy);
        assert!(
            ui.preferences
                .get_untracked()
                .session_tabs
                .contains(&"local:thr-offpage".to_owned())
        );

        // 4. Identical MemoryTelemetryUpdated samples do NOT bump `monitor_rev` redundantly.
        let sample = ProcessTreeTelemetry {
            app_pid: 1,
            app_private_ws_bytes: 128 * 1024 * 1024,
            codex_pid: None,
            codex_private_ws_bytes: 0,
            other_children_private_ws_bytes: 0,
            total_private_ws_bytes: 128 * 1024 * 1024,
            peak_total_private_ws_bytes: 128 * 1024 * 1024,
            alive_child_processes: 0,
            alive_child_pids: Vec::new(),
            skipped_pids: 0,
        };
        let rev_before = ui.signals.monitor_rev.get_untracked();
        let _ = driver.process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 3,
                event: CoreEvent::MemoryTelemetryUpdated(sample.clone()),
            })],
            10,
        );
        let rev_after_first = ui.signals.monitor_rev.get_untracked();
        assert_eq!(rev_after_first, rev_before + 1);

        let _ = driver.process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 4,
                event: CoreEvent::MemoryTelemetryUpdated(sample),
            })],
            15,
        );
        assert_eq!(
            ui.signals.monitor_rev.get_untracked(),
            rev_after_first,
            "identical memory telemetry must not trigger redundant monitor_rev bumps"
        );

        owner.dispose();
    }

    #[test]
    fn f7_f8_narrow_right_drawer_reachability_and_budget_yield_with_unified_latency() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        let ui = UiStore::new(
            make_active_thread_store("thr-budget"),
            None,
            UiPreferences::default(),
            ThemeMode::Dark,
            WindowChromeMode::Custom,
            680.0,
            600.0,
            false,
            None,
            false,
            false,
        );
        assert!(!ui.signals.right_panel_open.get_untracked());

        // F7: OpenRightRoute in 640-759 DIP MUST open drawer and update signal.
        handle_intent(
            &ui,
            UiIntent::OpenRightRoute(RightPanelRoute::Review(ReviewSubTab::Pending)),
        );
        assert!(ui.signals.right_panel_open.get_untracked());
        handle_intent(&ui, UiIntent::CloseRightPanel);
        assert!(!ui.signals.right_panel_open.get_untracked());

        // F8: Budget-capped reduction yields remaining frames in order & records boundary/tail samples.
        reset_render_latency_telemetry();
        let mut driver = PumpDriver::new();
        let frames: Vec<SubscriberFrame<SequencedEvent>> = (1..=5u64)
            .map(|seq| {
                SubscriberFrame::Event(SequencedEvent {
                    seq,
                    event: CoreEvent::StreamTextDelta {
                        thread_id: "thr-budget".to_owned(),
                        item_id: "msg-stream-1".to_owned(),
                        delta: format!("tok{seq}-"),
                    },
                })
            })
            .collect();
        let step1 = driver.process_frames_with_budget(
            &ui,
            frames,
            0,
            2,
            std::time::Duration::from_secs(10),
        );
        assert_eq!(
            step1.unprocessed_frames.len(),
            3,
            "remaining 3 frames must stay queued in FIFO order after 2-frame budget"
        );

        let step2 = driver.process_frames_with_budget(
            &ui,
            step1.unprocessed_frames,
            5,
            10,
            std::time::Duration::from_secs(10),
        );
        assert!(step2.unprocessed_frames.is_empty());
        assert!(driver.poll_tail_flush(&ui, 25));

        let samples = take_render_latency_samples();
        assert!(
            samples
                .iter()
                .any(|s| s.flush_kind == LatencyFlushKind::TailTimer && s.seq == 5),
            "tail timer flush must record RenderLatencySample covering seq 5"
        );
        let content = match &ui.model.borrow().threads[0].transcript[1] {
            TranscriptItem::AssistantMessage { content, .. } => content.clone(),
            other => panic!("expected assistant item, got {other:?}"),
        };
        assert_eq!(content, "tok1-tok2-tok3-tok4-tok5-");

        owner.dispose();
    }

    #[test]
    fn p1_1_cold_start_1560_pending_auto_opens_right_panel_end_to_end() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());

        let snapshot_with_pending = || {
            let mut thr = make_active_thread_store("thr-pending").threads.remove(0);
            thr.pending_interactions.push(PendingInteractionRef {
                id: "pi-1".to_owned(),
                kind: PendingInteractionKind::Approval,
                summary: "审批请求".to_owned(),
            });
            let mut snap = empty_initial_snapshot();
            snap.threads_page.threads = vec![thr];
            snap
        };

        // 1. Wide viewport (1600 DIP) + pending > 0 + right_panel_override == None -> auto-opens!
        let ui_open = UiStore::new(
            WorkbenchStore::empty_for_persistence(),
            None,
            UiPreferences::default(),
            ThemeMode::Dark,
            WindowChromeMode::Custom,
            1600.0,
            900.0,
            false,
            None,
            false,
            false,
        );
        assert!(!ui_open.signals.right_panel_open.get_untracked());
        assert_eq!(ui_open.layout.borrow().right_panel_user_open, None);
        assert!(
            !crate::shell::compute_shell_metrics(&ui_open.layout.borrow(), 1600.0, 900.0)
                .right_panel_visible
        );

        let mut driver = PumpDriver::new();
        let _ = driver.process_frames(
            &ui_open,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 1,
                event: CoreEvent::InitialStateLoaded(snapshot_with_pending()),
            })],
            0,
        );
        assert!(
            ui_open.signals.right_panel_open.get_untracked(),
            "vw >= 1560 + pending > 0 + no override must auto-open right panel on InitialStateLoaded"
        );
        assert!(
            crate::shell::compute_shell_metrics(&ui_open.layout.borrow(), 1600.0, 900.0)
                .right_panel_visible
        );

        // 2. Viewport 1440 DIP (< 1560) + pending > 0 + None -> stays closed.
        let ui_1440 = UiStore::new(
            WorkbenchStore::empty_for_persistence(),
            None,
            UiPreferences::default(),
            ThemeMode::Dark,
            WindowChromeMode::Custom,
            1440.0,
            900.0,
            false,
            None,
            false,
            false,
        );
        let mut drv_1440 = PumpDriver::new();
        let _ = drv_1440.process_frames(
            &ui_1440,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 1,
                event: CoreEvent::InitialStateLoaded(snapshot_with_pending()),
            })],
            0,
        );
        assert!(!ui_1440.signals.right_panel_open.get_untracked());
        assert!(
            !crate::shell::compute_shell_metrics(&ui_1440.layout.borrow(), 1440.0, 900.0)
                .right_panel_visible
        );

        // 3. Viewport 1600 DIP + pending == 0 + None -> stays closed.
        let ui_no_pending = UiStore::new(
            WorkbenchStore::empty_for_persistence(),
            None,
            UiPreferences::default(),
            ThemeMode::Dark,
            WindowChromeMode::Custom,
            1600.0,
            900.0,
            false,
            None,
            false,
            false,
        );
        let mut drv_np = PumpDriver::new();
        let _ = drv_np.process_frames(
            &ui_no_pending,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 1,
                event: CoreEvent::InitialStateLoaded(empty_initial_snapshot()),
            })],
            0,
        );
        assert!(!ui_no_pending.signals.right_panel_open.get_untracked());

        // 4. Viewport 1600 DIP + pending > 0 + explicit override Some(false) -> stays closed.
        let ui_override_false = UiStore::new(
            WorkbenchStore::empty_for_persistence(),
            None,
            UiPreferences::default(),
            ThemeMode::Dark,
            WindowChromeMode::Custom,
            1600.0,
            900.0,
            false,
            Some(false),
            false,
            false,
        );
        let mut drv_of = PumpDriver::new();
        let _ = drv_of.process_frames(
            &ui_override_false,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 1,
                event: CoreEvent::InitialStateLoaded(snapshot_with_pending()),
            })],
            0,
        );
        assert!(!ui_override_false.signals.right_panel_open.get_untracked());

        owner.dispose();
    }

    #[test]
    fn p2_1_p2_3_stale_events_notify_observers_and_new_thread_blocks_late_tail_page() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        let mut model = make_active_thread_store("thr-old");
        model.active_thread_id = Some("thr-old".to_owned());
        let ui = make_test_ui_store(model);

        let observed = Rc::new(RefCell::new(0usize));
        {
            let obs_c = Rc::clone(&observed);
            ui.event_observers.register("p2_1_observer", move |_, _| {
                *obs_c.borrow_mut() += 1;
            });
        }

        // User explicitly clicks NewThread -> sets `LatestSelectionTarget::NewThread`.
        handle_intent(
            &ui,
            UiIntent::NewThread {
                workspace_id: None,
                harness: None,
            },
        );
        assert!(matches!(
            *ui.latest_selection.borrow(),
            Some(crate::store::LatestSelectionTarget::NewThread { .. })
        ));
        assert_eq!(ui.model.borrow().active_thread_id, None);

        // Late ThreadTailPageLoaded for `thr-old` MUST NOT steal focus from blank NewThread!
        let mut driver = PumpDriver::new();
        let _ = driver.process_frames(
            &ui,
            vec![
                SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::ThreadTailPageLoaded {
                        thread: make_active_thread_store("thr-old").threads.remove(0),
                        tail_page: TranscriptPage {
                            thread_id: "thr-old".to_owned(),
                            items: Vec::new(),
                            total_items: 0,
                            earliest_seq: None,
                            latest_seq: None,
                            has_more: false,
                            has_newer: false,
                            payload_blobs: Vec::new(),
                        },
                    },
                }),
                // Late ThreadSelected for `thr-old` while in NewThread -> ignored & observer notified.
                SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::ThreadSelected {
                        thread: make_active_thread_store("thr-old").threads.remove(0),
                        tail_page: TranscriptPage {
                            thread_id: "thr-old".to_owned(),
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
                }),
                // Stale SearchResults -> dropped & observer STILL notified (`P2-1`).
                SubscriberFrame::Event(SequencedEvent {
                    seq: 3,
                    event: CoreEvent::SearchResults(ThreadSearchPage {
                        query: "stale".to_owned(),
                        inbox_only: false,
                        threads: Vec::new(),
                        results: Vec::new(),
                        total_matches: 0,
                        page: 0,
                        page_size: 20,
                        has_more: false,
                    }),
                }),
            ],
            0,
        );

        assert_eq!(
            ui.model.borrow().active_thread_id,
            None,
            "late ThreadTailPageLoaded / ThreadSelected must never steal focus from NewThread"
        );
        assert_eq!(
            *observed.borrow(),
            3,
            "all 3 events (including stale/dropped ones) must still invoke NotifyObservers"
        );

        owner.dispose();
    }
}
