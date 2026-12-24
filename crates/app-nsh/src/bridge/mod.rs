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
    GRACEFUL_EXIT_DRAFT_WAIT_MS, MAX_IDEMPOTENT_BACKPRESSURE_RETRIES,
    MAX_MUTATING_BACKPRESSURE_RETRIES, begin_graceful_quit, dispatch_core_command, handle_intent,
    is_idempotent_command, retry_backpressured_commands,
};
pub use ingress::{CoreIngress, build_startup_commands, collect_local_hydration_ids};
pub use pump::{
    BACKPRESSURE_RETRY_DELAY, PUMP_BATCH_BUDGET, PUMP_MAX_BATCH_FRAMES, PUMP_YIELD_DELAY,
    PumpDriver, PumpStepOutcome, install_core_pump, spawn_event_pump, spawn_tray_pump,
};
pub use recovery::{PumpMetrics, RecoveryCoordinator, RecoveryStage, SeqCheck, SequenceTracker};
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
        DraftPayload, HarnessKind, InitialStoreSnapshot, LocalSessionImportOutcome,
        LocalSessionScanSummary, SequencedTranscriptItem, StopTurnOutcome, ThreadRunState,
        ThreadSearchPage, ThreadSummary, ToolCallRecord, ToolPayload, ToolStatus, TranscriptItem,
        TranscriptPage, TurnMetrics, WorkbenchStore,
    };
    use workbench_core::peer::{
        IssuedPairingCode, PairingPayload, PeerCapabilities, PeerPermissionGrant, RemoteDirEntry,
        RemoteThreadSummary, RemoteThreadViewUpdate,
    };
    use workbench_core::theme::{ThemeMode, ToolCategory};

    use crate::contracts::{OverlayDismissTarget, ToastActionIntent, UiIntent};
    use crate::store::{BackpressuredCommand, Origin, RowKey, UiStore};
    use crate::theme::{UiPreferences, current_ui_preferences, preferences::update_ui_preferences};

    use super::dispatch::retry_backpressured_with;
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

        // User switches to a DIFFERENT thread `thr-b` while awaiting `thr-a` -> MUST unblock cleanly!
        let _ = driver.process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 12,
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

        // RevealAnnotation preserves full payload in `pending_reveal_annotation` (`P1-8`).
        handle_intent(
            &ui,
            UiIntent::RevealAnnotation {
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
        let _ = driver.process_frames(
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
}
