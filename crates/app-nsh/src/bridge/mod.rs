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
    MAX_IDEMPOTENT_BACKPRESSURE_RETRIES, MAX_MUTATING_BACKPRESSURE_RETRIES,
    acknowledge_unresolved_remote_creates, apply_draft_mutation, apply_draft_mutation_target,
    begin_forced_app_quit_fallback, begin_graceful_quit, begin_graceful_quit_rc,
    check_pending_thread_create_timeout, dispatch_core_command, dispatch_recovery_command,
    flush_all_dirty_drafts, flush_all_dirty_drafts_detailed, handle_intent, is_idempotent_command,
    retry_backpressured_commands, retry_exhausted_commands,
};
pub use ingress::{
    CoreIngress, INITIAL_SNAPSHOT_TIMEOUT, build_startup_commands,
    build_startup_commands_with_options, collect_local_hydration_ids,
};
pub use pump::{
    BACKPRESSURE_RETRY_DELAY, PUMP_BATCH_BUDGET, PUMP_MAX_BATCH_FRAMES, PUMP_YIELD_DELAY,
    PumpDriver, PumpStepOutcome, evaluate_initial_snapshot_watchdog, install_core_pump,
    should_yield_after_pump_step, spawn_event_pump, spawn_tray_pump,
};
pub use recovery::{
    PumpMetrics, RECOVERY_STAGE_TIMEOUT, RecoveryCommand, RecoveryCommandMeta, RecoveryCoordinator,
    RecoveryEventDisposition, RecoveryPhase, RecoveryStage, RecoveryTarget, SeqCheck,
    SequenceTracker, parse_operation_and_target,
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
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    use std::rc::Rc;
    use std::sync::{Arc, MutexGuard};
    use std::time::{Duration, Instant};

    use nsh_core::desktop::{DesktopCommand, QuitMode, WindowCloseCause, WindowEvent};
    use nsh_core::element::create_root;
    use nsh_core::element::reactive::Runtime;
    use nsh_core::prelude::effect;
    use workbench_core::command::{
        CommandSendError, CoreEvent, SendDisposition, SequencedEvent, UiCommand,
    };
    use workbench_core::control::{EventSubscriptionRegistry, SubscriberFrame};
    use workbench_core::layout::{RightPanelTab, WindowChromeMode};
    use workbench_core::model::{
        ApprovalDetail, ApprovalTargetKind, DraftAnnotation, DraftPayload, FilePathAttachment,
        HarnessKind, InitialStoreSnapshot, InteractionCard, InteractionPayload,
        InteractionResolution, LocalSessionImportOutcome, LocalSessionScanSummary,
        PendingInteractionKind, PendingInteractionRef, SequencedTranscriptItem, StopTurnOutcome,
        SubmitOrigin, ThreadReference, ThreadRunState, ThreadSearchPage, ThreadSummary,
        ToolCallRecord, ToolPayload, ToolStatus, TranscriptItem, TranscriptPage, TurnMetrics,
        WorkbenchStore,
    };
    use workbench_core::peer::{
        IssuedPairingCode, PairedPeerRecord, PairingPayload, PeerCapabilities, PeerPermissionGrant,
        RemoteDirEntry, RemoteThreadSummary, RemoteThreadViewUpdate,
    };
    use workbench_core::process::ProcessTreeTelemetry;
    use workbench_core::theme::{ThemeMode, ToolCategory};

    use crate::contracts::{
        ApprovalDecision, CardTargetContext, DIFF_ANNOTATION_TARGET_PREFIX, DraftMutation,
        DraftSubmitSource, FeatureCtx, GhostPresentKey, GhostPresentReceipt, GhostPresentTracker,
        LatencyFlushKind, LatencyPresentState, NarrowSidebarOverlayPort, OverlayDismissTarget,
        PREFLIGHT_SLOT_DIFF_ANNOTATIONS, PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS, PageConsumer,
        PreflightRevalidateNotice, PreflightReviewOutcome, PreflightReviewPort,
        PreflightReviewRequest, QUEUED_SUBMIT_ORIGIN_PREFIX, ReviewSubTab, RightPanelRoute,
        SearchConsumer, SendDraftPayload, ToastActionIntent, UiIntent, UiPreferencePatch,
        VisibleContentScope, WindowScope, mark_render_latency_frame_outcome_for_scope,
        mark_render_latency_presented_for_scope, render_latency_summary,
        reset_render_latency_telemetry, set_replay_enqueue_time_lookup,
        set_table_viewport_context_hook, take_render_latency_samples,
        wrap_table_scroll_with_viewport_hook,
    };
    use crate::store::{
        BackpressuredCommand, LatestSelectionTarget, Origin, RowKey, ThreadTransitionRecord,
        UiStore,
    };
    use crate::theme::{UiPreferences, current_ui_preferences, preferences::update_ui_preferences};

    use super::dispatch::{
        build_submit_command, dispatch_core_command_with, retry_backpressured_with,
    };
    use super::*;

    struct PrefsTestGuard {
        _lock: MutexGuard<'static, ()>,
        saved: UiPreferences,
    }

    impl PrefsTestGuard {
        fn with_prefs(prefs: UiPreferences) -> Self {
            let lock = crate::theme::preferences::test_preferences_lock();
            let saved = current_ui_preferences();
            crate::theme::preferences::reset_test_ui_preferences(prefs);
            Self { _lock: lock, saved }
        }
    }

    impl Drop for PrefsTestGuard {
        fn drop(&mut self) {
            crate::theme::preferences::reset_test_ui_preferences(self.saved.clone());
        }
    }

    struct LatencyTestGuard {
        _lock: MutexGuard<'static, ()>,
    }

    impl LatencyTestGuard {
        /// Serializes access to process-global latency telemetry & viewport hooks across parallel
        /// `cargo test` threads. Always acquire AFTER `PrefsTestGuard` when both are used.
        fn acquire() -> Self {
            let lock = crate::contracts::viewport::test_latency_telemetry_lock();
            reset_render_latency_telemetry();
            set_replay_enqueue_time_lookup(None);
            crate::contracts::set_render_latency_sink(None);
            set_table_viewport_context_hook(None);
            crate::contracts::set_table_viewport_hook(None);
            crate::contracts::set_ghost_present_hook(None);
            crate::contracts::set_ghost_present_receipt_hook(None);
            Self { _lock: lock }
        }
    }

    impl Drop for LatencyTestGuard {
        fn drop(&mut self) {
            reset_render_latency_telemetry();
            set_replay_enqueue_time_lookup(None);
            crate::contracts::set_render_latency_sink(None);
            set_table_viewport_context_hook(None);
            crate::contracts::set_table_viewport_hook(None);
            crate::contracts::set_ghost_present_hook(None);
            crate::contracts::set_ghost_present_receipt_hook(None);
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

    fn initial_snapshot_with_peers(hosts: &[&str]) -> InitialStoreSnapshot {
        let mut snap = empty_initial_snapshot();
        for host_id in hosts {
            snap.paired_peers.push(PairedPeerRecord {
                host_id: (*host_id).to_owned(),
                display_name: (*host_id).to_owned(),
                cert_sha256: "fp".to_owned(),
                endpoints: Vec::new(),
                relay_url: None,
                paired_at_ms: 1,
                revoked: false,
                updated_at_ms: 1,
            });
        }
        snap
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
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());
        let _latency_guard = LatencyTestGuard::acquire();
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
        let _latency_guard = LatencyTestGuard::acquire();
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
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());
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
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());
        let _latency_guard = LatencyTestGuard::acquire();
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
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());
        let _latency_guard = LatencyTestGuard::acquire();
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
        let _latency_guard = LatencyTestGuard::acquire();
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
            .update_user_target(Some("thr-b".to_owned()), None, None);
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
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());
        let _latency_guard = LatencyTestGuard::acquire();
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
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());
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
                waiting_manual: false,
                recovery: None,
                read_track: None,
                pending_create_id: None,
            });
        ui.pending_backpressure
            .borrow_mut()
            .push(BackpressuredCommand {
                command: UiCommand::SetBackgroundHostMode { enabled: true },
                idempotent: false,
                attempts: 0,
                waiting_manual: false,
                recovery: None,
                read_track: None,
                pending_create_id: None,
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
                waiting_manual: false,
                recovery: None,
                read_track: None,
                pending_create_id: None,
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

        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());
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
        let _latency_guard = LatencyTestGuard::acquire();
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
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());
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
                waiting_manual: false,
                recovery: None,
                read_track: None,
                pending_create_id: None,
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
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());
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
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());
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
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());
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
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        let mut model = make_active_thread_store("thr-a");
        model
            .threads
            .push(make_active_thread_store("thr-b").threads.remove(0));
        model.active_thread_id = Some("thr-b".to_owned());
        let ui = make_test_ui_store(model);
        *ui.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));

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
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());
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
        let _latency_guard = LatencyTestGuard::acquire();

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
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());
        let _latency_guard = LatencyTestGuard::acquire();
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
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());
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
                host_id: None,
                shared_workspace_id: None,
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

    // -------------------------------------------------------------------------
    // Stage 1 Round 2 Regression Suite (`R2-01`..`R2-07` & `Prep-A`..`Prep-E`)
    // -------------------------------------------------------------------------

    fn collect_desktop_commands(
        batch: &nsh_core::MountBatch,
    ) -> Vec<(nsh_core::NodeId, DesktopCommand)> {
        batch
            .items
            .iter()
            .filter_map(|item| match item {
                nsh_core::MountItem::Command {
                    id,
                    command: nsh_core::Command::Desktop(cmd),
                } => Some((*id, (**cmd).clone())),
                _ => None,
            })
            .collect()
    }

    fn count_quit_commands(commands: &[(nsh_core::NodeId, DesktopCommand)]) -> usize {
        commands
            .iter()
            .filter(|(_, cmd)| matches!(cmd, DesktopCommand::Quit))
            .count()
    }

    fn find_window_node_id(
        commands: &[(nsh_core::NodeId, DesktopCommand)],
        window_id: &str,
    ) -> Option<nsh_core::NodeId> {
        commands.iter().find_map(|(id, cmd)| match cmd {
            DesktopCommand::OpenWindow(open) if open.options.id == window_id => Some(*id),
            _ => None,
        })
    }

    fn make_remote_summary(
        host_id: &str,
        shared_workspace_id: &str,
        thread_id: &str,
    ) -> RemoteThreadSummary {
        RemoteThreadSummary {
            host_id: host_id.to_owned(),
            shared_workspace_id: shared_workspace_id.to_owned(),
            thread_id: thread_id.to_owned(),
            title: format!("远端 {thread_id}"),
            harness: HarnessKind::Codex,
            model_id: None,
            thinking_level: None,
            state: ThreadRunState::Running {
                action_summary: "运行中".to_owned(),
            },
            updated_label: "刚刚".to_owned(),
            updated_at_ms: 1_700_000_000_000,
            total_transcript_items: 1,
            parent_thread_id: None,
            delegation_request_id: None,
            delegation_phase: None,
            pending_interaction_count: 0,
        }
    }

    fn make_remote_snapshot(thread_id: &str, item_id: &str) -> TranscriptPage {
        TranscriptPage {
            thread_id: thread_id.to_owned(),
            items: vec![SequencedTranscriptItem {
                item_seq: 1,
                item: TranscriptItem::assistant(item_id, "", "刚刚", true),
            }],
            total_items: 1,
            earliest_seq: Some(1),
            latest_seq: Some(1),
            has_more: false,
            has_newer: false,
            payload_blobs: Vec::new(),
        }
    }

    type R201CoreAction = Box<dyn FnOnce(&Rc<UiStore>)>;

    thread_local! {
        static R201_HARNESS_SHUTDOWN_CALLS: Cell<usize> = const { Cell::new(0) };
        static R201_HARNESS_CMD_TX: RefCell<Option<flume::Sender<UiCommand>>> =
            const { RefCell::new(None) };
        static R201_HARNESS_ACTION_RX: RefCell<Option<flume::Receiver<()>>> =
            const { RefCell::new(None) };
        static R201_HARNESS_PENDING_ACTION: RefCell<Option<R201CoreAction>> =
            const { RefCell::new(None) };
        static R201_HARNESS_OPEN_SETTINGS: Cell<bool> = const { Cell::new(true) };
    }

    fn run_on_r201_core(
        core: &mut nsh_core::Core<nsh_core::ApproxTextEngine>,
        wake_tx: &flume::Sender<()>,
        f: impl FnOnce(&Rc<UiStore>) + 'static,
    ) {
        R201_HARNESS_PENDING_ACTION.with(|slot| *slot.borrow_mut() = Some(Box::new(f)));
        wake_tx.send(()).expect("wake action task");
        core.run_component_tasks();
        assert!(
            R201_HARNESS_PENDING_ACTION.with(|slot| slot.borrow().is_none()),
            "core action closure must execute inside Core runtime"
        );
    }

    #[nsh_core::prelude::component]
    fn R201RealQuitRoot() -> impl nsh_core::prelude::IntoElement {
        use crate::window::sync_quit_mode_for_lifecycle;
        use nsh_core::element::ParentElement;
        use nsh_core::element::desktop::{on_quit_request, window as app_window};
        use nsh_core::prelude::{provide_context, spawn, text, view};
        use workbench_core::process::LifecycleMode;

        let ui = Rc::new(make_test_ui_store(make_active_thread_store("thr-r201")));
        if R201_HARNESS_OPEN_SETTINGS.with(Cell::get) {
            ui.signals.settings_open.set(true);
        }
        *ui.core_shutdown_runner.borrow_mut() = Some(Rc::new(|| {
            R201_HARNESS_SHUTDOWN_CALLS.with(|c| c.set(c.get() + 1));
            true
        }));
        if let Some(tx) = R201_HARNESS_CMD_TX.with(|slot| slot.borrow().clone()) {
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| match tx.try_send(cmd) {
                Ok(()) => Ok(SendDisposition::Queued),
                Err(flume::TrySendError::Full(c)) => Err(CommandSendError::Backpressure {
                    command: Box::new(c),
                    capacity: 1,
                }),
                Err(flume::TrySendError::Disconnected(_)) => Err(CommandSendError::Disconnected),
            }));
        }
        provide_context(Rc::clone(&ui));

        // Spawn single-thread action pump inside Core's real Runtime so test probes run with
        // valid reactive graph context.
        if let Some(action_rx) = R201_HARNESS_ACTION_RX.with(|slot| slot.borrow_mut().take()) {
            let ui_act = Rc::clone(&ui);
            spawn(async move {
                while action_rx.recv_async().await.is_ok() {
                    if let Some(action) =
                        R201_HARNESS_PENDING_ACTION.with(|slot| slot.borrow_mut().take())
                    {
                        action(&ui_act);
                    }
                }
            });
        }

        // Mirror `shell/mod.rs`: enforce `QuitMode::Explicit` immediately at startup.
        sync_quit_mode_for_lifecycle(LifecycleMode::DesktopCoupled);

        let ui_req = Rc::downgrade(&ui);
        on_quit_request(move || {
            if let Some(store) = ui_req.upgrade() {
                handle_intent(&store, UiIntent::ExplicitQuit);
            }
        });

        let wb_open = ui.signals.workbench_open;
        let ui_wb_close = Rc::clone(&ui);
        let workbench_win = app_window()
            .id("workbench")
            .open(wb_open)
            .on_open_change(move |change| {
                // P2-13: invoke the EXACT production close wiring from `shell/mod.rs`!
                crate::shell::handle_workbench_window_open_change(&ui_wb_close, change.open);
            })
            .content(|| text("workbench"));

        let st_open = ui.signals.settings_open;
        let ui_st_close = Rc::clone(&ui);
        let settings_win = app_window()
            .id("settings")
            .open(st_open)
            .on_open_change(move |change| {
                if !change.open {
                    ui_st_close.signals.settings_open.set(false);
                }
            })
            .content(|| text("settings"));

        view().child(workbench_win).child(settings_win)
    }

    #[test]
    fn r2_01_headless_real_root_desktop_coupled_close_settings_coexistence_and_quit_idempotency() {
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());
        use nsh_core::geometry::{px, size};

        let (cmd_tx, cmd_rx) = flume::bounded::<UiCommand>(8);
        let (wake_tx, wake_rx) = flume::unbounded::<()>();
        R201_HARNESS_SHUTDOWN_CALLS.with(|c| c.set(0));
        R201_HARNESS_OPEN_SETTINGS.with(|c| c.set(true));
        R201_HARNESS_CMD_TX.with(|slot| *slot.borrow_mut() = Some(cmd_tx));
        R201_HARNESS_ACTION_RX.with(|slot| *slot.borrow_mut() = Some(wake_rx));

        let mut core = nsh_core::Core::new(nsh_core::ApproxTextEngine, size(px(1440.0), px(900.0)));
        core.set_environment(nsh_core::element::Environment {
            os: nsh_core::platform::Os::Windows,
            ..Default::default()
        });
        // Simulate real Windows platform default where last window closing would auto-Quit unless
        // `sync_quit_mode_for_lifecycle` enforces `QuitMode::Explicit`.
        core.__set_default_quit_mode(QuitMode::Platform);
        core.mount_root(&nsh_core::element::Root::of::<R201RealQuitRoot>());
        let init_batch = core.commit().expect("initial mount batch");
        core.run_component_tasks();
        let init_cmds = collect_desktop_commands(&init_batch);
        // `DesktopCommand::SetQuitMode` is core-handled (`is_core_handled() == true`) inside
        // `nsh-core` and applied directly to `Core::quit_mode`; verify policy mapping here and
        // live enforcement below by closing the last window under Windows + `QuitMode::Platform`.
        assert_eq!(
            crate::window::quit_mode_for_lifecycle(
                workbench_core::process::LifecycleMode::DesktopCoupled
            ),
            QuitMode::Explicit,
            "DesktopCoupled startup must enforce QuitMode::Explicit"
        );
        let wb_node = find_window_node_id(&init_cmds, "workbench").expect("workbench window node");
        let st_node = find_window_node_id(&init_cmds, "settings").expect("settings window node");

        // 1. Settings + Workbench coexistence: closing Settings MUST NOT quit or shut down Core.
        core.component_event(
            st_node,
            nsh_core::EventKind::Window,
            &nsh_core::EventPayload::Window(Box::new(WindowEvent::Closed {
                cause: WindowCloseCause::ClosePress,
            })),
        );
        let after_st_cmds = core
            .commit()
            .map(|b| collect_desktop_commands(&b))
            .unwrap_or_default();
        assert_eq!(count_quit_commands(&after_st_cmds), 0);
        run_on_r201_core(&mut core, &wake_tx, |ui| {
            assert!(ui.signals.workbench_open.get_untracked());
            assert!(!ui.signals.settings_open.get_untracked());
        });
        assert_eq!(R201_HARNESS_SHUTDOWN_CALLS.with(Cell::get), 0);

        // 2. Dirty draft on active thread + close last window (Workbench X).
        run_on_r201_core(&mut core, &wake_tx, |ui| {
            handle_intent(
                ui,
                UiIntent::MutateDraft {
                    target_owner: Some("thr-r201".to_owned()),
                    expected_version: Some(0),
                    mutation: DraftMutation::SetText("退出前未保存草稿".to_owned()),
                },
            );
        });
        while cmd_rx.try_recv().is_ok() {}

        core.component_event(
            wb_node,
            nsh_core::EventKind::Window,
            &nsh_core::EventPayload::Window(Box::new(WindowEvent::Closed {
                cause: WindowCloseCause::ClosePress,
            })),
        );
        let mut total_quits = core
            .commit()
            .map(|b| count_quit_commands(&collect_desktop_commands(&b)))
            .unwrap_or(0);
        assert_eq!(
            total_quits, 0,
            "closing last window in DesktopCoupled must NEVER auto-emit Quit before DraftSaved ack"
        );
        assert_eq!(R201_HARNESS_SHUTDOWN_CALLS.with(Cell::get), 0);
        assert!(matches!(cmd_rx.try_recv(), Ok(UiCommand::SaveDraft { .. })));

        // Wait 120ms BEFORE delivering DraftSaved: Quit must remain 0 during the wait window!
        std::thread::sleep(Duration::from_millis(120));
        core.run_component_tasks();
        total_quits += core
            .commit()
            .map(|b| count_quit_commands(&collect_desktop_commands(&b)))
            .unwrap_or(0);
        assert_eq!(
            total_quits, 0,
            "Quit must still be 0 while awaiting delayed 150ms DraftSaved receipt"
        );
        assert_eq!(R201_HARNESS_SHUTDOWN_CALLS.with(Cell::get), 0);

        std::thread::sleep(Duration::from_millis(30));
        run_on_r201_core(&mut core, &wake_tx, |ui| {
            let mut driver = PumpDriver::new();
            let _ = driver.process_frames(
                ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::DraftSaved {
                        draft_key: "thr-r201".to_owned(),
                        version: 1,
                        saved_len: 24,
                        applied: true,
                    },
                })],
                150,
            );
        });

        let wait_start = Instant::now();
        while total_quits == 0 && wait_start.elapsed() < Duration::from_millis(400) {
            std::thread::sleep(Duration::from_millis(12));
            core.run_component_tasks();
            total_quits += core
                .commit()
                .map(|b| count_quit_commands(&collect_desktop_commands(&b)))
                .unwrap_or(0);
        }
        assert_eq!(
            total_quits, 1,
            "exactly ONE DesktopCommand::Quit after DraftSaved ack"
        );
        assert_eq!(
            R201_HARNESS_SHUTDOWN_CALLS.with(Cell::get),
            1,
            "shutdown_core must execute exactly ONCE"
        );
        run_on_r201_core(&mut core, &wake_tx, |ui| {
            assert!(ui.signals.tray_withdrawn_for_shutdown.get_untracked());
            let report = ui
                .shutdown_report
                .borrow()
                .clone()
                .expect("ShutdownReport must be populated");
            assert!(report.had_core);
            assert_eq!(report.confirmed_drafts, vec![("thr-r201".to_owned(), 1)]);
            assert!(report.diagnostic_summary().is_none());

            // 3. Duplicate exit triggers are strictly idempotent.
            handle_intent(ui, UiIntent::ExplicitQuit);
            begin_forced_app_quit_fallback(ui);
        });
        core.component_event(
            nsh_core::ROOT_ID,
            nsh_core::EventKind::Window,
            &nsh_core::EventPayload::Window(Box::new(WindowEvent::QuitRequest)),
        );
        core.run_component_tasks();
        total_quits += core
            .commit()
            .map(|b| count_quit_commands(&collect_desktop_commands(&b)))
            .unwrap_or(0);
        assert_eq!(total_quits, 1);
        assert_eq!(R201_HARNESS_SHUTDOWN_CALLS.with(Cell::get), 1);

        drop(wake_tx);
        R201_HARNESS_CMD_TX.with(|slot| *slot.borrow_mut() = None);

        // 4. Separate real-root check for `on_quit_request` (Ctrl/Cmd+Q) + duplicate trigger.
        let (cmd_tx2, _cmd_rx2) = flume::bounded::<UiCommand>(4);
        let (wake_tx2, wake_rx2) = flume::unbounded::<()>();
        R201_HARNESS_SHUTDOWN_CALLS.with(|c| c.set(0));
        R201_HARNESS_OPEN_SETTINGS.with(|c| c.set(false));
        R201_HARNESS_CMD_TX.with(|slot| *slot.borrow_mut() = Some(cmd_tx2));
        R201_HARNESS_ACTION_RX.with(|slot| *slot.borrow_mut() = Some(wake_rx2));

        let mut core2 =
            nsh_core::Core::new(nsh_core::ApproxTextEngine, size(px(1440.0), px(900.0)));
        core2.set_environment(nsh_core::element::Environment {
            os: nsh_core::platform::Os::Windows,
            ..Default::default()
        });
        core2.__set_default_quit_mode(QuitMode::Platform);
        core2.mount_root(&nsh_core::element::Root::of::<R201RealQuitRoot>());
        let _ = core2.commit();
        core2.run_component_tasks();

        core2.component_event(
            nsh_core::ROOT_ID,
            nsh_core::EventKind::Window,
            &nsh_core::EventPayload::Window(Box::new(WindowEvent::QuitRequest)),
        );
        // Simulate simultaneous tray QuitCompletely / duplicate ExplicitQuit.
        run_on_r201_core(&mut core2, &wake_tx2, |ui| {
            handle_intent(ui, UiIntent::ExplicitQuit);
        });
        let mut quits2 = 0usize;
        let deadline2 = Instant::now() + Duration::from_millis(250);
        while quits2 == 0 && Instant::now() < deadline2 {
            std::thread::sleep(Duration::from_millis(10));
            core2.run_component_tasks();
            quits2 += core2
                .commit()
                .map(|b| count_quit_commands(&collect_desktop_commands(&b)))
                .unwrap_or(0);
        }
        assert_eq!(quits2, 1);
        assert_eq!(R201_HARNESS_SHUTDOWN_CALLS.with(Cell::get), 1);

        drop(wake_tx2);
        R201_HARNESS_CMD_TX.with(|slot| *slot.borrow_mut() = None);
    }

    #[test]
    fn r2_01_draft_saved_timeout_applied_false_rejected_flush_and_offline_reports() {
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        // Case 1: >250ms DraftSaved timeout -> explicit failure report, then 1 shutdown + 1 Quit.
        {
            let (tx, _rx) = flume::bounded::<UiCommand>(8);
            let ui = Rc::new(make_test_ui_store(make_active_thread_store("thr-to")));
            let quit_count = Rc::new(Cell::new(0usize));
            let shutdown_count = Rc::new(Cell::new(0usize));
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                tx.try_send(cmd)
                    .map(|()| SendDisposition::Queued)
                    .map_err(|_| CommandSendError::Disconnected)
            }));
            let q_c = Rc::clone(&quit_count);
            *ui.quit_executor.borrow_mut() = Some(Rc::new(move || q_c.set(q_c.get() + 1)));
            let s_c = Rc::clone(&shutdown_count);
            *ui.core_shutdown_runner.borrow_mut() = Some(Rc::new(move || {
                s_c.set(s_c.get() + 1);
                true
            }));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some("thr-to".to_owned()),
                    expected_version: Some(0),
                    mutation: DraftMutation::SetText("超时草稿".to_owned()),
                },
            );
            let t0 = Instant::now();
            begin_graceful_quit(&ui, true);
            assert!(
                t0.elapsed() >= Duration::from_millis(230),
                "must wait bounded DraftSaved timeout window"
            );
            let rep = ui.shutdown_report.borrow().clone().expect("report");
            assert!(rep.had_core);
            assert!(rep.confirmed_drafts.is_empty());
            assert!(rep.failed_drafts.iter().any(|s| s.contains("timeout")));
            assert!(rep.diagnostic_summary().is_some());
            assert_eq!(shutdown_count.get(), 1);
            assert_eq!(quit_count.get(), 1);
        }

        // Case 2: DraftSaved { applied: false } -> explicit failure report in real async quit!
        {
            use nsh_core::geometry::{px, size};

            let (cmd_tx, _cmd_rx) = flume::bounded::<UiCommand>(8);
            let (wake_tx, wake_rx) = flume::unbounded::<()>();
            R201_HARNESS_SHUTDOWN_CALLS.with(|c| c.set(0));
            R201_HARNESS_OPEN_SETTINGS.with(|c| c.set(false));
            R201_HARNESS_CMD_TX.with(|slot| *slot.borrow_mut() = Some(cmd_tx));
            R201_HARNESS_ACTION_RX.with(|slot| *slot.borrow_mut() = Some(wake_rx));

            let mut core =
                nsh_core::Core::new(nsh_core::ApproxTextEngine, size(px(1440.0), px(900.0)));
            core.set_environment(nsh_core::element::Environment {
                os: nsh_core::platform::Os::Windows,
                ..Default::default()
            });
            core.__set_default_quit_mode(QuitMode::Platform);
            core.mount_root(&nsh_core::element::Root::of::<R201RealQuitRoot>());
            let _ = core.commit();
            core.run_component_tasks();

            run_on_r201_core(&mut core, &wake_tx, |ui| {
                handle_intent(
                    ui,
                    UiIntent::MutateDraft {
                        target_owner: Some("thr-r201".to_owned()),
                        expected_version: Some(0),
                        mutation: DraftMutation::SetText("applied_false草稿".to_owned()),
                    },
                );
                handle_intent(ui, UiIntent::ExplicitQuit);
            });
            run_on_r201_core(&mut core, &wake_tx, |ui| {
                let mut driver = PumpDriver::new();
                let _ = driver.process_frames(
                    ui,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: 1,
                        event: CoreEvent::DraftSaved {
                            draft_key: "thr-r201".to_owned(),
                            version: 1,
                            saved_len: 0,
                            applied: false,
                        },
                    })],
                    10,
                );
            });
            let mut quits = 0usize;
            let deadline = Instant::now() + Duration::from_millis(300);
            while quits == 0 && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
                core.run_component_tasks();
                quits += core
                    .commit()
                    .map(|b| count_quit_commands(&collect_desktop_commands(&b)))
                    .unwrap_or(0);
            }
            assert_eq!(quits, 1);
            run_on_r201_core(&mut core, &wake_tx, |ui| {
                let rep = ui.shutdown_report.borrow().clone().expect("report");
                assert!(rep.confirmed_drafts.is_empty());
                assert!(
                    rep.failed_drafts
                        .iter()
                        .any(|s| s.contains("applied=false"))
                );
                assert!(rep.diagnostic_summary().is_some());
            });
            drop(wake_tx);
            R201_HARNESS_CMD_TX.with(|slot| *slot.borrow_mut() = None);
        }

        // Case 3: Draft flush rejected by full/closed channel -> NEVER treated as saved, explicit report!
        {
            let ui = Rc::new(make_test_ui_store(make_active_thread_store("thr-rej")));
            let quit_count = Rc::new(Cell::new(0usize));
            let reject_flag = Rc::new(Cell::new(false));
            let rej_c = Rc::clone(&reject_flag);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if rej_c.get() {
                    Err(CommandSendError::Backpressure {
                        command: Box::new(cmd),
                        capacity: 1,
                    })
                } else {
                    Ok(SendDisposition::Queued)
                }
            }));
            let q_c = Rc::clone(&quit_count);
            *ui.quit_executor.borrow_mut() = Some(Rc::new(move || q_c.set(q_c.get() + 1)));
            *ui.core_shutdown_runner.borrow_mut() = Some(Rc::new(|| true));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some("thr-rej".to_owned()),
                    expected_version: Some(0),
                    mutation: DraftMutation::SetText("被拒草稿".to_owned()),
                },
            );
            reject_flag.set(true);
            begin_graceful_quit(&ui, true);
            let rep = ui.shutdown_report.borrow().clone().expect("report");
            assert!(rep.had_core);
            assert!(rep.confirmed_drafts.is_empty());
            assert_eq!(rep.rejected_drafts, vec!["thr-rej".to_owned()]);
            assert!(rep.diagnostic_summary().is_some());
            assert_eq!(quit_count.get(), 1);
        }

        // Case 4: Offline (`core.is_none()` and no command sink) distinguishes from live Core.
        {
            let ui = Rc::new(make_test_ui_store(make_active_thread_store("thr-off")));
            let quit_count = Rc::new(Cell::new(0usize));
            let q_c = Rc::clone(&quit_count);
            *ui.quit_executor.borrow_mut() = Some(Rc::new(move || q_c.set(q_c.get() + 1)));
            *ui.core_shutdown_runner.borrow_mut() = Some(Rc::new(|| false));
            begin_graceful_quit(&ui, true);
            let rep = ui.shutdown_report.borrow().clone().expect("report");
            assert!(!rep.had_core);
            assert!(rep.rejected_drafts.is_empty());
            assert!(rep.failed_drafts.is_empty());
            assert_eq!(quit_count.get(), 1);
        }

        owner.dispose();
    }

    #[test]
    fn r2_02_head_of_line_manual_blocking_retry_cancel_disconnected_coalesce_and_oneshot() {
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        let setup_exhausted_a_and_queued_b = || {
            let (tx, rx) = flume::bounded::<UiCommand>(1);
            tx.try_send(UiCommand::SampleMemoryTelemetry)
                .expect("fill capacity-1 channel");

            let ui = Rc::new(make_test_ui_store(WorkbenchStore::empty_state()));
            let hook_hits = Rc::new(Cell::new(0usize));
            let h_c = Rc::clone(&hook_hits);
            *ui.backpressure_retry_hook.borrow_mut() = Some(Rc::new(move || {
                h_c.set(h_c.get() + 1);
            }));
            let tx_c = tx.clone();
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| match tx_c.try_send(cmd) {
                Ok(()) => Ok(SendDisposition::Queued),
                Err(flume::TrySendError::Full(c)) => Err(CommandSendError::Backpressure {
                    command: Box::new(c),
                    capacity: 1,
                }),
                Err(flume::TrySendError::Disconnected(_)) => Err(CommandSendError::Disconnected),
            }));

            assert!(matches!(
                dispatch_core_command(&ui, UiCommand::SetBackgroundHostMode { enabled: true }),
                Err(CommandSendError::Backpressure { .. })
            ));
            assert!(matches!(
                dispatch_core_command(&ui, UiCommand::SetBackgroundHostMode { enabled: false }),
                Err(CommandSendError::Backpressure { .. })
            ));

            for _ in 0..MAX_MUTATING_BACKPRESSURE_RETRIES {
                assert_eq!(retry_backpressured_commands(&ui), 0);
            }
            assert_eq!(ui.exhausted_backpressure.borrow().len(), 1);
            assert!(ui.exhausted_backpressure.borrow()[0].waiting_manual);
            assert_eq!(ui.pending_backpressure.borrow().len(), 1);

            // Restore channel capacity!
            assert!(matches!(
                rx.try_recv(),
                Ok(UiCommand::SampleMemoryTelemetry)
            ));

            // Trigger timer/pump retry AND dispatch new write C = SetBackgroundHostMode(true).
            let hooks_before = hook_hits.get();
            assert_eq!(retry_backpressured_commands(&ui), 0);
            assert!(matches!(
                dispatch_core_command(&ui, UiCommand::SetBackgroundHostMode { enabled: true }),
                Err(CommandSendError::Backpressure { .. })
            ));
            assert_eq!(retry_backpressured_commands(&ui), 0);

            assert!(
                rx.try_recv().is_err(),
                "B and C sent count must be 0 while A is waiting manual action"
            );
            assert_eq!(
                hook_hits.get(),
                hooks_before,
                "auto-retry hook must stop spinning while head-of-line blocked"
            );
            (ui, rx)
        };

        // Branch 1: Manual retry A -> exact sequence [A(true), B(false), C(true)] each once!
        {
            let (ui, rx) = setup_exhausted_a_and_queued_b();
            let mut delivered = Vec::new();
            let sent = super::dispatch::retry_exhausted_commands_with(&ui, |cmd| {
                delivered.push(cmd);
                Ok(SendDisposition::Queued)
            });
            assert_eq!(sent, 3);
            assert!(rx.try_recv().is_err());
            assert_eq!(
                delivered
                    .iter()
                    .map(|c| match c {
                        UiCommand::SetBackgroundHostMode { enabled } => *enabled,
                        other => panic!("unexpected {other:?}"),
                    })
                    .collect::<Vec<_>>(),
                vec![true, false, true]
            );
            assert!(ui.exhausted_backpressure.borrow().is_empty());
            assert!(ui.pending_backpressure.borrow().is_empty());
        }

        // Branch 2: Manual cancel A -> A NOT resent, exact sequence [B(false), C(true)] each once!
        {
            let (ui, _rx) = setup_exhausted_a_and_queued_b();
            let mut delivered = Vec::new();
            let (removed, sent) = super::dispatch::cancel_exhausted_command_with(&ui, 0, |cmd| {
                delivered.push(cmd);
                Ok(SendDisposition::Queued)
            });
            assert!(removed);
            assert_eq!(sent, 2);
            assert_eq!(
                delivered
                    .iter()
                    .map(|c| match c {
                        UiCommand::SetBackgroundHostMode { enabled } => *enabled,
                        other => panic!("unexpected {other:?}"),
                    })
                    .collect::<Vec<_>>(),
                vec![false, true]
            );
        }

        // Disconnected halts delivery and retains pending; SaveDraft coalescing NEVER crosses a
        // causal barrier; one-shot ResolveApproval accepted once is never replayed.
        {
            let ui = make_test_ui_store(WorkbenchStore::empty_state());
            let make_draft = |ver: u64, text: &str| DraftPayload {
                draft_key: "thr-d".to_owned(),
                version: ver,
                text: text.to_owned(),
                references: Vec::new(),
                annotations: Vec::new(),
                images: Vec::new(),
                files: Vec::new(),
            };
            let _ = dispatch_core_command_with(
                &ui,
                UiCommand::SaveDraft {
                    payload: make_draft(1, "v1"),
                },
                |c| {
                    Err(CommandSendError::Backpressure {
                        command: Box::new(c),
                        capacity: 1,
                    })
                },
            );
            let _ = dispatch_core_command_with(
                &ui,
                UiCommand::SetBackgroundHostMode { enabled: true },
                |_| Ok(SendDisposition::Queued),
            );
            let _ = dispatch_core_command_with(
                &ui,
                UiCommand::SaveDraft {
                    payload: make_draft(2, "v2"),
                },
                |_| Ok(SendDisposition::Queued),
            );
            let _ = dispatch_core_command_with(
                &ui,
                UiCommand::SaveDraft {
                    payload: make_draft(3, "v3"),
                },
                |_| Ok(SendDisposition::Queued),
            );

            assert_eq!(
                retry_backpressured_with(&ui, |_| Err(CommandSendError::Disconnected)),
                0
            );
            assert_eq!(ui.pending_backpressure.borrow().len(), 3);

            let mut sent_seq = Vec::new();
            assert_eq!(
                retry_backpressured_with(&ui, |c| {
                    sent_seq.push(c);
                    Ok(SendDisposition::Queued)
                }),
                3
            );
            assert!(matches!(
                &sent_seq[0],
                UiCommand::SaveDraft { payload } if payload.version == 1
            ));
            assert!(matches!(
                &sent_seq[1],
                UiCommand::SetBackgroundHostMode { enabled: true }
            ));
            assert!(matches!(
                &sent_seq[2],
                UiCommand::SaveDraft { payload } if payload.version == 3
            ));

            let approvals_sent = Rc::new(Cell::new(0usize));
            let a_c = Rc::clone(&approvals_sent);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if matches!(cmd, UiCommand::ResolveApproval { .. }) {
                    a_c.set(a_c.get() + 1);
                }
                Ok(SendDisposition::Queued)
            }));
            handle_intent(
                &ui,
                UiIntent::ResolveApproval(ApprovalDecision {
                    host_id: None,
                    shared_workspace_id: None,
                    thread_id: "thr-d".to_owned(),
                    interaction_id: "int-1".to_owned(),
                    approved: true,
                    for_session: false,
                    note: None,
                }),
            );
            assert_eq!(approvals_sent.get(), 1);
            assert!(ui.pending_backpressure.borrow().is_empty());
            assert_eq!(retry_backpressured_commands(&ui), 0);
            assert_eq!(approvals_sent.get(), 1);
        }

        owner.dispose();
    }

    #[test]
    fn r2_03_draft_target_isolation_local_and_remote_creation_identity_conversion() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());
        let _latency_guard = LatencyTestGuard::acquire();

        // 1. Blank local new-thread edit (`Some("")`) -> switch to same-version B -> late edit
        //    targeting `Some("")` MUST NEVER tamper with B's draft!
        {
            let mut model = make_active_thread_store("thr-b");
            model.active_thread_id = None;
            let ui = make_test_ui_store(model);

            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(String::new()),
                    expected_version: Some(0),
                    mutation: DraftMutation::SetText("新稿草稿v1".to_owned()),
                },
            );
            assert_eq!(ui.model.borrow().draft_version_for(None), 1);

            ui.model.borrow_mut().active_thread_id = Some("thr-b".to_owned());
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some("thr-b".to_owned()),
                    expected_version: Some(0),
                    mutation: DraftMutation::SetText("会话B原始草稿".to_owned()),
                },
            );
            assert_eq!(ui.model.borrow().draft_version_for(Some("thr-b")), 1);

            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(String::new()),
                    expected_version: Some(1),
                    mutation: DraftMutation::SetText("迟到的新稿编辑".to_owned()),
                },
            );
            assert_eq!(
                ui.model.borrow().draft_payload_for(Some("thr-b")).text,
                "会话B原始草稿",
                "explicit Some(\"\") must never fall back to active thread B"
            );
            assert_eq!(
                ui.model.borrow().draft_payload_for(None).text,
                "迟到的新稿编辑"
            );
        }

        // 2. Local first send -> ThreadCreated + PromptSubmitted -> same-ID tail page accepted!
        {
            let ui = make_test_ui_store(make_active_thread_store("thr-prev"));
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let s_c = Rc::clone(&sent);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                s_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }));

            handle_intent(
                &ui,
                UiIntent::NewThread {
                    workspace_id: Some("ws-1".to_owned()),
                    harness: Some(HarnessKind::Codex),
                    host_id: None,
                    shared_workspace_id: None,
                },
            );
            handle_intent(
                &ui,
                UiIntent::SendDraft(SendDraftPayload {
                    workspace_id: "ws-1".to_owned(),
                    thread_id: None,
                    remote_host_id: None,
                    remote_shared_workspace_id: None,
                    content: "本地首发消息".to_owned(),
                    harness: HarnessKind::Codex,
                    model_id: None,
                    thinking_level: None,
                    references: Vec::new(),
                    annotations: Vec::new(),
                    images: Vec::new(),
                    files: Vec::new(),
                    request_next_prompts: false,
                    draft_key: String::new(),
                    draft_version: 1,
                    submit_source: DraftSubmitSource::Direct,
                }),
            );
            assert!(ui.pending_thread_create.borrow().is_some());

            let new_thread = make_active_thread_store("thr-created-1").threads.remove(0);
            let mut driver = PumpDriver::new();
            let _ = driver.process_frames(
                &ui,
                vec![
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 1,
                        event: CoreEvent::ThreadCreated {
                            thread: new_thread.clone(),
                            tail_page: make_remote_snapshot("thr-created-1", "m-created"),
                        },
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 2,
                        event: CoreEvent::PromptSubmitted {
                            thread: new_thread.clone(),
                            user_item: SequencedTranscriptItem {
                                item_seq: 2,
                                item: TranscriptItem::user("u-1", "本地首发消息", "刚刚"),
                            },
                            created_new_thread: true,
                            origin: SubmitOrigin::User {
                                draft_key: String::new(),
                                draft_version: 1,
                            },
                        },
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 3,
                        event: CoreEvent::ThreadTailPageLoaded {
                            thread: new_thread,
                            tail_page: make_remote_snapshot("thr-created-1", "m-tail"),
                        },
                    }),
                ],
                0,
            );
            assert!(matches!(
                &*ui.latest_selection.borrow(),
                Some(LatestSelectionTarget::Thread {
                    host_id: None,
                    thread_id,
                    ..
                }) if thread_id == "thr-created-1"
            ));
            assert_eq!(
                ui.model.borrow().active_thread_id.as_deref(),
                Some("thr-created-1")
            );
            assert!(
                !ui.needs_page_reload
                    .borrow()
                    .contains(&(Origin::Local, "thr-created-1".to_owned())),
                "same-ID tail page after local creation must be accepted as active thread"
            );
        }

        // 3. Remote new-thread -> CreateRemoteThread -> RemoteThreadOpened -> first delta;
        //    plus non-empty references block, switch-to-B non-stealing, version mismatch, failure.
        {
            let ui = make_test_ui_store(make_active_thread_store("thr-b"));
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let s_c = Rc::clone(&sent);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                s_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }));

            handle_intent(
                &ui,
                UiIntent::NewThread {
                    workspace_id: None,
                    harness: Some(HarnessKind::Codex),
                    host_id: Some("peer-r".to_owned()),
                    shared_workspace_id: Some("sw-r".to_owned()),
                },
            );
            let remote_new_key = WorkbenchStore::remote_new_thread_draft_key("peer-r", "sw-r");
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(remote_new_key.clone()),
                    expected_version: Some(0),
                    mutation: DraftMutation::SetText("远端新会话首条消息".to_owned()),
                },
            );
            sent.borrow_mut().clear();

            handle_intent(
                &ui,
                UiIntent::SendDraft(SendDraftPayload {
                    workspace_id: String::new(),
                    thread_id: None,
                    remote_host_id: Some("peer-r".to_owned()),
                    remote_shared_workspace_id: Some("sw-r".to_owned()),
                    content: "带引用远端首发".to_owned(),
                    harness: HarnessKind::Codex,
                    model_id: None,
                    thinking_level: None,
                    references: vec![ThreadReference {
                        uri: "thread://local-ref".to_owned(),
                        thread_id: "local-ref".to_owned(),
                        host_id: None,
                        title: "引用".to_owned(),
                        harness: HarnessKind::Codex,
                        pinned_item_seq: None,
                    }],
                    annotations: Vec::new(),
                    images: Vec::new(),
                    files: Vec::new(),
                    request_next_prompts: false,
                    draft_key: remote_new_key.clone(),
                    draft_version: 1,
                    submit_source: DraftSubmitSource::Direct,
                }),
            );
            assert!(
                sent.borrow().is_empty(),
                "non-empty references must block CreateRemoteThread"
            );
            assert!(ui.transient.borrow().last_submit_rejection.is_some());
            assert_eq!(
                ui.model
                    .borrow()
                    .draft_payload_for(Some(&remote_new_key))
                    .text,
                "远端新会话首条消息"
            );

            handle_intent(
                &ui,
                UiIntent::SendDraft(SendDraftPayload {
                    workspace_id: String::new(),
                    thread_id: None,
                    remote_host_id: Some("peer-r".to_owned()),
                    remote_shared_workspace_id: Some("sw-r".to_owned()),
                    content: "远端新会话首条消息".to_owned(),
                    harness: HarnessKind::Codex,
                    model_id: None,
                    thinking_level: None,
                    references: Vec::new(),
                    annotations: Vec::new(),
                    images: Vec::new(),
                    files: Vec::new(),
                    request_next_prompts: false,
                    draft_key: remote_new_key.clone(),
                    draft_version: 1,
                    submit_source: DraftSubmitSource::Direct,
                }),
            );
            assert!(matches!(
                sent.borrow().as_slice(),
                [UiCommand::CreateRemoteThread { host_id, shared_workspace_id, .. }]
                if host_id == "peer-r" && shared_workspace_id == "sw-r"
            ));

            let mut driver = PumpDriver::new();
            let _ = driver.process_frames(
                &ui,
                vec![
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 1,
                        event: CoreEvent::RemoteThreadOpened {
                            host_id: "peer-r".to_owned(),
                            thread: make_remote_summary("peer-r", "sw-r", "rem-new-1"),
                            snapshot: make_remote_snapshot("rem-new-1", "rem-msg-1"),
                            pending_interactions: Vec::new(),
                            subscription_id: 11,
                        },
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 2,
                        event: CoreEvent::RemoteThreadUpdated {
                            host_id: "peer-r".to_owned(),
                            thread_id: "rem-new-1".to_owned(),
                            update: RemoteThreadViewUpdate::StreamTextDelta {
                                item_id: "rem-msg-1".to_owned(),
                                delta: "首个远端增量".to_owned(),
                            },
                            latest_seq: Some(1),
                        },
                    }),
                ],
                0,
            );
            assert!(driver.poll_tail_flush(&ui, 25));
            assert!(matches!(
                &*ui.latest_selection.borrow(),
                Some(LatestSelectionTarget::Thread {
                    host_id: Some(host_id),
                    thread_id,
                    ..
                }) if host_id == "peer-r" && thread_id == "rem-new-1"
            ));
            let rem_text = match &ui
                .model
                .borrow()
                .active_remote_thread
                .as_ref()
                .expect("remote thread open")
                .thread
                .transcript[0]
            {
                TranscriptItem::AssistantMessage { content, .. } => content.clone(),
                other => panic!("unexpected {other:?}"),
            };
            assert_eq!(rem_text, "首个远端增量");
            assert!(
                ui.model
                    .borrow()
                    .draft_payload_for(Some(&remote_new_key))
                    .text
                    .is_empty(),
                "matching draft version must clear remote new-thread draft upon creation"
            );

            // Switch to B + edit newer draft while create is in flight -> non-stealing + keep draft.
            handle_intent(
                &ui,
                UiIntent::NewThread {
                    workspace_id: None,
                    harness: Some(HarnessKind::Codex),
                    host_id: Some("peer-r".to_owned()),
                    shared_workspace_id: Some("sw-r".to_owned()),
                },
            );
            let ver_before = ui.model.borrow().draft_version_for(Some(&remote_new_key));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(remote_new_key.clone()),
                    expected_version: Some(ver_before),
                    mutation: DraftMutation::SetText("再次创建草稿".to_owned()),
                },
            );
            let ver_send = ui.model.borrow().draft_version_for(Some(&remote_new_key));
            handle_intent(
                &ui,
                UiIntent::SendDraft(SendDraftPayload {
                    workspace_id: String::new(),
                    thread_id: None,
                    remote_host_id: Some("peer-r".to_owned()),
                    remote_shared_workspace_id: Some("sw-r".to_owned()),
                    content: "再次创建草稿".to_owned(),
                    harness: HarnessKind::Codex,
                    model_id: None,
                    thinking_level: None,
                    references: Vec::new(),
                    annotations: Vec::new(),
                    images: Vec::new(),
                    files: Vec::new(),
                    request_next_prompts: false,
                    draft_key: remote_new_key.clone(),
                    draft_version: ver_send,
                    submit_source: DraftSubmitSource::Direct,
                }),
            );
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(remote_new_key.clone()),
                    expected_version: Some(ver_send),
                    mutation: DraftMutation::SetText("期间新编辑必须保留".to_owned()),
                },
            );
            handle_intent(
                &ui,
                UiIntent::SelectThread {
                    host_id: None,
                    shared_workspace_id: None,
                    thread_id: "thr-b".to_owned(),
                    target_seq: None,
                },
            );
            ui.model.borrow_mut().active_thread_id = Some("thr-b".to_owned());

            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 3,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: "peer-r".to_owned(),
                        thread: make_remote_summary("peer-r", "sw-r", "rem-new-2"),
                        snapshot: make_remote_snapshot("rem-new-2", "rem-msg-2"),
                        pending_interactions: Vec::new(),
                        subscription_id: 12,
                    },
                })],
                40,
            );
            assert_eq!(ui.model.borrow().active_thread_id.as_deref(), Some("thr-b"));
            assert_eq!(
                ui.model
                    .borrow()
                    .draft_payload_for(Some(&remote_new_key))
                    .text,
                "期间新编辑必须保留"
            );

            // Create failure clears pending create, preserves draft, and never auto-resends.
            handle_intent(
                &ui,
                UiIntent::NewThread {
                    workspace_id: None,
                    harness: Some(HarnessKind::Codex),
                    host_id: Some("peer-r".to_owned()),
                    shared_workspace_id: Some("sw-r".to_owned()),
                },
            );
            let ver_fail = ui.model.borrow().draft_version_for(Some(&remote_new_key));
            sent.borrow_mut().clear();
            handle_intent(
                &ui,
                UiIntent::SendDraft(SendDraftPayload {
                    workspace_id: String::new(),
                    thread_id: None,
                    remote_host_id: Some("peer-r".to_owned()),
                    remote_shared_workspace_id: Some("sw-r".to_owned()),
                    content: "期间新编辑必须保留".to_owned(),
                    harness: HarnessKind::Codex,
                    model_id: None,
                    thinking_level: None,
                    references: Vec::new(),
                    annotations: Vec::new(),
                    images: Vec::new(),
                    files: Vec::new(),
                    request_next_prompts: false,
                    draft_key: remote_new_key.clone(),
                    draft_version: ver_fail,
                    submit_source: DraftSubmitSource::Direct,
                }),
            );
            assert_eq!(sent.borrow().len(), 1);
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 4,
                    event: CoreEvent::Error {
                        operation: "CreateRemoteThread".to_owned(),
                        message: "peer refused".to_owned(),
                    },
                })],
                60,
            );
            assert!(ui.pending_thread_create.borrow().is_none());
            assert_eq!(
                ui.model
                    .borrow()
                    .draft_payload_for(Some(&remote_new_key))
                    .text,
                "期间新编辑必须保留"
            );
            assert_eq!(
                sent.borrow().len(),
                1,
                "failed create must never auto-resend"
            );
        }

        owner.dispose();
    }

    #[test]
    fn r2_04_consumer_isolated_single_flight_search_and_history_paging() {
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        let ui = make_test_ui_store(make_active_thread_store("thr-page"));
        let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
        let s_c = Rc::clone(&sent);
        *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
            s_c.borrow_mut().push(cmd);
            Ok(SendDisposition::Queued)
        }));

        // 1. Concurrent Palette (page_size=20) + Sidebar (page_size=50) same query page 0!
        handle_intent(
            &ui,
            UiIntent::OpenPalette {
                initial_query: Some("rust".to_owned()),
            },
        );
        handle_intent(
            &ui,
            UiIntent::SearchThreads {
                consumer: SearchConsumer::Palette,
                query: "rust".to_owned(),
                inbox_only: false,
                page: 0,
                page_size: 20,
            },
        );
        handle_intent(
            &ui,
            UiIntent::SearchThreads {
                consumer: SearchConsumer::Sidebar,
                query: "rust".to_owned(),
                inbox_only: false,
                page: 0,
                page_size: 50,
            },
        );
        assert_eq!(sent.borrow().len(), 1);
        assert!(matches!(
            &sent.borrow()[0],
            UiCommand::SearchThreads { page_size: 20, .. }
        ));

        let mut driver = PumpDriver::new();
        handle_intent(&ui, UiIntent::ClosePalette);
        handle_intent(
            &ui,
            UiIntent::OpenPalette {
                initial_query: Some("nsh".to_owned()),
            },
        );
        let out_stale_pal = driver.process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 1,
                event: CoreEvent::SearchResults(ThreadSearchPage {
                    query: "rust".to_owned(),
                    inbox_only: false,
                    threads: Vec::new(),
                    results: Vec::new(),
                    total_matches: 99,
                    page: 0,
                    page_size: 20,
                    has_more: false,
                }),
            })],
            0,
        );
        assert!(ui.transient.borrow().palette_search_results.is_none());
        assert_eq!(ui.model.borrow().search_total_matches, 0);
        assert_eq!(out_stale_pal.commands.len(), 1);
        assert!(matches!(
            &out_stale_pal.commands[0],
            UiCommand::SearchThreads { page_size: 50, .. }
        ));

        let _ = driver.process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 2,
                event: CoreEvent::SearchResults(ThreadSearchPage {
                    query: "rust".to_owned(),
                    inbox_only: false,
                    threads: Vec::new(),
                    results: Vec::new(),
                    total_matches: 7,
                    page: 0,
                    page_size: 50,
                    has_more: false,
                }),
            })],
            5,
        );
        assert_eq!(ui.model.borrow().search_total_matches, 7);
        assert!(ui.transient.borrow().palette_search_results.is_none());

        // 2. Concurrent Transcript + LibraryInspector Older pages + Newer + LoadTranscriptUntilSeq + Error!
        sent.borrow_mut().clear();
        ui.model.borrow_mut().threads[0].earliest_loaded_seq = Some(20);
        let initial_transcript_len = ui.model.borrow().threads[0].transcript.len();

        handle_intent(
            &ui,
            UiIntent::LoadOlderTranscript {
                consumer: PageConsumer::LibraryInspector,
                thread_id: "thr-page".to_owned(),
                before_seq: 50,
                limit: 10,
            },
        );
        handle_intent(
            &ui,
            UiIntent::LoadOlderTranscript {
                consumer: PageConsumer::Transcript,
                thread_id: "thr-page".to_owned(),
                before_seq: 20,
                limit: 30,
            },
        );
        handle_intent(
            &ui,
            UiIntent::LoadNewerTranscript {
                consumer: PageConsumer::Transcript,
                thread_id: "thr-page".to_owned(),
                after_seq: 1,
                limit: 20,
            },
        );
        assert_eq!(sent.borrow().len(), 2);

        let out_insp = driver.process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 3,
                event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                    thread_id: "thr-page".to_owned(),
                    items: vec![SequencedTranscriptItem {
                        item_seq: 40,
                        item: TranscriptItem::assistant("insp-40", "检查器内容", "刚刚", false),
                    }],
                    total_items: 50,
                    earliest_seq: Some(40),
                    latest_seq: Some(40),
                    has_more: true,
                    has_newer: true,
                    payload_blobs: Vec::new(),
                }),
            })],
            10,
        );
        assert!(ui.transient.borrow().library_inspector_page.is_some());
        assert_eq!(
            ui.model.borrow().threads[0].transcript.len(),
            initial_transcript_len,
            "LibraryInspector page must never mutate main transcript"
        );
        assert!(
            out_insp
                .commands
                .iter()
                .any(|c| matches!(c, UiCommand::LoadOlderTranscriptPage { before_seq: 20, .. }))
        );

        let _ = driver.process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 4,
                event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                    thread_id: "thr-page".to_owned(),
                    items: vec![SequencedTranscriptItem {
                        item_seq: 10,
                        item: TranscriptItem::assistant("tr-10", "正文历史页", "刚刚", false),
                    }],
                    total_items: 50,
                    earliest_seq: Some(10),
                    latest_seq: Some(10),
                    has_more: false,
                    has_newer: false,
                    payload_blobs: Vec::new(),
                }),
            })],
            15,
        );
        assert_eq!(
            ui.transient
                .borrow()
                .library_inspector_page
                .as_ref()
                .and_then(|p| p.earliest_seq),
            Some(40),
            "Transcript page must never overwrite LibraryInspector buffer"
        );
        assert!(ui.model.borrow().threads[0].transcript.iter().any(|item| {
            matches!(item, TranscriptItem::AssistantMessage { id, .. } if id == "tr-10")
        }));

        sent.borrow_mut().clear();
        handle_intent(
            &ui,
            UiIntent::DispatchCore(Box::new(UiCommand::LoadTranscriptUntilSeq {
                thread_id: "thr-page".to_owned(),
                target_seq: 5,
                before_seq: 40,
            })),
        );
        handle_intent(
            &ui,
            UiIntent::LoadOlderTranscript {
                consumer: PageConsumer::LibraryInspector,
                thread_id: "thr-page".to_owned(),
                before_seq: 30,
                limit: 10,
            },
        );
        assert_eq!(sent.borrow().len(), 1);
        let out_err = driver.process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 5,
                event: CoreEvent::Error {
                    operation: "LoadTranscriptUntilSeq".to_owned(),
                    message: "transient sqlite busy".to_owned(),
                },
            })],
            20,
        );
        assert!(
            out_err
                .commands
                .iter()
                .any(|c| matches!(c, UiCommand::LoadOlderTranscriptPage { before_seq: 30, .. })),
            "error on in-flight Older page must pump queued request"
        );

        owner.dispose();
    }

    #[test]
    fn r2_05_recovery_metadata_backpressure_stale_snapshot_remote_errors_and_timeouts() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());

        // 1. Cross-batch backpressured gen-1 SelectThread(A) -> user switches to NewThread
        //    -> restore channel capacity -> assert old SelectThread(A) sent count == 0!
        {
            let ui = Rc::new(make_test_ui_store(make_active_thread_store("thr-a")));
            let driver = Rc::new(RefCell::new(PumpDriver::new()));

            let drv_val = Rc::clone(&driver);
            *ui.recovery_validator_hook.borrow_mut() = Some(Rc::new(move |meta| {
                drv_val.borrow().recovery.is_meta_valid(meta)
            }));
            let drv_acc = Rc::clone(&driver);
            *ui.recovery_accepted_hook.borrow_mut() = Some(Rc::new(move |meta| {
                drv_acc.borrow_mut().recovery.record_command_accepted(meta);
            }));
            let drv_tgt = Rc::clone(&driver);
            *ui.recovery_target_hook.borrow_mut() =
                Some(Rc::new(move |local, local_seq, remote| {
                    drv_tgt
                        .borrow_mut()
                        .recovery
                        .update_user_target(local, local_seq, remote);
                }));

            let lag1 = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Lagged { missed_from_seq: 2 }],
                0,
            );
            assert!(lag1.needs_ack_resync);
            for rcmd in lag1.post_ack_commands {
                assert!(
                    super::dispatch::dispatch_recovery_command_with(&ui, rcmd, |_| {
                        Ok(SendDisposition::Queued)
                    })
                    .is_ok()
                );
            }

            let snap1 = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 10,
                    event: CoreEvent::InitialStateLoaded(empty_initial_snapshot()),
                })],
                10,
            );
            assert_eq!(snap1.recovery_commands.len(), 1);
            for rcmd in snap1.recovery_commands {
                assert!(matches!(
                    super::dispatch::dispatch_recovery_command_with(&ui, rcmd, |c| {
                        Err(CommandSendError::Backpressure {
                            command: Box::new(c),
                            capacity: 1,
                        })
                    }),
                    Err(CommandSendError::Backpressure { .. })
                ));
            }
            assert_eq!(ui.pending_backpressure.borrow().len(), 1);
            assert!(ui.pending_backpressure.borrow()[0].recovery.is_some());

            handle_intent(
                &ui,
                UiIntent::NewThread {
                    workspace_id: None,
                    harness: None,
                    host_id: None,
                    shared_workspace_id: None,
                },
            );

            let mut sent_cmds = Vec::new();
            let sent = retry_backpressured_with(&ui, |c| {
                sent_cmds.push(c);
                Ok(SendDisposition::Queued)
            });
            assert_eq!(
                sent, 0,
                "stale backpressured SelectThread(A) must NEVER be sent"
            );
            assert!(sent_cmds.is_empty());
            assert!(ui.pending_backpressure.borrow().is_empty());
        }

        // 2. Two indistinguishable InitialStateLoaded snapshots: gen-1 stale response dropped
        //    BEFORE reduce() (does NOT mutate model or advance gen-2!).
        {
            let ui = make_test_ui_store(make_active_thread_store("thr-keep"));
            let mut driver = PumpDriver::new();

            let _ =
                driver.process_frames(&ui, vec![SubscriberFrame::Lagged { missed_from_seq: 1 }], 0);
            driver
                .recovery
                .record_command_accepted(&RecoveryCommandMeta {
                    generation: 1,
                    phase: RecoveryPhase::InitialSnapshot,
                    target: RecoveryTarget::InitialSnapshot,
                    target_local_seq: None,
                });
            let _ =
                driver.process_frames(&ui, vec![SubscriberFrame::Lagged { missed_from_seq: 5 }], 5);
            assert!(matches!(
                driver.recovery.stage,
                RecoveryStage::AwaitingInitialState { generation: 2, .. }
            ));

            let mut stale_snap = empty_initial_snapshot();
            stale_snap
                .threads_page
                .threads
                .push(make_active_thread_store("thr-stale-gen1").threads.remove(0));
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 10,
                    event: CoreEvent::InitialStateLoaded(stale_snap),
                })],
                10,
            );
            assert!(matches!(
                driver.recovery.stage,
                RecoveryStage::AwaitingInitialState { generation: 2, .. }
            ));
            assert!(
                !ui.model
                    .borrow()
                    .threads
                    .iter()
                    .any(|t| t.id == "thr-stale-gen1"),
                "stale gen-1 snapshot must be discarded BEFORE reduce()"
            );
        }

        // 3. Same thread_id across different host_id + real Core remote error format matching +
        //    unrelated host error MUST NOT lift isolation + runtime stage timeout!
        {
            let ui = make_test_ui_store(WorkbenchStore::empty_state());
            let mut driver = PumpDriver::new();
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: "peer-a".to_owned(),
                        thread: make_remote_summary("peer-a", "sw-a", "thr-shared"),
                        snapshot: make_remote_snapshot("thr-shared", "m-a"),
                        pending_interactions: Vec::new(),
                        subscription_id: 1,
                    },
                })],
                0,
            );
            let _ =
                driver.process_frames(&ui, vec![SubscriberFrame::Lagged { missed_from_seq: 2 }], 5);
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 10,
                    event: CoreEvent::InitialStateLoaded(initial_snapshot_with_peers(&["peer-a"])),
                })],
                10,
            );
            assert!(matches!(
                driver.recovery.stage,
                RecoveryStage::AwaitingActiveThreadReload {
                    target_remote: Some((ref h, ref t, _)),
                    ..
                } if h == "peer-a" && t == "thr-shared"
            ));

            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 11,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: "peer-b".to_owned(),
                        thread: make_remote_summary("peer-b", "sw-b", "thr-shared"),
                        snapshot: make_remote_snapshot("thr-shared", "m-b"),
                        pending_interactions: Vec::new(),
                        subscription_id: 2,
                    },
                })],
                15,
            );
            assert!(
                matches!(
                    driver.recovery.stage,
                    RecoveryStage::AwaitingActiveThreadReload { .. }
                ),
                "different host_id with same thread_id must not complete peer-a recovery"
            );

            assert_eq!(
                parse_operation_and_target("OpenRemoteThread(peer-b/thr-9)"),
                ("OpenRemoteThread", Some("peer-b/thr-9"))
            );
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 12,
                    event: CoreEvent::Error {
                        operation: "OpenRemoteThread(peer-b/thr-9)".to_owned(),
                        message: "unrelated host offline".to_owned(),
                    },
                })],
                20,
            );
            assert!(
                matches!(
                    driver.recovery.stage,
                    RecoveryStage::AwaitingActiveThreadReload { .. }
                ),
                "unrelated remote error must never lift active peer-a isolation"
            );

            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 13,
                    event: CoreEvent::Error {
                        operation: "RemoteThreadStream(peer-a/thr-shared)".to_owned(),
                        message: "stream dropped".to_owned(),
                    },
                })],
                25,
            );
            assert_eq!(driver.recovery.stage, RecoveryStage::Idle);
            assert!(ui.signals.recovery_error.get_untracked().is_some());
            assert!(ui.needs_page_reload.borrow().contains(&(
                Origin::Remote {
                    host: "peer-a".to_owned()
                },
                "thr-shared".to_owned()
            )));

            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Lagged {
                    missed_from_seq: 14,
                }],
                30,
            );
            let future_now = Instant::now() + RECOVERY_STAGE_TIMEOUT + Duration::from_secs(1);
            let timeout_msg = driver.check_recovery_timeout(&ui, future_now);
            assert!(
                timeout_msg.is_some(),
                "runtime stage timeout must fire RecoveryTimeout"
            );
            assert_eq!(driver.recovery.stage, RecoveryStage::Idle);
            assert!(ui.signals.recovery_error.get_untracked().is_some());
        }

        // 4. Two-stage startup watchdog: first timeout triggers retry, second surfaces error.
        {
            let ui = make_test_ui_store(WorkbenchStore::empty_state());
            let retry_cmds = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let rc = Rc::clone(&retry_cmds);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                rc.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }));
            assert!(evaluate_initial_snapshot_watchdog(&ui));
            assert!(*ui.startup_retry_dispatched.borrow());
            assert!(matches!(
                retry_cmds.borrow().as_slice(),
                [UiCommand::LoadInitialState { .. }]
            ));
            assert!(!evaluate_initial_snapshot_watchdog(&ui));
            assert!(ui.transient.borrow().startup_error.is_some());
        }

        owner.dispose();
    }

    #[test]
    fn r2_06_authoritative_tabs_64_cap_second_recovery_archive_revocation_and_startup_load() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());

        // 1. A -> B -> close -> undo -> reload/restart: memory, prefs, active key ALL match!
        {
            let ui = make_test_ui_store(WorkbenchStore::empty_state());
            handle_intent(
                &ui,
                UiIntent::SwitchSessionTab {
                    tab_key: "local:thr-a".to_owned(),
                },
            );
            handle_intent(
                &ui,
                UiIntent::SwitchSessionTab {
                    tab_key: "local:thr-b".to_owned(),
                },
            );
            assert_eq!(
                ui.session_tabs.borrow().tabs,
                vec!["local:thr-a".to_owned(), "local:thr-b".to_owned()]
            );
            assert_eq!(
                current_ui_preferences().session_tabs,
                ui.session_tabs.borrow().tabs
            );
            assert_eq!(
                current_ui_preferences().session_tab_active.as_deref(),
                Some("local:thr-b")
            );

            handle_intent(
                &ui,
                UiIntent::CloseSessionTab {
                    tab_key: "local:thr-b".to_owned(),
                },
            );
            assert_eq!(
                ui.session_tabs.borrow().tabs,
                vec!["local:thr-a".to_owned()]
            );
            assert_eq!(
                current_ui_preferences().session_tabs,
                vec!["local:thr-a".to_owned()]
            );
            assert_eq!(
                current_ui_preferences().session_tab_active.as_deref(),
                Some("local:thr-a")
            );

            handle_intent(&ui, UiIntent::ReopenClosedTab);
            assert_eq!(
                ui.session_tabs.borrow().tabs,
                vec!["local:thr-a".to_owned(), "local:thr-b".to_owned()]
            );
            assert_eq!(
                current_ui_preferences().session_tabs,
                ui.session_tabs.borrow().tabs
            );
            assert_eq!(
                current_ui_preferences().session_tab_active.as_deref(),
                Some("local:thr-b")
            );

            let restarted = UiStore::new(
                WorkbenchStore::empty_for_persistence(),
                None,
                current_ui_preferences(),
                ThemeMode::Dark,
                WindowChromeMode::Native,
                1440.0,
                900.0,
                false,
                None,
                false,
                false,
            );
            assert_eq!(
                restarted.session_tabs.borrow().tabs,
                ui.session_tabs.borrow().tabs
            );
            assert_eq!(
                restarted.session_tabs.borrow().active_tab,
                ui.session_tabs.borrow().active_tab
            );
        }

        // 2. 64 -> 65 boundary: 65th rejected cleanly; memory, prefs, active key stay identical!
        {
            update_ui_preferences(|p| *p = UiPreferences::default());
            let ui = make_test_ui_store(WorkbenchStore::empty_state());
            for i in 0..crate::theme::MAX_SESSION_TABS {
                assert!(ui.open_and_activate_session_tab(format!("local:t-{i}")));
            }
            assert!(!ui.open_and_activate_session_tab("local:t-64".to_owned()));
            assert_eq!(
                ui.session_tabs.borrow().tabs.len(),
                crate::theme::MAX_SESSION_TABS
            );
            assert_eq!(
                current_ui_preferences().session_tabs,
                ui.session_tabs.borrow().tabs
            );
            assert_eq!(
                current_ui_preferences().session_tab_active,
                ui.session_tabs.borrow().active_tab
            );
            assert_eq!(
                ui.session_tabs.borrow().active_tab.as_deref(),
                Some("local:t-63")
            );
        }

        // 3. Second recovery cycle where InitialStateLoaded lacks an off-page tab -> hydrate restores it!
        {
            let mut prefs = UiPreferences::default();
            prefs.open_session_tab("local:thr-off2".to_owned(), None);
            prefs.set_session_tab_active(Some("local:thr-off2".to_owned()));
            update_ui_preferences(|p| *p = prefs.clone());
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
            let mut driver = PumpDriver::new();
            let _ = driver.process_frames(
                &ui,
                vec![
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 1,
                        event: CoreEvent::InitialStateLoaded(empty_initial_snapshot()),
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 2,
                        event: CoreEvent::PinnedThreadsHydrated {
                            threads: vec![make_active_thread_store("thr-off2").threads.remove(0)],
                        },
                    }),
                ],
                0,
            );
            assert!(!*ui.pending_initial_hydration.borrow());

            let _ =
                driver.process_frames(&ui, vec![SubscriberFrame::Lagged { missed_from_seq: 3 }], 5);
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 10,
                    event: CoreEvent::InitialStateLoaded(empty_initial_snapshot()),
                })],
                10,
            );
            assert!(
                *ui.pending_initial_hydration.borrow(),
                "second recovery cycle must re-arm hydration guard before pruning off-page tabs"
            );
            assert!(
                ui.session_tabs
                    .borrow()
                    .tabs
                    .contains(&"local:thr-off2".to_owned())
            );
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 11,
                    event: CoreEvent::PinnedThreadsHydrated {
                        threads: vec![make_active_thread_store("thr-off2").threads.remove(0)],
                    },
                })],
                15,
            );
            assert!(
                ui.session_tabs
                    .borrow()
                    .tabs
                    .contains(&"local:thr-off2".to_owned())
            );
        }

        // 4. Archive active tab + peer revocation cleanup + interleaved settings patch!
        {
            let mut prefs = UiPreferences::default();
            prefs.open_session_tab("local:thr-arch".to_owned(), None);
            prefs.open_session_tab("local:thr-stay".to_owned(), None);
            prefs.open_session_tab("remote:peer-rev:r-1".to_owned(), None);
            prefs.set_session_tab_active(Some("local:thr-arch".to_owned()));
            update_ui_preferences(|p| *p = prefs.clone());

            let ui = UiStore::new(
                make_active_thread_store("thr-arch"),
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
            handle_intent(
                &ui,
                UiIntent::UpdatePreferencePatch(UiPreferencePatch::HumorousProcessCopy(false)),
            );
            handle_intent(
                &ui,
                UiIntent::SwitchSessionTab {
                    tab_key: "local:thr-extra".to_owned(),
                },
            );
            assert!(!current_ui_preferences().humorous_process_copy);
            assert!(
                current_ui_preferences()
                    .session_tabs
                    .contains(&"local:thr-extra".to_owned())
            );

            let mut driver = PumpDriver::new();
            let _ = driver.process_frames(
                &ui,
                vec![
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 1,
                        event: CoreEvent::ThreadArchived {
                            root_thread_id: "thr-arch".to_owned(),
                            archived_thread_ids: vec!["thr-arch".to_owned()],
                            archived_threads: Vec::new(),
                            native_archive_synced_count: 1,
                        },
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 2,
                        event: CoreEvent::PairedPeerRevocationUpdated {
                            host_id: "peer-rev".to_owned(),
                            revoked: true,
                            peers: vec![PairedPeerRecord {
                                host_id: "peer-rev".to_owned(),
                                display_name: "Revoked".to_owned(),
                                cert_sha256: "fp".to_owned(),
                                endpoints: Vec::new(),
                                relay_url: None,
                                paired_at_ms: 1,
                                revoked: true,
                                updated_at_ms: 2,
                            }],
                        },
                    }),
                ],
                0,
            );
            assert!(
                !ui.session_tabs
                    .borrow()
                    .tabs
                    .contains(&"local:thr-arch".to_owned())
            );
            assert!(
                !ui.session_tabs
                    .borrow()
                    .tabs
                    .contains(&"remote:peer-rev:r-1".to_owned())
            );
            assert_eq!(
                current_ui_preferences().session_tabs,
                ui.session_tabs.borrow().tabs
            );
        }

        // 5. Startup active tab triggers SelectThread body load vs start_in_new_thread_mode stays blank.
        {
            let mut prefs = UiPreferences::default();
            prefs.new_session_model_policy = crate::theme::NewSessionModelPolicy::Manual;
            prefs
                .manual_default_models
                .insert(HarnessKind::Codex, "gpt-5.4".to_owned());
            prefs.open_session_tab("local:thr-boot".to_owned(), None);
            prefs.set_session_tab_active(Some("local:thr-boot".to_owned()));
            let cmds_live = build_startup_commands_with_options(&prefs, false);
            assert!(
                cmds_live
                    .iter()
                    .any(|c| matches!(c, UiCommand::SyncAllHarnessDefaults { .. }))
            );
            assert!(
                cmds_live
                    .iter()
                    .any(|c| matches!(c, UiCommand::ListArchivedThreads))
            );
            assert!(
                cmds_live
                    .iter()
                    .any(|c| matches!(c, UiCommand::SampleMemoryTelemetry))
            );
            let cmds_auto = build_startup_commands_with_options(&prefs, true);
            assert!(
                !cmds_auto
                    .iter()
                    .any(|c| matches!(c, UiCommand::SampleMemoryTelemetry))
            );

            update_ui_preferences(|p| *p = prefs.clone());
            let mut snap = empty_initial_snapshot();
            snap.threads_page
                .threads
                .push(make_active_thread_store("thr-boot").threads.remove(0));

            let ui_boot = UiStore::new(
                WorkbenchStore::empty_for_persistence(),
                None,
                prefs.clone(),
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
            let out_boot = driver.process_frames(
                &ui_boot,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::InitialStateLoaded(snap.clone()),
                })],
                0,
            );
            assert!(
                out_boot.commands.iter().any(|c| matches!(
                    c,
                    UiCommand::SelectThread { thread_id, .. } if thread_id == "thr-boot"
                )),
                "startup with valid persisted active tab must schedule body load"
            );

            let ui_new = UiStore::new(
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
            )
            .with_start_in_new_thread_mode(true);
            let mut driver_new = PumpDriver::new();
            let out_new = driver_new.process_frames(
                &ui_new,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::InitialStateLoaded(snap),
                })],
                0,
            );
            assert!(
                !out_new
                    .commands
                    .iter()
                    .any(|c| matches!(c, UiCommand::SelectThread { .. })),
                "start_in_new_thread_mode must keep blank composer"
            );
        }

        owner.dispose();
    }

    #[test]
    fn r2_07_pump_128_yield_2ms_budget_ab_timestamps_tail_flush_and_scoped_latency_present() {
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());
        let _latency_guard = LatencyTestGuard::acquire();
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        reset_render_latency_telemetry();
        set_replay_enqueue_time_lookup(None);

        // 1. 128 * 3 rapid events: explicit yield at every 128 boundary even with empty overflow!
        {
            let ui = make_test_ui_store(make_active_thread_store("thr-128"));
            let mut driver = PumpDriver::new();
            let total = PUMP_MAX_BATCH_FRAMES * 3;
            let mut seq = 0u64;
            let mut yields = 0usize;

            for chunk_idx in 0..3usize {
                let batch: Vec<_> = (0..PUMP_MAX_BATCH_FRAMES)
                    .map(|_| {
                        seq += 1;
                        (
                            SubscriberFrame::Event(SequencedEvent {
                                seq,
                                event: CoreEvent::StreamTextDelta {
                                    thread_id: "thr-128".to_owned(),
                                    item_id: "msg-stream-1".to_owned(),
                                    delta: format!("{seq},"),
                                },
                            }),
                            Instant::now(),
                        )
                    })
                    .collect();
                let outcome = driver.process_stamped_frames_with_budget(
                    &ui,
                    batch,
                    (chunk_idx as u64) * 20,
                    PUMP_MAX_BATCH_FRAMES,
                    Duration::from_secs(10),
                );
                assert!(
                    outcome.hit_budget,
                    "128-frame cap must set hit_budget = true"
                );
                assert!(outcome.unprocessed_stamped_frames.is_empty());
                assert!(
                    should_yield_after_pump_step(0, &outcome),
                    "must yield at 128 boundary even when overflow is empty"
                );
                yields += 1;
            }
            assert_eq!(yields, 3);
            assert!(driver.poll_tail_flush(&ui, 100));
            assert_eq!(ui.metrics.borrow().accepted, total as u64);
            let text = match &ui.model.borrow().threads[0].transcript[1] {
                TranscriptItem::AssistantMessage { content, .. } => content.clone(),
                other => panic!("unexpected {other:?}"),
            };
            let expected: String = (1..=(total as u64)).map(|n| format!("{n},")).collect();
            assert_eq!(
                text, expected,
                "zero drops and zero reordering across 128*3 frames"
            );

            // 2ms budget hit sets hit_budget = true and preserves unprocessed stamped frames.
            let t_keep = Instant::now();
            let budget_frames: Vec<_> = (1..=4u64)
                .map(|k| {
                    (
                        SubscriberFrame::Event(SequencedEvent {
                            seq: (total as u64) + k,
                            event: CoreEvent::StreamTextDelta {
                                thread_id: "thr-128".to_owned(),
                                item_id: "msg-stream-1".to_owned(),
                                delta: "z".to_owned(),
                            },
                        }),
                        t_keep,
                    )
                })
                .collect();
            let slow_out = driver.process_stamped_frames_with_budget(
                &ui,
                budget_frames,
                120,
                PUMP_MAX_BATCH_FRAMES,
                Duration::ZERO,
            );
            assert!(slow_out.hit_budget);
            assert_eq!(slow_out.processed_frames, 1);
            assert_eq!(slow_out.unprocessed_stamped_frames.len(), 3);
            assert_eq!(slow_out.unprocessed_stamped_frames[0].1, t_keep);
        }

        // 2. Alternating A/B deltas carry exact dequeue timestamps + tail flush + scoped present.
        {
            reset_render_latency_telemetry();
            set_replay_enqueue_time_lookup(None);

            let mut model = make_active_thread_store("thr-vis-a");
            model
                .threads
                .push(make_active_thread_store("thr-hid-b").threads.remove(0));
            let ui = make_test_ui_store(model);
            let mut driver = PumpDriver::new();

            let t_a = Instant::now();
            std::thread::sleep(Duration::from_millis(8));
            let t_b = Instant::now();
            assert!(t_b > t_a);

            let _ = driver.process_stamped_frames_with_budget(
                &ui,
                vec![
                    (
                        SubscriberFrame::Event(SequencedEvent {
                            seq: 1,
                            event: CoreEvent::StreamTextDelta {
                                thread_id: "thr-vis-a".to_owned(),
                                item_id: "msg-stream-1".to_owned(),
                                delta: "A1".to_owned(),
                            },
                        }),
                        t_a,
                    ),
                    (
                        SubscriberFrame::Event(SequencedEvent {
                            seq: 2,
                            event: CoreEvent::StreamTextDelta {
                                thread_id: "thr-hid-b".to_owned(),
                                item_id: "msg-stream-1".to_owned(),
                                delta: "B1".to_owned(),
                            },
                        }),
                        t_b,
                    ),
                ],
                0,
                PUMP_MAX_BATCH_FRAMES,
                Duration::from_secs(10),
            );
            assert!(driver.poll_tail_flush(&ui, 20));

            let t_present = Instant::now();
            // Zero-visible-row guard: empty visible_item_ids MUST return 0 and keep sample Unshown!
            assert_eq!(
                mark_render_latency_presented_for_scope(
                    "workbench",
                    &VisibleContentScope::local("thr-vis-a"),
                    2,
                    t_present,
                ),
                0,
                "empty visible_item_ids must never sign an entire thread"
            );
            let signed = mark_render_latency_presented_for_scope(
                "workbench",
                &VisibleContentScope::local("thr-vis-a")
                    .with_visible_items(vec!["msg-stream-1".to_owned()]),
                2,
                t_present,
            );
            assert_eq!(signed, 1, "only visible session A may be marked Presented");

            let samples = take_render_latency_samples();
            let sample_a = samples
                .iter()
                .find(|s| s.content.thread_id == "thr-vis-a")
                .expect("sample A");
            let sample_b = samples
                .iter()
                .find(|s| s.content.thread_id == "thr-hid-b")
                .expect("sample B");
            assert_eq!(sample_a.received_at, t_a);
            assert_eq!(
                sample_b.received_at, t_b,
                "B's received_at must be B's exact dequeue time, never A's"
            );
            assert_eq!(sample_a.enqueued_at, None);
            assert_eq!(sample_b.enqueued_at, None);
            assert_eq!(sample_a.present_state, LatencyPresentState::Presented);
            assert_eq!(sample_a.presented_at, Some(t_present));
            assert_eq!(
                sample_b.present_state,
                LatencyPresentState::Unshown,
                "hidden session B must remain Unshown when only A is painted"
            );
            assert_eq!(sample_b.presented_at, None);

            reset_render_latency_telemetry();
            let t_enq = Instant::now();
            set_replay_enqueue_time_lookup(Some(Arc::new(move |s| (s == 3).then_some(t_enq))));
            let _ = driver.process_stamped_frames_with_budget(
                &ui,
                vec![(
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 3,
                        event: CoreEvent::StreamTextDelta {
                            thread_id: "thr-hid-b".to_owned(),
                            item_id: "msg-stream-1".to_owned(),
                            delta: "B2".to_owned(),
                        },
                    }),
                    Instant::now(),
                )],
                30,
                PUMP_MAX_BATCH_FRAMES,
                Duration::from_secs(10),
            );
            assert!(driver.poll_tail_flush(&ui, 50));
            let skipped = mark_render_latency_frame_outcome_for_scope(
                "workbench",
                &VisibleContentScope::local("thr-hid-b")
                    .with_visible_items(vec!["msg-stream-1".to_owned()]),
                3,
                LatencyPresentState::Skipped,
                None,
            );
            assert_eq!(skipped, 1);
            assert_eq!(render_latency_summary().skipped_count, 1);
            let replay_samples = take_render_latency_samples();
            assert_eq!(replay_samples[0].enqueued_at, Some(t_enq));
            assert_eq!(
                replay_samples[0].present_state,
                LatencyPresentState::Skipped
            );
            set_replay_enqueue_time_lookup(None);
        }

        owner.dispose();
    }

    thread_local! {
        static PREP_C_CAPTURED_BLOCK_KEY: RefCell<Option<String>> = const { RefCell::new(None) };
    }

    fn prep_c_table_context_hook(
        scroll: nsh_core::prelude::Scroll,
        ctx: nsh_base::text_view::TableScrollContext,
    ) -> nsh_core::prelude::Scroll {
        PREP_C_CAPTURED_BLOCK_KEY.with(|k| *k.borrow_mut() = Some(ctx.block_key.to_string()));
        scroll
    }

    #[nsh_core::prelude::component]
    fn PrepCTableHookProbe() -> impl nsh_core::prelude::IntoElement {
        let vw_sig = nsh_core::prelude::signal(Some(nsh_core::geometry::px(520.0)));
        wrap_table_scroll_with_viewport_hook(
            nsh_core::prelude::scroll(),
            nsh_base::text_view::TableScrollContext {
                block_key: "tbl-42".into(),
                content_width: Some(nsh_core::geometry::px(960.0)),
                viewport_width: vw_sig.read_only(),
                scroll_ref: nsh_core::prelude::element_ref(),
            },
        )
    }

    #[test]
    fn prep_a_b_c_e_per_event_transitions_composite_preflight_host_contexts_and_narrow_overlay() {
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());
        let _latency_guard = LatencyTestGuard::acquire();
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        // Prep-A: Same-batch A completes normally, B starts running, C user-stopped -> all 3
        // ThreadTransitionRecords preserved distinctly & delivered per-event to observers!
        {
            let mut model = make_active_thread_store("thr-a");
            model
                .threads
                .push(make_active_thread_store("thr-b").threads.remove(0));
            model
                .threads
                .push(make_active_thread_store("thr-c").threads.remove(0));
            model.threads[1].state = ThreadRunState::Idle;
            let ui = make_test_ui_store(model);

            let observed_transitions = Rc::new(RefCell::new(Vec::<ThreadTransitionRecord>::new()));
            let obs_c = Rc::clone(&observed_transitions);
            ui.event_observers
                .register("prep_a_208_standin", move |store, _| {
                    if let Some(tr) = store.transient.borrow().last_thread_transition.clone() {
                        obs_c.borrow_mut().push(tr);
                    }
                });

            let mut c_stopped = make_active_thread_store("thr-c").threads.remove(0);
            c_stopped.state = ThreadRunState::Completed;

            let mut driver = PumpDriver::new();
            let _ = driver.process_frames(
                &ui,
                vec![
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 1,
                        event: CoreEvent::ThreadStateUpdated {
                            thread_id: "thr-a".to_owned(),
                            state: ThreadRunState::Completed,
                            turn_metrics: TurnMetrics::empty(),
                        },
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 2,
                        event: CoreEvent::ThreadStateUpdated {
                            thread_id: "thr-b".to_owned(),
                            state: ThreadRunState::Running {
                                action_summary: "运行中".to_owned(),
                            },
                            turn_metrics: TurnMetrics::empty(),
                        },
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 3,
                        event: CoreEvent::TurnStopped {
                            updated_thread: c_stopped,
                            outcome: StopTurnOutcome {
                                thread_id: "thr-c".to_owned(),
                                notice_index: 2,
                                notice_id: "n-stop".to_owned(),
                                stopped_streaming_items: 1,
                                interrupted_tool_indices: Vec::new(),
                            },
                            notice_item: SequencedTranscriptItem {
                                item_seq: 9,
                                item: TranscriptItem::assistant("n-stop", "已停止", "刚刚", false),
                            },
                        },
                    }),
                ],
                0,
            );

            let drained = ui.drain_thread_transitions();
            assert_eq!(drained.len(), 3);
            assert_eq!(drained[0].thread_id, "thr-a");
            assert!(drained[0].prev_running && !drained[0].was_user_stop);
            assert_eq!(drained[1].thread_id, "thr-b");
            assert!(!drained[1].prev_running && drained[1].next_state.is_running());
            assert_eq!(drained[2].thread_id, "thr-c");
            assert!(drained[2].prev_running && drained[2].was_user_stop);
            assert_eq!(observed_transitions.borrow().len(), 3);
            assert_eq!(observed_transitions.borrow()[0].thread_id, "thr-a");
            assert_eq!(observed_transitions.borrow()[1].thread_id, "thr-b");
            assert_eq!(observed_transitions.borrow()[2].thread_id, "thr-c");
        }

        // Prep-B: Two independent stand-in reviewers (210 message + 211 diff) coexist, merge
        // deterministically, fail closed on missing reviewer, and notify 208 revalidate listener!
        {
            struct MsgStandIn(PreflightReviewOutcome);
            impl PreflightReviewPort for MsgStandIn {
                fn review_before_submit(
                    &self,
                    _ui: &UiStore,
                    _request: &PreflightReviewRequest,
                ) -> PreflightReviewOutcome {
                    self.0.clone()
                }
            }
            struct DiffStandIn(PreflightReviewOutcome);
            impl PreflightReviewPort for DiffStandIn {
                fn review_before_submit(
                    &self,
                    _ui: &UiStore,
                    _request: &PreflightReviewRequest,
                ) -> PreflightReviewOutcome {
                    self.0.clone()
                }
            }

            let ui = Rc::new(make_test_ui_store(make_active_thread_store("thr-pf")));
            let emit: Rc<dyn Fn(UiIntent)> = {
                let u = Rc::clone(&ui);
                Rc::new(move |intent| handle_intent(&u, intent))
            };
            let ports = Rc::new(crate::features::build_feature_ports(
                Rc::clone(&ui.event_observers),
                Rc::clone(&ui.intent_handlers),
                Rc::clone(&*ui.preflight_review.borrow()),
                Rc::clone(&ui.settings_close_interceptors),
                Rc::clone(&ui.focus_consumers),
            ));
            let cx = FeatureCtx {
                store: Rc::clone(&ui),
                emit,
                ports,
                window_scope: WindowScope::Workbench,
            };

            let msg_ann = DraftAnnotation::new("a-msg", "msg-1", 0..3, "q", "n");
            let diff_ann = DraftAnnotation::new(
                "a-diff",
                format!("{DIFF_ANNOTATION_TARGET_PREFIX}src/lib.rs"),
                0..3,
                "q",
                "n",
            );

            let empty_req = PreflightReviewRequest {
                request_id: 1,
                draft_key: "thr-pf".to_owned(),
                draft_version: 1,
                host_id: None,
                thread_id: Some("thr-pf".to_owned()),
                annotations: Vec::new(),
            };
            assert_eq!(
                ui.composite_preflight_review
                    .review_before_submit(&ui, &empty_req),
                PreflightReviewOutcome::Ready
            );

            cx.register_preflight_reviewer(
                PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS,
                Rc::new(MsgStandIn(PreflightReviewOutcome::StaleLocked {
                    request_id: 2,
                    stale_annotation_ids: vec!["a-msg".to_owned()],
                    reason: "msg stale".to_owned(),
                })),
            );
            let mixed_req = PreflightReviewRequest {
                request_id: 2,
                draft_key: "thr-pf".to_owned(),
                draft_version: 1,
                host_id: None,
                thread_id: Some("thr-pf".to_owned()),
                annotations: vec![msg_ann, diff_ann],
            };
            assert!(matches!(
                ui.composite_preflight_review
                    .review_before_submit(&ui, &mixed_req),
                PreflightReviewOutcome::Blocked { .. }
            ));

            cx.register_preflight_reviewer(
                PREFLIGHT_SLOT_DIFF_ANNOTATIONS,
                Rc::new(DiffStandIn(PreflightReviewOutcome::StaleLocked {
                    request_id: 2,
                    stale_annotation_ids: vec!["a-diff".to_owned()],
                    reason: "diff stale".to_owned(),
                })),
            );
            match ui
                .composite_preflight_review
                .review_before_submit(&ui, &mixed_req)
            {
                PreflightReviewOutcome::StaleLocked {
                    stale_annotation_ids,
                    ..
                } => {
                    assert_eq!(
                        stale_annotation_ids,
                        vec!["a-msg".to_owned(), "a-diff".to_owned()]
                    );
                }
                other => panic!("expected merged StaleLocked, got {other:?}"),
            }

            let notices = Rc::new(RefCell::new(Vec::<PreflightRevalidateNotice>::new()));
            let n_c = Rc::clone(&notices);
            cx.register_preflight_revalidate_listener("208_standin", move |_store, notice| {
                n_c.borrow_mut().push(notice.clone());
            });
            cx.notify_preflight_revalidate(PreflightRevalidateNotice {
                request_id: 2,
                draft_key: "thr-pf".to_owned(),
                draft_version: 1,
                source_slot: PREFLIGHT_SLOT_DIFF_ANNOTATIONS,
            });
            assert_eq!(notices.borrow().len(), 1);
            assert_eq!(notices.borrow()[0].request_id, 2);
            assert_eq!(
                notices.borrow()[0].source_slot,
                PREFLIGHT_SLOT_DIFF_ANNOTATIONS
            );
        }

        // Prep-C: TableScrollContext preserved into context hook (mounted in real Core for
        // element_ref()) + NarrowSidebarOverlayPort stand-in + remote CardTargetContext in Rail.
        {
            use nsh_core::geometry::{px, size};

            PREP_C_CAPTURED_BLOCK_KEY.with(|k| *k.borrow_mut() = None);
            set_table_viewport_context_hook(Some(prep_c_table_context_hook));
            let mut probe_core =
                nsh_core::Core::new(nsh_core::ApproxTextEngine, size(px(800.0), px(600.0)));
            probe_core.mount_root(&nsh_core::element::Root::of::<PrepCTableHookProbe>());
            let _ = probe_core.commit();
            set_table_viewport_context_hook(None);
            assert_eq!(
                PREP_C_CAPTURED_BLOCK_KEY
                    .with(|k| k.borrow().clone())
                    .as_deref(),
                Some("tbl-42"),
                "wrap_table_scroll_with_viewport_hook must preserve TableScrollContext"
            );

            struct NarrowSidebarStandIn;
            impl NarrowSidebarOverlayPort for NarrowSidebarStandIn {
                fn render_narrow_sidebar_overlay(
                    &self,
                    _cx: &FeatureCtx,
                ) -> Option<nsh_core::prelude::AnyElement> {
                    use nsh_core::prelude::IntoElement;
                    Some(nsh_core::prelude::text("206-narrow-overlay").into_element())
                }
            }
            let ui = Rc::new(UiStore::new_with_options(
                make_active_thread_store("thr-narrow"),
                None,
                UiPreferences::default(),
                ThemeMode::Dark,
                WindowChromeMode::Custom,
                RightPanelTab::Session,
                680.0,
                600.0,
                false,
                None,
                false,
                false,
                false,
            ));
            let emit: Rc<dyn Fn(UiIntent)> = {
                let u = Rc::clone(&ui);
                Rc::new(move |intent| handle_intent(&u, intent))
            };
            let ports = Rc::new(crate::features::build_feature_ports(
                Rc::clone(&ui.event_observers),
                Rc::clone(&ui.intent_handlers),
                Rc::clone(&*ui.preflight_review.borrow()),
                Rc::clone(&ui.settings_close_interceptors),
                Rc::clone(&ui.focus_consumers),
            ));
            let cx = FeatureCtx {
                store: Rc::clone(&ui),
                emit,
                ports,
                window_scope: WindowScope::Workbench,
            };
            cx.set_narrow_sidebar_overlay(Some(Rc::new(NarrowSidebarStandIn)));
            assert!(!ui.signals.narrow_sidebar_drawer_open.get_untracked());
            handle_intent(&ui, UiIntent::ToggleSidebar);
            assert!(ui.signals.narrow_sidebar_drawer_open.get_untracked());
            assert!(
                ui.narrow_sidebar_overlay
                    .borrow()
                    .as_ref()
                    .and_then(|p| p.render_narrow_sidebar_overlay(&cx))
                    .is_some()
            );
            handle_intent(
                &ui,
                UiIntent::DismissOverlay(OverlayDismissTarget::NarrowSidebarDrawer),
            );
            assert!(!ui.signals.narrow_sidebar_drawer_open.get_untracked());

            let sent_jumps = Rc::new(RefCell::new(Vec::<UiIntent>::new()));
            let j_c = Rc::clone(&sent_jumps);
            let rail_host = crate::contracts::PromptRailHostContext {
                viewport_width: 1440.0,
                main_width: 800.0,
                scroll_to_anchor: Rc::new(move |target, seq| {
                    j_c.borrow_mut().push(UiIntent::SelectThread {
                        host_id: target.host_id,
                        shared_workspace_id: target.shared_workspace_id,
                        thread_id: target.thread_id,
                        target_seq: seq,
                    });
                }),
            };
            (rail_host.scroll_to_anchor)(
                CardTargetContext::remote("peer-rail", Some("sw-rail".to_owned()), "r-9"),
                Some(42),
            );
            assert!(matches!(
                sent_jumps.borrow().as_slice(),
                [UiIntent::SelectThread {
                    host_id: Some(h),
                    shared_workspace_id: Some(sw),
                    thread_id,
                    target_seq: Some(42),
                }] if h == "peer-rail" && sw == "sw-rail" && thread_id == "r-9"
            ));
        }

        // Prep-E: GhostPresentTracker validates window_id + monotonic frame_id + blur/occlusion/skip.
        {
            let key = GhostPresentKey {
                owner: "thr-ghost".to_owned(),
                draft_rev: 1,
                round: 1,
                candidate_index: 0,
                selection_utf16: 5,
                layout_rev: 1,
            };
            let mk_receipt = |win: &str, frame_id: u64, gen_id: u64| GhostPresentReceipt {
                key: key.clone(),
                window_id: win.to_owned(),
                frame_id,
                invalidation_generation: gen_id,
                presented_at: Instant::now(),
            };
            let mut tracker = GhostPresentTracker::new("workbench");
            tracker.mark_candidate_pending(key.clone());
            let gen0 = tracker.invalidation_generation();
            assert!(!tracker.confirm_presented(mk_receipt("settings", 10, gen0)));
            tracker.set_window_occluded(true);
            assert!(!tracker.confirm_presented(mk_receipt("workbench", 10, gen0)));
            tracker.set_window_occluded(false);
            // Prep-E: occlusion invalidated pending key + advanced frame floor & generation!
            assert!(!tracker.confirm_presented(mk_receipt("workbench", 10, gen0)));
            let key_re = GhostPresentKey {
                layout_rev: key.layout_rev + 1,
                ..key.clone()
            };
            tracker.mark_candidate_pending(key_re.clone());
            let gen1 = tracker.invalidation_generation();
            let f_ok = tracker.min_valid_frame_id();
            assert!(tracker.confirm_presented(GhostPresentReceipt {
                key: key_re.clone(),
                window_id: "workbench".to_owned(),
                frame_id: f_ok,
                invalidation_generation: gen1,
                presented_at: Instant::now(),
            }));
            assert!(tracker.is_presented_for(&key_re, "workbench", f_ok));
            assert!(!tracker.confirm_presented(GhostPresentReceipt {
                key: key_re.clone(),
                window_id: "workbench".to_owned(),
                frame_id: f_ok.saturating_sub(1),
                invalidation_generation: gen1,
                presented_at: Instant::now(),
            }));
            tracker.record_frame_skipped_or_failed(f_ok + 1);
            assert!(!tracker.is_presented(&key_re));
            assert!(tracker.confirm_presented(GhostPresentReceipt {
                key: key_re.clone(),
                window_id: "workbench".to_owned(),
                frame_id: f_ok + 2,
                invalidation_generation: gen1,
                presented_at: Instant::now(),
            }));
            tracker.invalidate_on_window_blur();
            assert!(!tracker.is_presented(&key_re));
        }

        owner.dispose();
    }

    #[test]
    fn r_205c_p2_boundary_regression_suite() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());

        // P2-01 + P2-08 + P2-09: Remote pending create blocks concurrent OpenRemoteThread on same
        // (host, shared_workspace), rejects hijacking by already-known thread, ignores unrelated
        // SubmitPrompt errors, and releases on timeout / post-recovery without auto-resending.
        {
            let mut model = make_active_thread_store("thr-local");
            model
                .remote_host_states
                .entry("peer-p2".to_owned())
                .or_default()
                .threads
                .push(make_remote_summary("peer-p2", "sw-p2", "rem-existing"));
            let ui = make_test_ui_store(model);
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let s_c = Rc::clone(&sent);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                s_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }));

            handle_intent(
                &ui,
                UiIntent::NewThread {
                    workspace_id: None,
                    harness: Some(HarnessKind::Codex),
                    host_id: Some("peer-p2".to_owned()),
                    shared_workspace_id: Some("sw-p2".to_owned()),
                },
            );
            let rkey = WorkbenchStore::remote_new_thread_draft_key("peer-p2", "sw-p2");
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(0),
                    mutation: DraftMutation::SetText("重要远端新稿".to_owned()),
                },
            );
            sent.borrow_mut().clear();
            handle_intent(
                &ui,
                UiIntent::SendDraft(SendDraftPayload {
                    workspace_id: String::new(),
                    thread_id: None,
                    remote_host_id: Some("peer-p2".to_owned()),
                    remote_shared_workspace_id: Some("sw-p2".to_owned()),
                    content: "重要远端新稿".to_owned(),
                    harness: HarnessKind::Codex,
                    model_id: None,
                    thinking_level: None,
                    references: Vec::new(),
                    annotations: Vec::new(),
                    images: Vec::new(),
                    files: Vec::new(),
                    request_next_prompts: false,
                    draft_key: rkey.clone(),
                    draft_version: 1,
                    submit_source: DraftSubmitSource::Direct,
                }),
            );
            assert_eq!(sent.borrow().len(), 1);
            assert!(ui.pending_thread_create.borrow().is_some());

            // P2-01a + R2-P2-02: Concurrent SelectThread & DispatchCore(OpenRemoteThread) on same
            // (peer-p2, sw-p2) are blocked WITHOUT mutating `latest_selection` or recovery target!
            let sel_before_blocked = ui.latest_selection.borrow().clone();
            sent.borrow_mut().clear();
            handle_intent(
                &ui,
                UiIntent::SelectThread {
                    host_id: Some("peer-p2".to_owned()),
                    shared_workspace_id: Some("sw-p2".to_owned()),
                    thread_id: "rem-existing".to_owned(),
                    target_seq: None,
                },
            );
            assert_eq!(
                *ui.latest_selection.borrow(),
                sel_before_blocked,
                "blocked SelectThread must NOT tamper with latest_selection"
            );
            handle_intent(
                &ui,
                UiIntent::DispatchCore(Box::new(UiCommand::OpenRemoteThread {
                    host_id: "peer-p2".to_owned(),
                    thread_id: "rem-existing".to_owned(),
                    shared_workspace_id: Some("sw-p2".to_owned()),
                    tail_limit: 50,
                    stream_queue_capacity: None,
                })),
            );
            assert!(
                sent.borrow().is_empty(),
                "OpenRemoteThread on same (host, sw) must respect remote create single-flight"
            );

            // P2-01b: Late RemoteThreadOpened for already-known `rem-existing` must NOT hijack pending create or clear draft!
            let mut driver = PumpDriver::new();
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: "peer-p2".to_owned(),
                        thread: make_remote_summary("peer-p2", "sw-p2", "rem-existing"),
                        snapshot: make_remote_snapshot("rem-existing", "m-ex"),
                        pending_interactions: Vec::new(),
                        subscription_id: 99,
                    },
                })],
                0,
            );
            assert!(
                ui.pending_thread_create.borrow().is_some(),
                "already-known remote thread must never consume pending_thread_create"
            );
            assert_eq!(
                ui.model.borrow().draft_payload_for(Some(&rkey)).text,
                "重要远端新稿"
            );

            // P2-08: Unrelated local `SubmitPrompt` error must NOT clear remote pending_thread_create!
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::Error {
                        operation: "SubmitPrompt".to_owned(),
                        message: "unrelated local error".to_owned(),
                    },
                })],
                5,
            );
            assert!(
                ui.pending_thread_create.borrow().is_some(),
                "unrelated SubmitPrompt error must never clear remote pending create"
            );

            // P2-09 / R2-03: Timeout transitions accepted create into `ExpiredAwaitingVerification`
            // (retaining identity to block duplicates) while preserving draft (no auto-resend).
            let future = Instant::now()
                + crate::store::PENDING_THREAD_CREATE_TIMEOUT
                + Duration::from_secs(1);
            assert!(check_pending_thread_create_timeout(&ui, future));
            assert!(
                ui.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.is_expired_awaiting_verification()),
                "timeout must transition accepted pending create to ExpiredAwaitingVerification"
            );
            assert_eq!(
                ui.model.borrow().draft_payload_for(Some(&rkey)).text,
                "重要远端新稿"
            );
            assert!(ui.transient.borrow().last_submit_rejection.is_some());

            // P2-09b + R2-P2-04 + R2-03: Completing Lagged recovery marks pre-recovery pending
            // create (`accepted_at <= recovery_started_at`) as `ExpiredAwaitingVerification`,
            // while a creation submitted *during* recovery (`accepted_at > recovery_started_at`)
            // stays `AcceptedAwaitingReply`!
            let pre_recovery_at = Instant::now();
            *ui.pending_thread_create.borrow_mut() = Some(crate::store::PendingThreadCreate {
                origin: crate::store::PendingCreateOrigin::Remote,
                lifecycle: crate::store::PendingCreateLifecycle::AcceptedAwaitingReply {
                    command_id: 9001,
                    accepted_at: pre_recovery_at,
                },
                selection_gen: 99,
                prev_latest_selection: None,
                host_id: Some("peer-p2".to_owned()),
                shared_workspace_id: Some("sw-p2".to_owned()),
                workspace_id: String::new(),
                draft_key: rkey.clone(),
                origin_draft_key: rkey.clone(),
                draft_version: 1,
                is_queued_submit: false,
                created_at: pre_recovery_at,
                preexisting_remote_thread_ids: std::collections::HashSet::new(),
                tainted_at_creation: false,
                observed_tainted_remote_ids: std::collections::HashSet::new(),
            });
            std::thread::sleep(Duration::from_millis(2));
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Lagged { missed_from_seq: 3 }],
                10,
            );
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 10,
                    event: CoreEvent::InitialStateLoaded(initial_snapshot_with_peers(&["peer-p2"])),
                })],
                15,
            );
            assert!(
                ui.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.is_expired_awaiting_verification()),
                "post-Lagged recovery completion must mark pre-recovery pending create ExpiredAwaitingVerification"
            );
            assert_eq!(
                ui.model.borrow().draft_payload_for(Some(&rkey)).text,
                "重要远端新稿"
            );

            // R2-P2-04: Pending create submitted AFTER Lagged started survives recovery completion!
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Lagged {
                    missed_from_seq: 11,
                }],
                20,
            );
            std::thread::sleep(Duration::from_millis(2));
            let during_recovery_at = Instant::now();
            *ui.pending_thread_create.borrow_mut() = Some(crate::store::PendingThreadCreate {
                origin: crate::store::PendingCreateOrigin::Remote,
                lifecycle: crate::store::PendingCreateLifecycle::AcceptedAwaitingReply {
                    command_id: 9002,
                    accepted_at: during_recovery_at,
                },
                selection_gen: 100,
                prev_latest_selection: None,
                host_id: Some("peer-p2".to_owned()),
                shared_workspace_id: Some("sw-p2".to_owned()),
                workspace_id: String::new(),
                draft_key: rkey.clone(),
                origin_draft_key: rkey.clone(),
                draft_version: 1,
                is_queued_submit: false,
                created_at: during_recovery_at,
                preexisting_remote_thread_ids: std::collections::HashSet::new(),
                tainted_at_creation: false,
                observed_tainted_remote_ids: std::collections::HashSet::new(),
            });
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 20,
                    event: CoreEvent::InitialStateLoaded(initial_snapshot_with_peers(&["peer-p2"])),
                })],
                25,
            );
            assert!(
                ui.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.is_accepted()),
                "pending create submitted during recovery must stay AcceptedAwaitingReply when recovery finishes"
            );
            *ui.pending_thread_create.borrow_mut() = None;

            // R2-P2-01 + R2-P2-05: In-flight OpenRemoteThread(X) dispatched BEFORE create (even
            // when X is not yet in remote_host_states) is captured in preexisting_remote_thread_ids
            // and CANNOT hijack creation; meanwhile brand-new thread T inserted into
            // remote_host_states AFTER create starts IS still claimed cleanly!
            handle_intent(
                &ui,
                UiIntent::SelectThread {
                    host_id: Some("peer-p2".to_owned()),
                    shared_workspace_id: Some("sw-p2".to_owned()),
                    thread_id: "rem-inflight-x".to_owned(),
                    target_seq: None,
                },
            );
            handle_intent(
                &ui,
                UiIntent::NewThread {
                    workspace_id: None,
                    harness: Some(HarnessKind::Codex),
                    host_id: Some("peer-p2".to_owned()),
                    shared_workspace_id: Some("sw-p2".to_owned()),
                },
            );
            let ver_t = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::SendDraft(SendDraftPayload {
                    workspace_id: String::new(),
                    thread_id: None,
                    remote_host_id: Some("peer-p2".to_owned()),
                    remote_shared_workspace_id: Some("sw-p2".to_owned()),
                    content: "重要远端新稿".to_owned(),
                    harness: HarnessKind::Codex,
                    model_id: None,
                    thinking_level: None,
                    references: Vec::new(),
                    annotations: Vec::new(),
                    images: Vec::new(),
                    files: Vec::new(),
                    request_next_prompts: false,
                    draft_key: rkey.clone(),
                    draft_version: ver_t,
                    submit_source: DraftSubmitSource::Direct,
                }),
            );
            // Simulate RemoteHostThreadsLoaded inserting brand-new `rem-fresh-t` BEFORE RemoteThreadOpened!
            ui.model
                .borrow_mut()
                .remote_host_states
                .entry("peer-p2".to_owned())
                .or_default()
                .threads
                .push(make_remote_summary("peer-p2", "sw-p2", "rem-fresh-t"));
            // Late pre-existing in-flight `rem-inflight-x` arrives first -> must NOT hijack!
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 21,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: "peer-p2".to_owned(),
                        thread: make_remote_summary("peer-p2", "sw-p2", "rem-inflight-x"),
                        snapshot: make_remote_snapshot("rem-inflight-x", "m-ix"),
                        pending_interactions: Vec::new(),
                        subscription_id: 101,
                    },
                })],
                30,
            );
            assert!(
                ui.pending_thread_create.borrow().is_some(),
                "pre-existing in-flight OpenRemoteThread(X) must NOT hijack creation"
            );
            // True brand-new `rem-fresh-t` arrives -> MUST be claimed despite already being in remote_host_states!
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 22,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: "peer-p2".to_owned(),
                        thread: make_remote_summary("peer-p2", "sw-p2", "rem-fresh-t"),
                        snapshot: make_remote_snapshot("rem-fresh-t", "m-ft"),
                        pending_interactions: Vec::new(),
                        subscription_id: 102,
                    },
                })],
                35,
            );
            assert!(ui.pending_thread_create.borrow().is_none());
            assert!(matches!(
                &*ui.latest_selection.borrow(),
                Some(LatestSelectionTarget::Thread {
                    host_id: Some(h),
                    thread_id,
                    ..
                }) if h == "peer-p2" && thread_id == "rem-fresh-t"
            ));
            assert!(
                ui.model
                    .borrow()
                    .draft_payload_for(Some(&rkey))
                    .text
                    .is_empty(),
                "claiming rem-fresh-t with matching version must clear draft"
            );

            // R2-P2-02: Switching away to local thread B while remote create is in flight STILL
            // clears the original draft when version matches (without stealing B)!
            handle_intent(
                &ui,
                UiIntent::NewThread {
                    workspace_id: None,
                    harness: Some(HarnessKind::Codex),
                    host_id: Some("peer-p2".to_owned()),
                    shared_workspace_id: Some("sw-p2".to_owned()),
                },
            );
            let ver_sw0 = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(ver_sw0),
                    mutation: DraftMutation::SetText("切走仍需版本匹配清稿".to_owned()),
                },
            );
            let ver_sw1 = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::SendDraft(SendDraftPayload {
                    workspace_id: String::new(),
                    thread_id: None,
                    remote_host_id: Some("peer-p2".to_owned()),
                    remote_shared_workspace_id: Some("sw-p2".to_owned()),
                    content: "切走仍需版本匹配清稿".to_owned(),
                    harness: HarnessKind::Codex,
                    model_id: None,
                    thinking_level: None,
                    references: Vec::new(),
                    annotations: Vec::new(),
                    images: Vec::new(),
                    files: Vec::new(),
                    request_next_prompts: false,
                    draft_key: rkey.clone(),
                    draft_version: ver_sw1,
                    submit_source: DraftSubmitSource::Direct,
                }),
            );
            // Switch away to local thread WITHOUT editing draft further (version stays == ver_sw1).
            handle_intent(
                &ui,
                UiIntent::SelectThread {
                    host_id: None,
                    shared_workspace_id: None,
                    thread_id: "thr-local".to_owned(),
                    target_seq: None,
                },
            );
            ui.model.borrow_mut().active_thread_id = Some("thr-local".to_owned());
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 23,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: "peer-p2".to_owned(),
                        thread: make_remote_summary("peer-p2", "sw-p2", "rem-switched-clear"),
                        snapshot: make_remote_snapshot("rem-switched-clear", "m-sc"),
                        pending_interactions: Vec::new(),
                        subscription_id: 103,
                    },
                })],
                40,
            );
            assert_eq!(
                ui.model.borrow().active_thread_id.as_deref(),
                Some("thr-local")
            );
            assert!(
                ui.model
                    .borrow()
                    .draft_payload_for(Some(&rkey))
                    .text
                    .is_empty(),
                "switched-away remote create with unchanged draft version must still clear draft"
            );
        }

        // P2-02 + P2-10: finish_recovery() clears stale drain counters so subsequent valid
        // snapshots are never swallowed; early timeout check preserves deadline until expiry.
        {
            let ui = make_test_ui_store(make_active_thread_store("thr-p202"));
            let mut driver = PumpDriver::new();
            let _ =
                driver.process_frames(&ui, vec![SubscriberFrame::Lagged { missed_from_seq: 1 }], 0);
            driver
                .recovery
                .record_command_accepted(&RecoveryCommandMeta {
                    generation: 1,
                    phase: RecoveryPhase::InitialSnapshot,
                    target: RecoveryTarget::InitialSnapshot,
                    target_local_seq: None,
                });
            let _ =
                driver.process_frames(&ui, vec![SubscriberFrame::Lagged { missed_from_seq: 2 }], 5);
            // P2-10: early wake before deadline keeps stage_deadline intact.
            assert!(driver.check_recovery_timeout(&ui, Instant::now()).is_none());
            assert!(driver.recovery.stage_deadline().is_some());
            // Expire gen-2 via timeout -> finish_recovery() MUST clear stale_initial_to_drain!
            let expired = Instant::now() + RECOVERY_STAGE_TIMEOUT + Duration::from_secs(1);
            assert!(driver.check_recovery_timeout(&ui, expired).is_some());
            assert_eq!(driver.recovery.stage, RecoveryStage::Idle);

            // Gen-3 Lagged -> its SOLE InitialStateLoaded MUST NOT be swallowed as stale!
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Lagged { missed_from_seq: 5 }],
                10,
            );
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 20,
                    event: CoreEvent::InitialStateLoaded(empty_initial_snapshot()),
                })],
                15,
            );
            assert!(
                !matches!(
                    driver.recovery.stage,
                    RecoveryStage::AwaitingInitialState { .. }
                ),
                "stale counters cleared on finish_recovery must not swallow gen-3 snapshot"
            );
        }

        // P2-03 + P2-12: Disconnected sets transport_disconnected, halts retry re-arming, and
        // immediately reports CoreDisconnected for a recovery entry behind a non-recovery entry!
        {
            let ui = make_test_ui_store(WorkbenchStore::empty_state());
            let retry_hooks = Rc::new(Cell::new(0usize));
            let r_c = Rc::clone(&retry_hooks);
            *ui.backpressure_retry_hook.borrow_mut() =
                Some(Rc::new(move || r_c.set(r_c.get() + 1)));
            let rec_failures = Rc::new(RefCell::new(Vec::<String>::new()));
            let f_c = Rc::clone(&rec_failures);
            *ui.recovery_failure_hook.borrow_mut() = Some(Rc::new(move |op, _| {
                f_c.borrow_mut().push(op.to_owned());
            }));

            // Queue [non-recovery SearchThreads, recovery SelectThread].
            ui.pending_backpressure
                .borrow_mut()
                .push(BackpressuredCommand {
                    command: UiCommand::SearchThreads {
                        query: "x".to_owned(),
                        inbox_only: false,
                        page: 0,
                        page_size: 20,
                    },
                    idempotent: true,
                    attempts: 0,
                    waiting_manual: false,
                    recovery: None,
                    read_track: None,
                    pending_create_id: None,
                });
            ui.pending_backpressure
                .borrow_mut()
                .push(BackpressuredCommand {
                    command: UiCommand::SelectThread {
                        thread_id: "thr-rec".to_owned(),
                        tail_limit: 50,
                    },
                    idempotent: true,
                    attempts: 0,
                    waiting_manual: false,
                    recovery: Some(RecoveryCommandMeta {
                        generation: 1,
                        phase: RecoveryPhase::ActiveThreadReload,
                        target: RecoveryTarget::LocalThread("thr-rec".to_owned()),
                        target_local_seq: None,
                    }),
                    read_track: None,
                    pending_create_id: None,
                });
            assert_eq!(
                retry_backpressured_with(&ui, |_| Err(CommandSendError::Disconnected)),
                0
            );
            assert!(*ui.transport_disconnected.borrow());
            assert_eq!(retry_hooks.get(), 0, "Disconnected must stop retry hook");
            assert_eq!(
                rec_failures.borrow().as_slice(),
                &["CoreDisconnected"],
                "recovery item behind non-recovery item must immediately report CoreDisconnected"
            );
            // Successful send clears transport_disconnected!
            assert_eq!(
                retry_backpressured_with(&ui, |_| Ok(SendDisposition::Queued)),
                2
            );
            assert!(!*ui.transport_disconnected.borrow());
        }

        // P2-04 + P2-15: RemoteThreadUpdated(ThreadStateUpdated) emits ThreadTransitionRecord,
        // and thread_transitions queue is bounded to MAX_QUEUED_THREAD_TRANSITIONS.
        {
            let ui = make_test_ui_store(WorkbenchStore::empty_state());
            let mut driver = PumpDriver::new();
            let _ = driver.process_frames(
                &ui,
                vec![
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 1,
                        event: CoreEvent::RemoteThreadOpened {
                            host_id: "peer-tr".to_owned(),
                            thread: make_remote_summary("peer-tr", "sw-tr", "rem-tr-1"),
                            snapshot: make_remote_snapshot("rem-tr-1", "m-tr"),
                            pending_interactions: Vec::new(),
                            subscription_id: 5,
                        },
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 2,
                        event: CoreEvent::RemoteThreadUpdated {
                            host_id: "peer-tr".to_owned(),
                            thread_id: "rem-tr-1".to_owned(),
                            update: RemoteThreadViewUpdate::ThreadStateUpdated {
                                state: ThreadRunState::Completed,
                                turn_metrics: TurnMetrics::empty(),
                            },
                            latest_seq: Some(1),
                        },
                    }),
                ],
                0,
            );
            let drained = ui.drain_thread_transitions();
            assert_eq!(drained.len(), 1);
            assert_eq!(drained[0].host_id.as_deref(), Some("peer-tr"));
            assert_eq!(drained[0].thread_id, "rem-tr-1");
            assert!(drained[0].prev_running && !drained[0].next_state.is_running());

            for i in 0..(crate::store::MAX_QUEUED_THREAD_TRANSITIONS + 20) {
                ui.record_thread_transition(ThreadTransitionRecord {
                    host_id: None,
                    thread_id: format!("thr-{i}"),
                    prev_running: true,
                    prev_state: ThreadRunState::Running {
                        action_summary: String::new(),
                    },
                    next_state: ThreadRunState::Completed,
                    was_user_stop: false,
                });
            }
            let capped = ui.drain_thread_transitions();
            assert_eq!(capped.len(), crate::store::MAX_QUEUED_THREAD_TRANSITIONS);
            assert_eq!(capped.last().map(|r| r.thread_id.as_str()), Some("thr-275"));
        }

        // P2-05 + P2-14: Non-hydration InitialStateLoaded persists pruned revoked remote tabs,
        // and UpdatePreferences preserves authoritative session_tabs / session_tab_active!
        {
            let mut prefs = UiPreferences::default();
            prefs.open_session_tab("remote:peer-revoked:r-1".to_owned(), None);
            prefs.set_session_tab_active(Some("remote:peer-revoked:r-1".to_owned()));
            crate::theme::preferences::reset_test_ui_preferences(prefs.clone());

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
            assert!(!*ui.pending_initial_hydration.borrow());

            let mut snap = empty_initial_snapshot();
            snap.paired_peers.push(PairedPeerRecord {
                host_id: "peer-revoked".to_owned(),
                display_name: "Revoked".to_owned(),
                cert_sha256: "fp".to_owned(),
                endpoints: Vec::new(),
                relay_url: None,
                paired_at_ms: 1,
                revoked: true,
                updated_at_ms: 2,
            });
            let mut driver = PumpDriver::new();
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::InitialStateLoaded(snap),
                })],
                0,
            );
            assert!(
                !current_ui_preferences()
                    .session_tabs
                    .contains(&"remote:peer-revoked:r-1".to_owned()),
                "non-hydration InitialStateLoaded must persist pruned revoked remote tabs"
            );

            // P2-14: Opening a new tab then receiving an older UpdatePreferences snapshot must NOT roll back tabs!
            assert!(ui.open_and_activate_session_tab("local:keep-me".to_owned()));
            let mut stale_prefs = UiPreferences::default();
            stale_prefs.humorous_process_copy = false;
            handle_intent(&ui, UiIntent::UpdatePreferences(Box::new(stale_prefs)));
            assert!(!current_ui_preferences().humorous_process_copy);
            assert!(
                current_ui_preferences()
                    .session_tabs
                    .contains(&"local:keep-me".to_owned()),
                "UpdatePreferences must preserve authoritative session_tabs"
            );
            assert_eq!(
                current_ui_preferences().session_tab_active.as_deref(),
                Some("local:keep-me")
            );
        }

        // P2-07: DispatchCore(LoadOlderTranscriptPage) is serialized by PageCoordinatorState, and
        // closing right drawer invalidates in-flight LibraryInspector pagination!
        {
            let ui = make_test_ui_store(make_active_thread_store("thr-p207"));
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let s_c = Rc::clone(&sent);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                s_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }));
            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::LibraryInspector,
                    thread_id: "thr-p207".to_owned(),
                    before_seq: 50,
                    limit: 10,
                },
            );
            handle_intent(
                &ui,
                UiIntent::DispatchCore(Box::new(UiCommand::LoadOlderTranscriptPage {
                    thread_id: "thr-p207".to_owned(),
                    before_seq: 80,
                    limit: 20,
                })),
            );
            assert_eq!(
                sent.borrow().len(),
                1,
                "DispatchCore(LoadOlderTranscriptPage) must never bypass single-flight PageCoordinatorState"
            );
            // Closing right panel invalidates LibraryInspector so its late reply is dropped!
            handle_intent(&ui, UiIntent::CloseRightPanel);
            let mut driver = PumpDriver::new();
            let out = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                        thread_id: "thr-p207".to_owned(),
                        items: vec![SequencedTranscriptItem {
                            item_seq: 40,
                            item: TranscriptItem::assistant(
                                "stale-insp",
                                "旧检查器",
                                "刚刚",
                                false,
                            ),
                        }],
                        total_items: 50,
                        earliest_seq: Some(40),
                        latest_seq: Some(40),
                        has_more: false,
                        has_newer: false,
                        payload_blobs: Vec::new(),
                    }),
                })],
                0,
            );
            assert!(
                ui.transient.borrow().library_inspector_page.is_none(),
                "closing right drawer must invalidate in-flight LibraryInspector page"
            );
            assert!(
                out.commands.iter().any(|c| matches!(
                    c,
                    UiCommand::LoadOlderTranscriptPage { before_seq: 80, .. }
                ))
            );
        }

        // P2-11: begin_graceful_quit_rc(&ui, false) runs core_shutdown_runner (not just claim)!
        {
            let ui = Rc::new(make_test_ui_store(make_active_thread_store("thr-rc")));
            let shutdowns = Rc::new(Cell::new(0usize));
            let s_c = Rc::clone(&shutdowns);
            *ui.core_shutdown_runner.borrow_mut() = Some(Rc::new(move || {
                s_c.set(s_c.get() + 1);
                true
            }));
            begin_graceful_quit_rc(&ui, false);
            assert_eq!(shutdowns.get(), 1);
            let rep = ui.shutdown_report.borrow().clone().expect("report");
            assert!(rep.core_shutdown_invoked);
            assert!(!rep.quit_emitted);
        }

        // P2-16: CompositePreflightReviewPort filters annotations strictly by slot category!
        {
            struct CountingReviewer {
                calls: Rc<Cell<usize>>,
                last_len: Rc<Cell<usize>>,
            }
            impl PreflightReviewPort for CountingReviewer {
                fn review_before_submit(
                    &self,
                    _ui: &UiStore,
                    request: &PreflightReviewRequest,
                ) -> PreflightReviewOutcome {
                    self.calls.set(self.calls.get() + 1);
                    self.last_len.set(request.annotations.len());
                    PreflightReviewOutcome::Ready
                }
            }
            let ui = Rc::new(make_test_ui_store(make_active_thread_store("thr-p216")));
            let msg_calls = Rc::new(Cell::new(0usize));
            let msg_len = Rc::new(Cell::new(0usize));
            let diff_calls = Rc::new(Cell::new(0usize));
            let diff_len = Rc::new(Cell::new(0usize));
            ui.composite_preflight_review.register(
                PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS,
                Rc::new(CountingReviewer {
                    calls: Rc::clone(&msg_calls),
                    last_len: Rc::clone(&msg_len),
                }),
            );
            ui.composite_preflight_review.register(
                PREFLIGHT_SLOT_DIFF_ANNOTATIONS,
                Rc::new(CountingReviewer {
                    calls: Rc::clone(&diff_calls),
                    last_len: Rc::clone(&diff_len),
                }),
            );

            let msg_ann = DraftAnnotation::new("m1", "msg-1", 0..2, "q", "n");
            let diff_ann = DraftAnnotation::new(
                "d1",
                format!("{DIFF_ANNOTATION_TARGET_PREFIX}src/a.rs"),
                0..2,
                "q",
                "n",
            );
            // Message-only request -> calls ONLY 210, skips 211!
            let req_msg = PreflightReviewRequest {
                request_id: 1,
                draft_key: "thr-p216".to_owned(),
                draft_version: 1,
                host_id: None,
                thread_id: Some("thr-p216".to_owned()),
                annotations: vec![msg_ann.clone()],
            };
            assert_eq!(
                ui.composite_preflight_review
                    .review_before_submit(&ui, &req_msg),
                PreflightReviewOutcome::Ready
            );
            assert_eq!(msg_calls.get(), 1);
            assert_eq!(diff_calls.get(), 0);

            // Mixed request -> each slot receives ONLY its own annotation subset (len == 1)!
            let req_mixed = PreflightReviewRequest {
                request_id: 2,
                draft_key: "thr-p216".to_owned(),
                draft_version: 1,
                host_id: None,
                thread_id: Some("thr-p216".to_owned()),
                annotations: vec![msg_ann, diff_ann],
            };
            assert_eq!(
                ui.composite_preflight_review
                    .review_before_submit(&ui, &req_mixed),
                PreflightReviewOutcome::Ready
            );
            assert_eq!(msg_calls.get(), 2);
            assert_eq!(msg_len.get(), 1);
            assert_eq!(diff_calls.get(), 1);
            assert_eq!(diff_len.get(), 1);
        }

        owner.dispose();
    }

    #[test]
    fn r3_r2_03_delegation_isolation_non_evicting_switch_and_queued_create_lifecycle() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());

        // 1. Local Y first-send interleaved with SubmitOrigin::Delegation creating X:
        //    X must NOT consume Y's pending_thread_create or change latest_selection / recovery /
        //    active tab; when Y arrives, body, tab, and subsequent tail page are 100% consistent!
        {
            let ui = make_test_ui_store(make_active_thread_store("thr-old"));
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let s_c = Rc::clone(&sent);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                s_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }));

            handle_intent(
                &ui,
                UiIntent::NewThread {
                    workspace_id: Some("ws-1".to_owned()),
                    harness: Some(HarnessKind::Codex),
                    host_id: None,
                    shared_workspace_id: None,
                },
            );
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(String::new()),
                    expected_version: Some(0),
                    mutation: DraftMutation::SetText("本地首发Y".to_owned()),
                },
            );
            handle_intent(
                &ui,
                UiIntent::SendDraft(SendDraftPayload {
                    workspace_id: "ws-1".to_owned(),
                    thread_id: None,
                    remote_host_id: None,
                    remote_shared_workspace_id: None,
                    content: "本地首发Y".to_owned(),
                    harness: HarnessKind::Codex,
                    model_id: None,
                    thinking_level: None,
                    references: Vec::new(),
                    annotations: Vec::new(),
                    images: Vec::new(),
                    files: Vec::new(),
                    request_next_prompts: false,
                    draft_key: String::new(),
                    draft_version: 1,
                    submit_source: DraftSubmitSource::Direct,
                }),
            );
            assert!(
                ui.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.is_accepted())
            );
            let sel_before_deleg = ui.latest_selection.borrow().clone();
            let tab_before_deleg = ui.session_tabs.borrow().active_tab.clone();

            let mut driver = PumpDriver::new();
            let thread_x = make_active_thread_store("thr-deleg-x").threads.remove(0);
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::PromptSubmitted {
                        thread: thread_x,
                        user_item: SequencedTranscriptItem {
                            item_seq: 1,
                            item: TranscriptItem::user("ux-1", "对端委派X", "刚刚"),
                        },
                        created_new_thread: true,
                        origin: SubmitOrigin::Delegation {
                            request_id: "req-deleg".to_owned(),
                            parent_thread_id: "thr-parent".to_owned(),
                        },
                    },
                })],
                0,
            );
            assert!(
                ui.pending_thread_create.borrow().is_some(),
                "Delegation creation X must NOT consume local pending_thread_create Y"
            );
            assert_eq!(*ui.latest_selection.borrow(), sel_before_deleg);
            assert_eq!(ui.session_tabs.borrow().active_tab, tab_before_deleg);
            assert_eq!(ui.model.borrow().active_thread_id, None);
            assert!(
                ui.model
                    .borrow()
                    .threads
                    .iter()
                    .any(|t| t.id == "thr-deleg-x"),
                "Delegation X must still appear in sidebar list"
            );

            // Now real local Y PromptSubmitted + ThreadTailPageLoaded arrive.
            let thread_y = make_active_thread_store("thr-local-y").threads.remove(0);
            let _ = driver.process_frames(
                &ui,
                vec![
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 2,
                        event: CoreEvent::PromptSubmitted {
                            thread: thread_y.clone(),
                            user_item: SequencedTranscriptItem {
                                item_seq: 1,
                                item: TranscriptItem::user("uy-1", "本地首发Y", "刚刚"),
                            },
                            created_new_thread: true,
                            origin: SubmitOrigin::User {
                                draft_key: String::new(),
                                draft_version: 1,
                            },
                        },
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 3,
                        event: CoreEvent::ThreadTailPageLoaded {
                            thread: thread_y,
                            tail_page: make_remote_snapshot("thr-local-y", "my-tail"),
                        },
                    }),
                ],
                5,
            );
            assert!(ui.pending_thread_create.borrow().is_none());
            assert_eq!(
                ui.model.borrow().active_thread_id.as_deref(),
                Some("thr-local-y")
            );
            assert_eq!(
                ui.session_tabs.borrow().active_tab.as_deref(),
                Some("local:thr-local-y")
            );
            assert!(matches!(
                &*ui.latest_selection.borrow(),
                Some(LatestSelectionTarget::Thread {
                    host_id: None,
                    thread_id,
                    ..
                }) if thread_id == "thr-local-y"
            ));
            assert!(
                !ui.needs_page_reload
                    .borrow()
                    .contains(&(Origin::Local, "thr-local-y".to_owned()))
            );
        }

        // 2. Switched away to loaded B (with transcript, active_thread_item_seqs, draft, filter,
        //    and focused_interaction_id) before late User PromptSubmitted(A, created_new_thread):
        //    ZERO eviction of B! Old-version late arrival must NOT clear newer draft!
        {
            let mut model = make_active_thread_store("thr-b");
            model.active_thread_item_seqs.insert("tool-1".to_owned(), 1);
            model
                .active_thread_item_seqs
                .insert("msg-stream-1".to_owned(), 2);
            model.filter.inbox_only = true;
            model.focused_interaction_id = Some("int-b-focus".to_owned());
            let _ = model.set_draft_text(Some("thr-b"), "B的未发草稿".to_owned());
            let _ = model.set_draft_text(None, "A首发草稿v1".to_owned());
            let ui = make_test_ui_store(model);
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let s_c = Rc::clone(&sent);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                s_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }));

            // Submit A on blank new thread, then switch to B and edit blank draft to v2.
            handle_intent(
                &ui,
                UiIntent::NewThread {
                    workspace_id: Some("ws-1".to_owned()),
                    harness: Some(HarnessKind::Codex),
                    host_id: None,
                    shared_workspace_id: None,
                },
            );
            handle_intent(
                &ui,
                UiIntent::SendDraft(SendDraftPayload {
                    workspace_id: "ws-1".to_owned(),
                    thread_id: None,
                    remote_host_id: None,
                    remote_shared_workspace_id: None,
                    content: "A首发草稿v1".to_owned(),
                    harness: HarnessKind::Codex,
                    model_id: None,
                    thinking_level: None,
                    references: Vec::new(),
                    annotations: Vec::new(),
                    images: Vec::new(),
                    files: Vec::new(),
                    request_next_prompts: false,
                    draft_key: String::new(),
                    draft_version: 1,
                    submit_source: DraftSubmitSource::Direct,
                }),
            );
            // User edits blank draft to v2 before A's reply arrives, and switches back to B.
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(String::new()),
                    expected_version: Some(1),
                    mutation: DraftMutation::SetText("A后续新编辑v2不可误清".to_owned()),
                },
            );
            handle_intent(
                &ui,
                UiIntent::SelectThread {
                    host_id: None,
                    shared_workspace_id: None,
                    thread_id: "thr-b".to_owned(),
                    target_seq: None,
                },
            );
            {
                let mut m = ui.model.borrow_mut();
                m.active_thread_id = Some("thr-b".to_owned());
                m.filter.inbox_only = true;
                m.focused_interaction_id = Some("int-b-focus".to_owned());
                m.active_thread_item_seqs.insert("tool-1".to_owned(), 1);
                m.active_thread_item_seqs
                    .insert("msg-stream-1".to_owned(), 2);
            }
            let b_len_before = ui
                .model
                .borrow()
                .threads
                .iter()
                .find(|t| t.id == "thr-b")
                .expect("B")
                .transcript
                .len();

            let mut driver = PumpDriver::new();
            let thread_a = make_active_thread_store("thr-late-a").threads.remove(0);
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::PromptSubmitted {
                        thread: thread_a,
                        user_item: SequencedTranscriptItem {
                            item_seq: 1,
                            item: TranscriptItem::user("ua-1", "A首发草稿v1", "刚刚"),
                        },
                        created_new_thread: true,
                        origin: SubmitOrigin::User {
                            draft_key: String::new(),
                            draft_version: 1,
                        },
                    },
                })],
                0,
            );

            let m = ui.model.borrow();
            let b_thread = m.threads.iter().find(|t| t.id == "thr-b").expect("B");
            assert_eq!(m.active_thread_id.as_deref(), Some("thr-b"));
            assert!(
                b_thread.transcript_loaded && b_thread.transcript.len() == b_len_before,
                "switched-away PromptSubmitted(A) must NEVER evict B's resident transcript"
            );
            assert_eq!(m.active_thread_item_seqs.get("tool-1"), Some(&1));
            assert_eq!(m.active_thread_item_seqs.get("msg-stream-1"), Some(&2));
            assert!(m.filter.inbox_only);
            assert_eq!(m.focused_interaction_id.as_deref(), Some("int-b-focus"));
            assert_eq!(m.draft_payload_for(Some("thr-b")).text, "B的未发草稿");
            assert_eq!(
                m.draft_payload_for(None).text,
                "A后续新编辑v2不可误清",
                "old-version late PromptSubmitted must NOT clear newer v2 draft"
            );
            assert!(m.threads.iter().any(|t| t.id == "thr-late-a"));
        }

        // 3. Manual head blocks CreateRemoteThread > 15 s: QueuedUnaccepted MUST NOT time out,
        //    duplicate retry & cross-host create MUST be rejected, releasing head sends strictly
        //    ONE CreateRemoteThread; cancelling a queued CreateRemoteThread clears pending atomically!
        {
            let ui = make_test_ui_store(WorkbenchStore::empty_state());
            let sent_creates = Rc::new(RefCell::new(Vec::<(String, String)>::new()));
            let sc = Rc::clone(&sent_creates);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if let UiCommand::CreateRemoteThread {
                    host_id,
                    shared_workspace_id,
                    ..
                } = cmd
                {
                    sc.borrow_mut().push((host_id, shared_workspace_id));
                }
                Ok(SendDisposition::Queued)
            }));

            // Put a manual-blocked write head in `exhausted_backpressure`.
            ui.exhausted_backpressure
                .borrow_mut()
                .push(BackpressuredCommand {
                    command: UiCommand::SetBackgroundHostMode { enabled: true },
                    idempotent: false,
                    attempts: MAX_MUTATING_BACKPRESSURE_RETRIES,
                    waiting_manual: true,
                    recovery: None,
                    read_track: None,
                    pending_create_id: None,
                });

            let mk_remote_send = |host: &str, sw: &str| SendDraftPayload {
                workspace_id: String::new(),
                thread_id: None,
                remote_host_id: Some(host.to_owned()),
                remote_shared_workspace_id: Some(sw.to_owned()),
                content: format!("create on {host}"),
                harness: HarnessKind::Codex,
                model_id: None,
                thinking_level: None,
                references: Vec::new(),
                annotations: Vec::new(),
                images: Vec::new(),
                files: Vec::new(),
                request_next_prompts: false,
                draft_key: WorkbenchStore::remote_new_thread_draft_key(host, sw),
                draft_version: 1,
                submit_source: DraftSubmitSource::Direct,
            };

            handle_intent(&ui, UiIntent::SendDraft(mk_remote_send("peer-1", "sw-1")));
            assert!(sent_creates.borrow().is_empty());
            assert!(
                ui.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| !p.is_accepted()),
                "queued creation behind manual head must stay QueuedUnaccepted"
            );

            // Simulate > 15 s passing while still queued unaccepted -> MUST NOT time out!
            let after_20s = Instant::now() + Duration::from_secs(20);
            assert!(
                !check_pending_thread_create_timeout(&ui, after_20s),
                "QueuedUnaccepted creation must NEVER time out before Core accepts it"
            );
            assert!(ui.pending_thread_create.borrow().is_some());

            // Retry on same host AND cross-host create MUST BOTH be blocked by single-slot lock!
            handle_intent(&ui, UiIntent::SendDraft(mk_remote_send("peer-1", "sw-1")));
            handle_intent(&ui, UiIntent::SendDraft(mk_remote_send("peer-2", "sw-2")));
            assert_eq!(
                ui.pending_backpressure.borrow().len(),
                1,
                "write queue must NEVER hold a duplicate CreateRemoteThread"
            );

            // Cancel the blocking manual head -> releases the single queued CreateRemoteThread ONCE!
            handle_intent(&ui, UiIntent::CancelBackpressuredCommand { index: 0 });
            assert_eq!(
                sent_creates.borrow().as_slice(),
                &[("peer-1".to_owned(), "sw-1".to_owned())]
            );
            assert!(
                ui.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.is_accepted()),
                "once sent from queue, pending_thread_create transitions to AcceptedAwaitingReply"
            );
            *ui.pending_thread_create.borrow_mut() = None;

            // Cancelling a CreateRemoteThread directly in exhausted_backpressure atomically clears pending!
            *ui.command_sink.borrow_mut() = Some(Rc::new(|cmd: UiCommand| {
                Err(CommandSendError::Backpressure {
                    command: Box::new(cmd),
                    capacity: 1,
                })
            }));
            handle_intent(&ui, UiIntent::SendDraft(mk_remote_send("peer-3", "sw-3")));
            assert!(ui.pending_thread_create.borrow().is_some());
            for _ in 0..MAX_MUTATING_BACKPRESSURE_RETRIES {
                let _ = retry_backpressured_with(&ui, |c| {
                    Err(CommandSendError::Backpressure {
                        command: Box::new(c),
                        capacity: 1,
                    })
                });
            }
            assert_eq!(ui.exhausted_backpressure.borrow().len(), 1);
            assert!(ui.pending_thread_create.borrow().is_some());
            handle_intent(&ui, UiIntent::CancelBackpressuredCommand { index: 0 });
            assert!(ui.exhausted_backpressure.borrow().is_empty());
            assert!(
                ui.pending_thread_create.borrow().is_none(),
                "cancelling queued creation must atomically clear PendingThreadCreate"
            );
        }

        owner.dispose();
    }

    #[test]
    fn r3_r2_04_read_backpressure_exhaustion_disconnect_lagged_and_dispatch_core_search() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());

        // 1. Capacity-1 channel: Search A exhausts initial + 5 retries while Search B is queued;
        //    capacity recovers WITHOUT forging A's reply -> B is sent ONCE and writes to Sidebar!
        {
            let ui = make_test_ui_store(make_active_thread_store("thr-s"));
            let full = Rc::new(Cell::new(true));
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let full_c = Rc::clone(&full);
            let sent_c = Rc::clone(&sent);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if full_c.get() {
                    Err(CommandSendError::Backpressure {
                        command: Box::new(cmd),
                        capacity: 1,
                    })
                } else {
                    sent_c.borrow_mut().push(cmd);
                    Ok(SendDisposition::Queued)
                }
            }));

            handle_intent(
                &ui,
                UiIntent::OpenPalette {
                    initial_query: Some("alpha".to_owned()),
                },
            );
            handle_intent(
                &ui,
                UiIntent::SearchThreads {
                    consumer: SearchConsumer::Palette,
                    query: "alpha".to_owned(),
                    inbox_only: false,
                    page: 0,
                    page_size: 20,
                },
            );
            handle_intent(
                &ui,
                UiIntent::SearchThreads {
                    consumer: SearchConsumer::Sidebar,
                    query: "beta".to_owned(),
                    inbox_only: false,
                    page: 0,
                    page_size: 50,
                },
            );
            assert!(ui.search_coordinator.borrow().in_flight.is_none());
            assert!(ui.search_coordinator.borrow().pending_dispatch.is_some());

            // Exhaust all 5 automatic retries for Search A (NO reply for A ever arrives!).
            for _ in 0..MAX_IDEMPOTENT_BACKPRESSURE_RETRIES {
                let _ = retry_backpressured_commands(&ui);
            }
            assert!(ui.search_coordinator.borrow().last_error.is_some());
            assert!(sent.borrow().is_empty());

            // Recover channel capacity -> retry pass sends Search B STRICTLY ONCE!
            full.set(false);
            assert_eq!(retry_backpressured_commands(&ui), 1);
            assert_eq!(sent.borrow().len(), 1);
            assert!(matches!(
                &sent.borrow()[0],
                UiCommand::SearchThreads { query, page_size: 50, .. } if query == "beta"
            ));
            assert!(
                ui.search_coordinator
                    .borrow()
                    .in_flight
                    .as_ref()
                    .is_some_and(|r| r.consumer == SearchConsumer::Sidebar && r.query == "beta")
            );

            let mut driver = PumpDriver::new();
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::SearchResults(ThreadSearchPage {
                        query: "beta".to_owned(),
                        inbox_only: false,
                        threads: Vec::new(),
                        results: Vec::new(),
                        total_matches: 17,
                        page: 0,
                        page_size: 50,
                        has_more: false,
                    }),
                })],
                0,
            );
            assert_eq!(ui.model.borrow().search_total_matches, 17);
            assert!(ui.transient.borrow().palette_search_results.is_none());
        }

        // 2. Exhaustion + capacity recovery for Older, Newer, AND LoadTranscriptUntilSeq!
        for case in 0..3 {
            let ui = make_test_ui_store(make_active_thread_store("thr-pg"));
            let full = Rc::new(Cell::new(true));
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let full_c = Rc::clone(&full);
            let sent_c = Rc::clone(&sent);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if full_c.get() {
                    Err(CommandSendError::Backpressure {
                        command: Box::new(cmd),
                        capacity: 1,
                    })
                } else {
                    sent_c.borrow_mut().push(cmd);
                    Ok(SendDisposition::Queued)
                }
            }));

            match case {
                0 => {
                    handle_intent(
                        &ui,
                        UiIntent::LoadOlderTranscript {
                            consumer: PageConsumer::LibraryInspector,
                            thread_id: "thr-pg".to_owned(),
                            before_seq: 50,
                            limit: 10,
                        },
                    );
                    handle_intent(
                        &ui,
                        UiIntent::LoadOlderTranscript {
                            consumer: PageConsumer::Transcript,
                            thread_id: "thr-pg".to_owned(),
                            before_seq: 20,
                            limit: 30,
                        },
                    );
                }
                1 => {
                    handle_intent(
                        &ui,
                        UiIntent::LoadNewerTranscript {
                            consumer: PageConsumer::LibraryInspector,
                            thread_id: "thr-pg".to_owned(),
                            after_seq: 10,
                            limit: 10,
                        },
                    );
                    handle_intent(
                        &ui,
                        UiIntent::LoadNewerTranscript {
                            consumer: PageConsumer::Transcript,
                            thread_id: "thr-pg".to_owned(),
                            after_seq: 25,
                            limit: 30,
                        },
                    );
                }
                _ => {
                    handle_intent(
                        &ui,
                        UiIntent::DispatchCore(Box::new(UiCommand::LoadTranscriptUntilSeq {
                            thread_id: "thr-pg".to_owned(),
                            target_seq: 5,
                            before_seq: 40,
                        })),
                    );
                    handle_intent(
                        &ui,
                        UiIntent::LoadOlderTranscript {
                            consumer: PageConsumer::LibraryInspector,
                            thread_id: "thr-pg".to_owned(),
                            before_seq: 30,
                            limit: 10,
                        },
                    );
                }
            }

            for _ in 0..MAX_IDEMPOTENT_BACKPRESSURE_RETRIES {
                let _ = retry_backpressured_commands(&ui);
            }
            assert!(sent.borrow().is_empty());
            full.set(false);
            assert_eq!(
                retry_backpressured_commands(&ui),
                1,
                "case {case}: successor page request must be sent ONCE after A exhausts 5 retries"
            );
            assert_eq!(sent.borrow().len(), 1);
            match case {
                0 => assert!(matches!(
                    &sent.borrow()[0],
                    UiCommand::LoadOlderTranscriptPage { before_seq: 20, .. }
                )),
                1 => assert!(matches!(
                    &sent.borrow()[0],
                    UiCommand::LoadNewerTranscriptPage { after_seq: 25, .. }
                )),
                _ => assert!(matches!(
                    &sent.borrow()[0],
                    UiCommand::LoadOlderTranscriptPage { before_seq: 30, .. }
                )),
            }
        }

        // 3. In-flight Search + Page replies dropped by Lagged + reopen + cross-domain late reply +
        //    DispatchCore(SearchThreads) single-flight serialization!
        {
            let ui = make_test_ui_store(make_active_thread_store("thr-lag-r"));
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let s_c = Rc::clone(&sent);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                s_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }));

            handle_intent(
                &ui,
                UiIntent::OpenPalette {
                    initial_query: Some("lost".to_owned()),
                },
            );
            handle_intent(
                &ui,
                UiIntent::SearchThreads {
                    consumer: SearchConsumer::Palette,
                    query: "lost".to_owned(),
                    inbox_only: false,
                    page: 0,
                    page_size: 20,
                },
            );
            // DispatchCore(SearchThreads) MUST NOT bypass SearchCoordinatorState!
            handle_intent(
                &ui,
                UiIntent::DispatchCore(Box::new(UiCommand::SearchThreads {
                    query: "queued-sidebar".to_owned(),
                    inbox_only: false,
                    page: 0,
                    page_size: 50,
                })),
            );
            assert_eq!(
                sent.borrow().len(),
                1,
                "DispatchCore(SearchThreads) must respect single-flight SearchCoordinatorState"
            );

            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::LibraryInspector,
                    thread_id: "thr-lag-r".to_owned(),
                    before_seq: 50,
                    limit: 10,
                },
            );
            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::Transcript,
                    thread_id: "thr-lag-r".to_owned(),
                    before_seq: 20,
                    limit: 20,
                },
            );

            // R2-04 FIFO snapshot fence: Lagged releases in-flight Palette & Inspector slots,
            // arms `lagged_fence_until_initial_snapshot`, and holds queued Sidebar/Transcript
            // successors until confirmed post-Lagged `InitialStateLoaded` arrives!
            let mut driver = PumpDriver::new();
            let lag_out =
                driver.process_frames(&ui, vec![SubscriberFrame::Lagged { missed_from_seq: 1 }], 0);
            assert!(ui.search_coordinator.borrow().in_flight.is_none());
            assert!(ui.page_coordinator.borrow().older_in_flight.is_none());
            assert!(
                ui.search_coordinator
                    .borrow()
                    .lagged_fence_until_initial_snapshot
            );
            assert!(
                ui.page_coordinator
                    .borrow()
                    .lagged_fence_until_initial_snapshot
            );
            assert!(
                lag_out.commands.is_empty(),
                "R2-04 FIFO fence must hold read successors until confirmed InitialStateLoaded"
            );

            // Late cross-domain replies from pre-Lagged Palette & Inspector arrive BEFORE
            // InitialStateLoaded -> dropped by FIFO fence!
            let _ = driver.process_frames(
                &ui,
                vec![
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 10,
                        event: CoreEvent::SearchResults(ThreadSearchPage {
                            query: "lost".to_owned(),
                            inbox_only: false,
                            threads: Vec::new(),
                            results: Vec::new(),
                            total_matches: 88,
                            page: 0,
                            page_size: 20,
                            has_more: false,
                        }),
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 11,
                        event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                            thread_id: "thr-lag-r".to_owned(),
                            items: vec![SequencedTranscriptItem {
                                item_seq: 45,
                                item: TranscriptItem::assistant("stale-45", "旧页", "刚刚", false),
                            }],
                            total_items: 50,
                            earliest_seq: Some(45),
                            latest_seq: Some(45),
                            has_more: false,
                            has_newer: false,
                            payload_blobs: Vec::new(),
                        }),
                    }),
                ],
                5,
            );
            assert!(ui.transient.borrow().palette_search_results.is_none());
            assert!(ui.transient.borrow().library_inspector_page.is_none());

            // Confirmed post-Lagged InitialStateLoaded lifts the Search FIFO fence immediately
            // (1 tracked search command) while deferring Transcript pagination for the still-
            // reloading local active thread `thr-lag-r` until `ThreadSelected` lands (`R2-04`)!
            let mut snap_r = empty_initial_snapshot();
            snap_r
                .threads_page
                .threads
                .push(make_active_thread_store("thr-lag-r").threads.remove(0));
            let snap_out = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 12,
                    event: CoreEvent::InitialStateLoaded(snap_r),
                })],
                8,
            );
            assert_eq!(snap_out.commands.len(), 1);
            assert!(matches!(
                &snap_out.commands[0],
                UiCommand::SearchThreads { query, .. } if query == "queued-sidebar"
            ));
            assert_eq!(snap_out.recovery_commands.len(), 1);
            driver
                .recovery
                .record_command_accepted(&snap_out.recovery_commands[0].meta());
            for (idx, cmd) in snap_out.commands.into_iter().enumerate() {
                let meta = snap_out.command_read_metas[idx]
                    .clone()
                    .expect("tracked read meta");
                assert!(super::dispatch::dispatch_tracked_read_command(&ui, cmd, meta).is_ok());
            }

            // Active thread tail reload completes -> recovery reaches Idle and promotes the
            // deferred Transcript Older page with its authoritative cursor!
            let reload_out = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 13,
                    event: CoreEvent::ThreadSelected {
                        thread: make_active_thread_store("thr-lag-r").threads.remove(0),
                        tail_page: TranscriptPage {
                            thread_id: "thr-lag-r".to_owned(),
                            items: vec![SequencedTranscriptItem {
                                item_seq: 20,
                                item: TranscriptItem::assistant("tail-20", "尾页", "刚刚", false),
                            }],
                            total_items: 50,
                            earliest_seq: Some(20),
                            latest_seq: Some(20),
                            has_more: true,
                            has_newer: false,
                            payload_blobs: Vec::new(),
                        },
                        draft: None,
                        usage: None,
                    },
                })],
                9,
            );
            assert_eq!(driver.recovery.stage, RecoveryStage::Idle);
            assert_eq!(reload_out.commands.len(), 1);
            for (idx, cmd) in reload_out.commands.into_iter().enumerate() {
                let meta = reload_out.command_read_metas[idx]
                    .clone()
                    .expect("tracked read meta");
                assert!(super::dispatch::dispatch_tracked_read_command(&ui, cmd, meta).is_ok());
            }

            let _ = driver.process_frames(
                &ui,
                vec![
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 14,
                        event: CoreEvent::SearchResults(ThreadSearchPage {
                            query: "queued-sidebar".to_owned(),
                            inbox_only: false,
                            threads: Vec::new(),
                            results: Vec::new(),
                            total_matches: 12,
                            page: 0,
                            page_size: 50,
                            has_more: false,
                        }),
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 15,
                        event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                            thread_id: "thr-lag-r".to_owned(),
                            items: vec![SequencedTranscriptItem {
                                item_seq: 15,
                                item: TranscriptItem::assistant("fresh-15", "新页", "刚刚", false),
                            }],
                            total_items: 50,
                            earliest_seq: Some(15),
                            latest_seq: Some(15),
                            has_more: false,
                            has_newer: false,
                            payload_blobs: Vec::new(),
                        }),
                    }),
                ],
                10,
            );
            assert!(ui.transient.borrow().palette_search_results.is_none());
            assert!(ui.transient.borrow().library_inspector_page.is_none());
            assert_eq!(ui.model.borrow().search_total_matches, 12);
            assert!(ui.model.borrow().threads[0].transcript.iter().any(|item| {
                matches!(item, TranscriptItem::AssistantMessage { id, .. } if id == "fresh-15")
            }));
            assert!(!ui.model.borrow().threads[0].transcript.iter().any(|item| {
                matches!(item, TranscriptItem::AssistantMessage { id, .. } if id == "stale-45")
            }));
        }

        owner.dispose();
    }

    #[test]
    fn r3_r2_05_real_bounded_subscription_double_lag_confirm_refetch_idle_and_backpressure() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());

        let mk_snap_with = |tid: &str| {
            let mut snap = empty_initial_snapshot();
            snap.threads_page
                .threads
                .push(make_active_thread_store(tid).threads.remove(0));
            snap
        };

        // 1. Real capacity-2 subscription: old + new BOTH arrive -> stale gen-1 NEVER pollutes
        //    model, gen-2 fresh snapshot completes gen-2 cleanly!
        {
            let bus: EventSubscriptionRegistry<SequencedEvent> = EventSubscriptionRegistry::new();
            let sub = bus.subscribe(2);
            let ui = Rc::new(make_test_ui_store(WorkbenchStore::empty_state()));
            let mut driver = PumpDriver::new();

            // Trigger Lagged #1 on capacity-2 channel.
            let _ = bus.publish(
                1,
                &SequencedEvent {
                    seq: 1,
                    event: CoreEvent::CodexConfigWarning {
                        message: "w1".to_owned(),
                    },
                },
            );
            let _ = bus.publish(
                2,
                &SequencedEvent {
                    seq: 2,
                    event: CoreEvent::CodexConfigWarning {
                        message: "w2".to_owned(),
                    },
                },
            );
            let st1 = bus.publish(
                3,
                &SequencedEvent {
                    seq: 3,
                    event: CoreEvent::CodexConfigWarning {
                        message: "w3".to_owned(),
                    },
                },
            );
            assert_eq!(st1.newly_lagged, 1);

            let lag1 = driver.process_frames(&ui, sub.drain_ready(), 0);
            assert!(lag1.needs_ack_resync);
            sub.ack_resync();
            assert_eq!(lag1.post_ack_commands.len(), 1);
            driver
                .recovery
                .record_command_accepted(&lag1.post_ack_commands[0].meta());

            // Trigger Lagged #2 while gen-1 LoadInitialState is in flight.
            let _ = bus.publish(
                4,
                &SequencedEvent {
                    seq: 4,
                    event: CoreEvent::CodexConfigWarning {
                        message: "w4".to_owned(),
                    },
                },
            );
            let _ = bus.publish(
                5,
                &SequencedEvent {
                    seq: 5,
                    event: CoreEvent::CodexConfigWarning {
                        message: "w5".to_owned(),
                    },
                },
            );
            let st2 = bus.publish(
                6,
                &SequencedEvent {
                    seq: 6,
                    event: CoreEvent::CodexConfigWarning {
                        message: "w6".to_owned(),
                    },
                },
            );
            assert_eq!(st2.newly_lagged, 1);

            let lag2 = driver.process_frames(&ui, sub.drain_ready(), 5);
            assert!(lag2.needs_ack_resync);
            sub.ack_resync();
            driver
                .recovery
                .record_command_accepted(&lag2.post_ack_commands[0].meta());

            // Publish BOTH stale gen-1 and fresh gen-2 snapshots on the real capacity-2 channel.
            let _ = bus.publish(
                10,
                &SequencedEvent {
                    seq: 10,
                    event: CoreEvent::InitialStateLoaded(mk_snap_with("thr-stale-g1")),
                },
            );
            let _ = bus.publish(
                11,
                &SequencedEvent {
                    seq: 11,
                    event: CoreEvent::InitialStateLoaded(mk_snap_with("thr-fresh-g2")),
                },
            );
            let frames = sub.drain_ready();
            assert_eq!(frames.len(), 2);
            let out = driver.process_frames(&ui, frames, 10);
            assert_eq!(driver.recovery.stage, RecoveryStage::Idle);
            assert!(
                out.recovery_commands.is_empty(),
                "confirmation re-fetch must be pruned once fresh gen-2 succeeds in same batch"
            );
            assert!(
                !ui.model
                    .borrow()
                    .threads
                    .iter()
                    .any(|t| t.id == "thr-stale-g1"),
                "stale gen-1 snapshot must NEVER pollute model"
            );
            assert!(
                ui.model
                    .borrow()
                    .threads
                    .iter()
                    .any(|t| t.id == "thr-fresh-g2")
            );
        }

        // 2. Real capacity-1 subscription: gen-1 snapshot is GENUINELY DROPPED by Lagged #2 so
        //    ONLY gen-2's single snapshot arrives -> bounded confirmation re-fetch executes and
        //    gen-2 SUCCEEDS (no 6 s false timeout)!
        {
            let bus: EventSubscriptionRegistry<SequencedEvent> = EventSubscriptionRegistry::new();
            let sub = bus.subscribe(1);
            let ui = Rc::new(make_test_ui_store(WorkbenchStore::empty_state()));
            let mut driver = PumpDriver::new();

            // Lagged #1 -> ack -> gen-1 LoadInitialState accepted.
            let lag1 =
                driver.process_frames(&ui, vec![SubscriberFrame::Lagged { missed_from_seq: 1 }], 0);
            assert!(lag1.needs_ack_resync);
            sub.ack_resync();
            driver
                .recovery
                .record_command_accepted(&lag1.post_ack_commands[0].meta());

            // Fill capacity-1 channel with an unrelated event, then publish gen-1's snapshot:
            // EventSubscriptionRegistry::publish SKIPS gen-1's snapshot and emits Lagged #2!
            let _ = bus.publish(
                5,
                &SequencedEvent {
                    seq: 5,
                    event: CoreEvent::CodexConfigWarning {
                        message: "occupy-slot".to_owned(),
                    },
                },
            );
            let st_drop = bus.publish(
                6,
                &SequencedEvent {
                    seq: 6,
                    event: CoreEvent::InitialStateLoaded(mk_snap_with("thr-lost-g1")),
                },
            );
            assert_eq!(
                st_drop.newly_lagged, 1,
                "capacity-1 channel must genuinely drop gen-1 snapshot into Lagged #2"
            );

            let lag2 = driver.process_frames(&ui, sub.drain_ready(), 5);
            assert!(lag2.needs_ack_resync);
            sub.ack_resync();
            assert_eq!(lag2.post_ack_commands.len(), 1);
            driver
                .recovery
                .record_command_accepted(&lag2.post_ack_commands[0].meta());

            // ONLY gen-2's single snapshot arrives (gen-1 was dropped!).
            let _ = bus.publish(
                10,
                &SequencedEvent {
                    seq: 10,
                    event: CoreEvent::InitialStateLoaded(mk_snap_with("thr-only-g2")),
                },
            );
            let ambig_out = driver.process_frames(&ui, sub.drain_ready(), 10);
            assert!(
                matches!(
                    driver.recovery.stage,
                    RecoveryStage::AwaitingInitialState { generation: 2, .. }
                ),
                "ambiguous snapshot must not advance gen-2 before confirmation"
            );
            assert!(
                ui.model.borrow().threads.is_empty(),
                "ambiguous snapshot must NOT mutate model"
            );
            assert_eq!(
                ambig_out.recovery_commands.len(),
                1,
                "dropping ambiguous snapshot must issue 1 bounded confirmation LoadInitialState"
            );
            assert!(matches!(
                ambig_out.recovery_commands[0].command,
                UiCommand::LoadInitialState { .. }
            ));

            // Core accepts confirmation re-fetch and publishes fresh confirmed snapshot!
            driver
                .recovery
                .record_command_accepted(&ambig_out.recovery_commands[0].meta());
            let _ = bus.publish(
                11,
                &SequencedEvent {
                    seq: 11,
                    event: CoreEvent::InitialStateLoaded(mk_snap_with("thr-confirmed-g2")),
                },
            );
            let _ = driver.process_frames(&ui, sub.drain_ready(), 15);
            assert_eq!(
                driver.recovery.stage,
                RecoveryStage::Idle,
                "gen-2 MUST succeed upon confirmation snapshot without 6 s false timeout"
            );
            assert!(
                ui.model
                    .borrow()
                    .threads
                    .iter()
                    .any(|t| t.id == "thr-confirmed-g2")
            );
        }

        // 3. Recovery timeout / failure back to Idle -> late stale InitialStateLoaded AND
        //    PinnedThreadsHydrated MUST be dropped BEFORE reduce() with ZERO model overwrite!
        {
            let ui = make_test_ui_store(make_active_thread_store("thr-keep-safe"));
            let mut driver = PumpDriver::new();

            let _ =
                driver.process_frames(&ui, vec![SubscriberFrame::Lagged { missed_from_seq: 1 }], 0);
            let expired = Instant::now() + RECOVERY_STAGE_TIMEOUT + Duration::from_secs(1);
            assert!(driver.check_recovery_timeout(&ui, expired).is_some());
            assert_eq!(driver.recovery.stage, RecoveryStage::Idle);

            let _ = driver.process_frames(
                &ui,
                vec![
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 20,
                        event: CoreEvent::InitialStateLoaded(mk_snap_with("thr-late-idle-poison")),
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 21,
                        event: CoreEvent::PinnedThreadsHydrated {
                            threads: vec![
                                make_active_thread_store("thr-late-hyd-poison")
                                    .threads
                                    .remove(0),
                            ],
                        },
                    }),
                ],
                10,
            );
            assert!(
                ui.model
                    .borrow()
                    .threads
                    .iter()
                    .any(|t| t.id == "thr-keep-safe")
            );
            assert!(
                !ui.model
                    .borrow()
                    .threads
                    .iter()
                    .any(|t| t.id == "thr-late-idle-poison" || t.id == "thr-late-hyd-poison"),
                "Idle after recovery failure/timeout MUST drop late snapshots before reduce()"
            );
        }

        // 4. Gen-2 re-fetch still unaccepted in backpressure when stale same-type snapshot arrives:
        //    dropped immediately without advancing gen, mutating model, or emitting extra command;
        //    after gen-2 is accepted from backpressure, gen-2's fresh snapshot succeeds!
        {
            let ui = Rc::new(make_test_ui_store(make_active_thread_store("thr-bp-keep")));
            let driver = Rc::new(RefCell::new(PumpDriver::new()));

            let drv_val = Rc::clone(&driver);
            *ui.recovery_validator_hook.borrow_mut() = Some(Rc::new(move |meta| {
                drv_val.borrow().recovery.is_meta_valid(meta)
            }));
            let drv_acc = Rc::clone(&driver);
            *ui.recovery_accepted_hook.borrow_mut() = Some(Rc::new(move |meta| {
                drv_acc.borrow_mut().recovery.record_command_accepted(meta);
            }));
            let drv_bp = Rc::clone(&driver);
            *ui.recovery_backpressured_hook.borrow_mut() = Some(Rc::new(move |meta| {
                drv_bp
                    .borrow_mut()
                    .recovery
                    .record_command_backpressured(meta);
            }));

            let lag1 = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
                0,
            );
            assert!(
                super::dispatch::dispatch_recovery_command_with(
                    &ui,
                    lag1.post_ack_commands[0].clone(),
                    |_| Ok(SendDisposition::Queued),
                )
                .is_ok()
            );

            let lag2 = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Lagged { missed_from_seq: 2 }],
                5,
            );
            // Gen-2 LoadInitialState hits backpressure (unaccepted)!
            assert!(matches!(
                super::dispatch::dispatch_recovery_command_with(
                    &ui,
                    lag2.post_ack_commands[0].clone(),
                    |c| Err(CommandSendError::Backpressure {
                        command: Box::new(c),
                        capacity: 1,
                    }),
                ),
                Err(CommandSendError::Backpressure { .. })
            ));

            // Stale gen-1 snapshot arrives while gen-2 is still unaccepted in backpressure!
            let out_stale = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 10,
                    event: CoreEvent::InitialStateLoaded(mk_snap_with("thr-bp-stale-g1")),
                })],
                10,
            );
            assert!(out_stale.recovery_commands.is_empty());
            assert!(matches!(
                driver.borrow().recovery.stage,
                RecoveryStage::AwaitingInitialState { generation: 2, .. }
            ));
            assert!(
                !ui.model
                    .borrow()
                    .threads
                    .iter()
                    .any(|t| t.id == "thr-bp-stale-g1")
            );

            // Now gen-2's LoadInitialState succeeds on retry -> accepted -> fresh gen-2 succeeds!
            assert_eq!(
                retry_backpressured_with(&ui, |_| Ok(SendDisposition::Queued)),
                1
            );
            let _ = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 11,
                    event: CoreEvent::InitialStateLoaded(mk_snap_with("thr-bp-fresh-g2")),
                })],
                15,
            );
            assert!(
                !matches!(
                    driver.borrow().recovery.stage,
                    RecoveryStage::AwaitingInitialState { .. }
                ),
                "fresh gen-2 snapshot after acceptance must advance gen-2"
            );
            assert!(
                ui.model
                    .borrow()
                    .threads
                    .iter()
                    .any(|t| t.id == "thr-bp-fresh-g2")
            );
        }

        owner.dispose();
    }

    #[test]
    fn r3_r2_06_archive_revocation_64_cap_and_blocked_remote_tab_switch() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());

        // 1. [A, B, C] where A is active, adjacent tab is B (older updated_at), C is in the same
        //    workspace with NEWER updated_at -> ThreadArchived(A) converges ALL 6 surfaces on B!
        {
            let mut prefs = UiPreferences::default();
            prefs.open_session_tab("local:thr-a".to_owned(), None);
            prefs.open_session_tab("local:thr-b".to_owned(), None);
            prefs.open_session_tab("local:thr-c".to_owned(), None);
            prefs.set_session_tab_active(Some("local:thr-a".to_owned()));
            update_ui_preferences(|p| *p = prefs.clone());

            let mut model = make_active_thread_store("thr-a");
            model.threads[0].updated_at_ms = 1_700_000_000_100;
            let mut thread_b = make_active_thread_store("thr-b").threads.remove(0);
            thread_b.updated_at_ms = 1_700_000_000_200;
            thread_b.transcript_loaded = false;
            thread_b.transcript.clear();
            let mut thread_c = make_active_thread_store("thr-c").threads.remove(0);
            thread_c.updated_at_ms = 1_700_000_000_999; // newer than B!
            model.threads.push(thread_b.clone());
            model.threads.push(thread_c);
            model.active_thread_id = Some("thr-a".to_owned());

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
            *ui.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
                host_id: None,
                shared_workspace_id: None,
                thread_id: "thr-a".to_owned(),
                target_local_seq: None,
                generation: 1,
            });

            let mut driver = PumpDriver::new();
            let arch_out = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::ThreadArchived {
                        root_thread_id: "thr-a".to_owned(),
                        archived_thread_ids: vec!["thr-a".to_owned()],
                        archived_threads: Vec::new(),
                        native_archive_synced_count: 1,
                    },
                })],
                0,
            );
            // Exactly ONE load command for B (not C, not A).
            assert_eq!(
                arch_out
                    .commands
                    .iter()
                    .filter(|c| matches!(c, UiCommand::SelectThread { thread_id, .. } if thread_id == "thr-b"))
                    .count(),
                1
            );
            // Inject B's tail page immediately -> must be accepted as current target!
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::ThreadTailPageLoaded {
                        thread: thread_b.clone(),
                        tail_page: make_remote_snapshot("thr-b", "msg-b-tail"),
                    },
                })],
                5,
            );
            assert!(
                !ui.needs_page_reload
                    .borrow()
                    .contains(&(Origin::Local, "thr-b".to_owned()))
            );

            // Assert ALL surfaces converge on `thr-b` immediately after ThreadArchived(A)!
            assert_eq!(
                ui.session_tabs.borrow().active_tab.as_deref(),
                Some("local:thr-b")
            );
            assert_eq!(ui.model.borrow().active_thread_id.as_deref(), Some("thr-b"));
            assert!(matches!(
                &*ui.latest_selection.borrow(),
                Some(LatestSelectionTarget::Thread {
                    host_id: None,
                    thread_id,
                    ..
                }) if thread_id == "thr-b"
            ));
            assert_eq!(
                current_ui_preferences().session_tab_active.as_deref(),
                Some("local:thr-b")
            );

            // Inject Lagged immediately -> recovery MUST target B (never A or C)!
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Lagged { missed_from_seq: 3 }],
                10,
            );
            let mut post_arch_snap = empty_initial_snapshot();
            post_arch_snap.threads_page.threads.push(thread_b.clone());
            post_arch_snap
                .threads_page
                .threads
                .push(make_active_thread_store("thr-c").threads.remove(0));
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 10,
                    event: CoreEvent::InitialStateLoaded(post_arch_snap),
                })],
                15,
            );
            let hyd_out = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 11,
                    event: CoreEvent::PinnedThreadsHydrated {
                        threads: vec![thread_b],
                    },
                })],
                20,
            );
            assert!(hyd_out.recovery_commands.iter().any(|rc| matches!(
                &rc.command,
                UiCommand::SelectThread { thread_id, .. } if thread_id == "thr-b"
            )));

            // Assert ALL 6 surfaces remain converged on `thr-b` after Lagged & restart!
            assert_eq!(
                ui.session_tabs.borrow().active_tab.as_deref(),
                Some("local:thr-b")
            );
            assert!(matches!(
                &*ui.latest_selection.borrow(),
                Some(LatestSelectionTarget::Thread {
                    host_id: None,
                    thread_id,
                    ..
                }) if thread_id == "thr-b"
            ));
            assert_eq!(
                current_ui_preferences().session_tab_active.as_deref(),
                Some("local:thr-b")
            );
            let restarted = UiStore::new(
                WorkbenchStore::empty_for_persistence(),
                None,
                current_ui_preferences(),
                ThemeMode::Dark,
                WindowChromeMode::Native,
                1440.0,
                900.0,
                false,
                None,
                false,
                false,
            );
            assert_eq!(
                restarted.session_tabs.borrow().active_tab.as_deref(),
                Some("local:thr-b")
            );
        }

        // 2. Real SelectThread -> ThreadSelected for 65th session when 64 tabs are full:
        //    `session_tab_active` MUST become `None` in BOTH memory and preferences!
        {
            update_ui_preferences(|p| *p = UiPreferences::default());
            let ui = make_test_ui_store(WorkbenchStore::empty_state());
            for i in 0..crate::theme::MAX_SESSION_TABS {
                assert!(ui.open_and_activate_session_tab(format!("local:t-{i}")));
            }
            assert_eq!(
                ui.session_tabs.borrow().active_tab.as_deref(),
                Some("local:t-63")
            );

            handle_intent(
                &ui,
                UiIntent::SelectThread {
                    host_id: None,
                    shared_workspace_id: None,
                    thread_id: "t-64".to_owned(),
                    target_seq: None,
                },
            );
            let t64 = make_active_thread_store("t-64").threads.remove(0);
            let mut driver = PumpDriver::new();
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::ThreadSelected {
                        thread: t64,
                        tail_page: make_remote_snapshot("t-64", "m-64"),
                        draft: None,
                        usage: None,
                    },
                })],
                0,
            );
            assert_eq!(ui.model.borrow().active_thread_id.as_deref(), Some("t-64"));
            assert_eq!(
                ui.session_tabs.borrow().active_tab,
                None,
                "65th active session must honestly clear active tab instead of highlighting t-63"
            );
            assert_eq!(current_ui_preferences().session_tab_active, None);
        }

        // 3. Revoke active remote host -> immediate Lagged MUST NOT recover the revoked host!
        {
            update_ui_preferences(|p| *p = UiPreferences::default());
            let ui = make_test_ui_store(make_active_thread_store("thr-fallback"));
            assert!(ui.open_and_activate_session_tab("local:thr-fallback".to_owned()));
            let mut driver = PumpDriver::new();
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: "peer-bad".to_owned(),
                        thread: make_remote_summary("peer-bad", "sw-bad", "r-bad"),
                        snapshot: make_remote_snapshot("r-bad", "m-bad"),
                        pending_interactions: Vec::new(),
                        subscription_id: 77,
                    },
                })],
                0,
            );
            *ui.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
                host_id: Some("peer-bad".to_owned()),
                shared_workspace_id: Some("sw-bad".to_owned()),
                thread_id: "r-bad".to_owned(),
                target_local_seq: None,
                generation: 2,
            });
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::PairedPeerRevocationUpdated {
                        host_id: "peer-bad".to_owned(),
                        revoked: true,
                        peers: vec![PairedPeerRecord {
                            host_id: "peer-bad".to_owned(),
                            display_name: "Revoked".to_owned(),
                            cert_sha256: "fp".to_owned(),
                            endpoints: Vec::new(),
                            relay_url: None,
                            paired_at_ms: 1,
                            revoked: true,
                            updated_at_ms: 2,
                        }],
                    },
                })],
                5,
            );
            assert!(ui.model.borrow().active_remote_thread.is_none());
            assert_eq!(
                ui.model.borrow().active_thread_id.as_deref(),
                Some("thr-fallback")
            );
            assert_eq!(
                ui.session_tabs.borrow().active_tab.as_deref(),
                Some("local:thr-fallback")
            );
            assert!(matches!(
                &*ui.latest_selection.borrow(),
                Some(LatestSelectionTarget::Thread {
                    host_id: None,
                    thread_id,
                    ..
                }) if thread_id == "thr-fallback"
            ));

            // Immediate Lagged MUST recover `thr-fallback`, ZERO commands to `peer-bad`!
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Lagged { missed_from_seq: 3 }],
                10,
            );
            let mut post_rev_snap = empty_initial_snapshot();
            post_rev_snap
                .threads_page
                .threads
                .push(make_active_thread_store("thr-fallback").threads.remove(0));
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 10,
                    event: CoreEvent::InitialStateLoaded(post_rev_snap),
                })],
                15,
            );
            let rec_out = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 11,
                    event: CoreEvent::PinnedThreadsHydrated {
                        threads: vec![make_active_thread_store("thr-fallback").threads.remove(0)],
                    },
                })],
                20,
            );
            assert!(
                !rec_out.recovery_commands.iter().any(|rc| matches!(
                    &rc.command,
                    UiCommand::OpenRemoteThread { host_id, .. } if host_id == "peer-bad"
                )),
                "Lagged after peer revocation must NEVER reload revoked host"
            );
            assert!(rec_out.recovery_commands.iter().any(|rc| matches!(
                &rc.command,
                UiCommand::SelectThread { thread_id, .. } if thread_id == "thr-fallback"
            )));
        }

        // 4. SwitchSessionTab to a remote tab during pending remote create is blocked BEFORE
        //    modifying `session_tab_active` in memory or preferences!
        {
            update_ui_preferences(|p| *p = UiPreferences::default());
            let ui = make_test_ui_store(make_active_thread_store("thr-stay"));
            assert!(ui.open_and_activate_session_tab("remote:peer-lock:r-other".to_owned()));
            assert!(ui.open_and_activate_session_tab("local:thr-stay".to_owned()));
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let s_c = Rc::clone(&sent);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                s_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }));

            handle_intent(
                &ui,
                UiIntent::SendDraft(SendDraftPayload {
                    workspace_id: String::new(),
                    thread_id: None,
                    remote_host_id: Some("peer-lock".to_owned()),
                    remote_shared_workspace_id: Some("sw-lock".to_owned()),
                    content: "creating".to_owned(),
                    harness: HarnessKind::Codex,
                    model_id: None,
                    thinking_level: None,
                    references: Vec::new(),
                    annotations: Vec::new(),
                    images: Vec::new(),
                    files: Vec::new(),
                    request_next_prompts: false,
                    draft_key: WorkbenchStore::remote_new_thread_draft_key("peer-lock", "sw-lock"),
                    draft_version: 1,
                    submit_source: DraftSubmitSource::Direct,
                }),
            );
            sent.borrow_mut().clear();

            handle_intent(
                &ui,
                UiIntent::SwitchSessionTab {
                    tab_key: "remote:peer-lock:r-other".to_owned(),
                },
            );
            assert!(sent.borrow().is_empty());
            assert_eq!(
                ui.session_tabs.borrow().active_tab.as_deref(),
                Some("local:thr-stay"),
                "blocked SwitchSessionTab must NOT tamper with in-memory active_tab"
            );
            assert_eq!(
                current_ui_preferences().session_tab_active.as_deref(),
                Some("local:thr-stay"),
                "blocked SwitchSessionTab must NOT persist tampered session_tab_active"
            );
        }

        owner.dispose();
    }

    #[test]
    fn r3_prep_b_e_shutdown_draft_seal_and_empty_visible_scope_guards() {
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());
        let _latency_guard = LatencyTestGuard::acquire();
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});

        // 1. Prep-B end-to-end: real SendDraft binds real request_id -> edit invalidates old
        //    notice -> Loading NEVER counts as Ready -> duplicate notice triggers send ONCE!
        {
            struct DynamicReviewer(Rc<RefCell<PreflightReviewOutcome>>);
            impl PreflightReviewPort for DynamicReviewer {
                fn review_before_submit(
                    &self,
                    _ui: &UiStore,
                    request: &PreflightReviewRequest,
                ) -> PreflightReviewOutcome {
                    match &*self.0.borrow() {
                        PreflightReviewOutcome::Loading { .. } => PreflightReviewOutcome::Loading {
                            request_id: request.request_id,
                        },
                        other => other.clone(),
                    }
                }
            }

            let ui = Rc::new(make_test_ui_store(make_active_thread_store("thr-pf-e2e")));
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let s_c = Rc::clone(&sent);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                s_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }));

            let emit: Rc<dyn Fn(UiIntent)> = {
                let u = Rc::clone(&ui);
                Rc::new(move |intent| handle_intent(&u, intent))
            };
            let ports = Rc::new(crate::features::build_feature_ports(
                Rc::clone(&ui.event_observers),
                Rc::clone(&ui.intent_handlers),
                Rc::clone(&*ui.preflight_review.borrow()),
                Rc::clone(&ui.settings_close_interceptors),
                Rc::clone(&ui.focus_consumers),
            ));
            let cx = FeatureCtx {
                store: Rc::clone(&ui),
                emit,
                ports,
                window_scope: WindowScope::Workbench,
            };

            let msg_state = Rc::new(RefCell::new(PreflightReviewOutcome::Ready));
            let diff_state = Rc::new(RefCell::new(PreflightReviewOutcome::Loading {
                request_id: 0,
            }));
            cx.register_preflight_reviewer(
                PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS,
                Rc::new(DynamicReviewer(Rc::clone(&msg_state))),
            );
            cx.register_preflight_reviewer(
                PREFLIGHT_SLOT_DIFF_ANNOTATIONS,
                Rc::new(DynamicReviewer(Rc::clone(&diff_state))),
            );

            let msg_ann = DraftAnnotation::new("m1", "msg-1", 0..2, "q", "n");
            let diff_ann = DraftAnnotation::new(
                "d1",
                format!("{DIFF_ANNOTATION_TARGET_PREFIX}src/main.rs"),
                0..2,
                "q",
                "n",
            );
            let anns = vec![msg_ann, diff_ann];

            // 208 stand-in listener: correlates notice with `store.pending_preflight_review()`,
            // rejects edited/duplicate notices, and never treats Loading as Ready!
            let revalidated_submits = Rc::new(Cell::new(0usize));
            let rs_c = Rc::clone(&revalidated_submits);
            cx.register_preflight_revalidate_listener("208_e2e_standin", move |store, notice| {
                let Some(pending) = store.pending_preflight_review() else {
                    return;
                };
                let cur_ver = store.model.borrow().draft_version_for(
                    (!pending.draft_key.is_empty()).then_some(pending.draft_key.as_str()),
                );
                if !pending.matches_revalidate_notice(notice, cur_ver) {
                    return;
                }
                rs_c.set(rs_c.get() + 1);
                handle_intent(
                    store,
                    UiIntent::SendDraft(SendDraftPayload {
                        workspace_id: "ws-1".to_owned(),
                        thread_id: pending.thread_id,
                        remote_host_id: pending.host_id,
                        remote_shared_workspace_id: None,
                        content: "待发送正文".to_owned(),
                        harness: HarnessKind::Codex,
                        model_id: None,
                        thinking_level: None,
                        references: Vec::new(),
                        annotations: pending.annotations,
                        images: Vec::new(),
                        files: Vec::new(),
                        request_next_prompts: false,
                        draft_key: pending.draft_key,
                        draft_version: pending.draft_version,
                        submit_source: DraftSubmitSource::Direct,
                    }),
                );
            });

            // Real SendDraft #1 -> returns Loading and exposes real `request_id` on store!
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some("thr-pf-e2e".to_owned()),
                    expected_version: Some(0),
                    mutation: DraftMutation::SetText("待发送正文".to_owned()),
                },
            );
            sent.borrow_mut().clear();
            handle_intent(
                &ui,
                UiIntent::SendDraft(SendDraftPayload {
                    workspace_id: "ws-1".to_owned(),
                    thread_id: Some("thr-pf-e2e".to_owned()),
                    remote_host_id: None,
                    remote_shared_workspace_id: None,
                    content: "待发送正文".to_owned(),
                    harness: HarnessKind::Codex,
                    model_id: None,
                    thinking_level: None,
                    references: Vec::new(),
                    annotations: anns.clone(),
                    images: Vec::new(),
                    files: Vec::new(),
                    request_next_prompts: false,
                    draft_key: "thr-pf-e2e".to_owned(),
                    draft_version: 1,
                    submit_source: DraftSubmitSource::Direct,
                }),
            );
            assert!(sent.borrow().is_empty());
            let pending1 = ui
                .pending_preflight_review()
                .expect("SendDraft Loading must populate pending_preflight_review");
            assert!(matches!(
                pending1.outcome,
                PreflightReviewOutcome::Loading { request_id } if request_id == pending1.request_id
            ));

            // User edits draft (v1 -> v2) -> invalidates pending1 -> old notice MUST NOT send!
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some("thr-pf-e2e".to_owned()),
                    expected_version: Some(1),
                    mutation: DraftMutation::SetText("已修改v2".to_owned()),
                },
            );
            assert!(ui.pending_preflight_review().is_none());
            *diff_state.borrow_mut() = PreflightReviewOutcome::Ready;
            sent.borrow_mut().clear();
            cx.notify_preflight_revalidate(PreflightRevalidateNotice {
                request_id: pending1.request_id,
                draft_key: "thr-pf-e2e".to_owned(),
                draft_version: 1,
                source_slot: PREFLIGHT_SLOT_DIFF_ANNOTATIONS,
            });
            assert!(
                sent.borrow().is_empty(),
                "stale notice after draft edit must NEVER submit"
            );

            // Real SendDraft #2 (v2) while Loading -> notice while still Loading does NOT send ->
            // flip to Ready -> TWO identical notices trigger revalidation & send STRICTLY ONCE!
            *diff_state.borrow_mut() = PreflightReviewOutcome::Loading { request_id: 0 };
            handle_intent(
                &ui,
                UiIntent::SendDraft(SendDraftPayload {
                    workspace_id: "ws-1".to_owned(),
                    thread_id: Some("thr-pf-e2e".to_owned()),
                    remote_host_id: None,
                    remote_shared_workspace_id: None,
                    content: "已修改v2".to_owned(),
                    harness: HarnessKind::Codex,
                    model_id: None,
                    thinking_level: None,
                    references: Vec::new(),
                    annotations: anns,
                    images: Vec::new(),
                    files: Vec::new(),
                    request_next_prompts: false,
                    draft_key: "thr-pf-e2e".to_owned(),
                    draft_version: 2,
                    submit_source: DraftSubmitSource::Direct,
                }),
            );
            let pending2 = ui
                .pending_preflight_review()
                .expect("SendDraft #2 Loading snapshot");
            // Notice while reviewer STILL returns Loading -> MUST NOT send!
            cx.notify_preflight_revalidate(PreflightRevalidateNotice {
                request_id: pending2.request_id,
                draft_key: "thr-pf-e2e".to_owned(),
                draft_version: 2,
                source_slot: PREFLIGHT_SLOT_DIFF_ANNOTATIONS,
            });
            assert!(
                sent.borrow().is_empty(),
                "Loading outcome must NEVER be treated as Ready"
            );
            let pending3 = ui
                .pending_preflight_review()
                .expect("new request_id after still-Loading revalidation");
            *diff_state.borrow_mut() = PreflightReviewOutcome::Ready;
            revalidated_submits.set(0);
            let notice = PreflightRevalidateNotice {
                request_id: pending3.request_id,
                draft_key: "thr-pf-e2e".to_owned(),
                draft_version: 2,
                source_slot: PREFLIGHT_SLOT_DIFF_ANNOTATIONS,
            };
            cx.notify_preflight_revalidate(notice.clone());
            cx.notify_preflight_revalidate(notice);
            assert_eq!(
                revalidated_submits.get(),
                1,
                "duplicate PreflightRevalidateNotice must trigger revalidation at most ONCE"
            );
            assert_eq!(
                sent.borrow()
                    .iter()
                    .filter(|c| matches!(c, UiCommand::SubmitAnnotatedPrompt { .. }))
                    .count(),
                1
            );
            assert!(ui.pending_preflight_review().is_none());
        }

        // 2. Prep-E: blur & occlusion invalidate BOTH pending and presented keys and bump floor!
        {
            let mut tracker = GhostPresentTracker::new("workbench");
            let k1 = GhostPresentKey {
                owner: "thr-ghost-r3".to_owned(),
                draft_rev: 1,
                round: 1,
                candidate_index: 0,
                selection_utf16: 4,
                layout_rev: 1,
            };
            tracker.mark_candidate_pending(k1.clone());
            let gen0 = tracker.invalidation_generation();
            tracker.invalidate_on_window_blur();
            assert!(tracker.invalidation_generation() > gen0);
            tracker.set_window_active(true);

            // Pre-blur receipt arrives after refocus -> MUST be rejected!
            assert!(!tracker.confirm_presented(GhostPresentReceipt {
                key: k1.clone(),
                window_id: "workbench".to_owned(),
                frame_id: 100,
                invalidation_generation: gen0,
                presented_at: Instant::now(),
            }));
            assert!(!tracker.is_presented_for(&k1, "workbench", 1));

            // Advance layout_rev, re-register new pending key, confirm with frame >= min_valid!
            let k2 = GhostPresentKey {
                layout_rev: k1.layout_rev + 1,
                ..k1.clone()
            };
            tracker.mark_candidate_pending(k2.clone());
            let gen1 = tracker.invalidation_generation();
            let f2 = tracker.min_valid_frame_id();
            assert!(tracker.confirm_presented(GhostPresentReceipt {
                key: k2.clone(),
                window_id: "workbench".to_owned(),
                frame_id: f2,
                invalidation_generation: gen1,
                presented_at: Instant::now(),
            }));
            assert!(tracker.is_presented_for(&k2, "workbench", f2));

            // Same exact sequence for occlusion!
            tracker.set_window_occluded(true);
            tracker.set_window_occluded(false);
            assert!(!tracker.confirm_presented(GhostPresentReceipt {
                key: k2.clone(),
                window_id: "workbench".to_owned(),
                frame_id: f2 + 1,
                invalidation_generation: gen1,
                presented_at: Instant::now(),
            }));
            assert!(!tracker.is_presented_for(&k2, "workbench", f2));

            let k3 = GhostPresentKey {
                layout_rev: k2.layout_rev + 1,
                ..k2
            };
            tracker.mark_candidate_pending(k3.clone());
            let gen2 = tracker.invalidation_generation();
            let f3 = tracker.min_valid_frame_id();
            assert!(tracker.confirm_presented(GhostPresentReceipt {
                key: k3.clone(),
                window_id: "workbench".to_owned(),
                frame_id: f3,
                invalidation_generation: gen2,
                presented_at: Instant::now(),
            }));
            assert!(tracker.is_presented_for(&k3, "workbench", f3));
        }

        // 3. Shutdown late MutateDraft guard: sealed once `shutdown_closing == true`, does NOT
        //    mutate model or pollute `dirty_draft_owners`, while internal `DraftSaved` still works!
        {
            let ui = make_test_ui_store(make_active_thread_store("thr-seal"));
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let s_c = Rc::clone(&sent);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                s_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some("thr-seal".to_owned()),
                    expected_version: Some(0),
                    mutation: DraftMutation::SetText("退出前草稿".to_owned()),
                },
            );
            assert_eq!(ui.dirty_draft_owners.borrow().get("thr-seal"), Some(&1));

            *ui.shutdown_closing.borrow_mut() = true;
            sent.borrow_mut().clear();

            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some("thr-seal".to_owned()),
                    expected_version: Some(1),
                    mutation: DraftMutation::SetText("封口后迟到编辑".to_owned()),
                },
            );
            assert!(
                ui.transient
                    .borrow()
                    .last_draft_mutation
                    .as_ref()
                    .is_some_and(|r| !r.applied && r.error.is_some()),
                "late MutateDraft during shutdown_closing must be rejected"
            );
            assert_eq!(
                ui.model.borrow().draft_payload_for(Some("thr-seal")).text,
                "退出前草稿"
            );
            assert_eq!(ui.dirty_draft_owners.borrow().get("thr-seal"), Some(&1));
            assert!(
                sent.borrow().is_empty(),
                "late MutateDraft during shutdown_closing must NOT dispatch SaveDraft"
            );
            // Internal DraftSaved ack still resolves normally!
            let mut driver = PumpDriver::new();
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::DraftSaved {
                        draft_key: "thr-seal".to_owned(),
                        version: 1,
                        saved_len: 15,
                        applied: true,
                    },
                })],
                0,
            );
            assert!(!ui.dirty_draft_owners.borrow().contains_key("thr-seal"));
        }

        // 4. Empty `visible_item_ids` guard: returns 0 and leaves sample `Unshown`!
        {
            reset_render_latency_telemetry();
            let ui = make_test_ui_store(make_active_thread_store("thr-zero-vis"));
            let mut driver = PumpDriver::new();
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::StreamTextDelta {
                        thread_id: "thr-zero-vis".to_owned(),
                        item_id: "msg-stream-1".to_owned(),
                        delta: "hello".to_owned(),
                    },
                })],
                0,
            );
            assert!(driver.poll_tail_flush(&ui, 30));

            let signed_empty = mark_render_latency_presented_for_scope(
                "workbench",
                &VisibleContentScope {
                    host_id: None,
                    thread_id: "thr-zero-vis".to_owned(),
                    visible_item_ids: Vec::new(),
                },
                10,
                Instant::now(),
            );
            assert_eq!(
                signed_empty, 0,
                "visible_item_ids: vec![] must return 0 and NEVER sign the session"
            );
            let samples = take_render_latency_samples();
            assert_eq!(samples.len(), 1);
            assert_eq!(samples[0].present_state, LatencyPresentState::Unshown);
        }

        owner.dispose();
    }

    #[test]
    fn r3_r1_review_p1_01_and_p2_01_through_p2_06_closure() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());

        // 1. P1-01: Same-consumer queued successor survives Lagged generation bump for Search,
        //    Page(Older), AND Page(Newer), while late stale replies from lost requests are dropped!
        {
            let ui = make_test_ui_store(make_active_thread_store("thr-p101"));
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let s_c = Rc::clone(&sent);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                s_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }));

            // Same-consumer Sidebar: "A" in_flight + "AB" queued
            handle_intent(
                &ui,
                UiIntent::SearchThreads {
                    consumer: SearchConsumer::Sidebar,
                    query: "A".to_owned(),
                    inbox_only: false,
                    page: 0,
                    page_size: 50,
                },
            );
            handle_intent(
                &ui,
                UiIntent::SearchThreads {
                    consumer: SearchConsumer::Sidebar,
                    query: "AB".to_owned(),
                    inbox_only: false,
                    page: 0,
                    page_size: 50,
                },
            );
            // Same-consumer Transcript(Older): before 50 in_flight + before 20 queued
            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::Transcript,
                    thread_id: "thr-p101".to_owned(),
                    before_seq: 50,
                    limit: 20,
                },
            );
            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::Transcript,
                    thread_id: "thr-p101".to_owned(),
                    before_seq: 20,
                    limit: 20,
                },
            );
            // Same-consumer Transcript(Newer): after 10 in_flight + after 25 queued
            handle_intent(
                &ui,
                UiIntent::LoadNewerTranscript {
                    consumer: PageConsumer::Transcript,
                    thread_id: "thr-p101".to_owned(),
                    after_seq: 10,
                    limit: 20,
                },
            );
            handle_intent(
                &ui,
                UiIntent::LoadNewerTranscript {
                    consumer: PageConsumer::Transcript,
                    thread_id: "thr-p101".to_owned(),
                    after_seq: 25,
                    limit: 20,
                },
            );

            let mut driver = PumpDriver::new();
            let lag_out =
                driver.process_frames(&ui, vec![SubscriberFrame::Lagged { missed_from_seq: 1 }], 0);
            assert!(
                lag_out.commands.is_empty(),
                "R2-04 FIFO fence must hold same-consumer successors until confirmed InitialStateLoaded"
            );

            // Late stale replies from pre-Lagged requests arriving before snapshot are dropped!
            let _ = driver.process_frames(
                &ui,
                vec![
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 10,
                        event: CoreEvent::SearchResults(ThreadSearchPage {
                            query: "A".to_owned(),
                            inbox_only: false,
                            threads: Vec::new(),
                            results: Vec::new(),
                            total_matches: 99,
                            page: 0,
                            page_size: 50,
                            has_more: false,
                        }),
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 11,
                        event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                            thread_id: "thr-p101".to_owned(),
                            items: vec![SequencedTranscriptItem {
                                item_seq: 45,
                                item: TranscriptItem::assistant(
                                    "stale-old-45",
                                    "旧",
                                    "刚刚",
                                    false,
                                ),
                            }],
                            total_items: 50,
                            earliest_seq: Some(45),
                            latest_seq: Some(45),
                            has_more: false,
                            has_newer: false,
                            payload_blobs: Vec::new(),
                        }),
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 12,
                        event: CoreEvent::NewerTranscriptPageLoaded(TranscriptPage {
                            thread_id: "thr-p101".to_owned(),
                            items: vec![SequencedTranscriptItem {
                                item_seq: 12,
                                item: TranscriptItem::assistant(
                                    "stale-new-12",
                                    "旧",
                                    "刚刚",
                                    false,
                                ),
                            }],
                            total_items: 50,
                            earliest_seq: Some(12),
                            latest_seq: Some(12),
                            has_more: false,
                            has_newer: false,
                            payload_blobs: Vec::new(),
                        }),
                    }),
                ],
                5,
            );
            assert_eq!(ui.model.borrow().search_total_matches, 0);

            // Confirmed InitialStateLoaded lifts Search FIFO fence immediately ("AB") while
            // deferring `thr-p101` Transcript pagination until `ThreadSelected("thr-p101")` lands!
            let mut snap_p101 = empty_initial_snapshot();
            snap_p101
                .threads_page
                .threads
                .push(make_active_thread_store("thr-p101").threads.remove(0));
            let snap_out = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 13,
                    event: CoreEvent::InitialStateLoaded(snap_p101),
                })],
                8,
            );
            assert_eq!(
                snap_out
                    .commands
                    .iter()
                    .filter(
                        |c| matches!(c, UiCommand::SearchThreads { query, .. } if query == "AB")
                    )
                    .count(),
                1,
                "P1-01: same-consumer queued SearchThreads(\"AB\") must survive Lagged + FIFO fence"
            );
            assert_eq!(snap_out.commands.len(), 1);
            assert_eq!(snap_out.recovery_commands.len(), 1);
            driver
                .recovery
                .record_command_accepted(&snap_out.recovery_commands[0].meta());
            for (idx, cmd) in snap_out.commands.into_iter().enumerate() {
                let meta = snap_out.command_read_metas[idx]
                    .clone()
                    .expect("tracked read meta");
                assert!(super::dispatch::dispatch_tracked_read_command(&ui, cmd, meta).is_ok());
            }

            // Active thread reload lands -> promotes both surviving Older(20) and Newer(25)!
            let reload_out = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 14,
                    event: CoreEvent::ThreadSelected {
                        thread: make_active_thread_store("thr-p101").threads.remove(0),
                        tail_page: TranscriptPage {
                            thread_id: "thr-p101".to_owned(),
                            items: vec![
                                SequencedTranscriptItem {
                                    item_seq: 20,
                                    item: TranscriptItem::assistant("mid-20", "中", "刚刚", false),
                                },
                                SequencedTranscriptItem {
                                    item_seq: 25,
                                    item: TranscriptItem::assistant("mid-25", "中", "刚刚", false),
                                },
                            ],
                            total_items: 50,
                            earliest_seq: Some(20),
                            latest_seq: Some(25),
                            has_more: true,
                            has_newer: true,
                            payload_blobs: Vec::new(),
                        },
                        draft: None,
                        usage: None,
                    },
                })],
                9,
            );
            assert_eq!(driver.recovery.stage, RecoveryStage::Idle);
            assert_eq!(
                reload_out
                    .commands
                    .iter()
                    .filter(|c| matches!(
                        c,
                        UiCommand::LoadOlderTranscriptPage { before_seq: 20, .. }
                    ))
                    .count(),
                1,
                "P1-01: same-consumer queued Older page must survive Lagged + active-reload defer"
            );
            assert_eq!(
                reload_out
                    .commands
                    .iter()
                    .filter(|c| matches!(
                        c,
                        UiCommand::LoadNewerTranscriptPage { after_seq: 25, .. }
                    ))
                    .count(),
                1,
                "P1-01: same-consumer queued Newer page must survive Lagged + active-reload defer"
            );
            for (idx, cmd) in reload_out.commands.into_iter().enumerate() {
                let meta = reload_out.command_read_metas[idx]
                    .clone()
                    .expect("tracked read meta");
                assert!(super::dispatch::dispatch_tracked_read_command(&ui, cmd, meta).is_ok());
            }

            let _ = driver.process_frames(
                &ui,
                vec![
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 15,
                        event: CoreEvent::SearchResults(ThreadSearchPage {
                            query: "AB".to_owned(),
                            inbox_only: false,
                            threads: Vec::new(),
                            results: Vec::new(),
                            total_matches: 42,
                            page: 0,
                            page_size: 50,
                            has_more: false,
                        }),
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 16,
                        event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                            thread_id: "thr-p101".to_owned(),
                            items: vec![SequencedTranscriptItem {
                                item_seq: 15,
                                item: TranscriptItem::assistant(
                                    "fresh-old-15",
                                    "新旧",
                                    "刚刚",
                                    false,
                                ),
                            }],
                            total_items: 50,
                            earliest_seq: Some(15),
                            latest_seq: Some(15),
                            has_more: false,
                            has_newer: false,
                            payload_blobs: Vec::new(),
                        }),
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 17,
                        event: CoreEvent::NewerTranscriptPageLoaded(TranscriptPage {
                            thread_id: "thr-p101".to_owned(),
                            items: vec![SequencedTranscriptItem {
                                item_seq: 30,
                                item: TranscriptItem::assistant(
                                    "fresh-new-30",
                                    "新页",
                                    "刚刚",
                                    false,
                                ),
                            }],
                            total_items: 50,
                            earliest_seq: Some(30),
                            latest_seq: Some(30),
                            has_more: false,
                            has_newer: false,
                            payload_blobs: Vec::new(),
                        }),
                    }),
                ],
                10,
            );
            assert_eq!(ui.model.borrow().search_total_matches, 42);
            let model = ui.model.borrow();
            let transcript = &model.threads[0].transcript;
            assert!(transcript.iter().any(|i| i.id() == "fresh-old-15"));
            assert!(transcript.iter().any(|i| i.id() == "fresh-new-30"));
            assert!(!transcript.iter().any(|i| i.id() == "stale-old-45"));
            assert!(!transcript.iter().any(|i| i.id() == "stale-new-12"));
        }

        // 2. P2-01: Without live transport, SearchThreads releases slot + records last_error, and
        //    once transport is attached later, a new search dispatches cleanly!
        {
            let ui = make_test_ui_store(WorkbenchStore::empty_state());
            handle_intent(
                &ui,
                UiIntent::SearchThreads {
                    consumer: SearchConsumer::Sidebar,
                    query: "offline-q".to_owned(),
                    inbox_only: false,
                    page: 0,
                    page_size: 20,
                },
            );
            assert!(ui.search_coordinator.borrow().in_flight.is_none());
            assert!(ui.search_coordinator.borrow().pending_dispatch.is_none());
            assert!(ui.search_coordinator.borrow().last_error.is_some());

            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let s_c = Rc::clone(&sent);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                s_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }));
            handle_intent(
                &ui,
                UiIntent::SearchThreads {
                    consumer: SearchConsumer::Sidebar,
                    query: "online-q".to_owned(),
                    inbox_only: false,
                    page: 0,
                    page_size: 20,
                },
            );
            assert_eq!(sent.borrow().len(), 1);
            assert!(ui.search_coordinator.borrow().in_flight.is_some());
        }

        // 3. P2-02: Rejected/invalid remote create (missing shared_workspace_id) must NEVER
        //    overwrite `latest_selection = Thread{B}` or store `pending_thread_create`!
        {
            let ui = make_test_ui_store(make_active_thread_store("thr-b"));
            let original_sel = LatestSelectionTarget::Thread {
                host_id: None,
                shared_workspace_id: None,
                thread_id: "thr-b".to_owned(),
                target_local_seq: None,
                generation: 7,
            };
            *ui.latest_selection.borrow_mut() = Some(original_sel.clone());
            handle_intent(
                &ui,
                UiIntent::SendDraft(SendDraftPayload {
                    workspace_id: String::new(),
                    thread_id: None,
                    remote_host_id: Some("peer-x".to_owned()),
                    remote_shared_workspace_id: None,
                    content: "缺工作区远端新建".to_owned(),
                    harness: HarnessKind::Codex,
                    model_id: None,
                    thinking_level: None,
                    references: Vec::new(),
                    annotations: Vec::new(),
                    images: Vec::new(),
                    files: Vec::new(),
                    request_next_prompts: false,
                    draft_key: String::new(),
                    draft_version: 1,
                    submit_source: DraftSubmitSource::Direct,
                }),
            );
            assert_eq!(
                *ui.latest_selection.borrow(),
                Some(original_sel),
                "invalid remote create must NOT overwrite latest_selection"
            );
            assert!(ui.pending_thread_create.borrow().is_none());
        }

        // 4. P2-03: 4 consecutive Lagged overflows (all 3 prior snapshots dropped on capacity-1
        //    channel; only gen-4 + bounded confirmation snapshots arrive) -> gen-4 succeeds!
        {
            let bus: EventSubscriptionRegistry<SequencedEvent> = EventSubscriptionRegistry::new();
            let sub = bus.subscribe(1);
            let ui = make_test_ui_store(WorkbenchStore::empty_state());
            let mut driver = PumpDriver::new();

            let mk_snap = |tid: &str| {
                let mut snap = empty_initial_snapshot();
                snap.threads_page
                    .threads
                    .push(make_active_thread_store(tid).threads.remove(0));
                snap
            };

            let mut seq = 0u64;
            for gen_idx in 1..=4u64 {
                if gen_idx == 1 {
                    let lag = driver.process_frames(
                        &ui,
                        vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
                        0,
                    );
                    sub.ack_resync();
                    driver
                        .recovery
                        .record_command_accepted(&lag.post_ack_commands[0].meta());
                } else {
                    seq += 1;
                    let _ = bus.publish(
                        seq,
                        &SequencedEvent {
                            seq,
                            event: CoreEvent::CodexConfigWarning {
                                message: format!("fill-{gen_idx}"),
                            },
                        },
                    );
                    seq += 1;
                    let st = bus.publish(
                        seq,
                        &SequencedEvent {
                            seq,
                            event: CoreEvent::InitialStateLoaded(mk_snap(&format!(
                                "thr-lost-g{}",
                                gen_idx - 1
                            ))),
                        },
                    );
                    assert_eq!(st.newly_lagged, 1);
                    let lag = driver.process_frames(&ui, sub.drain_ready(), gen_idx * 5);
                    assert!(lag.needs_ack_resync);
                    sub.ack_resync();
                    driver
                        .recovery
                        .record_command_accepted(&lag.post_ack_commands[0].meta());
                }
            }

            // Deliver gen-4's sole snapshot + 3 bounded confirmation snapshots -> succeeds!
            for step in 0..4usize {
                seq += 1;
                let tid = if step == 3 {
                    "thr-g4-confirmed".to_owned()
                } else {
                    format!("thr-g4-step-{step}")
                };
                let _ = bus.publish(
                    seq,
                    &SequencedEvent {
                        seq,
                        event: CoreEvent::InitialStateLoaded(mk_snap(&tid)),
                    },
                );
                let out = driver.process_frames(&ui, sub.drain_ready(), 30 + (step as u64) * 5);
                if step < 3 {
                    assert_eq!(
                        out.recovery_commands.len(),
                        1,
                        "step {step} must issue bounded confirmation LoadInitialState"
                    );
                    driver
                        .recovery
                        .record_command_accepted(&out.recovery_commands[0].meta());
                }
            }
            assert_eq!(
                driver.recovery.stage,
                RecoveryStage::Idle,
                "4 consecutive Lagged overflows with all 3 prior snapshots lost must succeed"
            );
            assert!(
                ui.model
                    .borrow()
                    .threads
                    .iter()
                    .any(|t| t.id == "thr-g4-confirmed")
            );
        }

        // 5. P2-04: Repeated blur is idempotent (does not drift min_valid_frame_id), and after
        //    refocus + re-registering pending, frame_id == last_confirmed + 1 is accepted!
        {
            let mut tracker = GhostPresentTracker::new("workbench");
            let k1 = GhostPresentKey {
                owner: "thr-p204".to_owned(),
                draft_rev: 1,
                round: 1,
                candidate_index: 0,
                selection_utf16: 2,
                layout_rev: 1,
            };
            tracker.mark_candidate_pending(k1.clone());
            let gen0 = tracker.invalidation_generation();
            assert!(tracker.confirm_presented(GhostPresentReceipt {
                key: k1.clone(),
                window_id: "workbench".to_owned(),
                frame_id: 10,
                invalidation_generation: gen0,
                presented_at: Instant::now(),
            }));
            assert_eq!(tracker.min_valid_frame_id(), 11);

            tracker.set_window_active(false);
            let gen_after_first_blur = tracker.invalidation_generation();
            let min_after_first_blur = tracker.min_valid_frame_id();
            assert_eq!(min_after_first_blur, 11);

            // Repeated blur calls must NOT drift min_valid_frame_id or invalidation_generation!
            tracker.invalidate_on_window_blur();
            tracker.set_window_active(false);
            assert_eq!(tracker.min_valid_frame_id(), 11);
            assert_eq!(tracker.invalidation_generation(), gen_after_first_blur);

            tracker.set_window_active(true);
            let k2 = GhostPresentKey {
                layout_rev: 2,
                ..k1
            };
            tracker.mark_candidate_pending(k2.clone());
            assert!(
                tracker.confirm_presented(GhostPresentReceipt {
                    key: k2.clone(),
                    window_id: "workbench".to_owned(),
                    frame_id: 11,
                    invalidation_generation: gen_after_first_blur,
                    presented_at: Instant::now(),
                }),
                "frame_id == last_confirmed + 1 must be accepted after refocus + re-register"
            );
            assert!(tracker.is_presented(&k2));
        }

        // 6. P2-05: (a) single-tab [A] archive -> blank new thread across all 6 surfaces;
        //    (b) PairedPeerRemoved converges cleanly; (c) unhydrated off-page successor tab
        //    converges and dispatches EXACTLY 1 SelectThread!
        {
            // (a) Single-tab [A] archive
            let mut prefs = UiPreferences::default();
            prefs.open_session_tab("local:thr-only".to_owned(), None);
            prefs.set_session_tab_active(Some("local:thr-only".to_owned()));
            update_ui_preferences(|p| *p = prefs.clone());

            let ui = UiStore::new(
                make_active_thread_store("thr-only"),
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
            *ui.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
                host_id: None,
                shared_workspace_id: None,
                thread_id: "thr-only".to_owned(),
                target_local_seq: None,
                generation: 1,
            });
            let mut driver = PumpDriver::new();
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::ThreadArchived {
                        root_thread_id: "thr-only".to_owned(),
                        archived_thread_ids: vec!["thr-only".to_owned()],
                        archived_threads: Vec::new(),
                        native_archive_synced_count: 1,
                    },
                })],
                0,
            );
            assert_eq!(ui.session_tabs.borrow().active_tab, None);
            assert_eq!(current_ui_preferences().session_tab_active, None);
            assert_eq!(ui.model.borrow().active_thread_id, None);
            assert!(matches!(
                &*ui.latest_selection.borrow(),
                Some(LatestSelectionTarget::NewThread { host_id: None, .. })
            ));
            let _ =
                driver.process_frames(&ui, vec![SubscriberFrame::Lagged { missed_from_seq: 2 }], 5);
            let snap_out = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 10,
                    event: CoreEvent::InitialStateLoaded(empty_initial_snapshot()),
                })],
                10,
            );
            assert_eq!(driver.recovery.stage, RecoveryStage::Idle);
            assert!(snap_out.recovery_commands.is_empty());
            let restarted = UiStore::new(
                WorkbenchStore::empty_for_persistence(),
                None,
                current_ui_preferences(),
                ThemeMode::Dark,
                WindowChromeMode::Native,
                1440.0,
                900.0,
                false,
                None,
                false,
                false,
            );
            assert_eq!(restarted.session_tabs.borrow().active_tab, None);

            // (b) PairedPeerRemoved converges cleanly away from removed host
            update_ui_preferences(|p| *p = UiPreferences::default());
            let ui_rm = make_test_ui_store(make_active_thread_store("thr-keep"));
            assert!(ui_rm.open_and_activate_session_tab("local:thr-keep".to_owned()));
            let mut drv_rm = PumpDriver::new();
            let _ = drv_rm.process_frames(
                &ui_rm,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: "peer-rm".to_owned(),
                        thread: make_remote_summary("peer-rm", "sw-rm", "r-1"),
                        snapshot: make_remote_snapshot("r-1", "m-1"),
                        pending_interactions: Vec::new(),
                        subscription_id: 55,
                    },
                })],
                0,
            );
            *ui_rm.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
                host_id: Some("peer-rm".to_owned()),
                shared_workspace_id: Some("sw-rm".to_owned()),
                thread_id: "r-1".to_owned(),
                target_local_seq: None,
                generation: 2,
            });
            let _ = drv_rm.process_frames(
                &ui_rm,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::PairedPeerRemoved {
                        host_id: "peer-rm".to_owned(),
                        peers: Vec::new(),
                    },
                })],
                5,
            );
            assert!(ui_rm.model.borrow().active_remote_thread.is_none());
            assert_eq!(
                ui_rm.model.borrow().active_thread_id.as_deref(),
                Some("thr-keep")
            );
            assert_eq!(
                ui_rm.session_tabs.borrow().active_tab.as_deref(),
                Some("local:thr-keep")
            );
            assert!(matches!(
                &*ui_rm.latest_selection.borrow(),
                Some(LatestSelectionTarget::Thread {
                    host_id: None,
                    thread_id,
                    ..
                }) if thread_id == "thr-keep"
            ));

            // (c) Unhydrated off-page local successor tab converges and sends 1 SelectThread!
            let mut prefs_off = UiPreferences::default();
            prefs_off.open_session_tab("local:thr-a".to_owned(), None);
            prefs_off.open_session_tab("local:thr-offpage".to_owned(), None);
            prefs_off.set_session_tab_active(Some("local:thr-a".to_owned()));
            update_ui_preferences(|p| *p = prefs_off.clone());
            let ui_off = UiStore::new(
                make_active_thread_store("thr-a"),
                None,
                prefs_off,
                ThemeMode::Dark,
                WindowChromeMode::Native,
                1440.0,
                900.0,
                false,
                None,
                false,
                false,
            );
            let mut drv_off = PumpDriver::new();
            let off_out = drv_off.process_frames(
                &ui_off,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::ThreadArchived {
                        root_thread_id: "thr-a".to_owned(),
                        archived_thread_ids: vec!["thr-a".to_owned()],
                        archived_threads: Vec::new(),
                        native_archive_synced_count: 1,
                    },
                })],
                0,
            );
            assert_eq!(
                ui_off.session_tabs.borrow().active_tab.as_deref(),
                Some("local:thr-offpage")
            );
            assert_eq!(
                ui_off.model.borrow().active_thread_id.as_deref(),
                Some("thr-offpage")
            );
            assert!(matches!(
                &*ui_off.latest_selection.borrow(),
                Some(LatestSelectionTarget::Thread {
                    host_id: None,
                    thread_id,
                    ..
                }) if thread_id == "thr-offpage"
            ));
            assert_eq!(
                off_out
                    .commands
                    .iter()
                    .filter(|c| matches!(c, UiCommand::SelectThread { thread_id, .. } if thread_id == "thr-offpage"))
                    .count(),
                1
            );
        }

        // 7. P2-06: `shutdown_closing == true` blocks `UiIntent::Custom` before custom handlers!
        {
            let ui = make_test_ui_store(WorkbenchStore::empty_state());
            let hits = Rc::new(Cell::new(0usize));
            let h_c = Rc::clone(&hits);
            ui.intent_handlers.register("p2_06_probe", move |_, _| {
                h_c.set(h_c.get() + 1);
                true
            });
            *ui.shutdown_closing.borrow_mut() = true;
            handle_intent(
                &ui,
                UiIntent::Custom {
                    domain: "composer",
                    action: "edit".to_owned(),
                    payload: None,
                },
            );
            assert_eq!(
                hits.get(),
                0,
                "UiIntent::Custom must be blocked once shutdown_closing is true"
            );
        }

        owner.dispose();
    }

    #[test]
    fn r4_r2_03_expired_verification_taint_guard_no_transport_disconnect_and_unmatched_local() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());

        let mk_remote_payload =
            |host: &str, sw: &str, rkey: &str, text: &str, ver: u64| SendDraftPayload {
                workspace_id: String::new(),
                thread_id: None,
                remote_host_id: Some(host.to_owned()),
                remote_shared_workspace_id: Some(sw.to_owned()),
                content: text.to_owned(),
                harness: HarnessKind::Codex,
                model_id: None,
                thinking_level: None,
                references: Vec::new(),
                annotations: Vec::new(),
                images: Vec::new(),
                files: Vec::new(),
                request_next_prompts: false,
                draft_key: rkey.to_owned(),
                draft_version: ver,
                submit_source: DraftSubmitSource::Direct,
            };

        // Scene A: H/W v1 accepted -> 15s timeout -> ExpiredAwaitingVerification -> edit v2 ->
        // duplicate create Y blocked (actual_creates == 1, v2 intact) -> late X reconciles &
        // updates sidebar summary ONLY without clearing v2 or switching selection!
        {
            let ui = make_test_ui_store(make_active_thread_store("thr-base"));
            let actual_creates = Rc::new(Cell::new(0usize));
            let ac = Rc::clone(&actual_creates);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if matches!(cmd, UiCommand::CreateRemoteThread { .. }) {
                    ac.set(ac.get() + 1);
                }
                Ok(SendDisposition::Queued)
            }));

            handle_intent(
                &ui,
                UiIntent::NewThread {
                    workspace_id: None,
                    harness: Some(HarnessKind::Codex),
                    host_id: Some("peer-r4".to_owned()),
                    shared_workspace_id: Some("sw-r4".to_owned()),
                },
            );
            let rkey = WorkbenchStore::remote_new_thread_draft_key("peer-r4", "sw-r4");
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(0),
                    mutation: DraftMutation::SetText("v1-first".to_owned()),
                },
            );
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload("peer-r4", "sw-r4", &rkey, "v1-first", 1)),
            );
            assert_eq!(actual_creates.get(), 1);
            assert!(
                ui.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.is_accepted())
            );

            let future = Instant::now()
                + crate::store::PENDING_THREAD_CREATE_TIMEOUT
                + Duration::from_secs(1);
            assert!(check_pending_thread_create_timeout(&ui, future));
            assert!(
                ui.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.is_expired_awaiting_verification()),
                "15s timeout MUST transition to ExpiredAwaitingVerification instead of clearing slot"
            );

            // Edit to v2 and attempt to submit Y while ExpiredAwaitingVerification is active.
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(1),
                    mutation: DraftMutation::SetText("v2-precious".to_owned()),
                },
            );
            let sel_before_y = ui.latest_selection.borrow().clone();
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(
                    "peer-r4",
                    "sw-r4",
                    &rkey,
                    "v2-precious",
                    2,
                )),
            );
            assert_eq!(
                actual_creates.get(),
                1,
                "ExpiredAwaitingVerification must block indistinguishable create Y"
            );
            assert_eq!(*ui.latest_selection.borrow(), sel_before_y);
            assert_eq!(
                ui.model.borrow().draft_payload_for(Some(&rkey)).text,
                "v2-precious"
            );
            assert!(
                ui.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.is_expired_awaiting_verification())
            );

            // Late RemoteThreadOpened(X) arrives -> sidebar summary only, v2 intact, no focus steal,
            // and reconciles ExpiredAwaitingVerification cleanly!
            let mut driver = PumpDriver::new();
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: "peer-r4".to_owned(),
                        thread: make_remote_summary("peer-r4", "sw-r4", "rem-late-x"),
                        snapshot: make_remote_snapshot("rem-late-x", "m-x"),
                        pending_interactions: Vec::new(),
                        subscription_id: 201,
                    },
                })],
                0,
            );
            assert!(ui.pending_thread_create.borrow().is_none());
            assert!(ui.model.borrow().active_remote_thread.is_none());
            assert_eq!(*ui.latest_selection.borrow(), sel_before_y);
            assert_eq!(
                ui.model.borrow().draft_payload_for(Some(&rkey)).text,
                "v2-precious",
                "late X during ExpiredAwaitingVerification must NEVER clear v2 draft"
            );
            assert!(
                ui.model
                    .borrow()
                    .remote_host_states
                    .get("peer-r4")
                    .is_some_and(|st| st.threads.iter().any(|t| t.thread_id == "rem-late-x"))
            );
        }

        // Scene B: Post-recovery uncertain -> ExpiredAwaitingVerification -> user explicitly
        // finishes verification -> submits v2 (Y) -> late X arrives first -> disambiguation taint
        // consumes X as sidebar summary ONLY (never claims Y, never wipes v2, never selects X) ->
        // Y returns CoreEvent::Error -> Y cleared & v2 draft + save receipt remain 100% intact!
        {
            let ui = make_test_ui_store(make_active_thread_store("thr-base"));
            let actual_creates = Rc::new(Cell::new(0usize));
            let ac = Rc::clone(&actual_creates);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if matches!(cmd, UiCommand::CreateRemoteThread { .. }) {
                    ac.set(ac.get() + 1);
                }
                Ok(SendDisposition::Queued)
            }));

            handle_intent(
                &ui,
                UiIntent::NewThread {
                    workspace_id: None,
                    harness: Some(HarnessKind::Codex),
                    host_id: Some("peer-b".to_owned()),
                    shared_workspace_id: Some("sw-b".to_owned()),
                },
            );
            let rkey = WorkbenchStore::remote_new_thread_draft_key("peer-b", "sw-b");
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(0),
                    mutation: DraftMutation::SetText("v1-before-lag".to_owned()),
                },
            );
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(
                    "peer-b",
                    "sw-b",
                    &rkey,
                    "v1-before-lag",
                    1,
                )),
            );
            assert_eq!(actual_creates.get(), 1);
            std::thread::sleep(Duration::from_millis(2));

            // Lagged recovery finishes without reply for X -> transitions to ExpiredAwaitingVerification.
            let mut driver = PumpDriver::new();
            let _ =
                driver.process_frames(&ui, vec![SubscriberFrame::Lagged { missed_from_seq: 1 }], 0);
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 10,
                    event: CoreEvent::InitialStateLoaded(initial_snapshot_with_peers(&["peer-b"])),
                })],
                5,
            );
            assert!(
                ui.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.is_expired_awaiting_verification())
            );

            // Edit to v2 and confirm DraftSaved receipt for v2.
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(1),
                    mutation: DraftMutation::SetText("v2-must-survive".to_owned()),
                },
            );
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 11,
                    event: CoreEvent::DraftSaved {
                        draft_key: rkey.clone(),
                        version: 2,
                        saved_len: 15,
                        applied: true,
                    },
                })],
                6,
            );
            assert_eq!(
                ui.confirmed_draft_versions.borrow().get(&rkey),
                Some(&(2, true))
            );

            // User finishes verification via Custom intent -> unlocks slot & arms taint counter!
            handle_intent(
                &ui,
                UiIntent::Custom {
                    domain: "composer",
                    action: "finish_expired_create_verification".to_owned(),
                    payload: None,
                },
            );
            assert!(ui.pending_thread_create.borrow().is_none());
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&("peer-b".to_owned(), "sw-b".to_owned()))
                    .map(|q| q.len()),
                Some(1)
            );

            // Submit v2 (Y).
            let sel_y = ui.latest_selection.borrow().clone();
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(
                    "peer-b",
                    "sw-b",
                    &rkey,
                    "v2-must-survive",
                    2,
                )),
            );
            assert_eq!(actual_creates.get(), 2);
            assert!(
                ui.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.is_accepted() && p.draft_version == 2)
            );

            // Late X arrives FIRST while Y is active (`m == 1`): under R3-1 conservation law,
            // absorb `rem-x-late` into unresolved preexisting & Y.observed WITHOUT popping the
            // unresolved queue yet, and ONLY update sidebar summary!
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 12,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: "peer-b".to_owned(),
                        thread: make_remote_summary("peer-b", "sw-b", "rem-x-late"),
                        snapshot: make_remote_snapshot("rem-x-late", "m-xl"),
                        pending_interactions: Vec::new(),
                        subscription_id: 202,
                    },
                })],
                10,
            );
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&("peer-b".to_owned(), "sw-b".to_owned()))
                    .map(|q| q.len()),
                Some(1),
                "first arrival (m == 1) while Y is active must absorb without popping unresolved queue"
            );
            assert!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&("peer-b".to_owned(), "sw-b".to_owned()))
                    .and_then(|q| q.front())
                    .is_some_and(|e| e.preexisting_remote_thread_ids.contains("rem-x-late"))
            );
            assert!(
                ui.pending_thread_create.borrow().as_ref().is_some_and(|p| {
                    p.is_accepted()
                        && p.draft_version == 2
                        && p.observed_tainted_remote_ids.contains("rem-x-late")
                }),
                "late X must NEVER steal Y's AcceptedAwaitingReply slot"
            );
            assert!(ui.model.borrow().active_remote_thread.is_none());
            assert_eq!(*ui.latest_selection.borrow(), sel_y);
            assert_eq!(
                ui.model.borrow().draft_payload_for(Some(&rkey)).text,
                "v2-must-survive",
                "late X must NEVER clear Y's v2 draft"
            );
            assert!(
                ui.model
                    .borrow()
                    .remote_host_states
                    .get("peer-b")
                    .is_some_and(|st| st.threads.iter().any(|t| t.thread_id == "rem-x-late"))
            );

            // Now Y fails -> clears Y's pending slot, while v2 draft & save receipt stay intact!
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 13,
                    event: CoreEvent::Error {
                        operation: "CreateRemoteThread(peer-b/sw-b)".to_owned(),
                        message: "remote rejected Y".to_owned(),
                    },
                })],
                15,
            );
            assert!(ui.pending_thread_create.borrow().is_none());
            assert_eq!(
                ui.model.borrow().draft_payload_for(Some(&rkey)).text,
                "v2-must-survive"
            );
            assert_eq!(
                ui.confirmed_draft_versions.borrow().get(&rkey),
                Some(&(2, true))
            );
        }

        // Scene E (R-205e R1 P1-1 — all 5 zero-leak & zero-loop consumption/reconciliation paths):
        {
            let ui = make_test_ui_store(make_active_thread_store("thr-p11-base"));
            *ui.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
            let mut driver = PumpDriver::new();
            let mut seq = 0u64;
            let mut next_seq = || {
                seq += 1;
                seq
            };
            let host = "peer-e";
            let sw = "sw-e";
            let rkey = WorkbenchStore::remote_new_thread_draft_key(host, sw);

            // Helper: submit remote create on (host, sw) and expire via 15s timeout.
            let submit_and_expire = |ui: &UiStore, text: &str| {
                handle_intent(
                    ui,
                    UiIntent::NewThread {
                        workspace_id: None,
                        harness: Some(HarnessKind::Codex),
                        host_id: Some(host.to_owned()),
                        shared_workspace_id: Some(sw.to_owned()),
                    },
                );
                let cur_v = ui.model.borrow().draft_version_for(Some(&rkey));
                handle_intent(
                    ui,
                    UiIntent::MutateDraft {
                        target_owner: Some(rkey.clone()),
                        expected_version: Some(cur_v),
                        mutation: DraftMutation::SetText(text.to_owned()),
                    },
                );
                let v_send = ui.model.borrow().draft_version_for(Some(&rkey));
                handle_intent(
                    ui,
                    UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, text, v_send)),
                );
                let future = Instant::now()
                    + crate::store::PENDING_THREAD_CREATE_TIMEOUT
                    + Duration::from_secs(1);
                assert!(check_pending_thread_create_timeout(ui, future));
                assert!(
                    ui.pending_thread_create
                        .borrow()
                        .as_ref()
                        .is_some_and(|p| p.is_expired_awaiting_verification())
                );
            };

            // (1) ExpiredAwaitingVerification directly receives CoreEvent::Error -> clears slot
            //     WITHOUT adding any entry to unresolved_expired_remote_creates!
            submit_and_expire(&ui, "e1-v1");
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::Error {
                        operation: format!("CreateRemoteThread({host}/{sw})"),
                        message: "expired create failed".to_owned(),
                    },
                })],
                1,
            );
            assert!(ui.pending_thread_create.borrow().is_none());
            assert!(ui.unresolved_expired_remote_creates.borrow().is_empty());
            assert_eq!(
                ui.model.borrow().draft_payload_for(Some(&rkey)).text,
                "e1-v1"
            );

            // (2) After manual `finish`, X receives CoreEvent::Error -> pops unresolved entry ->
            //     subsequent Y is claimed normally & clears v2 draft!
            submit_and_expire(&ui, "e2-v1");
            assert!(ui.finish_expired_pending_create_verification());
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(1)
            );
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::Error {
                        operation: format!("CreateRemoteThread({host}/{sw})"),
                        message: "late X failed after finish".to_owned(),
                    },
                })],
                2,
            );
            assert!(ui.unresolved_expired_remote_creates.borrow().is_empty());
            let v2_cur = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(v2_cur),
                    mutation: DraftMutation::SetText("e2-y-ok".to_owned()),
                },
            );
            let v2_send = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, "e2-y-ok", v2_send)),
            );
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-e2-y"),
                        snapshot: make_remote_snapshot("rem-e2-y", "m-e2-y"),
                        pending_interactions: Vec::new(),
                        subscription_id: 301,
                    },
                })],
                3,
            );
            assert!(ui.pending_thread_create.borrow().is_none());
            assert_eq!(
                ui.model
                    .borrow()
                    .active_remote_thread
                    .as_ref()
                    .map(|v| v.summary.thread_id.as_str()),
                Some("rem-e2-y")
            );
            assert!(
                ui.model
                    .borrow()
                    .draft_payload_for(Some(&rkey))
                    .text
                    .is_empty()
            );

            // (3) R2-03 (R5 §2.1): after manual `finish`, RemoteHostThreadsLoaded (list snapshot /
            //     pagination) MUST ONLY surface a non-destructive verification reminder and MUST
            //     NEVER auto-pop `unresolved_expired_remote_creates`; explicit user acknowledgement
            //     via `UiIntent::Custom(acknowledge_unresolved_remote_creates)` then clears the
            //     queue so subsequent Y is claimed normally!
            submit_and_expire(&ui, "e3-v1");
            assert!(ui.finish_expired_pending_create_verification());
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(1)
            );
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteHostThreadsLoaded(
                        workbench_core::peer::RemoteHostThreadsPage {
                            host_id: host.to_owned(),
                            shared_workspace_id: Some(sw.to_owned()),
                            search: String::new(),
                            threads: vec![
                                make_remote_summary(host, sw, "rem-e2-y"),
                                make_remote_summary(host, sw, "rem-e3-x-snap"),
                            ],
                            next_cursor: None,
                            has_more: false,
                            is_append: false,
                            shared_workspaces: None,
                        },
                    ),
                })],
                4,
            );
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(1),
                "R5 §2.1: RemoteHostThreadsLoaded must NEVER auto-pop unresolved_expired_remote_creates"
            );
            assert!(
                ui.transient.borrow().last_submit_rejection.is_some(),
                "list snapshot revealing candidate must surface non-destructive verification reminder"
            );
            // Explicit production Custom intent clears the unresolved queue for (host, sw)!
            handle_intent(
                &ui,
                UiIntent::Custom {
                    domain: "composer",
                    action: "acknowledge_unresolved_remote_creates".to_owned(),
                    payload: Some(format!("{host}/{sw}")),
                },
            );
            assert!(
                ui.unresolved_expired_remote_creates.borrow().is_empty(),
                "explicit Custom acknowledge_unresolved_remote_creates must clear unresolved queue"
            );
            let v3_cur = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(v3_cur),
                    mutation: DraftMutation::SetText("e3-y-ok".to_owned()),
                },
            );
            let v3_send = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, "e3-y-ok", v3_send)),
            );
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-e3-y"),
                        snapshot: make_remote_snapshot("rem-e3-y", "m-e3-y"),
                        pending_interactions: Vec::new(),
                        subscription_id: 302,
                    },
                })],
                5,
            );
            assert!(ui.pending_thread_create.borrow().is_none());
            assert_eq!(
                ui.model
                    .borrow()
                    .active_remote_thread
                    .as_ref()
                    .map(|v| v.summary.thread_id.as_str()),
                Some("rem-e3-y")
            );

            // (3b) R5 §2.1 full dual-case pagination counterexample:
            //      Case 1: ExpiredAwaitingVerification slot still active -> appended page 2 loads
            //              older thread U (absent from page 0 preexisting) -> slot MUST NOT clear!
            //      Case 2: After `finish` pushes to unresolved queue -> appended page 2 & search
            //              filter load older threads U/U2 -> queue MUST NOT pop!
            //      In BOTH cases: submit Y (v2 dirty draft) -> deliver late X -> deliver Y Error:
            //      verify actual sent count, Y slot, v2 text + dirty marker intact, NO false
            //      DraftSaved receipt, latest_selection & active_remote_thread unhijacked, then
            //      explicit Custom acknowledge (reading active remote draft target) unlocks Z!
            for finish_before_paging in [false, true] {
                let ui_pg = make_test_ui_store(make_active_thread_store("thr-r5-pg-base"));
                let pg_creates = Rc::new(Cell::new(0usize));
                let pg_c = Rc::clone(&pg_creates);
                *ui_pg.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                    if matches!(cmd, UiCommand::CreateRemoteThread { .. }) {
                        pg_c.set(pg_c.get() + 1);
                    }
                    Ok(SendDisposition::Queued)
                }));
                let mut drv_pg = PumpDriver::new();
                let mut pg_seq = 0u64;
                let mut next_pg_seq = || {
                    pg_seq += 1;
                    pg_seq
                };
                let h_pg = "peer-r5-pg";
                let sw_pg = "sw-r5-pg";
                let rkey_pg = WorkbenchStore::remote_new_thread_draft_key(h_pg, sw_pg);

                // Page 0 loaded with only `rem-page1-old`; older thread `U` is still on page 2.
                let _ = drv_pg.process_frames(
                    &ui_pg,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: next_pg_seq(),
                        event: CoreEvent::RemoteHostThreadsLoaded(
                            workbench_core::peer::RemoteHostThreadsPage {
                                host_id: h_pg.to_owned(),
                                shared_workspace_id: Some(sw_pg.to_owned()),
                                search: String::new(),
                                threads: vec![make_remote_summary(h_pg, sw_pg, "rem-page1-old")],
                                next_cursor: Some("cursor-p2".to_owned()),
                                has_more: true,
                                is_append: false,
                                shared_workspaces: None,
                            },
                        ),
                    })],
                    1,
                );

                // Submit X (v1) -> accepted -> Lagged recovery completes without X -> ExpiredAwaitingVerification.
                handle_intent(
                    &ui_pg,
                    UiIntent::NewThread {
                        workspace_id: None,
                        harness: Some(HarnessKind::Codex),
                        host_id: Some(h_pg.to_owned()),
                        shared_workspace_id: Some(sw_pg.to_owned()),
                    },
                );
                let v1_cur = ui_pg.model.borrow().draft_version_for(Some(&rkey_pg));
                handle_intent(
                    &ui_pg,
                    UiIntent::MutateDraft {
                        target_owner: Some(rkey_pg.clone()),
                        expected_version: Some(v1_cur),
                        mutation: DraftMutation::SetText("r5-x-v1".to_owned()),
                    },
                );
                let v1_send = ui_pg.model.borrow().draft_version_for(Some(&rkey_pg));
                handle_intent(
                    &ui_pg,
                    UiIntent::SendDraft(mk_remote_payload(
                        h_pg, sw_pg, &rkey_pg, "r5-x-v1", v1_send,
                    )),
                );
                assert_eq!(pg_creates.get(), 1);
                std::thread::sleep(Duration::from_millis(2));
                let _ = drv_pg.process_frames(
                    &ui_pg,
                    vec![SubscriberFrame::Lagged {
                        missed_from_seq: next_pg_seq(),
                    }],
                    2,
                );
                let _ = drv_pg.process_frames(
                    &ui_pg,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: next_pg_seq() + 10,
                        event: CoreEvent::InitialStateLoaded(initial_snapshot_with_peers(&[h_pg])),
                    })],
                    3,
                );
                assert!(
                    ui_pg
                        .pending_thread_create
                        .borrow()
                        .as_ref()
                        .is_some_and(|p| p.is_expired_awaiting_verification())
                );

                if finish_before_paging {
                    assert!(ui_pg.finish_expired_pending_create_verification());
                    assert!(ui_pg.pending_thread_create.borrow().is_none());
                    assert_eq!(
                        ui_pg
                            .unresolved_expired_remote_creates
                            .borrow()
                            .get(&(h_pg.to_owned(), sw_pg.to_owned()))
                            .map(|q| q.len()),
                        Some(1)
                    );
                }

                // Page 2 appended containing older thread `U` (not in page 0 preexisting)!
                let _ = drv_pg.process_frames(
                    &ui_pg,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: next_pg_seq() + 20,
                        event: CoreEvent::RemoteHostThreadsLoaded(
                            workbench_core::peer::RemoteHostThreadsPage {
                                host_id: h_pg.to_owned(),
                                shared_workspace_id: Some(sw_pg.to_owned()),
                                search: String::new(),
                                threads: vec![make_remote_summary(h_pg, sw_pg, "rem-page2-old-u")],
                                next_cursor: None,
                                has_more: false,
                                is_append: true,
                                shared_workspaces: None,
                            },
                        ),
                    })],
                    4,
                );
                // Also test a search-filter reload returning another old thread `U2`!
                let _ = drv_pg.process_frames(
                    &ui_pg,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: next_pg_seq() + 30,
                        event: CoreEvent::RemoteHostThreadsLoaded(
                            workbench_core::peer::RemoteHostThreadsPage {
                                host_id: h_pg.to_owned(),
                                shared_workspace_id: Some(sw_pg.to_owned()),
                                search: "legacy".to_owned(),
                                threads: vec![make_remote_summary(
                                    h_pg,
                                    sw_pg,
                                    "rem-search-old-u2",
                                )],
                                next_cursor: None,
                                has_more: false,
                                is_append: false,
                                shared_workspaces: None,
                            },
                        ),
                    })],
                    5,
                );

                if !finish_before_paging {
                    assert!(
                        ui_pg
                            .pending_thread_create
                            .borrow()
                            .as_ref()
                            .is_some_and(|p| p.is_expired_awaiting_verification()),
                        "R5 §2.1 Case 1: paging older thread U must NEVER clear ExpiredAwaitingVerification"
                    );
                    assert!(!ui_pg.is_reconciled_expired_remote_id(h_pg, sw_pg, "rem-page2-old-u"));
                    assert!(ui_pg.finish_expired_pending_create_verification());
                } else {
                    assert_eq!(
                        ui_pg
                            .unresolved_expired_remote_creates
                            .borrow()
                            .get(&(h_pg.to_owned(), sw_pg.to_owned()))
                            .map(|q| q.len()),
                        Some(1),
                        "R5 §2.1 Case 2: paging older thread U must NEVER pop unresolved_expired_remote_creates"
                    );
                    assert!(!ui_pg.is_reconciled_expired_remote_id(h_pg, sw_pg, "rem-page2-old-u"));
                }

                // Edit draft to v2 (dirty, no DraftSaved receipt yet) and submit Y!
                let v2_cur = ui_pg.model.borrow().draft_version_for(Some(&rkey_pg));
                handle_intent(
                    &ui_pg,
                    UiIntent::MutateDraft {
                        target_owner: Some(rkey_pg.clone()),
                        expected_version: Some(v2_cur),
                        mutation: DraftMutation::SetText("r5-y-v2-must-survive".to_owned()),
                    },
                );
                let v2_send = ui_pg.model.borrow().draft_version_for(Some(&rkey_pg));
                ui_pg.mark_draft_dirty(rkey_pg.clone(), v2_send);
                ui_pg.confirmed_draft_versions.borrow_mut().remove(&rkey_pg);
                let sel_y_pg = ui_pg.latest_selection.borrow().clone();

                handle_intent(
                    &ui_pg,
                    UiIntent::SendDraft(mk_remote_payload(
                        h_pg,
                        sw_pg,
                        &rkey_pg,
                        "r5-y-v2-must-survive",
                        v2_send,
                    )),
                );
                assert_eq!(pg_creates.get(), 2);
                assert!(
                    ui_pg
                        .pending_thread_create
                        .borrow()
                        .as_ref()
                        .is_some_and(|p| p.is_accepted() && p.tainted_at_creation),
                    "Y MUST remain tainted_at_creation == true after paging U"
                );

                // Late X arrives FIRST -> MUST NOT claim Y, clear v2, write DraftSaved, clear dirty,
                // or hijack latest_selection / active_remote_thread!
                let _ = drv_pg.process_frames(
                    &ui_pg,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: next_pg_seq() + 40,
                        event: CoreEvent::RemoteThreadOpened {
                            host_id: h_pg.to_owned(),
                            thread: make_remote_summary(h_pg, sw_pg, "rem-r5-late-x"),
                            snapshot: make_remote_snapshot("rem-r5-late-x", "m-late-x"),
                            pending_interactions: Vec::new(),
                            subscription_id: 501,
                        },
                    })],
                    6,
                );
                assert_eq!(pg_creates.get(), 2);
                assert!(
                    ui_pg
                        .pending_thread_create
                        .borrow()
                        .as_ref()
                        .is_some_and(|p| {
                            p.is_accepted()
                                && p.tainted_at_creation
                                && p.draft_version == v2_send
                                && p.observed_tainted_remote_ids.contains("rem-r5-late-x")
                        })
                );
                assert_eq!(
                    ui_pg.model.borrow().draft_payload_for(Some(&rkey_pg)).text,
                    "r5-y-v2-must-survive"
                );
                assert_eq!(
                    ui_pg.dirty_draft_owners.borrow().get(&rkey_pg).copied(),
                    Some(v2_send),
                    "dirty marker for v2 must remain intact"
                );
                assert!(
                    ui_pg
                        .confirmed_draft_versions
                        .borrow()
                        .get(&rkey_pg)
                        .is_none(),
                    "late X must NEVER record false DraftSaved for Y"
                );
                assert_eq!(*ui_pg.latest_selection.borrow(), sel_y_pg);
                assert!(ui_pg.model.borrow().active_remote_thread.is_none());

                // Now Y fails -> clears Y slot while v2 draft, dirty marker, & selection stay intact!
                let _ = drv_pg.process_frames(
                    &ui_pg,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: next_pg_seq() + 50,
                        event: CoreEvent::Error {
                            operation: format!("CreateRemoteThread({h_pg}/{sw_pg})"),
                            message: "Y rejected by remote host".to_owned(),
                        },
                    })],
                    7,
                );
                assert_eq!(pg_creates.get(), 2);
                assert!(ui_pg.pending_thread_create.borrow().is_none());
                assert_eq!(
                    ui_pg.model.borrow().draft_payload_for(Some(&rkey_pg)).text,
                    "r5-y-v2-must-survive"
                );
                assert_eq!(
                    ui_pg.dirty_draft_owners.borrow().get(&rkey_pg).copied(),
                    Some(v2_send)
                );
                assert!(
                    ui_pg
                        .confirmed_draft_versions
                        .borrow()
                        .get(&rkey_pg)
                        .is_none()
                );
                assert_eq!(*ui_pg.latest_selection.borrow(), sel_y_pg);
                assert!(ui_pg.model.borrow().active_remote_thread.is_none());

                // Malformed non-empty payload MUST be rejected without silently falling back to
                // clearing the active remote draft target (`R-205f P2-5`)!
                handle_intent(
                    &ui_pg,
                    UiIntent::Custom {
                        domain: "composer",
                        action: "acknowledge_unresolved_remote_creates".to_owned(),
                        payload: Some("malformed-payload-no-sep".to_owned()),
                    },
                );
                assert_eq!(
                    ui_pg
                        .unresolved_expired_remote_creates
                        .borrow()
                        .get(&(h_pg.to_owned(), sw_pg.to_owned()))
                        .map(|q| q.len()),
                    Some(1),
                    "P2-5: unparseable non-empty payload must NOT silently clear current remote target"
                );

                // Explicit Custom intent WITHOUT payload resolves current remote draft target!
                handle_intent(
                    &ui_pg,
                    UiIntent::Custom {
                        domain: "composer",
                        action: "acknowledge_unresolved_remote_creates".to_owned(),
                        payload: None,
                    },
                );
                assert!(ui_pg.unresolved_expired_remote_creates.borrow().is_empty());

                // P2-5 / R-205f R2 P2: when queue is already empty (`cleared == 0`) but a typed
                // non-destructive verification reminder remains for `(h_pg, sw_pg)`, acknowledging
                // clears it cleanly without substring matching (and leaves unrelated errors intact)!
                {
                    let mut tr = ui_pg.transient.borrow_mut();
                    tr.last_submit_rejection = Some(
                        "远端列表已加载到候选会话，已保留待核验保护；请核对侧栏后手动确认退出核验"
                            .to_owned(),
                    );
                    tr.remote_create_verification_notice =
                        Some((h_pg.to_owned(), sw_pg.to_owned()));
                }
                assert_eq!(
                    acknowledge_unresolved_remote_creates(&ui_pg, h_pg, sw_pg),
                    0
                );
                assert!(
                    ui_pg.transient.borrow().last_submit_rejection.is_none()
                        && ui_pg
                            .transient
                            .borrow()
                            .remote_create_verification_notice
                            .is_none(),
                    "P2-5: acknowledge with cleared==0 must clear typed verification reminder"
                );

                // Subsequent Z claims cleanly on first RemoteThreadOpened!
                let vz_cur = ui_pg.model.borrow().draft_version_for(Some(&rkey_pg));
                handle_intent(
                    &ui_pg,
                    UiIntent::MutateDraft {
                        target_owner: Some(rkey_pg.clone()),
                        expected_version: Some(vz_cur),
                        mutation: DraftMutation::SetText("r5-z-clean".to_owned()),
                    },
                );
                let vz_send = ui_pg.model.borrow().draft_version_for(Some(&rkey_pg));
                handle_intent(
                    &ui_pg,
                    UiIntent::SendDraft(mk_remote_payload(
                        h_pg,
                        sw_pg,
                        &rkey_pg,
                        "r5-z-clean",
                        vz_send,
                    )),
                );
                assert_eq!(pg_creates.get(), 3);
                assert!(
                    ui_pg
                        .pending_thread_create
                        .borrow()
                        .as_ref()
                        .is_some_and(|p| p.is_accepted() && !p.tainted_at_creation)
                );
                let _ = drv_pg.process_frames(
                    &ui_pg,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: next_pg_seq() + 60,
                        event: CoreEvent::RemoteThreadOpened {
                            host_id: h_pg.to_owned(),
                            thread: make_remote_summary(h_pg, sw_pg, "rem-r5-z-ok"),
                            snapshot: make_remote_snapshot("rem-r5-z-ok", "m-z-ok"),
                            pending_interactions: Vec::new(),
                            subscription_id: 502,
                        },
                    })],
                    8,
                );
                assert!(ui_pg.pending_thread_create.borrow().is_none());
                assert_eq!(
                    ui_pg
                        .model
                        .borrow()
                        .active_remote_thread
                        .as_ref()
                        .map(|v| v.summary.thread_id.as_str()),
                    Some("rem-r5-z-ok")
                );
            }

            // (4a) After manual `finish`, X absorbed into Y.preexisting -> Y has
            //      `tainted_at_creation == true`; X's RemoteThreadOpened pops unresolved entry
            //      without touching Y, Y's reply is conservatively suppressed by the
            //      `tainted_at_creation` iron law (preserving draft) and reconciled cleanly on
            //      timeout -> subsequent Z (`tainted_at_creation == false`) claims on first reply!
            submit_and_expire(&ui, "e4a-v1");
            assert!(ui.finish_expired_pending_create_verification());
            ui.model
                .borrow_mut()
                .remote_host_states
                .entry(host.to_owned())
                .or_default()
                .threads
                .push(make_remote_summary(host, sw, "rem-e4a-x"));
            let v4a_cur = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(v4a_cur),
                    mutation: DraftMutation::SetText("e4a-y".to_owned()),
                },
            );
            let v4a_send = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, "e4a-y", v4a_send)),
            );
            assert!(
                ui.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.is_accepted() && p.tainted_at_creation)
            );
            // X arrives (in Y.preexisting) -> pops unresolved without stealing Y!
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-e4a-x"),
                        snapshot: make_remote_snapshot("rem-e4a-x", "m-e4a-x"),
                        pending_interactions: Vec::new(),
                        subscription_id: 303,
                    },
                })],
                6,
            );
            assert!(ui.unresolved_expired_remote_creates.borrow().is_empty());
            assert!(ui.is_reconciled_expired_remote_id(host, sw, "rem-e4a-x"));
            assert!(
                ui.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.is_accepted() && p.tainted_at_creation)
            );
            // Y arrives while tainted_at_creation == true -> summary only, v2 intact, observed recorded!
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-e4a-y"),
                        snapshot: make_remote_snapshot("rem-e4a-y", "m-e4a-y"),
                        pending_interactions: Vec::new(),
                        subscription_id: 304,
                    },
                })],
                7,
            );
            assert!(ui.pending_thread_create.borrow().as_ref().is_some_and(|p| {
                p.is_accepted() && p.observed_tainted_remote_ids.contains("rem-e4a-y")
            }));
            assert_eq!(
                ui.model.borrow().draft_payload_for(Some(&rkey)).text,
                "e4a-y"
            );
            let future_4a = Instant::now()
                + crate::store::PENDING_THREAD_CREATE_TIMEOUT
                + Duration::from_secs(1);
            assert!(check_pending_thread_create_timeout(&ui, future_4a));
            assert!(ui.pending_thread_create.borrow().is_none());
            assert!(ui.unresolved_expired_remote_creates.borrow().is_empty());
            // Next create Z (`tainted_at_creation == false`) claims immediately on first reply!
            let v4az_cur = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(v4az_cur),
                    mutation: DraftMutation::SetText("e4a-z".to_owned()),
                },
            );
            let v4az_send = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, "e4a-z", v4az_send)),
            );
            assert!(
                ui.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.is_accepted() && !p.tainted_at_creation)
            );
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-e4a-z"),
                        snapshot: make_remote_snapshot("rem-e4a-z", "m-e4a-z"),
                        pending_interactions: Vec::new(),
                        subscription_id: 3040,
                    },
                })],
                7,
            );
            assert!(ui.pending_thread_create.borrow().is_none());
            assert_eq!(
                ui.model
                    .borrow()
                    .active_remote_thread
                    .as_ref()
                    .map(|v| v.summary.thread_id.as_str()),
                Some("rem-e4a-z")
            );

            // (4b) R3-1: after manual `finish`, user explicitly opens an existing/selected thread
            //      (`explicitly_selected_remote == true`) -> MUST open normally WITHOUT popping
            //      the unresolved queue; explicit `acknowledge_unresolved_remote_creates` then
            //      clears the queue so subsequent Y is claimed normally!
            submit_and_expire(&ui, "e4b-v1");
            assert!(ui.finish_expired_pending_create_verification());
            handle_intent(
                &ui,
                UiIntent::SelectThread {
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                    thread_id: "rem-e4b-x".to_owned(),
                    target_seq: None,
                },
            );
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-e4b-x"),
                        snapshot: make_remote_snapshot("rem-e4b-x", "m-e4b-x"),
                        pending_interactions: Vec::new(),
                        subscription_id: 305,
                    },
                })],
                8,
            );
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(1),
                "explicitly_selected_remote must NEVER pop unresolved_expired_remote_creates"
            );
            assert_eq!(
                ui.model
                    .borrow()
                    .active_remote_thread
                    .as_ref()
                    .map(|v| v.summary.thread_id.as_str()),
                Some("rem-e4b-x"),
                "explicitly selected thread must still open normally"
            );
            assert_eq!(acknowledge_unresolved_remote_creates(&ui, host, sw), 1);
            assert!(ui.unresolved_expired_remote_creates.borrow().is_empty());
            handle_intent(
                &ui,
                UiIntent::NewThread {
                    workspace_id: None,
                    harness: Some(HarnessKind::Codex),
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                },
            );
            let v4b_cur = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(v4b_cur),
                    mutation: DraftMutation::SetText("e4b-y".to_owned()),
                },
            );
            let v4b_send = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, "e4b-y", v4b_send)),
            );
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-e4b-y"),
                        snapshot: make_remote_snapshot("rem-e4b-y", "m-e4b-y"),
                        pending_interactions: Vec::new(),
                        subscription_id: 306,
                    },
                })],
                9,
            );
            assert!(ui.pending_thread_create.borrow().is_none());
            assert_eq!(
                ui.model
                    .borrow()
                    .active_remote_thread
                    .as_ref()
                    .map(|v| v.summary.thread_id.as_str()),
                Some("rem-e4b-y")
            );

            // (5) Zero self-sustaining growth + explicit acknowledgement exit (R3-1): after manual
            //     `finish`, X permanently vanishes, Y's reply arrives first (`m == 1`) -> suppressed
            //     and absorbed (unresolved stays 1, v2 intact) -> 15s timeout clears Y via
            //     `ReconciledViaObservedTainted` WITHOUT appending to unresolved (queue stays 1,
            //     zero self-sustaining growth, honest warning notice, v2 intact) -> explicit
            //     `acknowledge_unresolved_remote_creates` clears queue to 0 -> next create Z claims
            //     cleanly on its very first RemoteThreadOpened!
            submit_and_expire(&ui, "e5-x-vanish");
            assert!(ui.finish_expired_pending_create_verification());
            let v5_cur = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(v5_cur),
                    mutation: DraftMutation::SetText("e5-y-v2-intact".to_owned()),
                },
            );
            let v5_send = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(
                    host,
                    sw,
                    &rkey,
                    "e5-y-v2-intact",
                    v5_send,
                )),
            );
            // X silently vanished; Y's reply arrives first (`m == 1`) -> absorbed, queue stays 1!
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-e5-y"),
                        snapshot: make_remote_snapshot("rem-e5-y", "m-e5-y"),
                        pending_interactions: Vec::new(),
                        subscription_id: 307,
                    },
                })],
                10,
            );
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(1),
                "m == 1 arrival must keep unresolved queue at 1 (conservation law)"
            );
            assert!(ui.pending_thread_create.borrow().as_ref().is_some_and(|p| {
                p.is_accepted() && p.observed_tainted_remote_ids.contains("rem-e5-y")
            }));
            assert_eq!(
                ui.model.borrow().draft_payload_for(Some(&rkey)).text,
                "e5-y-v2-intact"
            );
            // 15s timeout sees observed_tainted_remote_ids non-empty -> clears Y without growing
            // unresolved queue (stays 1, honest warning notice, v2 intact)!
            let future_y = Instant::now()
                + crate::store::PENDING_THREAD_CREATE_TIMEOUT
                + Duration::from_secs(1);
            assert!(check_pending_thread_create_timeout(&ui, future_y));
            assert!(
                ui.pending_thread_create.borrow().is_none(),
                "Y with observed_tainted_remote_ids must clear slot cleanly on timeout (no loop!)"
            );
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(1),
                "ReconciledViaObservedTainted must NOT append to unresolved queue (zero growth)"
            );
            assert!(
                ui.transient
                    .borrow()
                    .last_submit_rejection
                    .as_deref()
                    .is_some_and(|m| m.contains("未确认的旧创建结果")),
                "R3 P2-6: timeout notice must honestly warn about unconfirmed old creation"
            );
            assert_eq!(
                ui.model.borrow().draft_payload_for(Some(&rkey)).text,
                "e5-y-v2-intact"
            );
            // User verifies sidebar has no orphaned X and acknowledges -> queue clears to 0!
            assert_eq!(acknowledge_unresolved_remote_creates(&ui, host, sw), 1);
            assert!(ui.unresolved_expired_remote_creates.borrow().is_empty());

            // Next create Z is claimed immediately on its very first RemoteThreadOpened!
            let v5z_cur = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(v5z_cur),
                    mutation: DraftMutation::SetText("e5-z-clean".to_owned()),
                },
            );
            let v5z_send = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, "e5-z-clean", v5z_send)),
            );
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-e5-z"),
                        snapshot: make_remote_snapshot("rem-e5-z", "m-e5-z"),
                        pending_interactions: Vec::new(),
                        subscription_id: 308,
                    },
                })],
                11,
            );
            assert!(ui.pending_thread_create.borrow().is_none());
            assert_eq!(
                ui.model
                    .borrow()
                    .active_remote_thread
                    .as_ref()
                    .map(|v| v.summary.thread_id.as_str()),
                Some("rem-e5-z")
            );
            assert!(
                ui.model
                    .borrow()
                    .draft_payload_for(Some(&rkey))
                    .text
                    .is_empty()
            );

            // (6) R-205e R2 P1-1 counterexample #1: Y-first -> late X MUST NEVER claim Y, wipe v2,
            //     record DraftSaved, or switch selection/active view to X!
            submit_and_expire(&ui, "f1-x-v1");
            assert!(ui.finish_expired_pending_create_verification());
            let vf1_cur = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(vf1_cur),
                    mutation: DraftMutation::SetText("f1-y-v2-protected".to_owned()),
                },
            );
            let vf1_send = ui.model.borrow().draft_version_for(Some(&rkey));
            ui.confirmed_draft_versions.borrow_mut().remove(&rkey);
            let sel_f1 = ui.latest_selection.borrow().clone();
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(
                    host,
                    sw,
                    &rkey,
                    "f1-y-v2-protected",
                    vf1_send,
                )),
            );
            assert!(
                ui.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.is_accepted() && p.tainted_at_creation),
                "Y submitted while unresolved queue is non-empty MUST set tainted_at_creation = true"
            );
            // Y arrives FIRST (`m == 1`) -> absorbed without popping X (queue stays 1), writes
            // summary only, v2 intact.
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-f1-y"),
                        snapshot: make_remote_snapshot("rem-f1-y", "m-f1-y"),
                        pending_interactions: Vec::new(),
                        subscription_id: 309,
                    },
                })],
                12,
            );
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(1),
                "Y arriving first (m == 1) must NOT prematurely pop X from unresolved queue"
            );
            assert!(ui.is_reconciled_expired_remote_id(host, sw, "rem-f1-y"));
            assert_eq!(
                ui.model.borrow().draft_payload_for(Some(&rkey)).text,
                "f1-y-v2-protected"
            );
            assert!(ui.confirmed_draft_versions.borrow().get(&rkey).is_none());
            // Late X arrives SECOND (`m == 2`) -> exact conservation automatically pops 1 entry
            // (queue becomes 0!) while STILL forbidding claim, draft clear, DraftSaved, or view
            // switch!
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-f1-x-late"),
                        snapshot: make_remote_snapshot("rem-f1-x-late", "m-f1-x"),
                        pending_interactions: Vec::new(),
                        subscription_id: 310,
                    },
                })],
                13,
            );
            assert!(
                ui.unresolved_expired_remote_creates.borrow().is_empty(),
                "second distinct arrival (m == 2) must pop 1 unresolved entry so queue reaches 0"
            );
            assert!(ui.pending_thread_create.borrow().as_ref().is_some_and(|p| {
                p.is_accepted()
                    && p.tainted_at_creation
                    && p.observed_tainted_remote_ids.contains("rem-f1-y")
                    && p.observed_tainted_remote_ids.contains("rem-f1-x-late")
            }));
            assert_eq!(
                ui.model.borrow().draft_payload_for(Some(&rkey)).text,
                "f1-y-v2-protected",
                "late X arriving after Y-first must NEVER clear Y's v2 draft"
            );
            assert!(
                ui.confirmed_draft_versions.borrow().get(&rkey).is_none(),
                "late X must NEVER record DraftSaved for Y"
            );
            assert_eq!(*ui.latest_selection.borrow(), sel_f1);
            assert!(ui.model.borrow().active_remote_thread.is_none());
            // 15s timeout cleanly reconciles Y -> unresolved == 0, v2 intact -> Z claims immediately!
            let future_f1 = Instant::now()
                + crate::store::PENDING_THREAD_CREATE_TIMEOUT
                + Duration::from_secs(1);
            assert!(check_pending_thread_create_timeout(&ui, future_f1));
            assert!(ui.pending_thread_create.borrow().is_none());
            assert!(ui.unresolved_expired_remote_creates.borrow().is_empty());
            assert_eq!(
                ui.model.borrow().draft_payload_for(Some(&rkey)).text,
                "f1-y-v2-protected"
            );
            let vf1z_cur = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(vf1z_cur),
                    mutation: DraftMutation::SetText("f1-z-clean".to_owned()),
                },
            );
            let vf1z_send = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, "f1-z-clean", vf1z_send)),
            );
            assert!(
                ui.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.is_accepted() && !p.tainted_at_creation)
            );
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-f1-z"),
                        snapshot: make_remote_snapshot("rem-f1-z", "m-f1-z"),
                        pending_interactions: Vec::new(),
                        subscription_id: 311,
                    },
                })],
                14,
            );
            assert!(ui.pending_thread_create.borrow().is_none());
            assert_eq!(
                ui.model
                    .borrow()
                    .active_remote_thread
                    .as_ref()
                    .map(|v| v.summary.thread_id.as_str()),
                Some("rem-f1-z")
            );

            // (7) R-205e R2 P1-1 counterexample #2: finish X -> submit Y -> RemoteHostThreadsLoaded
            //     includes Y -> snapshot MUST NOT drain X while Y is active on (H, W) -> late X
            //     MUST NOT claim Y or wipe v2!
            submit_and_expire(&ui, "f2-x-v1");
            assert!(ui.finish_expired_pending_create_verification());
            let vf2_cur = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(vf2_cur),
                    mutation: DraftMutation::SetText("f2-y-v2-safe".to_owned()),
                },
            );
            let vf2_send = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, "f2-y-v2-safe", vf2_send)),
            );
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteHostThreadsLoaded(
                        workbench_core::peer::RemoteHostThreadsPage {
                            host_id: host.to_owned(),
                            shared_workspace_id: Some(sw.to_owned()),
                            search: String::new(),
                            threads: vec![make_remote_summary(host, sw, "rem-f2-y-in-snap")],
                            next_cursor: None,
                            has_more: false,
                            is_append: false,
                            shared_workspaces: None,
                        },
                    ),
                })],
                15,
            );
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(1),
                "snapshot must NOT drain unresolved queue while active pending Y exists on (H, W)"
            );
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-f2-x-late"),
                        snapshot: make_remote_snapshot("rem-f2-x-late", "m-f2-x"),
                        pending_interactions: Vec::new(),
                        subscription_id: 312,
                    },
                })],
                16,
            );
            assert!(
                ui.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.is_accepted() && p.tainted_at_creation)
            );
            assert_eq!(
                ui.model.borrow().draft_payload_for(Some(&rkey)).text,
                "f2-y-v2-safe"
            );
            assert!(ui.model.borrow().active_remote_thread.is_none());
            let future_f2 = Instant::now()
                + crate::store::PENDING_THREAD_CREATE_TIMEOUT
                + Duration::from_secs(1);
            assert!(check_pending_thread_create_timeout(&ui, future_f2));
            assert!(ui.pending_thread_create.borrow().is_none());
            // Only 1 `RemoteThreadOpened` arrived (`m == 1`), so unresolved stays 1 until Y's own
            // open (or snapshot when idle) reconciles the remaining entry cleanly!
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(1)
            );
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-f2-y-in-snap"),
                        snapshot: make_remote_snapshot("rem-f2-y-in-snap", "m-f2-y"),
                        pending_interactions: Vec::new(),
                        subscription_id: 3120,
                    },
                })],
                16,
            );
            assert!(ui.unresolved_expired_remote_creates.borrow().is_empty());

            // (8) R-205e R2 P2-1 / P2-2 / P2-3:
            //     - Two queued unresolved `[X1, X2]` + snapshot containing already-consumed `X1`
            //       MUST NOT falsely pop `X2`!
            //     - Cross-host `H2` occupying `pending_thread_create` slot MUST NOT block
            //       `CoreEvent::Error("CreateRemoteThread(H1/W1)")` from popping `H1`'s `X2`!
            //     - Queue cap (16) MUST refuse to silently drop oldest entry on 17th `finish`!
            submit_and_expire(&ui, "f3-x1");
            assert!(ui.finish_expired_pending_create_verification());
            submit_and_expire(&ui, "f3-x2");
            assert!(ui.finish_expired_pending_create_verification());
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(2)
            );
            // X1 arrives -> pops X1, records (host, sw, rem-f3-x1) in reconciled_expired_remote_ids.
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-f3-x1"),
                        snapshot: make_remote_snapshot("rem-f3-x1", "m-f3-x1"),
                        pending_interactions: Vec::new(),
                        subscription_id: 313,
                    },
                })],
                17,
            );
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(1)
            );
            assert!(ui.is_reconciled_expired_remote_id(host, sw, "rem-f3-x1"));
            // Snapshot containing already-consumed `rem-f3-x1` MUST NOT pop `X2`!
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteHostThreadsLoaded(
                        workbench_core::peer::RemoteHostThreadsPage {
                            host_id: host.to_owned(),
                            shared_workspace_id: Some(sw.to_owned()),
                            search: String::new(),
                            threads: vec![make_remote_summary(host, sw, "rem-f3-x1")],
                            next_cursor: None,
                            has_more: false,
                            is_append: false,
                            shared_workspaces: None,
                        },
                    ),
                })],
                18,
            );
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(1),
                "already-consumed X1 in snapshot must NOT pop queued X2"
            );
            // Occupy active slot with another host `(peer-h2, sw-h2)` -> late Error for
            // `(peer-e, sw-e)` MUST still pop `peer-e`'s `X2` without touching `peer-h2`!
            let rkey_h2 = WorkbenchStore::remote_new_thread_draft_key("peer-h2", "sw-h2");
            handle_intent(
                &ui,
                UiIntent::NewThread {
                    workspace_id: None,
                    harness: Some(HarnessKind::Codex),
                    host_id: Some("peer-h2".to_owned()),
                    shared_workspace_id: Some("sw-h2".to_owned()),
                },
            );
            let vh2_cur = ui.model.borrow().draft_version_for(Some(&rkey_h2));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey_h2.clone()),
                    expected_version: Some(vh2_cur),
                    mutation: DraftMutation::SetText("h2-active".to_owned()),
                },
            );
            let vh2_send = ui.model.borrow().draft_version_for(Some(&rkey_h2));
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(
                    "peer-h2",
                    "sw-h2",
                    &rkey_h2,
                    "h2-active",
                    vh2_send,
                )),
            );
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::Error {
                        operation: format!("CreateRemoteThread({host}/{sw})"),
                        message: "late H1 error while H2 active".to_owned(),
                    },
                })],
                19,
            );
            assert!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .is_none(),
                "H1 CreateRemoteThread error must pop H1 unresolved even while H2 holds active slot"
            );
            assert!(
                ui.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.host_id.as_deref() == Some("peer-h2") && p.is_accepted()),
                "H1 error must NOT clear H2's active pending_thread_create slot"
            );
            // Clear H2 slot, then verify cap=16 refuses to silently drop oldest entry.
            *ui.pending_thread_create.borrow_mut() = None;
            {
                let mut unresolved = ui.unresolved_expired_remote_creates.borrow_mut();
                let q = unresolved
                    .entry((host.to_owned(), sw.to_owned()))
                    .or_default();
                for i in 0..crate::store::MAX_UNRESOLVED_EXPIRED_REMOTE_CREATES_PER_WORKSPACE {
                    let mut pre = std::collections::HashSet::new();
                    pre.insert(format!("cap-pre-{i}"));
                    q.push_back(crate::store::UnresolvedExpiredRemoteCreate {
                        preexisting_remote_thread_ids: pre,
                    });
                }
            }
            submit_and_expire(&ui, "f3-cap-overflow");
            assert!(
                !ui.finish_expired_pending_create_verification(),
                "finish_expired_pending_create_verification must refuse to silently drop oldest when at cap 16"
            );
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(crate::store::MAX_UNRESOLVED_EXPIRED_REMOTE_CREATES_PER_WORKSPACE)
            );
            assert!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .and_then(|q| q.front())
                    .is_some_and(|e| e.preexisting_remote_thread_ids.contains("cap-pre-0")),
                "oldest unresolved entry must be preserved when cap 16 blocks finish"
            );
            assert!(
                ui.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.is_expired_awaiting_verification())
            );
        }

        // Scene 9 (R-205e R3-1 iron-law counterexamples 9a & 9b + R3 P2-2 FIFO eviction):
        {
            let ui = make_test_ui_store(make_active_thread_store("thr-r3-base"));
            *ui.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
            let mut driver = PumpDriver::new();
            let mut seq = 0u64;
            let mut next_seq = || {
                seq += 1;
                seq
            };
            let host = "peer-r3";
            let sw = "sw-r3";
            let rkey = WorkbenchStore::remote_new_thread_draft_key(host, sw);

            let submit_and_expire = |ui: &UiStore, text: &str| {
                handle_intent(
                    ui,
                    UiIntent::NewThread {
                        workspace_id: None,
                        harness: Some(HarnessKind::Codex),
                        host_id: Some(host.to_owned()),
                        shared_workspace_id: Some(sw.to_owned()),
                    },
                );
                let cur_v = ui.model.borrow().draft_version_for(Some(&rkey));
                handle_intent(
                    ui,
                    UiIntent::MutateDraft {
                        target_owner: Some(rkey.clone()),
                        expected_version: Some(cur_v),
                        mutation: DraftMutation::SetText(text.to_owned()),
                    },
                );
                let v_send = ui.model.borrow().draft_version_for(Some(&rkey));
                handle_intent(
                    ui,
                    UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, text, v_send)),
                );
                let future = Instant::now()
                    + crate::store::PENDING_THREAD_CREATE_TIMEOUT
                    + Duration::from_secs(1);
                assert!(check_pending_thread_create_timeout(ui, future));
                assert!(
                    ui.pending_thread_create
                        .borrow()
                        .as_ref()
                        .is_some_and(|p| p.is_expired_awaiting_verification())
                );
            };

            // Scene 9a: finish X -> submit Y (tainted) -> Y arrives (m=1, suppressed, queue stays 1)
            // -> 15s timeout clears Y -> submit Z (v3) -> Z.tainted_at_creation == true -> late X
            // arrives -> Z NOT claimed, v3 & confirmed_draft_versions & latest_selection &
            // active_remote_thread intact, X summary only -> Z's own reply arrives (m=2) -> pops X
            // and empties unresolved queue!
            submit_and_expire(&ui, "r3-9a-x-v1");
            assert!(ui.finish_expired_pending_create_verification());
            let v9a_y_cur = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(v9a_y_cur),
                    mutation: DraftMutation::SetText("r3-9a-y-v2".to_owned()),
                },
            );
            let v9a_y_send = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, "r3-9a-y-v2", v9a_y_send)),
            );
            assert!(
                ui.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.is_accepted() && p.tainted_at_creation)
            );
            // Y arrives first (`m == 1`): suppressed, absorbed, queue stays 1!
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-9a-y"),
                        snapshot: make_remote_snapshot("rem-9a-y", "m-9a-y"),
                        pending_interactions: Vec::new(),
                        subscription_id: 401,
                    },
                })],
                1,
            );
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(1)
            );
            // 15s timeout clears Y via ReconciledViaObservedTainted without growing queue (stays 1).
            let future_9a = Instant::now()
                + crate::store::PENDING_THREAD_CREATE_TIMEOUT
                + Duration::from_secs(1);
            assert!(check_pending_thread_create_timeout(&ui, future_9a));
            assert!(ui.pending_thread_create.borrow().is_none());
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(1)
            );
            // Submit Z (v3) -> MUST inherit `tainted_at_creation == true`!
            let v9a_z_cur = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(v9a_z_cur),
                    mutation: DraftMutation::SetText("r3-9a-z-v3-protected".to_owned()),
                },
            );
            let v9a_z_send = ui.model.borrow().draft_version_for(Some(&rkey));
            ui.confirmed_draft_versions.borrow_mut().remove(&rkey);
            let sel_9a_z = ui.latest_selection.borrow().clone();
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(
                    host,
                    sw,
                    &rkey,
                    "r3-9a-z-v3-protected",
                    v9a_z_send,
                )),
            );
            assert!(
                ui.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.is_accepted() && p.tainted_at_creation),
                "Scene 9a: Z submitted after Y's m=1 timeout MUST have tainted_at_creation == true"
            );
            // Late X arrives (`m == 1` for Z) -> MUST NOT claim Z, wipe v3, write DraftSaved, or
            // switch selection/active view; X inserted into sidebar summary only!
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-9a-x-late"),
                        snapshot: make_remote_snapshot("rem-9a-x-late", "m-9a-x"),
                        pending_interactions: Vec::new(),
                        subscription_id: 402,
                    },
                })],
                2,
            );
            assert!(
                ui.pending_thread_create.borrow().as_ref().is_some_and(|p| {
                    p.is_accepted()
                        && p.tainted_at_creation
                        && p.observed_tainted_remote_ids.contains("rem-9a-x-late")
                }),
                "Scene 9a: late X must NEVER claim Z"
            );
            assert_eq!(
                ui.model.borrow().draft_payload_for(Some(&rkey)).text,
                "r3-9a-z-v3-protected",
                "Scene 9a: late X must NEVER wipe Z's v3 draft"
            );
            assert!(
                ui.confirmed_draft_versions.borrow().get(&rkey).is_none(),
                "Scene 9a: late X must NEVER record DraftSaved for Z"
            );
            assert_eq!(*ui.latest_selection.borrow(), sel_9a_z);
            assert!(ui.model.borrow().active_remote_thread.is_none());
            assert!(
                ui.model
                    .borrow()
                    .remote_host_states
                    .get(host)
                    .is_some_and(|st| st.threads.iter().any(|t| t.thread_id == "rem-9a-x-late")),
                "Scene 9a: late X must be inserted into sidebar summary only"
            );
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(1)
            );
            // Z's own reply arrives (`m == 2` for Z) -> pops X and empties unresolved queue!
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-9a-z"),
                        snapshot: make_remote_snapshot("rem-9a-z", "m-9a-z"),
                        pending_interactions: Vec::new(),
                        subscription_id: 403,
                    },
                })],
                3,
            );
            assert!(
                ui.unresolved_expired_remote_creates.borrow().is_empty(),
                "Scene 9a: Z's reply (m == 2) must pop X so unresolved queue returns to 0"
            );
            // Clean up Z slot via timeout before Scene 9b.
            let future_9a_z = Instant::now()
                + crate::store::PENDING_THREAD_CREATE_TIMEOUT
                + Duration::from_secs(1);
            assert!(check_pending_thread_create_timeout(&ui, future_9a_z));
            assert!(ui.pending_thread_create.borrow().is_none());

            // Scene 9b: finish X -> user explicitly clicks another thread on (H, W)
            // (`explicitly_selected_remote`) -> MUST NOT pop X -> submit Z (v3) -> late X arrives
            // -> Z still protected, v3 & selection intact, X summary only!
            submit_and_expire(&ui, "r3-9b-x-v1");
            assert!(ui.finish_expired_pending_create_verification());
            handle_intent(
                &ui,
                UiIntent::SelectThread {
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                    thread_id: "rem-9b-clicked".to_owned(),
                    target_seq: None,
                },
            );
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-9b-clicked"),
                        snapshot: make_remote_snapshot("rem-9b-clicked", "m-9b-clicked"),
                        pending_interactions: Vec::new(),
                        subscription_id: 404,
                    },
                })],
                4,
            );
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(1),
                "Scene 9b: explicitly_selected_remote click must NOT pop unresolved X"
            );
            assert_eq!(
                ui.model
                    .borrow()
                    .active_remote_thread
                    .as_ref()
                    .map(|v| v.summary.thread_id.as_str()),
                Some("rem-9b-clicked")
            );
            // User switches to NewThread on (H, W) and submits Z (v3).
            handle_intent(
                &ui,
                UiIntent::NewThread {
                    workspace_id: None,
                    harness: Some(HarnessKind::Codex),
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                },
            );
            let v9b_z_cur = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(v9b_z_cur),
                    mutation: DraftMutation::SetText("r3-9b-z-v3-protected".to_owned()),
                },
            );
            let v9b_z_send = ui.model.borrow().draft_version_for(Some(&rkey));
            ui.confirmed_draft_versions.borrow_mut().remove(&rkey);
            let sel_9b_z = ui.latest_selection.borrow().clone();
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(
                    host,
                    sw,
                    &rkey,
                    "r3-9b-z-v3-protected",
                    v9b_z_send,
                )),
            );
            assert!(
                ui.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.is_accepted() && p.tainted_at_creation),
                "Scene 9b: Z submitted after explicit click MUST still have tainted_at_creation == true"
            );
            // Late X arrives -> Z stays protected, v3 draft & selection intact, X summary only!
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-9b-x-late"),
                        snapshot: make_remote_snapshot("rem-9b-x-late", "m-9b-x"),
                        pending_interactions: Vec::new(),
                        subscription_id: 405,
                    },
                })],
                5,
            );
            assert!(ui.pending_thread_create.borrow().as_ref().is_some_and(|p| {
                p.is_accepted()
                    && p.tainted_at_creation
                    && p.observed_tainted_remote_ids.contains("rem-9b-x-late")
            }));
            assert_eq!(
                ui.model.borrow().draft_payload_for(Some(&rkey)).text,
                "r3-9b-z-v3-protected"
            );
            assert!(ui.confirmed_draft_versions.borrow().get(&rkey).is_none());
            assert_eq!(*ui.latest_selection.borrow(), sel_9b_z);
            assert!(ui.model.borrow().active_remote_thread.is_none());
            assert!(
                ui.model
                    .borrow()
                    .remote_host_states
                    .get(host)
                    .is_some_and(|st| st.threads.iter().any(|t| t.thread_id == "rem-9b-x-late"))
            );

            // R3 P2-2: deterministic FIFO eviction when `reconciled_expired_remote_ids` exceeds 256.
            let ui_fifo = make_test_ui_store(make_active_thread_store("thr-fifo"));
            let cap = crate::store::MAX_RECONCILED_EXPIRED_REMOTE_IDS;
            for i in 0..(cap + 5) {
                ui_fifo.record_reconciled_expired_remote_id(
                    "h-fifo",
                    "sw-fifo",
                    &format!("id-{i}"),
                );
            }
            assert_eq!(ui_fifo.reconciled_expired_remote_ids.borrow().len(), cap);
            for i in 0..5 {
                assert!(
                    !ui_fifo.is_reconciled_expired_remote_id(
                        "h-fifo",
                        "sw-fifo",
                        &format!("id-{i}")
                    ),
                    "FIFO ring must evict earliest id-{i} once capacity {cap} is exceeded"
                );
            }
            for i in 5..(cap + 5) {
                assert!(
                    ui_fifo.is_reconciled_expired_remote_id(
                        "h-fifo",
                        "sw-fifo",
                        &format!("id-{i}")
                    ),
                    "FIFO ring must retain newer id-{i}"
                );
            }
            // Re-inserting an already-present ID must NOT cause spurious eviction.
            ui_fifo.record_reconciled_expired_remote_id("h-fifo", "sw-fifo", "id-10");
            assert!(ui_fifo.is_reconciled_expired_remote_id("h-fifo", "sw-fifo", "id-5"));
        }

        // Scene C: No live transport AND immediate Disconnected MUST NOT falsely accept and MUST
        // atomically roll back `latest_selection` to the pre-submit selection!
        {
            let ui = make_test_ui_store(make_active_thread_store("thr-keep"));
            let prev_sel = LatestSelectionTarget::Thread {
                host_id: None,
                shared_workspace_id: None,
                thread_id: "thr-keep".to_owned(),
                target_local_seq: None,
                generation: 42,
            };
            *ui.latest_selection.borrow_mut() = Some(prev_sel.clone());

            // C1: no core & no command_sink.
            handle_intent(
                &ui,
                UiIntent::SendDraft(SendDraftPayload {
                    workspace_id: "ws-1".to_owned(),
                    thread_id: None,
                    remote_host_id: None,
                    remote_shared_workspace_id: None,
                    content: "offline local create".to_owned(),
                    harness: HarnessKind::Codex,
                    model_id: None,
                    thinking_level: None,
                    references: Vec::new(),
                    annotations: Vec::new(),
                    images: Vec::new(),
                    files: Vec::new(),
                    request_next_prompts: false,
                    draft_key: String::new(),
                    draft_version: 1,
                    submit_source: DraftSubmitSource::Direct,
                }),
            );
            assert!(
                ui.pending_thread_create.borrow().is_none(),
                "no-transport submit must NEVER falsely accept pending_thread_create"
            );
            assert_eq!(
                *ui.latest_selection.borrow(),
                Some(prev_sel.clone()),
                "no-transport submit must roll back latest_selection"
            );

            // C2: live command_sink immediately returns Disconnected.
            *ui.command_sink.borrow_mut() = Some(Rc::new(|_| Err(CommandSendError::Disconnected)));
            let rkey = WorkbenchStore::remote_new_thread_draft_key("peer-dc", "sw-dc");
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload("peer-dc", "sw-dc", &rkey, "dc create", 1)),
            );
            assert!(
                ui.pending_thread_create.borrow().is_none(),
                "immediate Disconnected must clear pending_thread_create"
            );
            assert_eq!(
                *ui.latest_selection.borrow(),
                Some(prev_sel),
                "immediate Disconnected must roll back latest_selection"
            );
        }

        // Scene D: Local PromptSubmitted { created_new_thread: true } when pending is None,
        // version-mismatched, or ExpiredAwaitingVerification (even while on blank local NewThread)
        // MUST insert background summary only — NEVER activate or clear current local draft!
        {
            let ui = make_test_ui_store(make_active_thread_store("thr-old"));
            *ui.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
            handle_intent(
                &ui,
                UiIntent::NewThread {
                    workspace_id: Some("ws-1".to_owned()),
                    harness: Some(HarnessKind::Codex),
                    host_id: None,
                    shared_workspace_id: None,
                },
            );
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(String::new()),
                    expected_version: Some(0),
                    mutation: DraftMutation::SetText("当前本地新稿v1".to_owned()),
                },
            );
            let sel_new = ui.latest_selection.borrow().clone();
            let mut driver = PumpDriver::new();

            // D1: pending_thread_create == None on blank local NewThread.
            let t_unmatched = make_active_thread_store("thr-unmatched-none")
                .threads
                .remove(0);
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::PromptSubmitted {
                        thread: t_unmatched,
                        user_item: SequencedTranscriptItem {
                            item_seq: 1,
                            item: TranscriptItem::user("u-none", "旧发", "刚刚"),
                        },
                        created_new_thread: true,
                        origin: SubmitOrigin::User {
                            draft_key: String::new(),
                            draft_version: 1,
                        },
                    },
                })],
                0,
            );
            assert_eq!(ui.model.borrow().active_thread_id, None);
            assert_eq!(*ui.latest_selection.borrow(), sel_new);
            assert_eq!(
                ui.model.borrow().draft_payload_for(None).text,
                "当前本地新稿v1"
            );
            assert!(
                ui.model
                    .borrow()
                    .threads
                    .iter()
                    .any(|t| t.id == "thr-unmatched-none")
            );

            // D2: pending accepted for v2, but late PromptSubmitted arrives with v1.
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(String::new()),
                    expected_version: Some(1),
                    mutation: DraftMutation::SetText("当前本地新稿v2".to_owned()),
                },
            );
            handle_intent(
                &ui,
                UiIntent::SendDraft(SendDraftPayload {
                    workspace_id: "ws-1".to_owned(),
                    thread_id: None,
                    remote_host_id: None,
                    remote_shared_workspace_id: None,
                    content: "当前本地新稿v2".to_owned(),
                    harness: HarnessKind::Codex,
                    model_id: None,
                    thinking_level: None,
                    references: Vec::new(),
                    annotations: Vec::new(),
                    images: Vec::new(),
                    files: Vec::new(),
                    request_next_prompts: false,
                    draft_key: String::new(),
                    draft_version: 2,
                    submit_source: DraftSubmitSource::Direct,
                }),
            );
            let t_mismatch = make_active_thread_store("thr-unmatched-v1")
                .threads
                .remove(0);
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::PromptSubmitted {
                        thread: t_mismatch,
                        user_item: SequencedTranscriptItem {
                            item_seq: 1,
                            item: TranscriptItem::user("u-v1", "旧v1", "刚刚"),
                        },
                        created_new_thread: true,
                        origin: SubmitOrigin::User {
                            draft_key: String::new(),
                            draft_version: 1,
                        },
                    },
                })],
                5,
            );
            assert_eq!(ui.model.borrow().active_thread_id, None);
            assert_eq!(
                ui.model.borrow().draft_payload_for(None).text,
                "当前本地新稿v2"
            );
            assert!(
                ui.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.is_accepted() && p.draft_version == 2),
                "version-mismatched local PromptSubmitted must NOT consume v2 pending create"
            );

            // D3: timeout v2 -> ExpiredAwaitingVerification -> edit to v3 -> late v2 arrives ->
            // reconciles ExpiredAwaitingVerification without stealing focus or clearing v3!
            let future = Instant::now()
                + crate::store::PENDING_THREAD_CREATE_TIMEOUT
                + Duration::from_secs(1);
            assert!(check_pending_thread_create_timeout(&ui, future));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(String::new()),
                    expected_version: Some(2),
                    mutation: DraftMutation::SetText("当前本地新稿v3".to_owned()),
                },
            );
            let t_exp_v2 = make_active_thread_store("thr-expired-v2").threads.remove(0);
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 3,
                    event: CoreEvent::PromptSubmitted {
                        thread: t_exp_v2,
                        user_item: SequencedTranscriptItem {
                            item_seq: 1,
                            item: TranscriptItem::user("u-v2", "旧v2", "刚刚"),
                        },
                        created_new_thread: true,
                        origin: SubmitOrigin::User {
                            draft_key: String::new(),
                            draft_version: 2,
                        },
                    },
                })],
                10,
            );
            assert!(ui.pending_thread_create.borrow().is_none());
            assert_eq!(ui.model.borrow().active_thread_id, None);
            assert_eq!(
                ui.model.borrow().draft_payload_for(None).text,
                "当前本地新稿v3"
            );
            assert!(
                ui.model
                    .borrow()
                    .threads
                    .iter()
                    .any(|t| t.id == "thr-expired-v2")
            );
        }

        owner.dispose();
    }

    #[test]
    fn r4_r2_04_lagged_fifo_snapshot_fence_overlapping_pages_same_search_zero_page_size_and_disconnect()
     {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());

        let mk_seq_items = |range: std::ops::RangeInclusive<i64>, prefix: &str| {
            range
                .map(|s| SequencedTranscriptItem {
                    item_seq: s,
                    item: TranscriptItem::assistant(
                        format!("{prefix}-{s}"),
                        format!("{prefix} {s}"),
                        "刚刚",
                        false,
                    ),
                })
                .collect::<Vec<_>>()
        };

        // 1. Overlapping Older (10..=19 < 50), reverse-overlapping Newer (81..=85 > 59), empty
        //    page, identical dual-domain search params, and late pre-Lagged errors are ALL dropped
        //    behind the FIFO snapshot fence; confirmed InitialStateLoaded lifts fence and dispatches
        //    each latest successor ONCE, preserving strict contiguous transcript sequence!
        {
            let mut store = make_active_thread_store("thr-seq");
            store.threads[0].transcript = (50..=59)
                .map(|s| {
                    TranscriptItem::assistant(
                        format!("base-{s}"),
                        format!("base {s}"),
                        "刚刚",
                        false,
                    )
                })
                .collect();
            store.threads[0].earliest_loaded_seq = Some(50);
            store.threads[0].latest_loaded_seq = Some(59);
            store.threads[0].total_transcript_items = 90;
            store.threads[0].transcript_loaded = true;

            let ui = make_test_ui_store(store);
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let s_c = Rc::clone(&sent);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                s_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }));

            handle_intent(
                &ui,
                UiIntent::OpenPalette {
                    initial_query: Some("same-q".to_owned()),
                },
            );
            // Dual-domain IDENTICAL search params: Palette in_flight, Sidebar queued!
            handle_intent(
                &ui,
                UiIntent::SearchThreads {
                    consumer: SearchConsumer::Palette,
                    query: "same-q".to_owned(),
                    inbox_only: false,
                    page: 0,
                    page_size: 20,
                },
            );
            handle_intent(
                &ui,
                UiIntent::SearchThreads {
                    consumer: SearchConsumer::Sidebar,
                    query: "same-q".to_owned(),
                    inbox_only: false,
                    page: 0,
                    page_size: 20,
                },
            );
            // Overlapping Older: Inspector before=20 in_flight, Transcript before=50 queued!
            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::LibraryInspector,
                    thread_id: "thr-seq".to_owned(),
                    before_seq: 20,
                    limit: 10,
                },
            );
            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::Transcript,
                    thread_id: "thr-seq".to_owned(),
                    before_seq: 50,
                    limit: 10,
                },
            );
            // Reverse-overlapping Newer: Inspector after=80 in_flight, Transcript after=59 queued!
            handle_intent(
                &ui,
                UiIntent::LoadNewerTranscript {
                    consumer: PageConsumer::LibraryInspector,
                    thread_id: "thr-seq".to_owned(),
                    after_seq: 80,
                    limit: 10,
                },
            );
            handle_intent(
                &ui,
                UiIntent::LoadNewerTranscript {
                    consumer: PageConsumer::Transcript,
                    thread_id: "thr-seq".to_owned(),
                    after_seq: 59,
                    limit: 10,
                },
            );
            assert_eq!(sent.borrow().len(), 3);
            sent.borrow_mut().clear();

            // Lagged arms FIFO snapshot fence and emits ZERO read commands before snapshot!
            let mut driver = PumpDriver::new();
            let lag_out =
                driver.process_frames(&ui, vec![SubscriberFrame::Lagged { missed_from_seq: 1 }], 0);
            assert!(lag_out.commands.is_empty());
            assert!(
                ui.search_coordinator
                    .borrow()
                    .lagged_fence_until_initial_snapshot
            );
            assert!(
                ui.page_coordinator
                    .borrow()
                    .lagged_fence_until_initial_snapshot
            );

            // All pre-Lagged replies/errors arriving BEFORE InitialStateLoaded are dropped!
            let _ = driver.process_frames(
                &ui,
                vec![
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 10,
                        event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                            thread_id: "thr-seq".to_owned(),
                            items: mk_seq_items(10..=19, "stale-old"),
                            total_items: 90,
                            earliest_seq: Some(10),
                            latest_seq: Some(19),
                            has_more: true,
                            has_newer: true,
                            payload_blobs: Vec::new(),
                        }),
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 11,
                        event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                            thread_id: "thr-seq".to_owned(),
                            items: Vec::new(),
                            total_items: 90,
                            earliest_seq: None,
                            latest_seq: None,
                            has_more: false,
                            has_newer: true,
                            payload_blobs: Vec::new(),
                        }),
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 12,
                        event: CoreEvent::NewerTranscriptPageLoaded(TranscriptPage {
                            thread_id: "thr-seq".to_owned(),
                            items: mk_seq_items(81..=85, "stale-new"),
                            total_items: 90,
                            earliest_seq: Some(81),
                            latest_seq: Some(85),
                            has_more: true,
                            has_newer: false,
                            payload_blobs: Vec::new(),
                        }),
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 13,
                        event: CoreEvent::SearchResults(ThreadSearchPage {
                            query: "same-q".to_owned(),
                            inbox_only: false,
                            threads: Vec::new(),
                            results: Vec::new(),
                            total_matches: 999,
                            page: 0,
                            page_size: 20,
                            has_more: false,
                        }),
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 14,
                        event: CoreEvent::Error {
                            operation: "LoadOlderTranscriptPage".to_owned(),
                            message: "stale older error".to_owned(),
                        },
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 15,
                        event: CoreEvent::Error {
                            operation: "SearchThreads".to_owned(),
                            message: "stale search error".to_owned(),
                        },
                    }),
                ],
                5,
            );
            assert_eq!(ui.model.borrow().search_total_matches, 0);
            assert!(ui.transient.borrow().palette_search_results.is_none());
            assert!(ui.transient.borrow().library_inspector_page.is_none());

            // Confirmed InitialStateLoaded lifts Search FIFO fence immediately (1 command) while
            // deferring `thr-seq` Transcript Older/Newer pagination until `ThreadSelected(thr-seq)`
            // lands and recovery returns to `Idle` (`R2-04`, `R5 §2.2`)!
            let mut snap = empty_initial_snapshot();
            snap.threads_page
                .threads
                .push(make_active_thread_store("thr-seq").threads.remove(0));
            let snap_out = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 16,
                    event: CoreEvent::InitialStateLoaded(snap),
                })],
                10,
            );
            assert!(
                !ui.search_coordinator
                    .borrow()
                    .lagged_fence_until_initial_snapshot
            );
            assert!(
                !ui.page_coordinator
                    .borrow()
                    .lagged_fence_until_initial_snapshot
            );
            assert_eq!(
                ui.page_coordinator
                    .borrow()
                    .deferred_until_active_reload_thread
                    .as_deref(),
                Some("thr-seq")
            );
            assert_eq!(snap_out.recovery_commands.len(), 1);
            assert!(matches!(
                &snap_out.recovery_commands[0].command,
                UiCommand::SelectThread { thread_id, .. } if thread_id == "thr-seq"
            ));
            driver
                .recovery
                .record_command_accepted(&snap_out.recovery_commands[0].meta());
            assert_eq!(snap_out.commands.len(), 1);
            assert_eq!(
                snap_out
                    .commands
                    .iter()
                    .filter(|c| matches!(c, UiCommand::SearchThreads { query, page_size: 20, .. } if query == "same-q"))
                    .count(),
                1
            );
            for (idx, cmd) in snap_out.commands.into_iter().enumerate() {
                let meta = snap_out.command_read_metas[idx]
                    .clone()
                    .expect("tracked read meta");
                assert!(super::dispatch::dispatch_tracked_read_command(&ui, cmd, meta).is_ok());
            }

            // Active tail 50..=59 lands -> recovery reaches `Idle` -> ONLY NOW are `Older(50,10)`
            // and `Newer(59,10)` promoted with refreshed authoritative cursors!
            let base_thread = make_active_thread_store("thr-seq").threads.remove(0);
            let reload_out = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 17,
                    event: CoreEvent::ThreadSelected {
                        thread: base_thread,
                        tail_page: TranscriptPage {
                            thread_id: "thr-seq".to_owned(),
                            items: mk_seq_items(50..=59, "base"),
                            total_items: 90,
                            earliest_seq: Some(50),
                            latest_seq: Some(59),
                            has_more: true,
                            has_newer: true,
                            payload_blobs: Vec::new(),
                        },
                        draft: None,
                        usage: None,
                    },
                })],
                12,
            );
            assert_eq!(driver.recovery.stage, RecoveryStage::Idle);
            assert!(
                ui.page_coordinator
                    .borrow()
                    .deferred_until_active_reload_thread
                    .is_none()
            );
            assert_eq!(reload_out.commands.len(), 2);
            assert_eq!(
                reload_out
                    .commands
                    .iter()
                    .filter(|c| matches!(
                        c,
                        UiCommand::LoadOlderTranscriptPage { before_seq: 50, .. }
                    ))
                    .count(),
                1
            );
            assert_eq!(
                reload_out
                    .commands
                    .iter()
                    .filter(|c| matches!(
                        c,
                        UiCommand::LoadNewerTranscriptPage { after_seq: 59, .. }
                    ))
                    .count(),
                1
            );
            for (idx, cmd) in reload_out.commands.into_iter().enumerate() {
                let meta = reload_out.command_read_metas[idx]
                    .clone()
                    .expect("tracked read meta");
                assert!(super::dispatch::dispatch_tracked_read_command(&ui, cmd, meta).is_ok());
            }

            // Now deliver fresh Older 40..=49, Newer 60..=69, and Search!
            let _ = driver.process_frames(
                &ui,
                vec![
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 18,
                        event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                            thread_id: "thr-seq".to_owned(),
                            items: mk_seq_items(40..=49, "fresh-old"),
                            total_items: 90,
                            earliest_seq: Some(40),
                            latest_seq: Some(49),
                            has_more: true,
                            has_newer: true,
                            payload_blobs: Vec::new(),
                        }),
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 19,
                        event: CoreEvent::NewerTranscriptPageLoaded(TranscriptPage {
                            thread_id: "thr-seq".to_owned(),
                            items: mk_seq_items(60..=69, "fresh-new"),
                            total_items: 90,
                            earliest_seq: Some(60),
                            latest_seq: Some(69),
                            has_more: true,
                            has_newer: true,
                            payload_blobs: Vec::new(),
                        }),
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 20,
                        event: CoreEvent::SearchResults(ThreadSearchPage {
                            query: "same-q".to_owned(),
                            inbox_only: false,
                            threads: Vec::new(),
                            results: Vec::new(),
                            total_matches: 7,
                            page: 0,
                            page_size: 20,
                            has_more: false,
                        }),
                    }),
                ],
                15,
            );

            let model = ui.model.borrow();
            assert_eq!(model.search_total_matches, 7);
            assert!(ui.transient.borrow().palette_search_results.is_none());
            assert!(ui.transient.borrow().library_inspector_page.is_none());
            let thr = model
                .threads
                .iter()
                .find(|t| t.id == "thr-seq")
                .expect("thr-seq");
            assert_eq!(thr.earliest_loaded_seq, Some(40));
            assert_eq!(thr.latest_loaded_seq, Some(69));
            assert_eq!(thr.transcript.len(), 30);
            assert!(
                !thr.transcript
                    .iter()
                    .any(|i| i.id().starts_with("stale-old") || i.id().starts_with("stale-new")),
                "overlapping stale pages must never contaminate Transcript"
            );
            assert!(ui.search_coordinator.borrow().in_flight.is_none());
            assert!(ui.page_coordinator.borrow().older_in_flight.is_none());
            assert!(ui.page_coordinator.borrow().newer_in_flight.is_none());
        }

        // 2. LoadTranscriptUntilSeq behind Lagged fence + page_size == 0 normalization!
        {
            let ui = make_test_ui_store(make_active_thread_store("thr-until"));
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let s_c = Rc::clone(&sent);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                s_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }));

            handle_intent(
                &ui,
                UiIntent::SearchThreads {
                    consumer: SearchConsumer::Sidebar,
                    query: "zero-ps".to_owned(),
                    inbox_only: false,
                    page: 0,
                    page_size: 0,
                },
            );
            assert!(matches!(
                sent.borrow().as_slice(),
                [UiCommand::SearchThreads { query, page_size: 1, .. }] if query == "zero-ps"
            ));
            let mut driver = PumpDriver::new();
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::SearchResults(ThreadSearchPage {
                        query: "zero-ps".to_owned(),
                        inbox_only: false,
                        threads: Vec::new(),
                        results: Vec::new(),
                        total_matches: 3,
                        page: 0,
                        page_size: 1,
                        has_more: false,
                    }),
                })],
                0,
            );
            assert_eq!(ui.model.borrow().search_total_matches, 3);
            assert!(ui.search_coordinator.borrow().in_flight.is_none());

            // Inspector in_flight Older(before=20) + Transcript queued UntilSeq(before=50, target=35)
            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::LibraryInspector,
                    thread_id: "thr-until".to_owned(),
                    before_seq: 20,
                    limit: 10,
                },
            );
            handle_intent(
                &ui,
                UiIntent::DispatchCore(Box::new(UiCommand::LoadTranscriptUntilSeq {
                    thread_id: "thr-until".to_owned(),
                    target_seq: 35,
                    before_seq: 50,
                })),
            );
            let lag_out =
                driver.process_frames(&ui, vec![SubscriberFrame::Lagged { missed_from_seq: 2 }], 5);
            assert!(lag_out.commands.is_empty());
            let snap_out = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 10,
                    event: CoreEvent::InitialStateLoaded(empty_initial_snapshot()),
                })],
                10,
            );
            assert!(
                snap_out.commands.is_empty(),
                "UntilSeq for active reloading thread must wait until ThreadSelected lands"
            );
            assert_eq!(snap_out.recovery_commands.len(), 1);
            driver
                .recovery
                .record_command_accepted(&snap_out.recovery_commands[0].meta());
            let reload_out = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 11,
                    event: CoreEvent::ThreadSelected {
                        thread: make_active_thread_store("thr-until").threads.remove(0),
                        tail_page: TranscriptPage {
                            thread_id: "thr-until".to_owned(),
                            items: mk_seq_items(50..=89, "until-tail"),
                            total_items: 89,
                            earliest_seq: Some(50),
                            latest_seq: Some(89),
                            has_more: true,
                            has_newer: false,
                            payload_blobs: Vec::new(),
                        },
                        draft: None,
                        usage: None,
                    },
                })],
                12,
            );
            assert_eq!(driver.recovery.stage, RecoveryStage::Idle);
            assert_eq!(
                reload_out
                    .commands
                    .iter()
                    .filter(|c| matches!(
                        c,
                        UiCommand::LoadTranscriptUntilSeq {
                            target_seq: 35,
                            before_seq: 50,
                            ..
                        }
                    ))
                    .count(),
                1
            );
        }

        // 3. Disconnect drains queued cross-domain successors with explicit error (zero hang),
        //    and reconnecting allows immediate fresh dispatch!
        {
            let ui = make_test_ui_store(make_active_thread_store("thr-dc"));
            let mode = Rc::new(Cell::new(0u8)); // 0=backpressure, 1=disconnected, 2=ok
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let m_c = Rc::clone(&mode);
            let s_c = Rc::clone(&sent);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| match m_c.get() {
                0 => Err(CommandSendError::Backpressure {
                    command: Box::new(cmd),
                    capacity: 1,
                }),
                1 => Err(CommandSendError::Disconnected),
                _ => {
                    s_c.borrow_mut().push(cmd);
                    Ok(SendDisposition::Queued)
                }
            }));

            handle_intent(
                &ui,
                UiIntent::SearchThreads {
                    consumer: SearchConsumer::Palette,
                    query: "bp-a".to_owned(),
                    inbox_only: false,
                    page: 0,
                    page_size: 20,
                },
            );
            handle_intent(
                &ui,
                UiIntent::SearchThreads {
                    consumer: SearchConsumer::Sidebar,
                    query: "queued-b".to_owned(),
                    inbox_only: false,
                    page: 0,
                    page_size: 20,
                },
            );
            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::LibraryInspector,
                    thread_id: "thr-dc".to_owned(),
                    before_seq: 20,
                    limit: 10,
                },
            );
            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::Transcript,
                    thread_id: "thr-dc".to_owned(),
                    before_seq: 50,
                    limit: 10,
                },
            );

            // Switch transport to Disconnected and trigger retry -> BOTH coordinators drain cleanly!
            mode.set(1);
            let _ = retry_backpressured_commands(&ui);
            {
                let sc = ui.search_coordinator.borrow();
                assert!(sc.in_flight.is_none());
                assert!(sc.pending_dispatch.is_none());
                assert!(sc.queued_sidebar.is_none());
                assert!(sc.queued_palette.is_none());
                assert!(sc.last_error.is_some());
            }
            {
                let pc = ui.page_coordinator.borrow();
                assert!(pc.older_in_flight.is_none());
                assert!(pc.older_pending_dispatch.is_none());
                assert!(pc.queued_older_transcript.is_none());
                assert!(pc.queued_older_inspector.is_none());
                assert!(pc.last_error.is_some());
            }

            // Reconnect transport -> new requests dispatch immediately!
            mode.set(2);
            handle_intent(
                &ui,
                UiIntent::SearchThreads {
                    consumer: SearchConsumer::Sidebar,
                    query: "after-reconnect".to_owned(),
                    inbox_only: false,
                    page: 0,
                    page_size: 10,
                },
            );
            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::Transcript,
                    thread_id: "thr-dc".to_owned(),
                    before_seq: 30,
                    limit: 10,
                },
            );
            assert_eq!(sent.borrow().len(), 2);
            assert!(ui.search_coordinator.borrow().in_flight.is_some());
            assert!(ui.page_coordinator.borrow().older_in_flight.is_some());

            // Recovery timeout while fenced must also explicitly fail and drain fenced queued reads!
            handle_intent(
                &ui,
                UiIntent::SearchThreads {
                    consumer: SearchConsumer::Palette,
                    query: "fenced-timeout-q".to_owned(),
                    inbox_only: false,
                    page: 0,
                    page_size: 10,
                },
            );
            let mut drv_abort = PumpDriver::new();
            let _ = drv_abort.process_frames(
                &ui,
                vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
                0,
            );
            assert!(
                ui.search_coordinator
                    .borrow()
                    .lagged_fence_until_initial_snapshot
            );
            let expired = Instant::now() + RECOVERY_STAGE_TIMEOUT + Duration::from_secs(1);
            assert!(drv_abort.check_recovery_timeout(&ui, expired).is_some());
            {
                let sc = ui.search_coordinator.borrow();
                assert!(!sc.lagged_fence_until_initial_snapshot);
                assert!(sc.queued_palette.is_none());
                assert!(sc.last_error.is_some());
            }

            // R2-04 P2-2: when recovery aborts while fenced, an idle coordinator with zero pending
            // work MUST NOT receive a spurious `last_error`!
            {
                let ui_p22 = make_test_ui_store(make_active_thread_store("thr-p22"));
                *ui_p22.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
                handle_intent(
                    &ui_p22,
                    UiIntent::SearchThreads {
                        consumer: SearchConsumer::Sidebar,
                        query: "only-search".to_owned(),
                        inbox_only: false,
                        page: 0,
                        page_size: 10,
                    },
                );
                let mut drv_p22 = PumpDriver::new();
                let _ = drv_p22.process_frames(
                    &ui_p22,
                    vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
                    0,
                );
                let expired_p22 = Instant::now() + RECOVERY_STAGE_TIMEOUT + Duration::from_secs(1);
                assert!(
                    drv_p22
                        .check_recovery_timeout(&ui_p22, expired_p22)
                        .is_some()
                );
                assert!(
                    !ui_p22
                        .page_coordinator
                        .borrow()
                        .lagged_fence_until_initial_snapshot
                );
                assert!(
                    ui_p22.page_coordinator.borrow().last_error.is_none(),
                    "idle PageCoordinatorState with no pending work must not get spurious last_error"
                );
            }

            // R2-04 P2-1: Single batch `[Lagged, InitialStateLoaded, Lagged]` AND accepted-Lagged
            // followed by single batch `[InitialStateLoaded, Lagged]` MUST prune any tracked read
            // promoted by the first snapshot so ZERO reads escape under the 2nd fence!
            sent.borrow_mut().clear();
            handle_intent(
                &ui,
                UiIntent::SearchThreads {
                    consumer: SearchConsumer::Sidebar,
                    query: "batch-double-lag-1".to_owned(),
                    inbox_only: false,
                    page: 0,
                    page_size: 10,
                },
            );
            handle_intent(
                &ui,
                UiIntent::SearchThreads {
                    consumer: SearchConsumer::Palette,
                    query: "batch-double-lag-2".to_owned(),
                    inbox_only: false,
                    page: 0,
                    page_size: 10,
                },
            );
            sent.borrow_mut().clear();
            let mut drv_triple = PumpDriver::new();
            // (a) Literal `[Lagged, InitialStateLoaded, Lagged]` in one batch -> 0 reads escape.
            let triple_out = drv_triple.process_frames(
                &ui,
                vec![
                    SubscriberFrame::Lagged { missed_from_seq: 1 },
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 10,
                        event: CoreEvent::InitialStateLoaded(empty_initial_snapshot()),
                    }),
                    SubscriberFrame::Lagged {
                        missed_from_seq: 11,
                    },
                ],
                0,
            );
            assert!(
                triple_out.commands.is_empty(),
                "R2-04 P2-1: [Lagged, InitialStateLoaded, Lagged] must emit 0 reads"
            );
            // (b) Accept the LoadInitialState recovery command, then deliver
            // `[InitialStateLoaded (promotes queued_palette), Lagged (arms 2nd fence)]` in ONE
            // batch -> the promoted read MUST be pruned from `outcome.commands` and rolled back
            // into `queued_palette`!
            drv_triple
                .recovery
                .record_command_accepted(&triple_out.post_ack_commands[0].meta());
            let snap_then_lag = drv_triple.process_frames(
                &ui,
                vec![
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 12,
                        event: CoreEvent::InitialStateLoaded(empty_initial_snapshot()),
                    }),
                    SubscriberFrame::Lagged {
                        missed_from_seq: 13,
                    },
                ],
                1,
            );
            assert!(
                snap_then_lag.commands.is_empty(),
                "R2-04 P2-1: second Lagged in same batch after confirmed InitialStateLoaded must prune promoted reads"
            );
            assert!(
                ui.search_coordinator
                    .borrow()
                    .lagged_fence_until_initial_snapshot
            );
            assert!(ui.search_coordinator.borrow().pending_dispatch.is_none());
            assert!(ui.search_coordinator.borrow().queued_palette.is_some());
            // Even a direct dispatch_tracked_read_command_with under active fence MUST be blocked!
            let pal_gen = ui
                .search_coordinator
                .borrow()
                .current_generation(SearchConsumer::Palette);
            assert!(
                super::dispatch::dispatch_tracked_read_command_with(
                    &ui,
                    UiCommand::SearchThreads {
                        query: "batch-double-lag-2".to_owned(),
                        inbox_only: false,
                        page: 0,
                        page_size: 10,
                    },
                    crate::store::ReadTrackMeta::Search {
                        consumer: SearchConsumer::Palette,
                        generation: pal_gen,
                    },
                    |cmd| {
                        sent.borrow_mut().push(cmd);
                        Ok(SendDisposition::Queued)
                    },
                )
                .is_err()
            );
            assert!(sent.borrow().is_empty());

            // R2-04 P2-3 + P2-5: Forward `AcceptedWithGap` arms FIFO read fence, releases
            // in-flight reads while keeping queued successor, AND aborting recovery with zero
            // remaining work clears the stale Lagged fence notice (`已暂停读后继`).
            {
                let ui_gap = make_test_ui_store(make_active_thread_store("thr-gap"));
                *ui_gap.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
                let mut drv_gap = PumpDriver::new();
                // Establish seq baseline = 1.
                let _ = drv_gap.process_frames(
                    &ui_gap,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: 1,
                        event: CoreEvent::Error {
                            operation: "Noop".to_owned(),
                            message: "baseline".to_owned(),
                        },
                    })],
                    0,
                );
                // Dispatch an in-flight search (no queued successor so we also test P2-5 fence
                // notice cleanup on abort!).
                handle_intent(
                    &ui_gap,
                    UiIntent::SearchThreads {
                        consumer: SearchConsumer::Sidebar,
                        query: "before-gap".to_owned(),
                        inbox_only: false,
                        page: 0,
                        page_size: 10,
                    },
                );
                assert!(ui_gap.search_coordinator.borrow().in_flight.is_some());
                // Deliver a forward seq gap (seq = 5) -> AcceptedWithGap arms FIFO fence!
                let _ = drv_gap.process_frames(
                    &ui_gap,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: 5,
                        event: CoreEvent::Error {
                            operation: "Noop".to_owned(),
                            message: "gap-trigger".to_owned(),
                        },
                    })],
                    1,
                );
                assert!(
                    ui_gap
                        .search_coordinator
                        .borrow()
                        .lagged_fence_until_initial_snapshot,
                    "AcceptedWithGap must arm FIFO read fence"
                );
                assert!(ui_gap.search_coordinator.borrow().in_flight.is_none());
                assert!(ui_gap.search_coordinator.borrow().fence_notice_active);
                assert!(ui_gap.search_coordinator.borrow().last_error.is_some());
                // Abort recovery via timeout while search has NO queued successor -> P2-5 must
                // clear the stale Lagged fence notice via `fence_notice_active` rather than leaving
                // it behind!
                let expired_gap = Instant::now() + RECOVERY_STAGE_TIMEOUT + Duration::from_secs(1);
                assert!(
                    drv_gap
                        .check_recovery_timeout(&ui_gap, expired_gap)
                        .is_some()
                );
                assert!(
                    !ui_gap
                        .search_coordinator
                        .borrow()
                        .lagged_fence_until_initial_snapshot
                );
                assert!(!ui_gap.search_coordinator.borrow().fence_notice_active);
                assert!(
                    ui_gap.search_coordinator.borrow().last_error.is_none(),
                    "P2-5: aborting recovery with no remaining work must clear stale Lagged fence notice"
                );
            }

            // R2-04 P2-4 + P2-5 + R2 P2-4:
            // (a) `has_pending_mutating` early-return preserves `recovery` and `read_track`!
            // (b) `retry_backpressured_with` drops fenced tracked reads without sending!
            // (c) `retry_backpressured_commands` drains & fails reads when transport is absent!
            {
                let ui_bp = make_test_ui_store(make_active_thread_store("thr-bp-meta"));
                ui_bp
                    .pending_backpressure
                    .borrow_mut()
                    .push(BackpressuredCommand {
                        command: UiCommand::SetBackgroundHostMode { enabled: true },
                        idempotent: false,
                        attempts: 0,
                        waiting_manual: false,
                        recovery: None,
                        read_track: None,
                        pending_create_id: None,
                    });
                let rec_cmd = RecoveryCommand {
                    generation: 7,
                    target: RecoveryTarget::InitialSnapshot,
                    command: UiCommand::SetBackgroundHostMode { enabled: false },
                };
                let rec_meta = rec_cmd.meta();
                let _ = super::dispatch::dispatch_recovery_command_with(&ui_bp, rec_cmd, |_| {
                    Ok(SendDisposition::Queued)
                });
                let rmeta = crate::store::ReadTrackMeta::Search {
                    consumer: SearchConsumer::Sidebar,
                    generation: 0,
                };
                let _ = super::dispatch::dispatch_tracked_read_command_with(
                    &ui_bp,
                    UiCommand::SetBackgroundHostMode { enabled: true },
                    rmeta.clone(),
                    |_| Ok(SendDisposition::Queued),
                );
                {
                    let bp = ui_bp.pending_backpressure.borrow();
                    assert_eq!(bp.len(), 3);
                    assert_eq!(bp[1].recovery.as_ref(), Some(&rec_meta));
                    assert_eq!(bp[2].read_track.as_ref(), Some(&rmeta));
                }

                // R2 P2-4: retry_backpressured_with under active fence drops fenced tracked read
                // without invoking try_send!
                let ui_rf = make_test_ui_store(make_active_thread_store("thr-rf"));
                ui_rf
                    .search_coordinator
                    .borrow_mut()
                    .lagged_fence_until_initial_snapshot = true;
                ui_rf
                    .pending_backpressure
                    .borrow_mut()
                    .push(BackpressuredCommand {
                        command: UiCommand::SearchThreads {
                            query: "fenced-retry".to_owned(),
                            inbox_only: false,
                            page: 0,
                            page_size: 10,
                        },
                        idempotent: true,
                        attempts: 0,
                        waiting_manual: false,
                        recovery: None,
                        read_track: Some(crate::store::ReadTrackMeta::Search {
                            consumer: SearchConsumer::Sidebar,
                            generation: 0,
                        }),
                        pending_create_id: None,
                    });
                let mut sent_rf = 0usize;
                let n_rf = retry_backpressured_with(&ui_rf, |_| {
                    sent_rf += 1;
                    Ok(SendDisposition::Queued)
                });
                assert_eq!(n_rf, 0);
                assert_eq!(sent_rf, 0);
                assert!(ui_rf.pending_backpressure.borrow().is_empty());

                // R2-04 P2-5: retry_backpressured_commands without live transport drains & fails
                // pending tracked reads explicitly instead of silently returning 0.
                let ui_nt = make_test_ui_store(make_active_thread_store("thr-nt"));
                *ui_nt.command_sink.borrow_mut() = Some(Rc::new(|cmd| {
                    Err(CommandSendError::Backpressure {
                        command: Box::new(cmd),
                        capacity: 1,
                    })
                }));
                handle_intent(
                    &ui_nt,
                    UiIntent::SearchThreads {
                        consumer: SearchConsumer::Sidebar,
                        query: "no-transport-drain".to_owned(),
                        inbox_only: false,
                        page: 0,
                        page_size: 10,
                    },
                );
                assert!(!ui_nt.pending_backpressure.borrow().is_empty());
                assert!(ui_nt.search_coordinator.borrow().has_pending_work());
                // Drop live command transport.
                *ui_nt.command_sink.borrow_mut() = None;
                assert_eq!(retry_backpressured_commands(&ui_nt), 0);
                assert!(ui_nt.pending_backpressure.borrow().is_empty());
                assert!(!ui_nt.search_coordinator.borrow().has_pending_work());
                assert!(ui_nt.search_coordinator.borrow().last_error.is_some());
            }
        }

        // 4. R5 §2.2 real FIFO ordering WITH local session tab (`AwaitingPinnedHydration`):
        //    HydratePinnedThreads -> PinnedThreadsHydrated -> SelectThread(T) -> ThreadSelected(T)
        //    (50..=89) -> RecoveryStage::Idle -> ONLY THEN promote Older(T, 50, 10) / UntilSeq /
        //    Newer -> 40..=89 contiguous & delivered strictly once (NEVER overwritten by tail!).
        for page_kind in 0..3u8 {
            let mut prefs = UiPreferences::default();
            prefs.open_session_tab("local:thr-fifo".to_owned(), None);
            prefs.set_session_tab_active(Some("local:thr-fifo".to_owned()));
            update_ui_preferences(|p| *p = prefs.clone());

            let mut store = make_active_thread_store("thr-fifo");
            let tail_range = if page_kind == 2 { 50..=79 } else { 50..=89 };
            store.threads[0].transcript = tail_range
                .clone()
                .map(|s| {
                    TranscriptItem::assistant(
                        format!("init-{s}"),
                        format!("init {s}"),
                        "刚刚",
                        false,
                    )
                })
                .collect();
            store.threads[0].earliest_loaded_seq = Some(*tail_range.start());
            store.threads[0].latest_loaded_seq = Some(*tail_range.end());
            store.threads[0].total_transcript_items = 89;
            store.threads[0].has_older_history = true;
            store.threads[0].has_newer_history = page_kind == 2;
            store.threads[0].transcript_loaded = true;

            let ui = Rc::new(UiStore::new(
                store,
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
            ));
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let s_c = Rc::clone(&sent);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                s_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }));

            // Inspector holds the in-flight slot; Transcript queues the successor!
            match page_kind {
                0 => {
                    handle_intent(
                        &ui,
                        UiIntent::LoadOlderTranscript {
                            consumer: PageConsumer::LibraryInspector,
                            thread_id: "thr-fifo".to_owned(),
                            before_seq: 20,
                            limit: 10,
                        },
                    );
                    handle_intent(
                        &ui,
                        UiIntent::LoadOlderTranscript {
                            consumer: PageConsumer::Transcript,
                            thread_id: "thr-fifo".to_owned(),
                            before_seq: 50,
                            limit: 10,
                        },
                    );
                }
                1 => {
                    handle_intent(
                        &ui,
                        UiIntent::LoadOlderTranscript {
                            consumer: PageConsumer::LibraryInspector,
                            thread_id: "thr-fifo".to_owned(),
                            before_seq: 20,
                            limit: 10,
                        },
                    );
                    handle_intent(
                        &ui,
                        UiIntent::DispatchCore(Box::new(UiCommand::LoadTranscriptUntilSeq {
                            thread_id: "thr-fifo".to_owned(),
                            target_seq: 35,
                            before_seq: 50,
                        })),
                    );
                }
                _ => {
                    handle_intent(
                        &ui,
                        UiIntent::LoadNewerTranscript {
                            consumer: PageConsumer::LibraryInspector,
                            thread_id: "thr-fifo".to_owned(),
                            after_seq: 85,
                            limit: 10,
                        },
                    );
                    handle_intent(
                        &ui,
                        UiIntent::LoadNewerTranscript {
                            consumer: PageConsumer::Transcript,
                            thread_id: "thr-fifo".to_owned(),
                            after_seq: 79,
                            limit: 10,
                        },
                    );
                }
            }
            sent.borrow_mut().clear();

            let mut drv = PumpDriver::new();
            let lag_out =
                drv.process_frames(&ui, vec![SubscriberFrame::Lagged { missed_from_seq: 1 }], 0);
            drv.recovery
                .record_command_accepted(&lag_out.post_ack_commands[0].meta());

            // Step 1: InitialStateLoaded enters `AwaitingPinnedHydration` -> ZERO transcript page
            // commands may be emitted before hydration + SelectThread!
            let mut snap = empty_initial_snapshot();
            snap.threads_page
                .threads
                .push(make_active_thread_store("thr-fifo").threads.remove(0));
            let init_out = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 10,
                    event: CoreEvent::InitialStateLoaded(snap),
                })],
                1,
            );
            assert!(matches!(
                drv.recovery.stage,
                RecoveryStage::AwaitingPinnedHydration { .. }
            ));
            assert_eq!(init_out.recovery_commands.len(), 1);
            assert!(matches!(
                &init_out.recovery_commands[0].command,
                UiCommand::HydratePinnedThreads { .. }
            ));
            assert!(
                init_out.commands.is_empty(),
                "R5 §2.2 (kind={page_kind}): InitialStateLoaded while AwaitingPinnedHydration MUST NOT emit transcript pagination!"
            );
            drv.recovery
                .record_command_accepted(&init_out.recovery_commands[0].meta());

            // Step 2: PinnedThreadsHydrated enters `AwaitingActiveThreadReload` and emits
            // `SelectThread(thr-fifo)` -> STILL ZERO transcript page commands!
            let hyd_out = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 11,
                    event: CoreEvent::PinnedThreadsHydrated {
                        threads: vec![make_active_thread_store("thr-fifo").threads.remove(0)],
                    },
                })],
                2,
            );
            assert!(matches!(
                drv.recovery.stage,
                RecoveryStage::AwaitingActiveThreadReload { .. }
            ));
            assert_eq!(hyd_out.recovery_commands.len(), 1);
            assert!(matches!(
                &hyd_out.recovery_commands[0].command,
                UiCommand::SelectThread { thread_id, .. } if thread_id == "thr-fifo"
            ));
            assert!(
                hyd_out.commands.is_empty(),
                "R5 §2.2 (kind={page_kind}): PinnedThreadsHydrated before ThreadSelected MUST NOT emit transcript pagination!"
            );
            drv.recovery
                .record_command_accepted(&hyd_out.recovery_commands[0].meta());

            // Step 3: ThreadSelected(thr-fifo) lands authoritative tail -> recovery becomes Idle
            // -> ONLY NOW does the deferred page command promote ONCE!
            let sel_out = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 12,
                    event: CoreEvent::ThreadSelected {
                        thread: make_active_thread_store("thr-fifo").threads.remove(0),
                        tail_page: TranscriptPage {
                            thread_id: "thr-fifo".to_owned(),
                            items: mk_seq_items(tail_range.clone(), "tail"),
                            total_items: 89,
                            earliest_seq: Some(*tail_range.start()),
                            latest_seq: Some(*tail_range.end()),
                            has_more: true,
                            has_newer: page_kind == 2,
                            payload_blobs: Vec::new(),
                        },
                        draft: None,
                        usage: None,
                    },
                })],
                3,
            );
            assert_eq!(drv.recovery.stage, RecoveryStage::Idle);
            assert_eq!(sel_out.commands.len(), 1);
            let meta = sel_out.command_read_metas[0]
                .clone()
                .expect("tracked read meta");
            assert!(
                super::dispatch::dispatch_tracked_read_command(
                    &ui,
                    sel_out.commands[0].clone(),
                    meta
                )
                .is_ok()
            );
            assert_eq!(sent.borrow().len(), 1);

            // Step 4: Deliver page reply -> verify full contiguous range & empty slot!
            let page_event = match page_kind {
                0 => {
                    assert!(matches!(
                        &sent.borrow()[0],
                        UiCommand::LoadOlderTranscriptPage {
                            thread_id,
                            before_seq: 50,
                            limit: 10,
                        } if thread_id == "thr-fifo"
                    ));
                    CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                        thread_id: "thr-fifo".to_owned(),
                        items: mk_seq_items(40..=49, "page-old"),
                        total_items: 89,
                        earliest_seq: Some(40),
                        latest_seq: Some(49),
                        has_more: true,
                        has_newer: false,
                        payload_blobs: Vec::new(),
                    })
                }
                1 => {
                    assert!(matches!(
                        &sent.borrow()[0],
                        UiCommand::LoadTranscriptUntilSeq {
                            thread_id,
                            target_seq: 35,
                            before_seq: 50,
                        } if thread_id == "thr-fifo"
                    ));
                    CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                        thread_id: "thr-fifo".to_owned(),
                        items: mk_seq_items(35..=49, "page-until"),
                        total_items: 89,
                        earliest_seq: Some(35),
                        latest_seq: Some(49),
                        has_more: true,
                        has_newer: false,
                        payload_blobs: Vec::new(),
                    })
                }
                _ => {
                    assert!(matches!(
                        &sent.borrow()[0],
                        UiCommand::LoadNewerTranscriptPage {
                            thread_id,
                            after_seq: 79,
                            limit: 10,
                        } if thread_id == "thr-fifo"
                    ));
                    CoreEvent::NewerTranscriptPageLoaded(TranscriptPage {
                        thread_id: "thr-fifo".to_owned(),
                        items: mk_seq_items(80..=89, "page-new"),
                        total_items: 89,
                        earliest_seq: Some(80),
                        latest_seq: Some(89),
                        has_more: true,
                        has_newer: false,
                        payload_blobs: Vec::new(),
                    })
                }
            };
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 13,
                    event: page_event,
                })],
                4,
            );
            let model = ui.model.borrow();
            let thr = model
                .threads
                .iter()
                .find(|t| t.id == "thr-fifo")
                .expect("thr-fifo");
            match page_kind {
                0 => {
                    assert_eq!(thr.earliest_loaded_seq, Some(40));
                    assert_eq!(thr.latest_loaded_seq, Some(89));
                    assert_eq!(thr.transcript.len(), 50);
                }
                1 => {
                    assert_eq!(thr.earliest_loaded_seq, Some(35));
                    assert_eq!(thr.latest_loaded_seq, Some(89));
                    assert_eq!(thr.transcript.len(), 55);
                }
                _ => {
                    assert_eq!(thr.earliest_loaded_seq, Some(50));
                    assert_eq!(thr.latest_loaded_seq, Some(89));
                    assert_eq!(thr.transcript.len(), 40);
                }
            }
            assert!(ui.page_coordinator.borrow().older_in_flight.is_none());
            assert!(ui.page_coordinator.borrow().newer_in_flight.is_none());
        }

        // 5. R5 §2.2 unconfirmed live-channel timeout abort boundary:
        //    Lagged -> timeout abort WITHOUT InitialStateLoaded (channel unbroken) -> user
        //    immediately re-issues Older(before=50) -> late pre-Lagged 10..=19 (19 < 50) arrives
        //    -> MUST be rejected without claiming slot -> after confirmed InitialStateLoaded +
        //    ThreadSelected(50..=89), 40..=49 is delivered cleanly!
        {
            update_ui_preferences(|p| *p = UiPreferences::default());
            let mut store = make_active_thread_store("thr-unconf");
            store.threads[0].transcript = (50..=89)
                .map(|s| {
                    TranscriptItem::assistant(format!("u-{s}"), format!("u {s}"), "刚刚", false)
                })
                .collect();
            store.threads[0].earliest_loaded_seq = Some(50);
            store.threads[0].latest_loaded_seq = Some(89);
            store.threads[0].total_transcript_items = 89;
            store.threads[0].transcript_loaded = true;

            let ui = Rc::new(make_test_ui_store(store));
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let s_c = Rc::clone(&sent);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                s_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }));
            let drv = Rc::new(RefCell::new(PumpDriver::new()));
            super::pump::install_driver_recovery_hooks(&drv, &ui, None);

            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::LibraryInspector,
                    thread_id: "thr-unconf".to_owned(),
                    before_seq: 20,
                    limit: 10,
                },
            );
            sent.borrow_mut().clear();

            // Lagged -> timeout abort before InitialStateLoaded arrives!
            let _ = drv.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
                0,
            );
            let expired = Instant::now() + RECOVERY_STAGE_TIMEOUT + Duration::from_secs(1);
            assert!(
                drv.borrow_mut()
                    .check_recovery_timeout(&ui, expired)
                    .is_some()
            );
            assert!(
                !ui.page_coordinator
                    .borrow()
                    .lagged_fence_until_initial_snapshot
            );
            assert!(
                ui.page_coordinator.borrow().unconfirmed_live_channel_lag,
                "timeout abort without snapshot confirmation must preserve unconfirmed_live_channel_lag"
            );

            // User immediately retries Older(before=50) -> held behind controlled resync, NOT sent raw!
            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::Transcript,
                    thread_id: "thr-unconf".to_owned(),
                    before_seq: 50,
                    limit: 10,
                },
            );
            assert!(
                !sent
                    .borrow()
                    .iter()
                    .any(|c| matches!(c, UiCommand::LoadOlderTranscriptPage { .. })),
                "fresh Older(50) under unconfirmed_live_channel_lag must NOT bypass snapshot resync"
            );
            assert!(
                sent.borrow()
                    .iter()
                    .any(|c| matches!(c, UiCommand::LoadInitialState { .. })),
                "read_resync_hook must trigger a controlled LoadInitialState resync"
            );
            assert!(ui.page_coordinator.borrow().older_in_flight.is_none());
            assert!(
                ui.page_coordinator
                    .borrow()
                    .queued_older_transcript
                    .is_some()
            );
            sent.borrow_mut().clear();

            // Late pre-Lagged 10..=19 (19 < 50) arrives -> MUST be rejected without claiming slot!
            let _ = drv.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 20,
                    event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                        thread_id: "thr-unconf".to_owned(),
                        items: mk_seq_items(10..=19, "stale-pre-timeout"),
                        total_items: 89,
                        earliest_seq: Some(10),
                        latest_seq: Some(19),
                        has_more: true,
                        has_newer: true,
                        payload_blobs: Vec::new(),
                    }),
                })],
                1,
            );
            assert!(
                ui.page_coordinator
                    .borrow()
                    .queued_older_transcript
                    .is_some()
            );
            assert!(
                !ui.model.borrow().threads[0]
                    .transcript
                    .iter()
                    .any(|i| i.id().starts_with("stale-pre-timeout"))
            );

            // Confirmed InitialStateLoaded + ThreadSelected(50..=89) -> promotes Older(50,10)!
            let mut snap = empty_initial_snapshot();
            snap.threads_page
                .threads
                .push(make_active_thread_store("thr-unconf").threads.remove(0));
            let s_out = drv.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 21,
                    event: CoreEvent::InitialStateLoaded(snap),
                })],
                2,
            );
            assert!(!ui.page_coordinator.borrow().unconfirmed_live_channel_lag);
            assert!(s_out.commands.is_empty());
            assert_eq!(s_out.recovery_commands.len(), 1);
            let _ = dispatch_recovery_command(&ui, s_out.recovery_commands[0].clone());

            let t_out = drv.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 22,
                    event: CoreEvent::ThreadSelected {
                        thread: make_active_thread_store("thr-unconf").threads.remove(0),
                        tail_page: TranscriptPage {
                            thread_id: "thr-unconf".to_owned(),
                            items: mk_seq_items(50..=89, "fresh-tail"),
                            total_items: 89,
                            earliest_seq: Some(50),
                            latest_seq: Some(89),
                            has_more: true,
                            has_newer: false,
                            payload_blobs: Vec::new(),
                        },
                        draft: None,
                        usage: None,
                    },
                })],
                3,
            );
            assert_eq!(t_out.commands.len(), 1);
            let meta = t_out.command_read_metas[0].clone().expect("meta");
            assert!(
                super::dispatch::dispatch_tracked_read_command(
                    &ui,
                    t_out.commands[0].clone(),
                    meta
                )
                .is_ok()
            );
            let _ = drv.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 23,
                    event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                        thread_id: "thr-unconf".to_owned(),
                        items: mk_seq_items(40..=49, "fresh-40"),
                        total_items: 89,
                        earliest_seq: Some(40),
                        latest_seq: Some(49),
                        has_more: true,
                        has_newer: false,
                        payload_blobs: Vec::new(),
                    }),
                })],
                4,
            );
            let model = ui.model.borrow();
            let thr = &model.threads[0];
            assert_eq!(thr.earliest_loaded_seq, Some(40));
            assert_eq!(thr.latest_loaded_seq, Some(89));
            assert_eq!(thr.transcript.len(), 50);
        }

        // 6. R5 §2.2 non-read disconnect in Idle AND event-channel closure in Idle MUST fail and
        //    drain ALL in-flight & queued Search/Page readers with explicit errors!
        for via_event_close in [false, true] {
            update_ui_preferences(|p| *p = UiPreferences::default());
            let ui = make_test_ui_store(make_active_thread_store("thr-idle-dc"));
            let disconnected_flag = Rc::new(Cell::new(false));
            let df = Rc::clone(&disconnected_flag);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |_| {
                if df.get() {
                    Err(CommandSendError::Disconnected)
                } else {
                    Ok(SendDisposition::Queued)
                }
            }));

            handle_intent(
                &ui,
                UiIntent::SearchThreads {
                    consumer: SearchConsumer::Palette,
                    query: "idle-s1".to_owned(),
                    inbox_only: false,
                    page: 0,
                    page_size: 20,
                },
            );
            handle_intent(
                &ui,
                UiIntent::SearchThreads {
                    consumer: SearchConsumer::Sidebar,
                    query: "idle-s2".to_owned(),
                    inbox_only: false,
                    page: 0,
                    page_size: 20,
                },
            );
            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::LibraryInspector,
                    thread_id: "thr-idle-dc".to_owned(),
                    before_seq: 20,
                    limit: 10,
                },
            );
            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::Transcript,
                    thread_id: "thr-idle-dc".to_owned(),
                    before_seq: 50,
                    limit: 10,
                },
            );
            assert!(ui.search_coordinator.borrow().has_pending_work());
            assert!(ui.page_coordinator.borrow().has_pending_work());

            if !via_event_close {
                // Ordinary NON-READ command discovers disconnect first!
                disconnected_flag.set(true);
                handle_intent(&ui, UiIntent::ToggleBackgroundMode);
            } else {
                // Event channel closes while recovery is `Idle`!
                let mut drv_idle = PumpDriver::new();
                assert_eq!(drv_idle.recovery.stage, RecoveryStage::Idle);
                drv_idle.handle_event_channel_closed(&ui);
            }
            {
                let sc = ui.search_coordinator.borrow();
                assert!(!sc.has_pending_work());
                assert!(!sc.unconfirmed_live_channel_lag);
                assert!(sc.last_error.is_some());
            }
            {
                let pc = ui.page_coordinator.borrow();
                assert!(!pc.has_pending_work());
                assert!(!pc.unconfirmed_live_channel_lag);
                assert!(pc.last_error.is_some());
            }
        }

        // 7. R-205f P2-2 & P2-3:
        //    (a) After `InitialStateLoaded` succeeds, if `AwaitingActiveThreadReload` times out
        //        and aborts, any deferred Transcript pages for that thread MUST be explicitly
        //        cleared with a visible `last_error` (never left silently stranded!).
        //    (b) Transitioning to `UiIntent::NewThread` while a thread's Transcript page is
        //        deferred MUST invalidate pagination BEFORE cancelling recovery so ZERO redundant
        //        page commands are emitted for the abandoned thread!
        {
            // (a) Post-snapshot `AwaitingActiveThreadReload` timeout abort fails deferred pages.
            update_ui_preferences(|p| *p = UiPreferences::default());
            let ui_def = make_test_ui_store(make_active_thread_store("thr-def-abort"));
            *ui_def.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
            handle_intent(
                &ui_def,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::LibraryInspector,
                    thread_id: "thr-def-abort".to_owned(),
                    before_seq: 20,
                    limit: 10,
                },
            );
            handle_intent(
                &ui_def,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::Transcript,
                    thread_id: "thr-def-abort".to_owned(),
                    before_seq: 50,
                    limit: 10,
                },
            );
            handle_intent(
                &ui_def,
                UiIntent::LoadNewerTranscript {
                    consumer: PageConsumer::LibraryInspector,
                    thread_id: "thr-def-abort".to_owned(),
                    after_seq: 80,
                    limit: 10,
                },
            );
            handle_intent(
                &ui_def,
                UiIntent::LoadNewerTranscript {
                    consumer: PageConsumer::Transcript,
                    thread_id: "thr-def-abort".to_owned(),
                    after_seq: 59,
                    limit: 10,
                },
            );

            let mut drv_def = PumpDriver::new();
            let lag_def = drv_def.process_frames(
                &ui_def,
                vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
                0,
            );
            drv_def
                .recovery
                .record_command_accepted(&lag_def.post_ack_commands[0].meta());

            let mut snap_def = empty_initial_snapshot();
            snap_def
                .threads_page
                .threads
                .push(make_active_thread_store("thr-def-abort").threads.remove(0));
            let s_def = drv_def.process_frames(
                &ui_def,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 10,
                    event: CoreEvent::InitialStateLoaded(snap_def),
                })],
                1,
            );
            assert!(matches!(
                drv_def.recovery.stage,
                RecoveryStage::AwaitingActiveThreadReload { .. }
            ));
            assert!(s_def.commands.is_empty());
            assert_eq!(
                ui_def
                    .page_coordinator
                    .borrow()
                    .deferred_until_active_reload_thread
                    .as_deref(),
                Some("thr-def-abort")
            );
            assert!(
                ui_def
                    .page_coordinator
                    .borrow()
                    .queued_older_transcript
                    .is_some()
            );
            assert!(
                ui_def
                    .page_coordinator
                    .borrow()
                    .queued_newer_transcript
                    .is_some()
            );

            let ws_rev_before = ui_def.signals.workspace_rev.get_untracked();
            let tr_rev_before = ui_def.signals.transient_rev.get_untracked();
            let expired_def = Instant::now() + RECOVERY_STAGE_TIMEOUT + Duration::from_secs(1);
            assert!(
                drv_def
                    .check_recovery_timeout(&ui_def, expired_def)
                    .is_some()
            );
            {
                let pc = ui_def.page_coordinator.borrow();
                assert!(pc.deferred_until_active_reload_thread.is_none());
                assert!(!pc.unconfirmed_live_channel_lag);
                assert!(
                    pc.queued_older_transcript.is_none(),
                    "P2-2: deferred Older transcript page must be cleared on reload timeout abort"
                );
                assert!(
                    pc.queued_newer_transcript.is_none(),
                    "P2-2: deferred Newer transcript page must be cleared on reload timeout abort"
                );
                assert!(
                    pc.last_error.is_some(),
                    "P2-2: failing deferred pages must record explicit error for waiting consumers"
                );
            }
            assert!(ui_def.signals.workspace_rev.get_untracked() > ws_rev_before);
            assert!(ui_def.signals.transient_rev.get_untracked() > tr_rev_before);

            // (b) P2-3: `UiIntent::NewThread` invalidates Transcript pagination BEFORE cancelling
            //     recovery so `sync_deferred_page_reload_outside_batch` sends ZERO wasted pages!
            update_ui_preferences(|p| *p = UiPreferences::default());
            let ui_nt_def = Rc::new(make_test_ui_store(make_active_thread_store("thr-nt-def")));
            let sent_nt = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let sn = Rc::clone(&sent_nt);
            *ui_nt_def.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                sn.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }));
            let drv_nt = Rc::new(RefCell::new(PumpDriver::new()));
            super::pump::install_driver_recovery_hooks(&drv_nt, &ui_nt_def, None);

            handle_intent(
                &ui_nt_def,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::LibraryInspector,
                    thread_id: "thr-nt-def".to_owned(),
                    before_seq: 20,
                    limit: 10,
                },
            );
            handle_intent(
                &ui_nt_def,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::Transcript,
                    thread_id: "thr-nt-def".to_owned(),
                    before_seq: 50,
                    limit: 10,
                },
            );
            let lag_nt = drv_nt.borrow_mut().process_frames(
                &ui_nt_def,
                vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
                0,
            );
            let _ = dispatch_recovery_command(&ui_nt_def, lag_nt.post_ack_commands[0].clone());
            let mut snap_nt = empty_initial_snapshot();
            snap_nt
                .threads_page
                .threads
                .push(make_active_thread_store("thr-nt-def").threads.remove(0));
            let _ = drv_nt.borrow_mut().process_frames(
                &ui_nt_def,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 10,
                    event: CoreEvent::InitialStateLoaded(snap_nt),
                })],
                1,
            );
            assert_eq!(
                ui_nt_def
                    .page_coordinator
                    .borrow()
                    .deferred_until_active_reload_thread
                    .as_deref(),
                Some("thr-nt-def")
            );
            sent_nt.borrow_mut().clear();

            handle_intent(
                &ui_nt_def,
                UiIntent::NewThread {
                    workspace_id: None,
                    harness: None,
                    host_id: None,
                    shared_workspace_id: None,
                },
            );
            assert_eq!(drv_nt.borrow().recovery.stage, RecoveryStage::Idle);
            assert!(
                sent_nt.borrow().is_empty(),
                "P2-3: switching to NewThread must NOT emit a wasted deferred page for abandoned thread"
            );
            assert!(
                ui_nt_def
                    .page_coordinator
                    .borrow()
                    .queued_older_transcript
                    .is_none()
            );
        }

        owner.dispose();
    }

    #[test]
    fn r4_r2_05_active_thread_reload_double_lag_local_and_remote_confirm_refetch() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());

        // 1. Real capacity-1 subscription, local active target T:
        //    Gen 1 SelectThread(T) accepted, its ThreadSelected(T) triggers Lagged #2 (skipped!).
        //    Gen 2 InitialStateLoaded proves Gen 1 local SelectThread finished (clears stale_local)
        //    -> Gen 2's SOLE ThreadSelected(T) converges immediately to Idle without 6s timeout!
        {
            let bus: EventSubscriptionRegistry<SequencedEvent> = EventSubscriptionRegistry::new();
            let sub = bus.subscribe(1);
            let ui = make_test_ui_store(make_active_thread_store("thr-act"));
            *ui.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
                host_id: None,
                shared_workspace_id: None,
                thread_id: "thr-act".to_owned(),
                target_local_seq: None,
                generation: 1,
            });
            let mut driver = PumpDriver::new();

            // Lagged #1 -> InitialStateLoaded -> SelectThread(thr-act) accepted.
            let lag1 =
                driver.process_frames(&ui, vec![SubscriberFrame::Lagged { missed_from_seq: 1 }], 0);
            sub.ack_resync();
            driver
                .recovery
                .record_command_accepted(&lag1.post_ack_commands[0].meta());

            let mut snap1 = empty_initial_snapshot();
            snap1
                .threads_page
                .threads
                .push(make_active_thread_store("thr-act").threads.remove(0));
            let _ = bus.publish(
                2,
                &SequencedEvent {
                    seq: 2,
                    event: CoreEvent::InitialStateLoaded(snap1.clone()),
                },
            );
            let s1_out = driver.process_frames(&ui, sub.drain_ready(), 5);
            assert_eq!(s1_out.recovery_commands.len(), 1);
            driver
                .recovery
                .record_command_accepted(&s1_out.recovery_commands[0].meta());
            assert!(matches!(
                driver.recovery.stage,
                RecoveryStage::AwaitingActiveThreadReload { generation: 1, .. }
            ));

            // Fill cap-1 with NativeSessionFileUpdated, then ThreadSelected(thr-act) triggers Lagged #2!
            let _ = bus.publish(
                3,
                &SequencedEvent {
                    seq: 3,
                    event: CoreEvent::NativeSessionFileUpdated {
                        thread_id: "thr-act".to_owned(),
                        native_session_file: Some("/tmp/s1".to_owned()),
                    },
                },
            );
            let st_lag2 = bus.publish(
                4,
                &SequencedEvent {
                    seq: 4,
                    event: CoreEvent::ThreadSelected {
                        thread: make_active_thread_store("thr-act").threads.remove(0),
                        tail_page: make_remote_snapshot("thr-act", "lost-g1"),
                        draft: None,
                        usage: None,
                    },
                },
            );
            assert_eq!(st_lag2.newly_lagged, 1);

            let lag2 = driver.process_frames(&ui, sub.drain_ready(), 10);
            assert!(lag2.needs_ack_resync);
            sub.ack_resync();
            driver
                .recovery
                .record_command_accepted(&lag2.post_ack_commands[0].meta());

            // Gen 2 InitialStateLoaded arrives -> clears stale_local_to_drain via FIFO proof!
            let _ = bus.publish(
                5,
                &SequencedEvent {
                    seq: 5,
                    event: CoreEvent::InitialStateLoaded(snap1),
                },
            );
            let s2_out = driver.process_frames(&ui, sub.drain_ready(), 15);
            assert_eq!(s2_out.recovery_commands.len(), 1);
            driver
                .recovery
                .record_command_accepted(&s2_out.recovery_commands[0].meta());

            // Gen 2's SOLE ThreadSelected(thr-act) arrives -> accepted immediately, NO false timeout!
            let _ = bus.publish(
                6,
                &SequencedEvent {
                    seq: 6,
                    event: CoreEvent::ThreadSelected {
                        thread: make_active_thread_store("thr-act").threads.remove(0),
                        tail_page: make_remote_snapshot("thr-act", "fresh-g2-local"),
                        draft: None,
                        usage: None,
                    },
                },
            );
            let final_out = driver.process_frames(&ui, sub.drain_ready(), 20);
            assert!(final_out.recovery_commands.is_empty());
            assert_eq!(driver.recovery.stage, RecoveryStage::Idle);
            assert!(
                ui.model.borrow().threads[0]
                    .transcript
                    .iter()
                    .any(|i| i.id() == "fresh-g2-local")
            );
        }

        // 2. Real capacity-1 subscription, remote active target (H, T):
        //    Gen 1 OpenRemoteThread(H, T) accepted -> skipped in Lagged #2 -> Gen 2 InitialStateLoaded
        //    MUST NOT clear stale_remote_to_drain -> Gen 2's first RemoteThreadOpened triggers
        //    bounded DropAmbiguousAndRefetch -> confirmation RemoteThreadOpened converges to Idle!
        {
            update_ui_preferences(|p| *p = UiPreferences::default());
            let bus: EventSubscriptionRegistry<SequencedEvent> = EventSubscriptionRegistry::new();
            let sub = bus.subscribe(1);
            let ui = make_test_ui_store(WorkbenchStore::empty_state());
            *ui.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
                host_id: Some("peer-r5".to_owned()),
                shared_workspace_id: Some("sw-r5".to_owned()),
                thread_id: "rem-act".to_owned(),
                target_local_seq: None,
                generation: 1,
            });
            let mut driver = PumpDriver::new();

            let lag1 =
                driver.process_frames(&ui, vec![SubscriberFrame::Lagged { missed_from_seq: 1 }], 0);
            sub.ack_resync();
            driver
                .recovery
                .record_command_accepted(&lag1.post_ack_commands[0].meta());

            let _ = bus.publish(
                2,
                &SequencedEvent {
                    seq: 2,
                    event: CoreEvent::InitialStateLoaded(initial_snapshot_with_peers(&["peer-r5"])),
                },
            );
            let s1_out = driver.process_frames(&ui, sub.drain_ready(), 5);
            assert_eq!(s1_out.recovery_commands.len(), 1);
            assert!(matches!(
                &s1_out.recovery_commands[0].command,
                UiCommand::OpenRemoteThread {
                    host_id,
                    thread_id,
                    ..
                } if host_id == "peer-r5" && thread_id == "rem-act"
            ));
            driver
                .recovery
                .record_command_accepted(&s1_out.recovery_commands[0].meta());

            // Lagged #2 skips Gen 1's RemoteThreadOpened!
            let _ = bus.publish(
                3,
                &SequencedEvent {
                    seq: 3,
                    event: CoreEvent::CodexConfigWarning {
                        message: "fill".to_owned(),
                    },
                },
            );
            let st_lag2 = bus.publish(
                4,
                &SequencedEvent {
                    seq: 4,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: "peer-r5".to_owned(),
                        thread: make_remote_summary("peer-r5", "sw-r5", "rem-act"),
                        snapshot: make_remote_snapshot("rem-act", "lost-rem-g1"),
                        pending_interactions: Vec::new(),
                        subscription_id: 1,
                    },
                },
            );
            assert_eq!(st_lag2.newly_lagged, 1);

            let lag2 = driver.process_frames(&ui, sub.drain_ready(), 10);
            sub.ack_resync();
            driver
                .recovery
                .record_command_accepted(&lag2.post_ack_commands[0].meta());

            let _ = bus.publish(
                5,
                &SequencedEvent {
                    seq: 5,
                    event: CoreEvent::InitialStateLoaded(initial_snapshot_with_peers(&["peer-r5"])),
                },
            );
            let s2_out = driver.process_frames(&ui, sub.drain_ready(), 15);
            assert_eq!(s2_out.recovery_commands.len(), 1);
            assert!(matches!(
                &s2_out.recovery_commands[0].command,
                UiCommand::OpenRemoteThread {
                    host_id,
                    thread_id,
                    ..
                } if host_id == "peer-r5" && thread_id == "rem-act"
            ));
            driver
                .recovery
                .record_command_accepted(&s2_out.recovery_commands[0].meta());

            // First RemoteThreadOpened in Gen 2 is ambiguous -> DropAmbiguousAndRefetch!
            let _ = bus.publish(
                6,
                &SequencedEvent {
                    seq: 6,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: "peer-r5".to_owned(),
                        thread: make_remote_summary("peer-r5", "sw-r5", "rem-act"),
                        snapshot: make_remote_snapshot("rem-act", "ambig-g2"),
                        pending_interactions: Vec::new(),
                        subscription_id: 2,
                    },
                },
            );
            let ambig_out = driver.process_frames(&ui, sub.drain_ready(), 20);
            assert_eq!(
                ambig_out.recovery_commands.len(),
                1,
                "ambiguous remote active reload must emit bounded confirmation OpenRemoteThread"
            );
            assert!(matches!(
                &ambig_out.recovery_commands[0].command,
                UiCommand::OpenRemoteThread {
                    host_id,
                    thread_id,
                    shared_workspace_id,
                    ..
                } if host_id == "peer-r5"
                    && thread_id == "rem-act"
                    && shared_workspace_id.as_deref() == Some("sw-r5")
            ));
            assert!(ui.model.borrow().active_remote_thread.is_none());
            driver
                .recovery
                .record_command_accepted(&ambig_out.recovery_commands[0].meta());

            // Confirmation reply arrives -> accepted cleanly & finishes to Idle!
            let _ = bus.publish(
                7,
                &SequencedEvent {
                    seq: 7,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: "peer-r5".to_owned(),
                        thread: make_remote_summary("peer-r5", "sw-r5", "rem-act"),
                        snapshot: make_remote_snapshot("rem-act", "confirmed-rem-g2"),
                        pending_interactions: Vec::new(),
                        subscription_id: 3,
                    },
                },
            );
            let done_out = driver.process_frames(&ui, sub.drain_ready(), 25);
            assert!(done_out.recovery_commands.is_empty());
            assert_eq!(driver.recovery.stage, RecoveryStage::Idle);
            assert!(
                ui.model
                    .borrow()
                    .active_remote_thread
                    .as_ref()
                    .expect("remote active")
                    .thread
                    .transcript
                    .iter()
                    .any(|i| i.id() == "confirmed-rem-g2")
            );
        }

        // 2b. Remote old + new BOTH arrive on Gen 2 (real cap-2 subscription): old is dropped &
        //     triggers bounded confirmation, fresh Gen 2 reply completes to Idle without poisoning!
        {
            update_ui_preferences(|p| *p = UiPreferences::default());
            let bus: EventSubscriptionRegistry<SequencedEvent> = EventSubscriptionRegistry::new();
            let sub = bus.subscribe(2);
            let ui = make_test_ui_store(WorkbenchStore::empty_state());
            *ui.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
                host_id: Some("peer-r5b".to_owned()),
                shared_workspace_id: Some("sw-r5b".to_owned()),
                thread_id: "rem-both".to_owned(),
                target_local_seq: None,
                generation: 1,
            });
            let mut driver = PumpDriver::new();

            let lag1 =
                driver.process_frames(&ui, vec![SubscriberFrame::Lagged { missed_from_seq: 1 }], 0);
            sub.ack_resync();
            driver
                .recovery
                .record_command_accepted(&lag1.post_ack_commands[0].meta());
            let _ = bus.publish(
                2,
                &SequencedEvent {
                    seq: 2,
                    event: CoreEvent::InitialStateLoaded(initial_snapshot_with_peers(&[
                        "peer-r5b",
                    ])),
                },
            );
            let s1 = driver.process_frames(&ui, sub.drain_ready(), 5);
            driver
                .recovery
                .record_command_accepted(&s1.recovery_commands[0].meta());

            // Lagged #2 happens due to unrelated bursts while Gen 1's RemoteThreadOpened is still in flight.
            for k in 3..=5u64 {
                let _ = bus.publish(
                    k,
                    &SequencedEvent {
                        seq: k,
                        event: CoreEvent::CodexConfigWarning {
                            message: format!("burst-{k}"),
                        },
                    },
                );
            }
            let lag2 = driver.process_frames(&ui, sub.drain_ready(), 10);
            assert!(lag2.needs_ack_resync);
            sub.ack_resync();
            driver
                .recovery
                .record_command_accepted(&lag2.post_ack_commands[0].meta());

            let _ = bus.publish(
                6,
                &SequencedEvent {
                    seq: 6,
                    event: CoreEvent::InitialStateLoaded(initial_snapshot_with_peers(&[
                        "peer-r5b",
                    ])),
                },
            );
            let s2 = driver.process_frames(&ui, sub.drain_ready(), 15);
            driver
                .recovery
                .record_command_accepted(&s2.recovery_commands[0].meta());

            // BOTH old Gen 1 reply AND fresh Gen 2 reply arrive!
            let _ = bus.publish(
                7,
                &SequencedEvent {
                    seq: 7,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: "peer-r5b".to_owned(),
                        thread: make_remote_summary("peer-r5b", "sw-r5b", "rem-both"),
                        snapshot: make_remote_snapshot("rem-both", "stale-rem-g1"),
                        pending_interactions: Vec::new(),
                        subscription_id: 21,
                    },
                },
            );
            let _ = bus.publish(
                8,
                &SequencedEvent {
                    seq: 8,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: "peer-r5b".to_owned(),
                        thread: make_remote_summary("peer-r5b", "sw-r5b", "rem-both"),
                        snapshot: make_remote_snapshot("rem-both", "fresh-rem-g2"),
                        pending_interactions: Vec::new(),
                        subscription_id: 22,
                    },
                },
            );
            let _ = driver.process_frames(&ui, sub.drain_ready(), 20);
            assert_eq!(driver.recovery.stage, RecoveryStage::Idle);
            let active_rem = ui
                .model
                .borrow()
                .active_remote_thread
                .as_ref()
                .expect("active remote")
                .thread
                .transcript
                .clone();
            assert!(active_rem.iter().any(|i| i.id() == "fresh-rem-g2"));
            assert!(!active_rem.iter().any(|i| i.id() == "stale-rem-g1"));
        }

        // 3. Target switch mid-recovery excludes old target + Idle failure drop protection!
        {
            update_ui_preferences(|p| *p = UiPreferences::default());
            let ui = make_test_ui_store(WorkbenchStore::empty_state());
            *ui.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
                host_id: Some("peer-r5".to_owned()),
                shared_workspace_id: Some("sw-r5".to_owned()),
                thread_id: "rem-old".to_owned(),
                target_local_seq: None,
                generation: 1,
            });
            let mut driver = PumpDriver::new();
            let lag1 =
                driver.process_frames(&ui, vec![SubscriberFrame::Lagged { missed_from_seq: 1 }], 0);
            driver
                .recovery
                .record_command_accepted(&lag1.post_ack_commands[0].meta());
            let s1 = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::InitialStateLoaded(initial_snapshot_with_peers(&["peer-r5"])),
                })],
                5,
            );
            driver
                .recovery
                .record_command_accepted(&s1.recovery_commands[0].meta());

            // Switch target to rem-new mid-recovery!
            *ui.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
                host_id: Some("peer-r5".to_owned()),
                shared_workspace_id: Some("sw-r5".to_owned()),
                thread_id: "rem-new".to_owned(),
                target_local_seq: None,
                generation: 2,
            });
            driver.recovery.update_user_target(
                None,
                None,
                Some((
                    "peer-r5".to_owned(),
                    "rem-new".to_owned(),
                    Some("sw-r5".to_owned()),
                )),
            );
            // Late rem-old arrives -> dropped as stale (no refetch, no model mutation)!
            let old_out = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 3,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: "peer-r5".to_owned(),
                        thread: make_remote_summary("peer-r5", "sw-r5", "rem-old"),
                        snapshot: make_remote_snapshot("rem-old", "m-old"),
                        pending_interactions: Vec::new(),
                        subscription_id: 10,
                    },
                })],
                10,
            );
            assert!(old_out.recovery_commands.is_empty());
            assert!(ui.model.borrow().active_remote_thread.is_none());

            // Timeout on rem-new -> Idle block rejects unsolicited late rem-new!
            let rec_cmd = driver.recovery.build_active_reload_command().expect("cmd");
            driver.recovery.record_command_accepted(&rec_cmd.meta());
            let expired = Instant::now() + RECOVERY_STAGE_TIMEOUT + Duration::from_secs(1);
            assert!(driver.check_recovery_timeout(&ui, expired).is_some());
            assert_eq!(driver.recovery.stage, RecoveryStage::Idle);
            let _ = driver.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 4,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: "peer-r5".to_owned(),
                        thread: make_remote_summary("peer-r5", "sw-r5", "rem-new"),
                        snapshot: make_remote_snapshot("rem-new", "late-idle-rem"),
                        pending_interactions: Vec::new(),
                        subscription_id: 11,
                    },
                })],
                15,
            );
            assert!(
                ui.model.borrow().active_remote_thread.is_none(),
                "abandoned recovery remote open arriving in Idle must be dropped"
            );

            // R2-05 P2-3: Mirror assertion for local active-reload timeout -> Idle drops late
            // unsolicited ThreadSelected(T)!
            let ui_loc = make_test_ui_store(WorkbenchStore::empty_state());
            *ui_loc.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
                host_id: None,
                shared_workspace_id: None,
                thread_id: "thr-idle-block".to_owned(),
                target_local_seq: None,
                generation: 1,
            });
            let mut drv_loc = PumpDriver::new();
            let l1 = drv_loc.process_frames(
                &ui_loc,
                vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
                0,
            );
            drv_loc
                .recovery
                .record_command_accepted(&l1.post_ack_commands[0].meta());
            let s_loc = drv_loc.process_frames(
                &ui_loc,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::InitialStateLoaded(empty_initial_snapshot()),
                })],
                5,
            );
            drv_loc
                .recovery
                .record_command_accepted(&s_loc.recovery_commands[0].meta());
            let expired_loc = Instant::now() + RECOVERY_STAGE_TIMEOUT + Duration::from_secs(1);
            assert!(
                drv_loc
                    .check_recovery_timeout(&ui_loc, expired_loc)
                    .is_some()
            );
            assert_eq!(drv_loc.recovery.stage, RecoveryStage::Idle);
            let _ = drv_loc.process_frames(
                &ui_loc,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 3,
                    event: CoreEvent::ThreadSelected {
                        thread: make_active_thread_store("thr-idle-block").threads.remove(0),
                        tail_page: make_remote_snapshot("thr-idle-block", "late-idle-local"),
                        draft: None,
                        usage: None,
                    },
                })],
                10,
            );
            assert!(
                ui_loc.model.borrow().active_thread_id.is_none(),
                "abandoned recovery local ThreadSelected arriving in Idle must be dropped"
            );
        }

        // 4. R5 §2.3 real `UiIntent::SelectThread` + production hooks A -> B -> A rapid switch
        //    during `AwaitingActiveThreadReload` (remote AND local): Core cancels prior streams
        //    and delivers ONLY the final A reply -> ordinary switch MUST register Accepted via
        //    `recovery_active_reload_meta_hook`, trigger bounded `DropAmbiguousAndRefetch`, and
        //    converge to A body complete + `RecoveryStage::Idle` with NO 6s false timeout!
        {
            // (a) Remote H/A -> H/B -> H/A
            update_ui_preferences(|p| *p = UiPreferences::default());
            let ui = Rc::new(make_test_ui_store(WorkbenchStore::empty_state()));
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let s_c = Rc::clone(&sent);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                s_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }));
            *ui.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
                host_id: Some("peer-aba".to_owned()),
                shared_workspace_id: Some("sw-aba".to_owned()),
                thread_id: "rem-a".to_owned(),
                target_local_seq: None,
                generation: 1,
            });
            let driver = Rc::new(RefCell::new(PumpDriver::new()));
            super::pump::install_driver_recovery_hooks(&driver, &ui, None);

            let lag = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
                0,
            );
            let _ = dispatch_recovery_command(&ui, lag.post_ack_commands[0].clone());
            let snap_out = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::InitialStateLoaded(initial_snapshot_with_peers(&[
                        "peer-aba",
                    ])),
                })],
                1,
            );
            assert_eq!(snap_out.recovery_commands.len(), 1);
            let _ = dispatch_recovery_command(&ui, snap_out.recovery_commands[0].clone());
            assert!(matches!(
                driver.borrow().recovery.stage,
                RecoveryStage::AwaitingActiveThreadReload {
                    target_remote: Some((ref h, ref t, _)),
                    ..
                } if h == "peer-aba" && t == "rem-a"
            ));

            // User rapidly clicks H/B then H/A via real `UiIntent::SelectThread` between pump turns!
            handle_intent(
                &ui,
                UiIntent::SelectThread {
                    host_id: Some("peer-aba".to_owned()),
                    shared_workspace_id: Some("sw-aba".to_owned()),
                    thread_id: "rem-b".to_owned(),
                    target_seq: None,
                },
            );
            handle_intent(
                &ui,
                UiIntent::SelectThread {
                    host_id: Some("peer-aba".to_owned()),
                    shared_workspace_id: Some("sw-aba".to_owned()),
                    thread_id: "rem-a".to_owned(),
                    target_seq: None,
                },
            );
            assert!(matches!(
                driver.borrow().recovery.stage,
                RecoveryStage::AwaitingActiveThreadReload {
                    target_remote: Some((ref h, ref t, _)),
                    ..
                } if h == "peer-aba" && t == "rem-a"
            ));

            // Core cancels first two streams and delivers ONLY final A's RemoteThreadOpened!
            let ambig_out = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 3,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: "peer-aba".to_owned(),
                        thread: make_remote_summary("peer-aba", "sw-aba", "rem-a"),
                        snapshot: make_remote_snapshot("rem-a", "aba-only-a"),
                        pending_interactions: Vec::new(),
                        subscription_id: 901,
                    },
                })],
                2,
            );
            assert_eq!(
                ambig_out.recovery_commands.len(),
                1,
                "R5 §2.3 remote A->B->A: ordinary switch must register Accepted and trigger bounded confirmation refetch"
            );
            assert!(matches!(
                &ambig_out.recovery_commands[0].command,
                UiCommand::OpenRemoteThread {
                    host_id,
                    thread_id,
                    ..
                } if host_id == "peer-aba" && thread_id == "rem-a"
            ));
            let _ = dispatch_recovery_command(&ui, ambig_out.recovery_commands[0].clone());

            // Confirmation reply arrives -> body belongs to A, recovery returns to Idle!
            let done_out = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 4,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: "peer-aba".to_owned(),
                        thread: make_remote_summary("peer-aba", "sw-aba", "rem-a"),
                        snapshot: make_remote_snapshot("rem-a", "aba-confirmed-a"),
                        pending_interactions: Vec::new(),
                        subscription_id: 902,
                    },
                })],
                3,
            );
            assert!(done_out.recovery_commands.is_empty());
            assert_eq!(driver.borrow().recovery.stage, RecoveryStage::Idle);
            assert_eq!(
                sent.borrow()
                    .iter()
                    .filter(|c| matches!(
                        c,
                        UiCommand::OpenRemoteThread { host_id, .. } if host_id == "peer-aba"
                    ))
                    .count(),
                4,
                "initial recovery Open(A) + user Open(B) + user Open(A) + confirmation refetch Open(A)"
            );
            assert!(
                ui.model
                    .borrow()
                    .active_remote_thread
                    .as_ref()
                    .is_some_and(|v| {
                        v.host_id == "peer-aba"
                            && v.summary.thread_id == "rem-a"
                            && v.thread
                                .transcript
                                .iter()
                                .any(|i| i.id() == "aba-confirmed-a")
                    })
            );

            // (b) Local A -> B -> A via real `UiIntent::SelectThread` + production hooks
            update_ui_preferences(|p| *p = UiPreferences::default());
            let mut local_store = make_active_thread_store("thr-loc-a");
            local_store
                .threads
                .push(make_active_thread_store("thr-loc-b").threads.remove(0));
            let ui_l = Rc::new(make_test_ui_store(local_store));
            *ui_l.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
            *ui_l.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
                host_id: None,
                shared_workspace_id: None,
                thread_id: "thr-loc-a".to_owned(),
                target_local_seq: None,
                generation: 1,
            });
            let drv_l = Rc::new(RefCell::new(PumpDriver::new()));
            super::pump::install_driver_recovery_hooks(&drv_l, &ui_l, None);

            let lag_l = drv_l.borrow_mut().process_frames(
                &ui_l,
                vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
                0,
            );
            let _ = dispatch_recovery_command(&ui_l, lag_l.post_ack_commands[0].clone());
            let mut snap_l = empty_initial_snapshot();
            snap_l
                .threads_page
                .threads
                .push(make_active_thread_store("thr-loc-a").threads.remove(0));
            snap_l
                .threads_page
                .threads
                .push(make_active_thread_store("thr-loc-b").threads.remove(0));
            let s_l = drv_l.borrow_mut().process_frames(
                &ui_l,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::InitialStateLoaded(snap_l),
                })],
                1,
            );
            let _ = dispatch_recovery_command(&ui_l, s_l.recovery_commands[0].clone());

            handle_intent(
                &ui_l,
                UiIntent::SelectThread {
                    host_id: None,
                    shared_workspace_id: None,
                    thread_id: "thr-loc-b".to_owned(),
                    target_seq: None,
                },
            );
            handle_intent(
                &ui_l,
                UiIntent::SelectThread {
                    host_id: None,
                    shared_workspace_id: None,
                    thread_id: "thr-loc-a".to_owned(),
                    target_seq: None,
                },
            );
            // Suppose only final ThreadSelected(thr-loc-a) arrives -> bounded confirmation refetch!
            let ambig_l = drv_l.borrow_mut().process_frames(
                &ui_l,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 3,
                    event: CoreEvent::ThreadSelected {
                        thread: make_active_thread_store("thr-loc-a").threads.remove(0),
                        tail_page: make_remote_snapshot("thr-loc-a", "loc-aba-first"),
                        draft: None,
                        usage: None,
                    },
                })],
                2,
            );
            assert_eq!(
                ambig_l.recovery_commands.len(),
                1,
                "R5 §2.3 local A->B->A: ordinary switch must register Accepted and trigger bounded confirmation refetch"
            );
            let _ = dispatch_recovery_command(&ui_l, ambig_l.recovery_commands[0].clone());
            let done_l = drv_l.borrow_mut().process_frames(
                &ui_l,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 4,
                    event: CoreEvent::ThreadSelected {
                        thread: make_active_thread_store("thr-loc-a").threads.remove(0),
                        tail_page: make_remote_snapshot("thr-loc-a", "loc-aba-confirmed"),
                        draft: None,
                        usage: None,
                    },
                })],
                3,
            );
            assert!(done_l.recovery_commands.is_empty());
            assert_eq!(drv_l.borrow().recovery.stage, RecoveryStage::Idle);
            assert!(
                ui_l.model
                    .borrow()
                    .threads
                    .iter()
                    .find(|t| t.id == "thr-loc-a")
                    .is_some_and(|t| t.transcript.iter().any(|i| i.id() == "loc-aba-confirmed"))
            );
        }

        owner.dispose();
    }

    #[test]
    fn r4_r2_06_intra_batch_recovery_target_sync_revocation_removal_archive() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());

        // Test matrix:
        // - event_kind: 0=PairedPeerRevocationUpdated(H), 1=PairedPeerRemoved(H), 2=ThreadArchived(A)
        // - b_mode: 0=B resident, 1=B non-resident, 2=no B (blank NewThread)
        // - reverse_order: false=[PinnedHydrated, Event], true=[Event, PinnedHydrated]
        for event_kind in 0..3u8 {
            for b_mode in 0..3u8 {
                for reverse_order in [false, true] {
                    update_ui_preferences(|p| *p = UiPreferences::default());
                    let is_remote_case = event_kind != 2;

                    let mut prefs = UiPreferences::default();
                    let mut model = WorkbenchStore::empty_state();
                    if is_remote_case {
                        prefs.open_session_tab("remote:peer-h:rem-t".to_owned(), None);
                        if b_mode != 2 {
                            prefs.open_session_tab("local:thr-b".to_owned(), None);
                        }
                        prefs.set_session_tab_active(Some("remote:peer-h:rem-t".to_owned()));
                        model.set_paired_peers(vec![PairedPeerRecord {
                            host_id: "peer-h".to_owned(),
                            display_name: "Peer H".to_owned(),
                            cert_sha256: "fp".to_owned(),
                            endpoints: Vec::new(),
                            relay_url: None,
                            paired_at_ms: 1,
                            revoked: false,
                            updated_at_ms: 1,
                        }]);
                        model.apply_remote_thread_opened_with_pending(
                            "peer-h".to_owned(),
                            make_remote_summary("peer-h", "sw-h", "rem-t"),
                            make_remote_snapshot("rem-t", "m-rt"),
                            Vec::new(),
                            77,
                        );
                    } else {
                        prefs.open_session_tab("local:thr-a".to_owned(), None);
                        if b_mode != 2 {
                            prefs.open_session_tab("local:thr-b".to_owned(), None);
                        }
                        prefs.set_session_tab_active(Some("local:thr-a".to_owned()));
                        model
                            .threads
                            .push(make_active_thread_store("thr-a").threads.remove(0));
                        model.active_thread_id = Some("thr-a".to_owned());
                    }

                    // Ensure PinnedThreadsHydrated stage is always entered even when b_mode == 2
                    // (by pinning an unrelated local thread `thr-pin` if needed, NOT in tabs!).
                    prefs.pinned_threads.insert("local:thr-pin".to_owned());
                    let mut thr_b = make_active_thread_store("thr-b").threads.remove(0);
                    if b_mode == 1 {
                        thr_b.transcript_loaded = false;
                        thr_b.transcript.clear();
                    }
                    if b_mode != 2 {
                        model.threads.push(thr_b.clone());
                    }
                    update_ui_preferences(|p| *p = prefs.clone());

                    let ui = Rc::new(UiStore::new(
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
                    ));
                    let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
                    let s_c = Rc::clone(&sent);
                    *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                        s_c.borrow_mut().push(cmd);
                        Ok(SendDisposition::Queued)
                    }));
                    *ui.latest_selection.borrow_mut() = Some(if is_remote_case {
                        LatestSelectionTarget::Thread {
                            host_id: Some("peer-h".to_owned()),
                            shared_workspace_id: Some("sw-h".to_owned()),
                            thread_id: "rem-t".to_owned(),
                            target_local_seq: None,
                            generation: 1,
                        }
                    } else {
                        LatestSelectionTarget::Thread {
                            host_id: None,
                            shared_workspace_id: None,
                            thread_id: "thr-a".to_owned(),
                            target_local_seq: None,
                            generation: 1,
                        }
                    });

                    // Wire recovery_target_hook identically to spawn_event_pump (borrowing driver
                    // during process_frames makes try_borrow_mut fail, reproducing the exact R4 bug!).
                    let driver = Rc::new(RefCell::new(PumpDriver::new()));
                    {
                        let drv_t = Rc::clone(&driver);
                        let ui_w = Rc::downgrade(&ui);
                        *ui.recovery_target_hook.borrow_mut() =
                            Some(Rc::new(move |loc, loc_seq, rem| {
                                if let Ok(mut drv) = drv_t.try_borrow_mut() {
                                    drv.recovery.update_user_target(loc, loc_seq, rem);
                                    if let Some(u) = ui_w.upgrade() {
                                        *u.pending_recovery_target.borrow_mut() = None;
                                    }
                                }
                            }));
                    }
                    {
                        let drv_acc = Rc::clone(&driver);
                        *ui.recovery_accepted_hook.borrow_mut() = Some(Rc::new(move |meta| {
                            if let Ok(mut drv) = drv_acc.try_borrow_mut() {
                                drv.recovery.record_command_accepted(meta);
                            }
                        }));
                    }

                    // Advance recovery to `AwaitingPinnedHydration`.
                    let lag = driver.borrow_mut().process_frames(
                        &ui,
                        vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
                        0,
                    );
                    driver
                        .borrow_mut()
                        .recovery
                        .record_command_accepted(&lag.post_ack_commands[0].meta());

                    let mut snap = empty_initial_snapshot();
                    if is_remote_case {
                        snap.paired_peers.push(PairedPeerRecord {
                            host_id: "peer-h".to_owned(),
                            display_name: "Peer H".to_owned(),
                            cert_sha256: "fp".to_owned(),
                            endpoints: Vec::new(),
                            relay_url: None,
                            paired_at_ms: 1,
                            revoked: false,
                            updated_at_ms: 1,
                        });
                    } else {
                        snap.threads_page
                            .threads
                            .push(make_active_thread_store("thr-a").threads.remove(0));
                    }
                    if b_mode != 2 {
                        snap.threads_page.threads.push(thr_b.clone());
                    }
                    let init_out = driver.borrow_mut().process_frames(
                        &ui,
                        vec![SubscriberFrame::Event(SequencedEvent {
                            seq: 10,
                            event: CoreEvent::InitialStateLoaded(snap),
                        })],
                        5,
                    );
                    assert!(matches!(
                        driver.borrow().recovery.stage,
                        RecoveryStage::AwaitingPinnedHydration { .. }
                    ));
                    driver
                        .borrow_mut()
                        .recovery
                        .record_command_accepted(&init_out.recovery_commands[0].meta());

                    // Build the single-batch pair of frames!
                    let hydrated_ev = CoreEvent::PinnedThreadsHydrated {
                        threads: vec![make_active_thread_store("thr-pin").threads.remove(0)],
                    };
                    let removal_ev = match event_kind {
                        0 => CoreEvent::PairedPeerRevocationUpdated {
                            host_id: "peer-h".to_owned(),
                            revoked: true,
                            peers: vec![PairedPeerRecord {
                                host_id: "peer-h".to_owned(),
                                display_name: "Peer H".to_owned(),
                                cert_sha256: "fp".to_owned(),
                                endpoints: Vec::new(),
                                relay_url: None,
                                paired_at_ms: 1,
                                revoked: true,
                                updated_at_ms: 2,
                            }],
                        },
                        1 => CoreEvent::PairedPeerRemoved {
                            host_id: "peer-h".to_owned(),
                            peers: Vec::new(),
                        },
                        _ => CoreEvent::ThreadArchived {
                            root_thread_id: "thr-a".to_owned(),
                            archived_thread_ids: vec!["thr-a".to_owned()],
                            archived_threads: Vec::new(),
                            native_archive_synced_count: 1,
                        },
                    };
                    let batch_frames = if reverse_order {
                        vec![
                            SubscriberFrame::Event(SequencedEvent {
                                seq: 11,
                                event: removal_ev,
                            }),
                            SubscriberFrame::Event(SequencedEvent {
                                seq: 12,
                                event: hydrated_ev,
                            }),
                        ]
                    } else {
                        vec![
                            SubscriberFrame::Event(SequencedEvent {
                                seq: 11,
                                event: hydrated_ev,
                            }),
                            SubscriberFrame::Event(SequencedEvent {
                                seq: 12,
                                event: removal_ev,
                            }),
                        ]
                    };

                    // Process batch under RefCell borrow (mirrors spawn_event_pump!).
                    let out = driver.borrow_mut().process_frames(&ui, batch_frames, 10);

                    // Dispatch output commands exactly as spawn_event_pump does!
                    for rcmd in &out.recovery_commands {
                        if driver.borrow().recovery.is_command_valid(rcmd) {
                            let _ = dispatch_recovery_command(&ui, rcmd.clone());
                        }
                    }
                    for cmd in &out.commands {
                        let _ = dispatch_core_command(&ui, cmd.clone());
                    }

                    // 1. ZERO old target commands in BOTH outcome AND actual sent channel!
                    let has_stale_old = |cmd: &UiCommand| {
                        if is_remote_case {
                            matches!(cmd, UiCommand::OpenRemoteThread { host_id, .. } if host_id == "peer-h")
                        } else {
                            matches!(cmd, UiCommand::SelectThread { thread_id, .. } if thread_id == "thr-a")
                        }
                    };
                    assert!(
                        !out.recovery_commands
                            .iter()
                            .any(|rc| has_stale_old(&rc.command))
                            && !out.commands.iter().any(has_stale_old)
                            && !sent.borrow().iter().any(has_stale_old),
                        "case ({event_kind},{b_mode},{reverse_order}): stale old target MUST be 0 in outcome & sent!"
                    );

                    // 2. Verify all 6 surfaces + exact load count + clean recovery completion!
                    let b_loads_sent = sent
                        .borrow()
                        .iter()
                        .filter(|c| matches!(c, UiCommand::SelectThread { thread_id, .. } if thread_id == "thr-b"))
                        .count();
                    if b_mode == 2 {
                        // No B -> blank NewThread & Idle immediately, 0 loads!
                        assert_eq!(b_loads_sent, 0);
                        assert_eq!(driver.borrow().recovery.stage, RecoveryStage::Idle);
                        assert_eq!(ui.session_tabs.borrow().active_tab, None);
                        assert_eq!(current_ui_preferences().session_tab_active, None);
                        assert_eq!(ui.model.borrow().active_thread_id, None);
                        assert!(ui.model.borrow().active_remote_thread.is_none());
                        assert!(matches!(
                            &*ui.latest_selection.borrow(),
                            Some(LatestSelectionTarget::NewThread { host_id: None, .. })
                        ));
                    } else {
                        assert_eq!(
                            ui.session_tabs.borrow().active_tab.as_deref(),
                            Some("local:thr-b")
                        );
                        assert_eq!(
                            current_ui_preferences().session_tab_active.as_deref(),
                            Some("local:thr-b")
                        );
                        assert_eq!(ui.model.borrow().active_thread_id.as_deref(), Some("thr-b"));
                        assert!(ui.model.borrow().active_remote_thread.is_none());
                        assert!(matches!(
                            &*ui.latest_selection.borrow(),
                            Some(LatestSelectionTarget::Thread {
                                host_id: None,
                                thread_id,
                                ..
                            }) if thread_id == "thr-b"
                        ));
                        assert!(ui.model.borrow().session_tab_thread_ids.contains("thr-b"));

                        if b_mode == 1 || reverse_order {
                            assert_eq!(
                                b_loads_sent, 1,
                                "case ({event_kind},{b_mode},{reverse_order}): SelectThread(B) must be sent EXACTLY ONCE"
                            );
                            // Deliver ThreadSelected(B) -> finishes recovery cleanly to Idle!
                            let _ = driver.borrow_mut().process_frames(
                                &ui,
                                vec![SubscriberFrame::Event(SequencedEvent {
                                    seq: 13,
                                    event: CoreEvent::ThreadSelected {
                                        thread: make_active_thread_store("thr-b").threads.remove(0),
                                        tail_page: make_remote_snapshot("thr-b", "m-b-rec"),
                                        draft: None,
                                        usage: None,
                                    },
                                })],
                                15,
                            );
                            assert_eq!(driver.borrow().recovery.stage, RecoveryStage::Idle);
                        } else {
                            // [Hydrated, Event] with already-resident B -> 0 redundant loads & Idle!
                            assert_eq!(b_loads_sent, 0);
                            assert_eq!(driver.borrow().recovery.stage, RecoveryStage::Idle);
                        }
                    }
                }
            }
        }

        // R2-06 P2-2: Duplicate `notify_recovery_target` for the EXACT SAME active reload target
        // must neither prematurely finish an accepted `AwaitingActiveThreadReload` nor re-emit a
        // duplicate recovery `SelectThread` command!
        {
            update_ui_preferences(|p| *p = UiPreferences::default());
            let ui_dup = make_test_ui_store(make_active_thread_store("thr-same"));
            ui_dup.model.borrow_mut().threads[0].transcript_loaded = true;
            *ui_dup.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
                host_id: None,
                shared_workspace_id: None,
                thread_id: "thr-same".to_owned(),
                target_local_seq: None,
                generation: 1,
            });
            let mut drv_dup = PumpDriver::new();
            let l_out = drv_dup.process_frames(
                &ui_dup,
                vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
                0,
            );
            drv_dup
                .recovery
                .record_command_accepted(&l_out.post_ack_commands[0].meta());
            let mut snap_dup = empty_initial_snapshot();
            let mut thr_same_unloaded = make_active_thread_store("thr-same").threads.remove(0);
            thr_same_unloaded.transcript_loaded = false;
            thr_same_unloaded.transcript.clear();
            snap_dup.threads_page.threads.push(thr_same_unloaded);
            let snap_out = drv_dup.process_frames(
                &ui_dup,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::InitialStateLoaded(snap_dup),
                })],
                1,
            );
            assert!(matches!(
                drv_dup.recovery.stage,
                RecoveryStage::AwaitingActiveThreadReload {
                    target_local_thread: Some(ref tid),
                    target_remote: None,
                    ..
                } if tid == "thr-same"
            ));
            assert_eq!(snap_out.recovery_commands.len(), 1);
            drv_dup
                .recovery
                .record_command_accepted(&snap_out.recovery_commands[0].meta());
            // Re-seed resident model entry so a buggy duplicate notification would mistakenly
            // trigger `complete_active_reload_already_resident()`.
            ui_dup.model.borrow_mut().threads = make_active_thread_store("thr-same").threads;
            ui_dup.model.borrow_mut().threads[0].transcript_loaded = true;
            // Verify BOTH the intra-batch `consume_pending_recovery_target_in_batch` path AND
            // a subsequent `process_frames` tick against duplicate same-target notification.
            ui_dup.notify_recovery_target(Some("thr-same".to_owned()), None, None);
            let mut dup_effects = Vec::new();
            let mut dup_batch_out = PumpStepOutcome::default();
            drv_dup.consume_pending_recovery_target_in_batch(
                &ui_dup,
                &mut dup_effects,
                &mut dup_batch_out,
            );
            assert!(
                matches!(
                    drv_dup.recovery.stage,
                    RecoveryStage::AwaitingActiveThreadReload {
                        target_local_thread: Some(ref tid),
                        target_remote: None,
                        ..
                    } if tid == "thr-same"
                ),
                "duplicate same-target intra-batch notification must NOT prematurely end active reload"
            );
            assert!(
                dup_batch_out.recovery_commands.is_empty(),
                "duplicate same-target intra-batch notification must NOT emit duplicate recovery SelectThread"
            );
            ui_dup.notify_recovery_target(Some("thr-same".to_owned()), None, None);
            let dup_out = drv_dup.process_frames(&ui_dup, vec![], 2);
            assert!(
                matches!(
                    drv_dup.recovery.stage,
                    RecoveryStage::AwaitingActiveThreadReload {
                        target_local_thread: Some(ref tid),
                        target_remote: None,
                        ..
                    } if tid == "thr-same"
                ),
                "duplicate same-target notification must NOT prematurely end active reload"
            );
            assert!(
                dup_out.recovery_commands.is_empty(),
                "duplicate same-target notification must NOT emit duplicate recovery SelectThread"
            );
        }

        // R5 §2.4 real backpressure + batch-tail retry + timer retry across all 3 removal kinds
        // (`PairedPeerRevocationUpdated`, `PairedPeerRemoved`, `ThreadArchived` with both
        // `SelectThread` and `SelectThreadAtSeq`), while preserving an unrelated queued command!
        // case_kind:
        //   0 = Revocation (ordinary OpenRemoteThread(H,T) backpressured)
        //   1 = Removal    (ordinary OpenRemoteThread(H,T) backpressured)
        //   2 = Archive    (ordinary SelectThread(A) backpressured)
        //   3 = Archive    (ordinary SelectThreadAtSeq(A, 12) backpressured)
        for case_kind in 0..4u8 {
            for b_resident in [true, false] {
                update_ui_preferences(|p| *p = UiPreferences::default());
                let is_remote = case_kind < 2;
                let mut prefs = UiPreferences::default();
                let mut model = WorkbenchStore::empty_state();
                if is_remote {
                    prefs.open_session_tab("remote:peer-bp:rem-bp".to_owned(), None);
                    prefs.open_session_tab("local:thr-bp-b".to_owned(), None);
                    prefs.set_session_tab_active(Some("remote:peer-bp:rem-bp".to_owned()));
                    model.set_paired_peers(vec![PairedPeerRecord {
                        host_id: "peer-bp".to_owned(),
                        display_name: "Peer BP".to_owned(),
                        cert_sha256: "fp".to_owned(),
                        endpoints: Vec::new(),
                        relay_url: None,
                        paired_at_ms: 1,
                        revoked: false,
                        updated_at_ms: 1,
                    }]);
                } else {
                    prefs.open_session_tab("local:thr-bp-a".to_owned(), None);
                    prefs.open_session_tab("local:thr-bp-b".to_owned(), None);
                    prefs.set_session_tab_active(Some("local:thr-bp-a".to_owned()));
                    model
                        .threads
                        .push(make_active_thread_store("thr-bp-a").threads.remove(0));
                    model.active_thread_id = Some("thr-bp-a".to_owned());
                }
                prefs.pinned_threads.insert("local:thr-bp-pin".to_owned());
                let mut thr_b = make_active_thread_store("thr-bp-b").threads.remove(0);
                if !b_resident {
                    thr_b.transcript_loaded = false;
                    thr_b.transcript.clear();
                }
                model.threads.push(thr_b.clone());
                update_ui_preferences(|p| *p = prefs.clone());

                let ui = Rc::new(UiStore::new(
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
                ));
                let channel_full = Rc::new(Cell::new(false));
                let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
                let cf = Rc::clone(&channel_full);
                let s_c = Rc::clone(&sent);
                *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                    if cf.get() {
                        Err(CommandSendError::Backpressure {
                            command: Box::new(cmd),
                            capacity: 1,
                        })
                    } else {
                        s_c.borrow_mut().push(cmd);
                        Ok(SendDisposition::Queued)
                    }
                }));
                let driver = Rc::new(RefCell::new(PumpDriver::new()));
                super::pump::install_driver_recovery_hooks(&driver, &ui, None);

                // Advance recovery to `AwaitingPinnedHydration`.
                let lag = driver.borrow_mut().process_frames(
                    &ui,
                    vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
                    0,
                );
                let _ = dispatch_recovery_command(&ui, lag.post_ack_commands[0].clone());
                let mut snap = empty_initial_snapshot();
                if is_remote {
                    snap.paired_peers.push(PairedPeerRecord {
                        host_id: "peer-bp".to_owned(),
                        display_name: "Peer BP".to_owned(),
                        cert_sha256: "fp".to_owned(),
                        endpoints: Vec::new(),
                        relay_url: None,
                        paired_at_ms: 1,
                        revoked: false,
                        updated_at_ms: 1,
                    });
                } else {
                    snap.threads_page
                        .threads
                        .push(make_active_thread_store("thr-bp-a").threads.remove(0));
                }
                snap.threads_page.threads.push(thr_b.clone());
                let init_out = driver.borrow_mut().process_frames(
                    &ui,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: 10,
                        event: CoreEvent::InitialStateLoaded(snap),
                    })],
                    1,
                );
                assert!(matches!(
                    driver.borrow().recovery.stage,
                    RecoveryStage::AwaitingPinnedHydration { .. }
                ));
                let _ = dispatch_recovery_command(&ui, init_out.recovery_commands[0].clone());
                sent.borrow_mut().clear();

                // Simulate FULL command channel during `AwaitingPinnedHydration`:
                // 1) User clicks old target -> ordinary navigation command hits real Backpressure!
                // 2) An unrelated mutating/config command also hits Backpressure to verify FIFO
                //    preservation!
                channel_full.set(true);
                match case_kind {
                    0 | 1 => handle_intent(
                        &ui,
                        UiIntent::SelectThread {
                            host_id: Some("peer-bp".to_owned()),
                            shared_workspace_id: Some("sw-bp".to_owned()),
                            thread_id: "rem-bp".to_owned(),
                            target_seq: None,
                        },
                    ),
                    2 => handle_intent(
                        &ui,
                        UiIntent::SelectThread {
                            host_id: None,
                            shared_workspace_id: None,
                            thread_id: "thr-bp-a".to_owned(),
                            target_seq: None,
                        },
                    ),
                    _ => handle_intent(
                        &ui,
                        UiIntent::SelectThread {
                            host_id: None,
                            shared_workspace_id: None,
                            thread_id: "thr-bp-a".to_owned(),
                            target_seq: Some(12),
                        },
                    ),
                }
                let _ =
                    dispatch_core_command(&ui, UiCommand::SetBackgroundHostMode { enabled: true });
                assert_eq!(ui.pending_backpressure.borrow().len(), 2);
                assert!(ui.pending_backpressure.borrow()[0].recovery.is_none());
                assert!(ui.pending_backpressure.borrow()[0].read_track.is_none());

                // Deliver single batch `[PinnedThreadsHydrated, Revocation/Removal/Archive]`!
                let removal_ev = match case_kind {
                    0 => CoreEvent::PairedPeerRevocationUpdated {
                        host_id: "peer-bp".to_owned(),
                        revoked: true,
                        peers: vec![PairedPeerRecord {
                            host_id: "peer-bp".to_owned(),
                            display_name: "Peer BP".to_owned(),
                            cert_sha256: "fp".to_owned(),
                            endpoints: Vec::new(),
                            relay_url: None,
                            paired_at_ms: 1,
                            revoked: true,
                            updated_at_ms: 2,
                        }],
                    },
                    1 => CoreEvent::PairedPeerRemoved {
                        host_id: "peer-bp".to_owned(),
                        peers: Vec::new(),
                    },
                    _ => CoreEvent::ThreadArchived {
                        root_thread_id: "thr-bp-a".to_owned(),
                        archived_thread_ids: vec!["thr-bp-a".to_owned()],
                        archived_threads: Vec::new(),
                        native_archive_synced_count: 1,
                    },
                };
                let out = driver.borrow_mut().process_frames(
                    &ui,
                    vec![
                        SubscriberFrame::Event(SequencedEvent {
                            seq: 11,
                            event: CoreEvent::PinnedThreadsHydrated {
                                threads: vec![
                                    make_active_thread_store("thr-bp-pin").threads.remove(0),
                                ],
                            },
                        }),
                        SubscriberFrame::Event(SequencedEvent {
                            seq: 12,
                            event: removal_ev,
                        }),
                    ],
                    2,
                );

                // Capacity recovers BEFORE batch-tail dispatch & retry (exact spawn_event_pump flow)!
                channel_full.set(false);
                for rcmd in &out.recovery_commands {
                    if driver.borrow().recovery.is_command_valid(rcmd) {
                        let _ = dispatch_recovery_command(&ui, rcmd.clone());
                    }
                }
                for cmd in &out.commands {
                    let _ = dispatch_core_command(&ui, cmd.clone());
                }
                // Production batch-tail retry + subsequent timer retry!
                let _ = retry_backpressured_commands(&ui);
                let _ = retry_backpressured_commands(&ui);

                let is_stale_old = |cmd: &UiCommand| {
                    if is_remote {
                        matches!(cmd, UiCommand::OpenRemoteThread { host_id, .. } if host_id == "peer-bp")
                    } else {
                        matches!(
                            cmd,
                            UiCommand::SelectThread { thread_id, .. }
                                | UiCommand::SelectThreadAtSeq { thread_id, .. }
                                if thread_id == "thr-bp-a"
                        )
                    }
                };
                assert!(
                    !out.recovery_commands
                        .iter()
                        .any(|rc| is_stale_old(&rc.command))
                        && !out.commands.iter().any(is_stale_old)
                        && !ui
                            .pending_backpressure
                            .borrow()
                            .iter()
                            .any(|e| is_stale_old(&e.command))
                        && !sent.borrow().iter().any(is_stale_old),
                    "R5 §2.4 (case={case_kind}, b_res={b_resident}): stale backpressured navigation MUST be 0 in output, queue, and sent!"
                );
                assert!(
                    ui.in_flight_remote_opens.borrow().is_empty(),
                    "revoked/removed in_flight_remote_opens must be cleaned"
                );
                assert_eq!(
                    sent.borrow()
                        .iter()
                        .filter(|c| matches!(c, UiCommand::SetBackgroundHostMode { enabled: true }))
                        .count(),
                    1,
                    "unrelated queued write/config command must remain preserved and sent strictly once"
                );
                let b_loads = sent
                    .borrow()
                    .iter()
                    .filter(|c| matches!(c, UiCommand::SelectThread { thread_id, .. } if thread_id == "thr-bp-b"))
                    .count();
                if b_resident {
                    assert_eq!(b_loads, 0);
                    assert_eq!(driver.borrow().recovery.stage, RecoveryStage::Idle);
                } else {
                    assert_eq!(b_loads, 1);
                    let _ = driver.borrow_mut().process_frames(
                        &ui,
                        vec![SubscriberFrame::Event(SequencedEvent {
                            seq: 13,
                            event: CoreEvent::ThreadSelected {
                                thread: make_active_thread_store("thr-bp-b").threads.remove(0),
                                tail_page: make_remote_snapshot("thr-bp-b", "m-bp-b"),
                                draft: None,
                                usage: None,
                            },
                        })],
                        3,
                    );
                    assert_eq!(driver.borrow().recovery.stage, RecoveryStage::Idle);
                }
            }
        }

        // R-205f P2-1: when `paired_peers` has not finished loading yet (empty at startup), a
        // backpressured ordinary `OpenRemoteThread` whose `latest_selection` still targets `(H,T)`
        // MUST NOT be falsely pruned on retry!
        {
            update_ui_preferences(|p| *p = UiPreferences::default());
            let ui_early = make_test_ui_store(WorkbenchStore::empty_state());
            assert!(ui_early.model.borrow().paired_peers.is_empty());
            let channel_full = Rc::new(Cell::new(true));
            let sent_early = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let cf = Rc::clone(&channel_full);
            let se = Rc::clone(&sent_early);
            *ui_early.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if cf.get() {
                    Err(CommandSendError::Backpressure {
                        command: Box::new(cmd),
                        capacity: 1,
                    })
                } else {
                    se.borrow_mut().push(cmd);
                    Ok(SendDisposition::Queued)
                }
            }));
            handle_intent(
                &ui_early,
                UiIntent::SelectThread {
                    host_id: Some("peer-early".to_owned()),
                    shared_workspace_id: Some("sw-early".to_owned()),
                    thread_id: "rem-early".to_owned(),
                    target_seq: None,
                },
            );
            assert_eq!(ui_early.pending_backpressure.borrow().len(), 1);
            channel_full.set(false);
            assert_eq!(retry_backpressured_commands(&ui_early), 1);
            assert!(matches!(
                sent_early.borrow().as_slice(),
                [UiCommand::OpenRemoteThread {
                    host_id,
                    thread_id,
                    ..
                }] if host_id == "peer-early" && thread_id == "rem-early"
            ));
        }

        owner.dispose();
    }

    #[test]
    fn r4_prep_e_same_key_reregister_invalidation_generation_guard() {
        let _latency_guard = LatencyTestGuard::acquire();
        let mut tracker = GhostPresentTracker::new("workbench");
        let k = GhostPresentKey {
            owner: "thr-prep-e-r4".to_owned(),
            draft_rev: 1,
            round: 1,
            candidate_index: 0,
            selection_utf16: 6,
            layout_rev: 1,
        };

        // 1. Confirm frame 10 under gen0 -> register same K -> blur -> refocus -> re-register EXACT
        //    SAME K -> pre-blur old frame 11 (gen0) arrives FIRST -> MUST reject -> new frame 11
        //    (gen1) arrives NEXT -> MUST pass immediately (zero dropped frames)!
        tracker.mark_candidate_pending(k.clone());
        let gen0 = tracker.invalidation_generation();
        assert!(tracker.confirm_presented(GhostPresentReceipt {
            key: k.clone(),
            window_id: "workbench".to_owned(),
            frame_id: 10,
            invalidation_generation: gen0,
            presented_at: Instant::now(),
        }));
        assert!(tracker.is_presented(&k));

        tracker.mark_candidate_pending(k.clone());
        tracker.invalidate_on_window_blur();
        let gen1 = tracker.invalidation_generation();
        assert!(gen1 > gen0);
        tracker.set_window_active(true);
        // Re-register EXACT SAME key K before old frame 11 arrives!
        tracker.mark_candidate_pending(k.clone());

        assert!(
            !tracker.confirm_presented(GhostPresentReceipt {
                key: k.clone(),
                window_id: "workbench".to_owned(),
                frame_id: 11,
                invalidation_generation: gen0,
                presented_at: Instant::now(),
            }),
            "pre-blur frame 11 with stale invalidation_generation must be rejected even with identical key K"
        );
        assert!(!tracker.is_presented(&k));

        assert!(
            tracker.confirm_presented(GhostPresentReceipt {
                key: k.clone(),
                window_id: "workbench".to_owned(),
                frame_id: 11,
                invalidation_generation: gen1,
                presented_at: Instant::now(),
            }),
            "post-refocus frame 11 with new invalidation_generation must pass immediately"
        );
        assert!(tracker.is_presented(&k));
        assert!(tracker.is_presented_for(&k, "workbench", 11));

        // 2. Occlusion -> unocclude -> same-key re-register -> stale frame 12 (gen1) rejected ->
        //    fresh frame 12 (gen2) passes immediately!
        tracker.set_window_occluded(true);
        let gen2 = tracker.invalidation_generation();
        assert!(gen2 > gen1);
        tracker.set_window_occluded(false);
        tracker.mark_candidate_pending(k.clone());

        assert!(!tracker.confirm_presented(GhostPresentReceipt {
            key: k.clone(),
            window_id: "workbench".to_owned(),
            frame_id: 12,
            invalidation_generation: gen1,
            presented_at: Instant::now(),
        }));
        assert!(!tracker.is_presented(&k));
        assert!(tracker.confirm_presented(GhostPresentReceipt {
            key: k.clone(),
            window_id: "workbench".to_owned(),
            frame_id: 12,
            invalidation_generation: gen2,
            presented_at: Instant::now(),
        }));
        assert!(tracker.is_presented(&k));

        // 3. Window switch -> switch back -> same-key re-register -> stale frame 13 (gen2)
        //    rejected -> fresh frame 13 (gen_back) passes immediately!
        tracker.set_expected_window_id("workbench-other");
        tracker.set_expected_window_id("workbench");
        let gen_back = tracker.invalidation_generation();
        assert!(gen_back > gen2);
        tracker.mark_candidate_pending(k.clone());

        assert!(!tracker.confirm_presented(GhostPresentReceipt {
            key: k.clone(),
            window_id: "workbench".to_owned(),
            frame_id: 13,
            invalidation_generation: gen2,
            presented_at: Instant::now(),
        }));
        assert!(!tracker.is_presented(&k));
        assert!(tracker.confirm_presented(GhostPresentReceipt {
            key: k.clone(),
            window_id: "workbench".to_owned(),
            frame_id: 13,
            invalidation_generation: gen_back,
            presented_at: Instant::now(),
        }));
        assert!(tracker.is_presented(&k));
    }

    #[test]
    fn r4_r2_03_known_open_origin_and_typed_verification_notice() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());

        let mk_remote_payload =
            |host: &str, sw: &str, key: &str, text: &str, ver: u64| SendDraftPayload {
                workspace_id: String::new(),
                thread_id: None,
                remote_host_id: Some(host.to_owned()),
                remote_shared_workspace_id: Some(sw.to_owned()),
                content: text.to_owned(),
                harness: HarnessKind::Codex,
                model_id: None,
                thinking_level: None,
                references: Vec::new(),
                annotations: Vec::new(),
                images: Vec::new(),
                files: Vec::new(),
                request_next_prompts: false,
                draft_key: key.to_owned(),
                draft_version: ver,
                submit_source: DraftSubmitSource::Direct,
            };

        // 1. R6 §2.1 exact counterexample across ALL 3 known-open origins:
        //    origin_kind 0 = click (`UiIntent::SelectThread`)
        //    origin_kind 1 = session tab switch (`UiIntent::SwitchSessionTab`)
        //    origin_kind 2 = recovery open (`dispatch_recovery_command`)
        for origin_kind in 0..3u8 {
            update_ui_preferences(|p| *p = UiPreferences::default());
            let ui = make_test_ui_store(make_active_thread_store("thr-r6-base"));
            let creates = Rc::new(Cell::new(0usize));
            let c_cnt = Rc::clone(&creates);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if matches!(cmd, UiCommand::CreateRemoteThread { .. }) {
                    c_cnt.set(c_cnt.get() + 1);
                }
                Ok(SendDisposition::Queued)
            }));
            let mut drv = PumpDriver::new();
            let mut seq = 0u64;
            let mut next_seq = || {
                seq += 1;
                seq
            };
            let host = "peer-r6-03";
            let sw = "sw-r6-03";
            let rkey = WorkbenchStore::remote_new_thread_draft_key(host, sw);

            // Seed page 0 (U is NOT in page 0 preexisting).
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteHostThreadsLoaded(
                        workbench_core::peer::RemoteHostThreadsPage {
                            host_id: host.to_owned(),
                            shared_workspace_id: Some(sw.to_owned()),
                            search: String::new(),
                            threads: vec![make_remote_summary(host, sw, "rem-p0-old")],
                            next_cursor: Some("p2".to_owned()),
                            has_more: true,
                            is_append: false,
                            shared_workspaces: None,
                        },
                    ),
                })],
                1,
            );

            // Submit X (v1) -> accepted -> Lagged recovery finishes without X -> ExpiredAwaitingVerification -> finish X.
            handle_intent(
                &ui,
                UiIntent::NewThread {
                    workspace_id: None,
                    harness: Some(HarnessKind::Codex),
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                },
            );
            let v1_0 = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(v1_0),
                    mutation: DraftMutation::SetText("r6-x-v1".to_owned()),
                },
            );
            let v1 = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, "r6-x-v1", v1)),
            );
            assert_eq!(creates.get(), 1);
            std::thread::sleep(Duration::from_millis(2));
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Lagged {
                    missed_from_seq: next_seq(),
                }],
                2,
            );
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::InitialStateLoaded(initial_snapshot_with_peers(&[host])),
                })],
                3,
            );
            assert!(
                ui.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.is_expired_awaiting_verification())
            );
            assert!(ui.finish_expired_pending_create_verification());
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(1)
            );

            // Page 2 loads older thread U (not in X's page 0 preexisting set).
            let u_id = format!("rem-p2-u-{origin_kind}");
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteHostThreadsLoaded(
                        workbench_core::peer::RemoteHostThreadsPage {
                            host_id: host.to_owned(),
                            shared_workspace_id: Some(sw.to_owned()),
                            search: String::new(),
                            threads: vec![make_remote_summary(host, sw, &u_id)],
                            next_cursor: None,
                            has_more: false,
                            is_append: true,
                            shared_workspaces: None,
                        },
                    ),
                })],
                4,
            );
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(1)
            );
            // Typed verification reminder must be recorded for `(host, sw)`.
            assert_eq!(
                ui.transient.borrow().remote_create_verification_notice,
                Some((host.to_owned(), sw.to_owned()))
            );

            // Trigger known open of U via click / tab switch / recovery dispatch.
            match origin_kind {
                0 => handle_intent(
                    &ui,
                    UiIntent::SelectThread {
                        host_id: Some(host.to_owned()),
                        shared_workspace_id: Some(sw.to_owned()),
                        thread_id: u_id.clone(),
                        target_seq: None,
                    },
                ),
                1 => {
                    let tab_key = format!("remote:{host}:{u_id}");
                    assert!(ui.open_and_activate_session_tab(tab_key.clone()));
                    handle_intent(&ui, UiIntent::SwitchSessionTab { tab_key });
                }
                _ => {
                    let rcmd = RecoveryCommand {
                        generation: 1,
                        target: RecoveryTarget::RemoteThread {
                            host_id: host.to_owned(),
                            thread_id: u_id.clone(),
                        },
                        command: UiCommand::OpenRemoteThread {
                            host_id: host.to_owned(),
                            thread_id: u_id.clone(),
                            shared_workspace_id: Some(sw.to_owned()),
                            tail_limit: 50,
                            stream_queue_capacity: None,
                        },
                    };
                    assert!(dispatch_recovery_command(&ui, rcmd).is_ok());
                }
            }
            assert!(
                ui.in_flight_remote_opens
                    .borrow()
                    .contains(&(host.to_owned(), u_id.clone())),
                "origin={origin_kind}: known open must register in_flight_remote_opens"
            );

            // BEFORE U's RemoteThreadOpened arrives, user switches back to NewThread(H, W)!
            handle_intent(
                &ui,
                UiIntent::NewThread {
                    workspace_id: None,
                    harness: Some(HarnessKind::Codex),
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                },
            );
            let sel_before_u = ui.latest_selection.borrow().clone();

            // Deliver RemoteThreadOpened(U) while selection is already NewThread!
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, &u_id),
                        snapshot: make_remote_snapshot(&u_id, "m-u-reply"),
                        pending_interactions: Vec::new(),
                        subscription_id: 600 + u64::from(origin_kind),
                    },
                })],
                5,
            );
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(1),
                "R6 §2.1 (origin={origin_kind}): switched-away known open of U MUST NOT pop unresolved X!"
            );
            assert!(!ui.is_reconciled_expired_remote_id(host, sw, &u_id));
            assert_eq!(*ui.latest_selection.borrow(), sel_before_u);
            assert!(ui.model.borrow().active_remote_thread.is_none());

            // Edit v2 (dirty, no DraftSaved yet) and submit Y -> MUST be tainted_at_creation == true!
            let v2_0 = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(v2_0),
                    mutation: DraftMutation::SetText("r6-y-v2-protected".to_owned()),
                },
            );
            let v2 = ui.model.borrow().draft_version_for(Some(&rkey));
            ui.mark_draft_dirty(rkey.clone(), v2);
            ui.confirmed_draft_versions.borrow_mut().remove(&rkey);
            let sel_y = ui.latest_selection.borrow().clone();

            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, "r6-y-v2-protected", v2)),
            );
            assert_eq!(creates.get(), 2);
            assert!(
                ui.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.is_accepted() && p.tainted_at_creation),
                "origin={origin_kind}: Y must be tainted_at_creation == true"
            );

            // Late X arrives FIRST -> MUST NOT claim Y, clear v2, write DraftSaved, or hijack view!
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-r6-late-x"),
                        snapshot: make_remote_snapshot("rem-r6-late-x", "m-late-x"),
                        pending_interactions: Vec::new(),
                        subscription_id: 610 + u64::from(origin_kind),
                    },
                })],
                6,
            );
            assert_eq!(
                ui.model.borrow().draft_payload_for(Some(&rkey)).text,
                "r6-y-v2-protected"
            );
            assert_eq!(ui.dirty_draft_owners.borrow().get(&rkey).copied(), Some(v2));
            assert!(ui.confirmed_draft_versions.borrow().get(&rkey).is_none());
            assert_eq!(*ui.latest_selection.borrow(), sel_y);
            assert!(ui.model.borrow().active_remote_thread.is_none());

            // Y fails -> clears Y slot while v2 text, dirty marker, no false DraftSaved, and view stay intact!
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::Error {
                        operation: format!("CreateRemoteThread({host}/{sw})"),
                        message: "Y failed".to_owned(),
                    },
                })],
                7,
            );
            assert!(ui.pending_thread_create.borrow().is_none());
            assert_eq!(
                ui.model.borrow().draft_payload_for(Some(&rkey)).text,
                "r6-y-v2-protected"
            );
            assert_eq!(ui.dirty_draft_owners.borrow().get(&rkey).copied(), Some(v2));
            assert!(ui.confirmed_draft_versions.borrow().get(&rkey).is_none());
            assert_eq!(*ui.latest_selection.borrow(), sel_y);
            assert!(ui.model.borrow().active_remote_thread.is_none());

            // Explicit acknowledge clears protection -> Z claims cleanly on first RemoteThreadOpened!
            assert_eq!(acknowledge_unresolved_remote_creates(&ui, host, sw), 1);
            assert!(ui.unresolved_expired_remote_creates.borrow().is_empty());
            let vz_0 = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(vz_0),
                    mutation: DraftMutation::SetText("r6-z-clean".to_owned()),
                },
            );
            let vz = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, "r6-z-clean", vz)),
            );
            assert_eq!(creates.get(), 3);
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-r6-z-ok"),
                        snapshot: make_remote_snapshot("rem-r6-z-ok", "m-z"),
                        pending_interactions: Vec::new(),
                        subscription_id: 620 + u64::from(origin_kind),
                    },
                })],
                8,
            );
            assert!(ui.pending_thread_create.borrow().is_none());
            assert_eq!(
                ui.model
                    .borrow()
                    .active_remote_thread
                    .as_ref()
                    .map(|v| v.summary.thread_id.as_str()),
                Some("rem-r6-z-ok")
            );
        }

        // 2. Typed `remote_create_verification_notice` negative guards (R-205f R2 P2):
        //    - unrelated `(other_host, other_sw)` ack MUST NOT clear `(h, sw)` notice;
        //    - unrelated plain submission error (`notice == None`) MUST NOT be cleared by empty ack.
        {
            let ui_n = make_test_ui_store(make_active_thread_store("thr-notice"));
            {
                let mut tr = ui_n.transient.borrow_mut();
                tr.last_submit_rejection = Some("reminder".to_owned());
                tr.remote_create_verification_notice = Some(("h-a".to_owned(), "sw-a".to_owned()));
            }
            assert_eq!(
                acknowledge_unresolved_remote_creates(&ui_n, "h-other", "sw-other"),
                0
            );
            assert_eq!(
                ui_n.transient.borrow().last_submit_rejection.as_deref(),
                Some("reminder")
            );
            assert_eq!(
                acknowledge_unresolved_remote_creates(&ui_n, "h-a", "sw-a"),
                0
            );
            assert!(ui_n.transient.borrow().last_submit_rejection.is_none());
            assert!(
                ui_n.transient
                    .borrow()
                    .remote_create_verification_notice
                    .is_none()
            );

            ui_n.transient.borrow_mut().last_submit_rejection =
                Some("普通提交校验错误，非核验提醒".to_owned());
            assert_eq!(
                acknowledge_unresolved_remote_creates(&ui_n, "h-a", "sw-a"),
                0
            );
            assert_eq!(
                ui_n.transient.borrow().last_submit_rejection.as_deref(),
                Some("普通提交校验错误，非核验提醒")
            );
        }

        owner.dispose();
    }

    #[test]
    fn r4_r2_04_same_thread_target_seq_window_switch_and_monotonic_guard() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());

        let mk_seq_items = |range: std::ops::RangeInclusive<i64>, prefix: &str| {
            range
                .map(|s| SequencedTranscriptItem {
                    item_seq: s,
                    item: TranscriptItem::assistant(
                        format!("{prefix}-{s}"),
                        format!("{prefix} {s}"),
                        "刚刚",
                        false,
                    ),
                })
                .collect::<Vec<_>>()
        };

        // 1. R6 §2.2 exact counterexample in BOTH separate-batch and same-batch delivery orders:
        //    Thread T has 1..=300; current window is 42..=89 (search hit 50).
        //    Recovery accepts SelectThread(T) (will return tail 261..=300), user clicks search hit
        //    SelectThreadAtSeq(T, 50) (will return 42..=89), then requests Older(T, 42, 10).
        for same_batch in [false, true] {
            update_ui_preferences(|p| *p = UiPreferences::default());
            let mut store = make_active_thread_store("thr-r6-04");
            store.threads[0].transcript = (42..=89)
                .map(|s| {
                    TranscriptItem::assistant(format!("hit-{s}"), format!("hit {s}"), "刚刚", false)
                })
                .collect();
            for s in 42..=89i64 {
                store.active_thread_item_seqs.insert(format!("hit-{s}"), s);
            }
            store.threads[0].earliest_loaded_seq = Some(42);
            store.threads[0].latest_loaded_seq = Some(89);
            store.threads[0].total_transcript_items = 300;
            store.threads[0].has_older_history = true;
            store.threads[0].has_newer_history = true;
            store.threads[0].transcript_loaded = true;

            let ui = Rc::new(make_test_ui_store(store));
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let s_c = Rc::clone(&sent);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                s_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }));
            let driver = Rc::new(RefCell::new(PumpDriver::new()));
            super::pump::install_driver_recovery_hooks(&driver, &ui, None);

            // Lagged -> InitialStateLoaded -> recovery SelectThread(T) accepted.
            let lag_out = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
                0,
            );
            assert!(dispatch_recovery_command(&ui, lag_out.post_ack_commands[0].clone()).is_ok());

            let mut snap = empty_initial_snapshot();
            snap.threads_page
                .threads
                .push(make_active_thread_store("thr-r6-04").threads.remove(0));
            let init_out = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::InitialStateLoaded(snap),
                })],
                1,
            );
            assert_eq!(init_out.recovery_commands.len(), 1);
            assert!(matches!(
                &init_out.recovery_commands[0].command,
                UiCommand::SelectThread { thread_id, .. } if thread_id == "thr-r6-04"
            ));
            assert!(dispatch_recovery_command(&ui, init_out.recovery_commands[0].clone()).is_ok());
            sent.borrow_mut().clear();

            // User clicks search hit 50 again (`SelectThreadAtSeq(T, 50)`) then requests `Older(42, 10)`!
            handle_intent(
                &ui,
                UiIntent::SelectThread {
                    host_id: None,
                    shared_workspace_id: None,
                    thread_id: "thr-r6-04".to_owned(),
                    target_seq: Some(50),
                },
            );
            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::Transcript,
                    thread_id: "thr-r6-04".to_owned(),
                    before_seq: 42,
                    limit: 10,
                },
            );
            assert!(sent.borrow().iter().any(|c| matches!(
                c,
                UiCommand::SelectThreadAtSeq {
                    thread_id,
                    target_seq: 50,
                    ..
                } if thread_id == "thr-r6-04"
            )));
            assert!(
                !sent
                    .borrow()
                    .iter()
                    .any(|c| matches!(c, UiCommand::LoadOlderTranscriptPage { .. })),
                "Older(42, 10) must stay deferred while T's window reload is pending"
            );

            let tail_ev = CoreEvent::ThreadSelected {
                thread: make_active_thread_store("thr-r6-04").threads.remove(0),
                tail_page: TranscriptPage {
                    thread_id: "thr-r6-04".to_owned(),
                    items: mk_seq_items(261..=300, "tail"),
                    total_items: 300,
                    earliest_seq: Some(261),
                    latest_seq: Some(300),
                    has_more: true,
                    has_newer: false,
                    payload_blobs: Vec::new(),
                },
                draft: None,
                usage: None,
            };
            let hit_ev = CoreEvent::ThreadSelected {
                thread: make_active_thread_store("thr-r6-04").threads.remove(0),
                tail_page: TranscriptPage {
                    thread_id: "thr-r6-04".to_owned(),
                    items: mk_seq_items(42..=89, "hit"),
                    total_items: 300,
                    earliest_seq: Some(42),
                    latest_seq: Some(89),
                    has_more: true,
                    has_newer: true,
                    payload_blobs: Vec::new(),
                },
                draft: None,
                usage: None,
            };

            let mut dispatched_extra_confirm = false;
            let final_sel_out = if same_batch {
                let out = driver.borrow_mut().process_frames(
                    &ui,
                    vec![
                        SubscriberFrame::Event(SequencedEvent {
                            seq: 3,
                            event: tail_ev,
                        }),
                        SubscriberFrame::Event(SequencedEvent {
                            seq: 4,
                            event: hit_ev,
                        }),
                    ],
                    2,
                );
                assert!(
                    out.recovery_commands.is_empty(),
                    "same-batch completion must prune redundant confirmation refetch"
                );
                out
            } else {
                // Batch 1: old tail 261..=300 arrives first -> MUST drop as stale, stay recovering,
                // and emit ZERO Older(before=261) commands!
                let out1 = driver.borrow_mut().process_frames(
                    &ui,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: 3,
                        event: tail_ev,
                    })],
                    2,
                );
                assert!(
                    matches!(
                        driver.borrow().recovery.stage,
                        RecoveryStage::AwaitingActiveThreadReload {
                            target_local_thread: Some(ref tid),
                            target_local_seq: Some(50),
                            ..
                        } if tid == "thr-r6-04"
                    ),
                    "R6 §2.2: old tail 261..=300 must NOT prematurely complete SelectThreadAtSeq(50)"
                );
                assert!(
                    out1.commands.is_empty(),
                    "R6 §2.2: old tail 261..=300 must NEVER promote Older(before=261)!"
                );
                for rcmd in &out1.recovery_commands {
                    assert!(
                        matches!(
                            &rcmd.command,
                            UiCommand::SelectThreadAtSeq {
                                thread_id,
                                target_seq: 50,
                                ..
                            } if thread_id == "thr-r6-04"
                        ),
                        "any confirmation refetch must preserve target_seq=50"
                    );
                    if driver.borrow().recovery.is_command_valid(rcmd) {
                        assert!(dispatch_recovery_command(&ui, rcmd.clone()).is_ok());
                        dispatched_extra_confirm = true;
                    }
                }
                // Batch 2: targeted window 42..=89 arrives -> finishes to Idle & promotes Older(42)!
                driver.borrow_mut().process_frames(
                    &ui,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: 4,
                        event: hit_ev,
                    })],
                    3,
                )
            };

            assert_eq!(driver.borrow().recovery.stage, RecoveryStage::Idle);
            assert_eq!(final_sel_out.commands.len(), 1);
            let page_meta = final_sel_out.command_read_metas[0]
                .clone()
                .expect("tracked page meta");
            assert!(
                super::dispatch::dispatch_tracked_read_command(
                    &ui,
                    final_sel_out.commands[0].clone(),
                    page_meta,
                )
                .is_ok()
            );

            // Assert strictly ONE `LoadOlderTranscriptPage` sent with `before_seq == 42` (ZERO `261`)!
            let older_cmds: Vec<(i64, usize)> = sent
                .borrow()
                .iter()
                .filter_map(|c| match c {
                    UiCommand::LoadOlderTranscriptPage {
                        thread_id,
                        before_seq,
                        limit,
                    } if thread_id == "thr-r6-04" => Some((*before_seq, *limit)),
                    _ => None,
                })
                .collect();
            assert_eq!(
                older_cmds,
                vec![(42, 10)],
                "R6 §2.2 (same_batch={same_batch}): must send strictly ONE Older(before=42, limit=10), never before=261"
            );

            // Deliver 32..=41 (plus any extra confirmation reply arriving afterwards in Idle!).
            let _ = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 5,
                    event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                        thread_id: "thr-r6-04".to_owned(),
                        items: mk_seq_items(32..=41, "older"),
                        total_items: 300,
                        earliest_seq: Some(32),
                        latest_seq: Some(41),
                        has_more: true,
                        has_newer: false,
                        payload_blobs: Vec::new(),
                    }),
                })],
                4,
            );
            if dispatched_extra_confirm {
                let _ = driver.borrow_mut().process_frames(
                    &ui,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: 6,
                        event: CoreEvent::ThreadSelected {
                            thread: make_active_thread_store("thr-r6-04").threads.remove(0),
                            tail_page: TranscriptPage {
                                thread_id: "thr-r6-04".to_owned(),
                                items: mk_seq_items(42..=89, "confirm"),
                                total_items: 300,
                                earliest_seq: Some(42),
                                latest_seq: Some(89),
                                has_more: true,
                                has_newer: true,
                                payload_blobs: Vec::new(),
                            },
                            draft: None,
                            usage: None,
                        },
                    })],
                    5,
                );
            }

            let model = ui.model.borrow();
            let thr = model
                .threads
                .iter()
                .find(|t| t.id == "thr-r6-04")
                .expect("thr-r6-04");
            let actual_seqs: Vec<i64> = thr
                .transcript
                .iter()
                .map(|item| {
                    *model
                        .active_thread_item_seqs
                        .get(item.id())
                        .expect("seq recorded")
                })
                .collect();
            let expected_seqs: Vec<i64> = (32..=89).collect();
            assert_eq!(
                actual_seqs, expected_seqs,
                "R6 §2.2 (same_batch={same_batch}): transcript sequence numbers must be strictly 32..=89"
            );
            assert_eq!(thr.earliest_loaded_seq, Some(32));
            assert_eq!(thr.latest_loaded_seq, Some(89));
            let pc = ui.page_coordinator.borrow();
            assert!(pc.older_in_flight.is_none() && pc.older_pending_dispatch.is_none());
            assert!(pc.newer_in_flight.is_none() && pc.newer_pending_dispatch.is_none());
            assert!(pc.queued_older_transcript.is_none() && pc.queued_newer_transcript.is_none());
        }

        // 2. Direct reducer monotonic interval guard + window-replace in-flight invalidation:
        {
            let mut store = make_active_thread_store("thr-mono");
            store.threads[0].transcript = (42..=89)
                .map(|s| {
                    TranscriptItem::assistant(format!("m-{s}"), format!("m {s}"), "刚刚", false)
                })
                .collect();
            for s in 42..=89i64 {
                store.active_thread_item_seqs.insert(format!("m-{s}"), s);
            }
            store.threads[0].earliest_loaded_seq = Some(42);
            store.threads[0].latest_loaded_seq = Some(89);
            store.threads[0].has_older_history = true;
            store.threads[0].has_newer_history = true;
            store.threads[0].transcript_loaded = true;

            let ui = make_test_ui_store(store);
            let mut drv = PumpDriver::new();
            // Misplaced Older 251..=260 (>= cur_earliest 42) MUST be rejected!
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                        thread_id: "thr-mono".to_owned(),
                        items: mk_seq_items(251..=260, "bad-old"),
                        total_items: 300,
                        earliest_seq: Some(251),
                        latest_seq: Some(260),
                        has_more: true,
                        has_newer: false,
                        payload_blobs: Vec::new(),
                    }),
                })],
                0,
            );
            // Misplaced Newer 42..=50 (<= cur_latest 89) MUST be rejected!
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::NewerTranscriptPageLoaded(TranscriptPage {
                        thread_id: "thr-mono".to_owned(),
                        items: mk_seq_items(42..=50, "bad-new"),
                        total_items: 300,
                        earliest_seq: Some(42),
                        latest_seq: Some(50),
                        has_more: false,
                        has_newer: true,
                        payload_blobs: Vec::new(),
                    }),
                })],
                1,
            );
            let thr = &ui.model.borrow().threads[0];
            assert_eq!(thr.transcript.len(), 48);
            assert_eq!(thr.earliest_loaded_seq, Some(42));
            assert_eq!(thr.latest_loaded_seq, Some(89));
        }

        owner.dispose();
    }

    #[test]
    fn r4_r2_05_local_aba_target_seq_confirm_refetch_preserves_window() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());

        let mk_seq_items = |range: std::ops::RangeInclusive<i64>, prefix: &str| {
            range
                .map(|s| SequencedTranscriptItem {
                    item_seq: s,
                    item: TranscriptItem::assistant(
                        format!("{prefix}-{s}"),
                        format!("{prefix} {s}"),
                        "刚刚",
                        false,
                    ),
                })
                .collect::<Vec<_>>()
        };

        // R6 §2.3 exact counterexample:
        // Production hooks + sent command log:
        //   recovery SelectThread(A) accepted -> user SelectThread(B) accepted ->
        //   user SelectThreadAtSeq(A, 50) accepted.
        // Deliver strictly in order:
        //   Batch 1: old A tail (261..=300) alone -> triggers confirmation refetch
        //            (MUST preserve `SelectThreadAtSeq(A, 50)`, NEVER downgrade to `SelectThread(A)`!)
        //   Batch 2: B -> dropped
        //   Batch 3: targeted A (42..=89) -> accepted & Idle
        //   Batch 4: actual confirmation refetch reply (42..=89) -> drained cleanly without overwriting!
        let mut store = make_active_thread_store("thr-r6-a");
        store
            .threads
            .push(make_active_thread_store("thr-r6-b").threads.remove(0));
        let ui = Rc::new(make_test_ui_store(store));
        let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
        let s_c = Rc::clone(&sent);
        *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
            s_c.borrow_mut().push(cmd);
            Ok(SendDisposition::Queued)
        }));
        *ui.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
            host_id: None,
            shared_workspace_id: None,
            thread_id: "thr-r6-a".to_owned(),
            target_local_seq: None,
            generation: 1,
        });
        let driver = Rc::new(RefCell::new(PumpDriver::new()));
        super::pump::install_driver_recovery_hooks(&driver, &ui, None);

        let lag = driver.borrow_mut().process_frames(
            &ui,
            vec![SubscriberFrame::Lagged { missed_from_seq: 1 }],
            0,
        );
        assert!(dispatch_recovery_command(&ui, lag.post_ack_commands[0].clone()).is_ok());

        let mut snap = empty_initial_snapshot();
        snap.threads_page
            .threads
            .push(make_active_thread_store("thr-r6-a").threads.remove(0));
        snap.threads_page
            .threads
            .push(make_active_thread_store("thr-r6-b").threads.remove(0));
        let init_out = driver.borrow_mut().process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 2,
                event: CoreEvent::InitialStateLoaded(snap),
            })],
            1,
        );
        assert_eq!(init_out.recovery_commands.len(), 1);
        assert!(dispatch_recovery_command(&ui, init_out.recovery_commands[0].clone()).is_ok());

        // User switches B -> A(target_seq = 50) via real `UiIntent::SelectThread`!
        handle_intent(
            &ui,
            UiIntent::SelectThread {
                host_id: None,
                shared_workspace_id: None,
                thread_id: "thr-r6-b".to_owned(),
                target_seq: None,
            },
        );
        handle_intent(
            &ui,
            UiIntent::SelectThread {
                host_id: None,
                shared_workspace_id: None,
                thread_id: "thr-r6-a".to_owned(),
                target_seq: Some(50),
            },
        );
        assert!(matches!(
            driver.borrow().recovery.stage,
            RecoveryStage::AwaitingActiveThreadReload {
                target_local_thread: Some(ref tid),
                target_local_seq: Some(50),
                target_remote: None,
                ..
            } if tid == "thr-r6-a"
        ));

        // Batch 1: old A tail (261..=300) arrives ALONE!
        let batch1 = driver.borrow_mut().process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 3,
                event: CoreEvent::ThreadSelected {
                    thread: make_active_thread_store("thr-r6-a").threads.remove(0),
                    tail_page: TranscriptPage {
                        thread_id: "thr-r6-a".to_owned(),
                        items: mk_seq_items(261..=300, "old-a-tail"),
                        total_items: 300,
                        earliest_seq: Some(261),
                        latest_seq: Some(300),
                        has_more: true,
                        has_newer: false,
                        payload_blobs: Vec::new(),
                    },
                    draft: None,
                    usage: None,
                },
            })],
            2,
        );
        // Dispatch whatever confirmation refetch was actually emitted and assert it preserves seq 50!
        let mut confirm_cmds_sent = Vec::new();
        for rcmd in &batch1.recovery_commands {
            assert!(
                matches!(
                    &rcmd.command,
                    UiCommand::SelectThreadAtSeq {
                        thread_id,
                        target_seq: 50,
                        ..
                    } if thread_id == "thr-r6-a"
                ),
                "R6 §2.3: confirmation refetch MUST preserve SelectThreadAtSeq(A, 50), got {:?}",
                rcmd.command
            );
            confirm_cmds_sent.push(rcmd.command.clone());
            assert!(dispatch_recovery_command(&ui, rcmd.clone()).is_ok());
        }
        assert!(
            !confirm_cmds_sent.is_empty(),
            "R6 §2.3: old A tail alone must emit non-empty SelectThreadAtSeq(50) confirmation refetch"
        );

        // Batch 2: B arrives -> dropped!
        let _ = driver.borrow_mut().process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 4,
                event: CoreEvent::ThreadSelected {
                    thread: make_active_thread_store("thr-r6-b").threads.remove(0),
                    tail_page: make_remote_snapshot("thr-r6-b", "m-b"),
                    draft: None,
                    usage: None,
                },
            })],
            3,
        );
        assert!(matches!(
            driver.borrow().recovery.stage,
            RecoveryStage::AwaitingActiveThreadReload { .. }
        ));

        // Batch 3: targeted A (42..=89, containing seq 50) arrives -> accepted & Idle!
        let _ = driver.borrow_mut().process_frames(
            &ui,
            vec![SubscriberFrame::Event(SequencedEvent {
                seq: 5,
                event: CoreEvent::ThreadSelected {
                    thread: make_active_thread_store("thr-r6-a").threads.remove(0),
                    tail_page: TranscriptPage {
                        thread_id: "thr-r6-a".to_owned(),
                        items: mk_seq_items(42..=89, "hit-a"),
                        total_items: 300,
                        earliest_seq: Some(42),
                        latest_seq: Some(89),
                        has_more: true,
                        has_newer: true,
                        payload_blobs: Vec::new(),
                    },
                    draft: None,
                    usage: None,
                },
            })],
            4,
        );
        assert_eq!(driver.borrow().recovery.stage, RecoveryStage::Idle);
        assert!(ui.signals.recovery_error.get_untracked().is_none());

        // Batch 4: deliver the actual reply for every emitted confirmation command!
        // (Core returns 42..=89 for `SelectThreadAtSeq(50)` or 261..=300 for `SelectThread`.)
        let mut next_seq = 6u64;
        for cmd in confirm_cmds_sent {
            let reply_range = match cmd {
                UiCommand::SelectThreadAtSeq { target_seq: 50, .. } => 42..=89,
                _ => 261..=300,
            };
            let _ = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq,
                    event: CoreEvent::ThreadSelected {
                        thread: make_active_thread_store("thr-r6-a").threads.remove(0),
                        tail_page: TranscriptPage {
                            thread_id: "thr-r6-a".to_owned(),
                            items: mk_seq_items(reply_range.clone(), "confirm-a"),
                            total_items: 300,
                            earliest_seq: Some(*reply_range.start()),
                            latest_seq: Some(*reply_range.end()),
                            has_more: true,
                            has_newer: *reply_range.end() < 300,
                            payload_blobs: Vec::new(),
                        },
                        draft: None,
                        usage: None,
                    },
                })],
                5,
            );
            next_seq += 1;
        }

        assert_eq!(driver.borrow().recovery.stage, RecoveryStage::Idle);
        assert!(ui.signals.recovery_error.get_untracked().is_none());
        let model = ui.model.borrow();
        let thr_a = model
            .threads
            .iter()
            .find(|t| t.id == "thr-r6-a")
            .expect("thr-r6-a");
        let seqs: Vec<i64> = thr_a
            .transcript
            .iter()
            .map(|item| {
                *model
                    .active_thread_item_seqs
                    .get(item.id())
                    .expect("item seq")
            })
            .collect();
        assert_eq!(
            seqs,
            (42..=89).collect::<Vec<i64>>(),
            "R6 §2.3: after draining all replies, seq 50 window 42..=89 MUST remain intact"
        );
        assert!(seqs.contains(&50));
        // Confirm no plain `SelectThread("thr-r6-a")` was sent after user's `SelectThreadAtSeq(50)`!
        let sent_cmds = sent.borrow();
        let at_seq_pos = sent_cmds
            .iter()
            .position(|c| {
                matches!(
                    c,
                    UiCommand::SelectThreadAtSeq {
                        thread_id,
                        target_seq: 50,
                        ..
                    } if thread_id == "thr-r6-a"
                )
            })
            .expect("SelectThreadAtSeq(50) sent");
        assert!(
            !sent_cmds[at_seq_pos + 1..].iter().any(|c| matches!(
                c,
                UiCommand::SelectThread { thread_id, .. } if thread_id == "thr-r6-a"
            )),
            "R6 §2.3: must NEVER send plain SelectThread(A) after SelectThreadAtSeq(A, 50)"
        );

        owner.dispose();
    }

    #[test]
    fn r4_r2_06_lagged_removed_revoked_peer_authoritative_snapshot_convergence() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());

        // Scenario A (last peer removed -> authoritative `paired_peers = []`) &
        // Scenario B (peer revoked -> authoritative `paired_peers = [H{revoked: true}]`),
        // across all 3 successor modes (0 = B resident, 1 = B unloaded, 2 = no B -> NewThread),
        // with a real capacity-1 `EventSubscription` so the removal/revocation event is genuinely
        // swallowed by `Lagged`!
        for is_revoked_case in [false, true] {
            for b_mode in 0..3u8 {
                update_ui_preferences(|p| *p = UiPreferences::default());
                let bus: EventSubscriptionRegistry<SequencedEvent> =
                    EventSubscriptionRegistry::new();
                let sub = bus.subscribe(1);

                let mut prefs = UiPreferences::default();
                prefs.open_session_tab("remote:peer-last:rem-t".to_owned(), None);
                if b_mode != 2 {
                    prefs.open_session_tab("local:thr-b".to_owned(), None);
                }
                prefs.set_session_tab_active(Some("remote:peer-last:rem-t".to_owned()));
                update_ui_preferences(|p| *p = prefs.clone());

                let mut model = WorkbenchStore::empty_state();
                model.set_paired_peers(vec![PairedPeerRecord {
                    host_id: "peer-last".to_owned(),
                    display_name: "Peer Last".to_owned(),
                    cert_sha256: "fp".to_owned(),
                    endpoints: Vec::new(),
                    relay_url: None,
                    paired_at_ms: 1,
                    revoked: false,
                    updated_at_ms: 1,
                }]);
                model.apply_remote_thread_opened_with_pending(
                    "peer-last".to_owned(),
                    make_remote_summary("peer-last", "sw-last", "rem-t"),
                    make_remote_snapshot("rem-t", "m-rt"),
                    Vec::new(),
                    99,
                );
                let mut thr_b = make_active_thread_store("thr-b").threads.remove(0);
                if b_mode == 1 {
                    thr_b.transcript_loaded = false;
                    thr_b.transcript.clear();
                }
                if b_mode != 2 {
                    model.threads.push(thr_b.clone());
                }

                let ui = Rc::new(UiStore::new(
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
                ));
                // Ensure no pinned local hydration so recovery advances straight from InitialState!
                *ui.pending_initial_hydration.borrow_mut() = false;
                let channel_full = Rc::new(Cell::new(false));
                let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
                let cf = Rc::clone(&channel_full);
                let s_c = Rc::clone(&sent);
                *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                    if cf.get() {
                        Err(CommandSendError::Backpressure {
                            command: Box::new(cmd),
                            capacity: 1,
                        })
                    } else {
                        s_c.borrow_mut().push(cmd);
                        Ok(SendDisposition::Queued)
                    }
                }));
                *ui.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
                    host_id: Some("peer-last".to_owned()),
                    shared_workspace_id: Some("sw-last".to_owned()),
                    thread_id: "rem-t".to_owned(),
                    target_local_seq: None,
                    generation: 1,
                });
                let driver = Rc::new(RefCell::new(PumpDriver::new()));
                super::pump::install_driver_recovery_hooks(&driver, &ui, None);

                // Fill cap=1 subscription, then publish removal/revocation so it is genuinely
                // dropped and replaced by `SubscriberFrame::Lagged`!
                let _ = bus.publish(
                    1,
                    &SequencedEvent {
                        seq: 1,
                        event: CoreEvent::CodexConfigWarning {
                            message: "fill-cap-1".to_owned(),
                        },
                    },
                );
                let swallowed_ev = if is_revoked_case {
                    CoreEvent::PairedPeerRevocationUpdated {
                        host_id: "peer-last".to_owned(),
                        revoked: true,
                        peers: vec![PairedPeerRecord {
                            host_id: "peer-last".to_owned(),
                            display_name: "Peer Last".to_owned(),
                            cert_sha256: "fp".to_owned(),
                            endpoints: Vec::new(),
                            relay_url: None,
                            paired_at_ms: 1,
                            revoked: true,
                            updated_at_ms: 2,
                        }],
                    }
                } else {
                    CoreEvent::PairedPeerRemoved {
                        host_id: "peer-last".to_owned(),
                        peers: Vec::new(),
                    }
                };
                let stats = bus.publish(
                    2,
                    &SequencedEvent {
                        seq: 2,
                        event: swallowed_ev,
                    },
                );
                assert_eq!(
                    stats.newly_lagged, 1,
                    "removal/revocation event must genuinely overflow cap=1 subscription"
                );

                // Pump processes [Warning, Lagged] -> ack_resync() -> dispatch LoadInitialState.
                let lag_out = driver
                    .borrow_mut()
                    .process_frames(&ui, sub.drain_ready(), 1);
                assert!(lag_out.needs_ack_resync);
                sub.ack_resync();
                assert!(
                    dispatch_recovery_command(&ui, lag_out.post_ack_commands[0].clone()).is_ok()
                );
                sent.borrow_mut().clear();

                // While AwaitingInitialState, channel is full and user clicks stale H/T + issues
                // an unrelated command -> ordinary OpenRemoteThread(H, T) enters pending_backpressure!
                channel_full.set(true);
                handle_intent(
                    &ui,
                    UiIntent::SelectThread {
                        host_id: Some("peer-last".to_owned()),
                        shared_workspace_id: Some("sw-last".to_owned()),
                        thread_id: "rem-t".to_owned(),
                        target_seq: None,
                    },
                );
                let _ =
                    dispatch_core_command(&ui, UiCommand::SetBackgroundHostMode { enabled: true });
                assert_eq!(ui.pending_backpressure.borrow().len(), 2);

                // Deliver authoritative InitialStateLoaded ONLY (swallowed event never replayed)!
                let mut snap = empty_initial_snapshot();
                if is_revoked_case {
                    snap.paired_peers.push(PairedPeerRecord {
                        host_id: "peer-last".to_owned(),
                        display_name: "Peer Last".to_owned(),
                        cert_sha256: "fp".to_owned(),
                        endpoints: Vec::new(),
                        relay_url: None,
                        paired_at_ms: 1,
                        revoked: true,
                        updated_at_ms: 2,
                    });
                }
                if b_mode != 2 {
                    snap.threads_page.threads.push(thr_b.clone());
                }
                let _ = bus.publish(
                    3,
                    &SequencedEvent {
                        seq: 3,
                        event: CoreEvent::InitialStateLoaded(snap),
                    },
                );
                let snap_out = driver
                    .borrow_mut()
                    .process_frames(&ui, sub.drain_ready(), 2);
                assert!(ui.paired_peers_authoritative.get());

                // Channel capacity recovers -> execute production dispatch + batch-tail retry + timer retry!
                channel_full.set(false);
                for rcmd in &snap_out.recovery_commands {
                    if driver.borrow().recovery.is_command_valid(rcmd) {
                        let _ = dispatch_recovery_command(&ui, rcmd.clone());
                    }
                }
                for cmd in &snap_out.commands {
                    let _ = dispatch_core_command(&ui, cmd.clone());
                }
                let _ = retry_backpressured_commands(&ui);
                let _ = retry_backpressured_commands(&ui);

                // If `local:thr-b` is in session tabs, InitialStateLoaded enters `AwaitingPinnedHydration`
                // first (emitting `HydratePinnedThreads`), then `PinnedThreadsHydrated` advances to
                // `AwaitingActiveThreadReload("thr-b")` emitting strictly ONE `SelectThread("thr-b")`.
                let mut next_bus_seq = 4u64;
                if matches!(
                    driver.borrow().recovery.stage,
                    RecoveryStage::AwaitingPinnedHydration { .. }
                ) {
                    let _ = bus.publish(
                        next_bus_seq,
                        &SequencedEvent {
                            seq: next_bus_seq,
                            event: CoreEvent::PinnedThreadsHydrated {
                                threads: vec![thr_b.clone()],
                            },
                        },
                    );
                    next_bus_seq += 1;
                    let hyd_out = driver
                        .borrow_mut()
                        .process_frames(&ui, sub.drain_ready(), 3);
                    for rcmd in &hyd_out.recovery_commands {
                        if driver.borrow().recovery.is_command_valid(rcmd) {
                            let _ = dispatch_recovery_command(&ui, rcmd.clone());
                        }
                    }
                    for cmd in &hyd_out.commands {
                        let _ = dispatch_core_command(&ui, cmd.clone());
                    }
                    let _ = retry_backpressured_commands(&ui);
                }

                let is_stale_remote = |c: &UiCommand| matches!(c, UiCommand::OpenRemoteThread { host_id, .. } if host_id == "peer-last");
                assert!(
                    !snap_out
                        .recovery_commands
                        .iter()
                        .any(|rc| is_stale_remote(&rc.command))
                        && !snap_out.commands.iter().any(is_stale_remote)
                        && !ui
                            .pending_backpressure
                            .borrow()
                            .iter()
                            .any(|e| is_stale_remote(&e.command))
                        && !sent.borrow().iter().any(is_stale_remote),
                    "R6 §2.4 (revoked={is_revoked_case}, b_mode={b_mode}): OpenRemoteThread(peer-last) MUST be 0 everywhere!"
                );
                assert!(ui.in_flight_remote_opens.borrow().is_empty());
                assert!(ui.model.borrow().active_remote_thread.is_none());
                assert!(
                    !ui.session_tabs
                        .borrow()
                        .tabs
                        .iter()
                        .any(|k| k.starts_with("remote:peer-last:"))
                );
                assert_eq!(
                    sent.borrow()
                        .iter()
                        .filter(|c| matches!(c, UiCommand::SetBackgroundHostMode { enabled: true }))
                        .count(),
                    1
                );

                let b_loads = sent
                    .borrow()
                    .iter()
                    .filter(|c| matches!(c, UiCommand::SelectThread { thread_id, .. } if thread_id == "thr-b"))
                    .count();
                if b_mode == 2 {
                    assert_eq!(b_loads, 0);
                    assert_eq!(driver.borrow().recovery.stage, RecoveryStage::Idle);
                    assert!(matches!(
                        &*ui.latest_selection.borrow(),
                        Some(LatestSelectionTarget::NewThread { host_id: None, .. })
                    ));
                    assert_eq!(ui.session_tabs.borrow().active_tab, None);
                } else {
                    assert_eq!(
                        b_loads, 1,
                        "R6 §2.4 (revoked={is_revoked_case}, b_mode={b_mode}): successor B must load strictly once"
                    );
                    assert_eq!(
                        ui.session_tabs.borrow().active_tab.as_deref(),
                        Some("local:thr-b")
                    );
                    let _ = bus.publish(
                        next_bus_seq,
                        &SequencedEvent {
                            seq: next_bus_seq,
                            event: CoreEvent::ThreadSelected {
                                thread: make_active_thread_store("thr-b").threads.remove(0),
                                tail_page: make_remote_snapshot("thr-b", "m-b-loaded"),
                                draft: None,
                                usage: None,
                            },
                        },
                    );
                    let _ = driver
                        .borrow_mut()
                        .process_frames(&ui, sub.drain_ready(), 4);
                    assert_eq!(driver.borrow().recovery.stage, RecoveryStage::Idle);
                }
            }
        }

        // Scenario C: Startup before any authoritative paired-peer snapshot (`paired_peers_authoritative == false`)
        // preserves ordinary backpressured remote open retry.
        {
            update_ui_preferences(|p| *p = UiPreferences::default());
            let ui_boot = make_test_ui_store(WorkbenchStore::empty_state());
            assert!(!ui_boot.paired_peers_authoritative.get());
            let full = Rc::new(Cell::new(true));
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let f_c = Rc::clone(&full);
            let s_c = Rc::clone(&sent);
            *ui_boot.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if f_c.get() {
                    Err(CommandSendError::Backpressure {
                        command: Box::new(cmd),
                        capacity: 1,
                    })
                } else {
                    s_c.borrow_mut().push(cmd);
                    Ok(SendDisposition::Queued)
                }
            }));
            handle_intent(
                &ui_boot,
                UiIntent::SelectThread {
                    host_id: Some("peer-boot".to_owned()),
                    shared_workspace_id: Some("sw-boot".to_owned()),
                    thread_id: "rem-boot".to_owned(),
                    target_seq: None,
                },
            );
            assert_eq!(ui_boot.pending_backpressure.borrow().len(), 1);
            full.set(false);
            assert_eq!(retry_backpressured_commands(&ui_boot), 1);
            assert!(matches!(
                sent.borrow().as_slice(),
                [UiCommand::OpenRemoteThread {
                    host_id,
                    thread_id,
                    ..
                }] if host_id == "peer-boot" && thread_id == "rem-boot"
            ));
        }

        owner.dispose();
    }

    #[test]
    fn r7_r2_03_duplicate_accepted_remote_open_and_error_p2_1_p2_6() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());

        let mk_remote_payload =
            |host: &str, sw: &str, key: &str, text: &str, ver: u64| SendDraftPayload {
                workspace_id: String::new(),
                thread_id: None,
                remote_host_id: Some(host.to_owned()),
                remote_shared_workspace_id: Some(sw.to_owned()),
                content: text.to_owned(),
                harness: HarnessKind::Codex,
                model_id: None,
                thinking_level: None,
                references: Vec::new(),
                annotations: Vec::new(),
                images: Vec::new(),
                files: Vec::new(),
                request_next_prompts: false,
                draft_key: key.to_owned(),
                draft_version: ver,
                submit_source: DraftSubmitSource::Direct,
            };

        // 1. R7 §2.1 exact counterexample + Error variants (`OpenRemoteThread` & `RemoteThreadStream`):
        //    first_reply_kind:
        //      0 => Opened(U1) -> switch back to NewThread(H,W) -> Closed(U) -> Opened(U2)
        //      1 => Error("OpenRemoteThread(H/U)") -> switch back to NewThread(H,W) -> Opened(U2)
        //      2 => Error("RemoteThreadStream(H/U)") -> switch back to NewThread(H,W) -> Opened(U2)
        for first_reply_kind in 0..3u8 {
            update_ui_preferences(|p| *p = UiPreferences::default());
            let ui = Rc::new(make_test_ui_store(make_active_thread_store("thr-r7-base")));
            let creates = Rc::new(Cell::new(0usize));
            let c_cnt = Rc::clone(&creates);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if matches!(cmd, UiCommand::CreateRemoteThread { .. }) {
                    c_cnt.set(c_cnt.get() + 1);
                }
                Ok(SendDisposition::Queued)
            }));
            let driver = Rc::new(RefCell::new(PumpDriver::new()));
            super::pump::install_driver_recovery_hooks(&driver, &ui, None);

            let mut seq = 0u64;
            let mut next_seq = || {
                seq += 1;
                seq
            };
            let host = "peer-r7-03";
            let sw = "sw-r7-03";
            let rkey = WorkbenchStore::remote_new_thread_draft_key(host, sw);
            let u_id = format!("rem-r7-u-{first_reply_kind}");

            // Seed page 0 (U is absent from X's preexisting snapshot).
            let _ = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteHostThreadsLoaded(
                        workbench_core::peer::RemoteHostThreadsPage {
                            host_id: host.to_owned(),
                            shared_workspace_id: Some(sw.to_owned()),
                            search: String::new(),
                            threads: vec![make_remote_summary(host, sw, "rem-p0-old")],
                            next_cursor: Some("p2".to_owned()),
                            has_more: true,
                            is_append: false,
                            shared_workspaces: None,
                        },
                    ),
                })],
                1,
            );

            // Submit X(v1) -> Lagged recovery without X -> ExpiredAwaitingVerification -> finish X.
            handle_intent(
                &ui,
                UiIntent::NewThread {
                    workspace_id: None,
                    harness: Some(HarnessKind::Codex),
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                },
            );
            let v1_0 = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(v1_0),
                    mutation: DraftMutation::SetText("r7-x-v1".to_owned()),
                },
            );
            let v1 = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, "r7-x-v1", v1)),
            );
            assert_eq!(creates.get(), 1);
            if first_reply_kind == 2 {
                // Non-Lagged clean stream-mirror state: under R-205i, `Error("RemoteThreadStream")`
                // NEVER consumes `accepted_remote_opens` (stays 2), so subsequent `Opened(U2)`
                // still matches `from_known_open = true` (`2 -> 1`).
                let _ = driver.borrow_mut().process_frames(
                    &ui,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: next_seq(),
                        event: CoreEvent::InitialStateLoaded(initial_snapshot_with_peers(&[host])),
                    })],
                    2,
                );
                assert!(check_pending_thread_create_timeout(
                    &ui,
                    Instant::now()
                        + crate::store::PENDING_THREAD_CREATE_TIMEOUT
                        + Duration::from_secs(1),
                ));
            } else {
                std::thread::sleep(Duration::from_millis(2));
                let lag = driver.borrow_mut().process_frames(
                    &ui,
                    vec![SubscriberFrame::Lagged {
                        missed_from_seq: next_seq(),
                    }],
                    2,
                );
                assert!(dispatch_recovery_command(&ui, lag.post_ack_commands[0].clone()).is_ok());
                let _ = driver.borrow_mut().process_frames(
                    &ui,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: next_seq(),
                        event: CoreEvent::InitialStateLoaded(initial_snapshot_with_peers(&[host])),
                    })],
                    3,
                );
            }
            assert!(
                ui.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.is_expired_awaiting_verification())
            );
            assert!(ui.finish_expired_pending_create_verification());
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(1)
            );

            // Page 2 loads old thread U (not in X's preexisting set).
            let _ = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteHostThreadsLoaded(
                        workbench_core::peer::RemoteHostThreadsPage {
                            host_id: host.to_owned(),
                            shared_workspace_id: Some(sw.to_owned()),
                            search: String::new(),
                            threads: vec![make_remote_summary(host, sw, &u_id)],
                            next_cursor: None,
                            has_more: false,
                            is_append: true,
                            shared_workspaces: None,
                        },
                    ),
                })],
                4,
            );
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(1)
            );

            // Dispatch TWO consecutive accepted opens U1 and U2 for the SAME (H, U)!
            handle_intent(
                &ui,
                UiIntent::SelectThread {
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                    thread_id: u_id.clone(),
                    target_seq: None,
                },
            );
            handle_intent(
                &ui,
                UiIntent::SelectThread {
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                    thread_id: u_id.clone(),
                    target_seq: None,
                },
            );
            assert_eq!(
                ui.accepted_remote_opens
                    .borrow()
                    .get(&(host.to_owned(), u_id.clone()))
                    .copied(),
                Some(2),
                "kind={first_reply_kind}: two accepted opens for same (H,U) must track count 2"
            );

            // Deliver first reply (U1 Opened or Error) -> count MUST decrement 2 -> 1!
            let first_event = match first_reply_kind {
                0 => CoreEvent::RemoteThreadOpened {
                    host_id: host.to_owned(),
                    thread: make_remote_summary(host, sw, &u_id),
                    snapshot: make_remote_snapshot(&u_id, "m-u1"),
                    pending_interactions: Vec::new(),
                    subscription_id: 701,
                },
                1 => CoreEvent::Error {
                    operation: format!("OpenRemoteThread({host}/{u_id})"),
                    message: "u1 open error".to_owned(),
                },
                _ => CoreEvent::Error {
                    operation: format!("RemoteThreadStream({host}/{u_id})"),
                    message: "u1 stream error".to_owned(),
                },
            };
            let _ = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: first_event,
                })],
                5,
            );
            let expected_after_first = if first_reply_kind == 2 { 2 } else { 1 };
            assert_eq!(
                ui.accepted_remote_opens
                    .borrow()
                    .get(&(host.to_owned(), u_id.clone()))
                    .copied(),
                Some(expected_after_first),
                "kind={first_reply_kind}: first U1 reply/error must preserve U2 open token"
            );

            // Switch back to NewThread(H, W) BEFORE U2 arrives!
            handle_intent(
                &ui,
                UiIntent::NewThread {
                    workspace_id: None,
                    harness: Some(HarnessKind::Codex),
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                },
            );
            let sel_new_thread = ui.latest_selection.borrow().clone();

            if first_reply_kind == 0 {
                // Deliver Closed(U) between U1 and U2 -> must NOT touch accepted_remote_opens!
                let _ = driver.borrow_mut().process_frames(
                    &ui,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: next_seq(),
                        event: CoreEvent::RemoteThreadClosed {
                            host_id: host.to_owned(),
                            thread_id: u_id.clone(),
                        },
                    })],
                    6,
                );
                assert_eq!(
                    ui.accepted_remote_opens
                        .borrow()
                        .get(&(host.to_owned(), u_id.clone()))
                        .copied(),
                    Some(1)
                );
            }

            // Deliver Opened(U2) -> MUST recognize from_known_open (1 -> 0) and NEVER pop X!
            let _ = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, &u_id),
                        snapshot: make_remote_snapshot(&u_id, "m-u2"),
                        pending_interactions: Vec::new(),
                        subscription_id: 702,
                    },
                })],
                7,
            );
            if first_reply_kind == 2 {
                assert_eq!(
                    ui.accepted_remote_opens
                        .borrow()
                        .get(&(host.to_owned(), u_id.clone()))
                        .copied(),
                    Some(1)
                );
            } else {
                assert!(
                    !ui.accepted_remote_opens
                        .borrow()
                        .contains_key(&(host.to_owned(), u_id.clone()))
                );
                assert!(ui.in_flight_remote_opens.borrow().is_empty());
            }
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(1),
                "R7 §2.1 (kind={first_reply_kind}): Opened(U2) MUST NOT pop unresolved X!"
            );
            assert!(!ui.is_reconciled_expired_remote_id(host, sw, &u_id));
            assert_eq!(*ui.latest_selection.borrow(), sel_new_thread);
            assert!(ui.model.borrow().active_remote_thread.is_none());

            // Edit v2 (dirty, unconfirmed) and submit non-queued Y(v2) -> MUST be tainted!
            let v2_0 = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(v2_0),
                    mutation: DraftMutation::SetText("r7-y-v2-safe".to_owned()),
                },
            );
            let v2 = ui.model.borrow().draft_version_for(Some(&rkey));
            ui.mark_draft_dirty(rkey.clone(), v2);
            ui.confirmed_draft_versions.borrow_mut().remove(&rkey);
            let sel_y = ui.latest_selection.borrow().clone();

            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, "r7-y-v2-safe", v2)),
            );
            assert_eq!(creates.get(), 2);
            assert!(
                ui.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.is_accepted() && p.tainted_at_creation),
                "R7 §2.1 (kind={first_reply_kind}): Y must retain tainted_at_creation == true"
            );

            // Late X opens -> MUST NOT steal Y, wipe v2, write DraftSaved, or switch view!
            let _ = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-r7-late-x"),
                        snapshot: make_remote_snapshot("rem-r7-late-x", "m-late-x"),
                        pending_interactions: Vec::new(),
                        subscription_id: 703,
                    },
                })],
                8,
            );
            assert_eq!(
                ui.model.borrow().draft_payload_for(Some(&rkey)).text,
                "r7-y-v2-safe"
            );
            assert_eq!(ui.dirty_draft_owners.borrow().get(&rkey).copied(), Some(v2));
            assert!(ui.confirmed_draft_versions.borrow().get(&rkey).is_none());
            assert_eq!(*ui.latest_selection.borrow(), sel_y);
            assert!(ui.model.borrow().active_remote_thread.is_none());

            // Y fails -> clears Y slot while v2, dirty flag, and no false DraftSaved remain intact!
            let _ = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::Error {
                        operation: format!("CreateRemoteThread({host}/{sw})"),
                        message: "Y create failed".to_owned(),
                    },
                })],
                9,
            );
            assert!(ui.pending_thread_create.borrow().is_none());
            assert_eq!(
                ui.model.borrow().draft_payload_for(Some(&rkey)).text,
                "r7-y-v2-safe"
            );
            assert_eq!(ui.dirty_draft_owners.borrow().get(&rkey).copied(), Some(v2));
            assert!(ui.confirmed_draft_versions.borrow().get(&rkey).is_none());
            assert_eq!(*ui.latest_selection.borrow(), sel_y);
            assert!(ui.model.borrow().active_remote_thread.is_none());

            // Explicit acknowledge -> new create Z claims cleanly on first RemoteThreadOpened!
            assert_eq!(acknowledge_unresolved_remote_creates(&ui, host, sw), 1);
            assert!(ui.unresolved_expired_remote_creates.borrow().is_empty());
            let vz_0 = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(vz_0),
                    mutation: DraftMutation::SetText("r7-z-ok".to_owned()),
                },
            );
            let vz = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, "r7-z-ok", vz)),
            );
            assert_eq!(creates.get(), 3);
            let _ = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-r7-z-ok"),
                        snapshot: make_remote_snapshot("rem-r7-z-ok", "m-z"),
                        pending_interactions: Vec::new(),
                        subscription_id: 704,
                    },
                })],
                10,
            );
            assert!(ui.pending_thread_create.borrow().is_none());
            assert_eq!(
                ui.model
                    .borrow()
                    .active_remote_thread
                    .as_ref()
                    .map(|v| v.summary.thread_id.as_str()),
                Some("rem-r7-z-ok")
            );
        }

        // 2. P2-1: idempotent backpressure retry exhaustion releases `backpressured_remote_opens`
        //    without ever disturbing already-accepted `accepted_remote_opens`!
        {
            update_ui_preferences(|p| *p = UiPreferences::default());
            let ui_bp = make_test_ui_store(WorkbenchStore::empty_state());
            let full = Rc::new(Cell::new(false));
            let f_c = Rc::clone(&full);
            *ui_bp.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if f_c.get() {
                    Err(CommandSendError::Backpressure {
                        command: Box::new(cmd),
                        capacity: 1,
                    })
                } else {
                    Ok(SendDisposition::Queued)
                }
            }));
            handle_intent(
                &ui_bp,
                UiIntent::SelectThread {
                    host_id: Some("peer-bp".to_owned()),
                    shared_workspace_id: Some("sw-bp".to_owned()),
                    thread_id: "rem-bp".to_owned(),
                    target_seq: None,
                },
            );
            full.set(true);
            handle_intent(
                &ui_bp,
                UiIntent::SelectThread {
                    host_id: Some("peer-bp".to_owned()),
                    shared_workspace_id: Some("sw-bp".to_owned()),
                    thread_id: "rem-bp".to_owned(),
                    target_seq: None,
                },
            );
            let pair = ("peer-bp".to_owned(), "rem-bp".to_owned());
            assert_eq!(
                ui_bp.accepted_remote_opens.borrow().get(&pair).copied(),
                Some(1)
            );
            assert_eq!(
                ui_bp
                    .backpressured_remote_opens
                    .borrow()
                    .get(&pair)
                    .copied(),
                Some(1)
            );
            for _ in 0..=MAX_IDEMPOTENT_BACKPRESSURE_RETRIES {
                let _ = retry_backpressured_commands(&ui_bp);
            }
            assert!(ui_bp.pending_backpressure.borrow().is_empty());
            assert!(ui_bp.backpressured_remote_opens.borrow().is_empty());
            assert_eq!(
                ui_bp.accepted_remote_opens.borrow().get(&pair).copied(),
                Some(1),
                "P2-1: exhausting backpressured retry must clear backpressured count while preserving accepted count"
            );
        }

        // 3. P2-6: when `cleared > 0`, `acknowledge_unresolved_remote_creates` MUST NOT wipe
        //    unrelated validation errors (`notice == None`) or another `(host2, sw2)` notice!
        {
            let ui_p26 = make_test_ui_store(make_active_thread_store("thr-p26"));
            let push_unresolved = |host: &str, sw: &str| {
                ui_p26
                    .unresolved_expired_remote_creates
                    .borrow_mut()
                    .entry((host.to_owned(), sw.to_owned()))
                    .or_default()
                    .push_back(crate::store::UnresolvedExpiredRemoteCreate {
                        preexisting_remote_thread_ids: std::collections::HashSet::new(),
                    });
            };

            // (a) `cleared > 0` with plain validation error (`notice == None`) -> preserve error!
            push_unresolved("h1", "sw1");
            {
                let mut tr = ui_p26.transient.borrow_mut();
                tr.last_submit_rejection = Some("普通校验错误，不得误清".to_owned());
                tr.remote_create_verification_notice = None;
            }
            assert_eq!(
                acknowledge_unresolved_remote_creates(&ui_p26, "h1", "sw1"),
                1
            );
            assert_eq!(
                ui_p26.transient.borrow().last_submit_rejection.as_deref(),
                Some("普通校验错误，不得误清")
            );

            // (b) `cleared > 0` with notice owned by `(h2, sw2)` -> preserve `(h2, sw2)` notice & copy!
            push_unresolved("h1", "sw1");
            {
                let mut tr = ui_p26.transient.borrow_mut();
                tr.last_submit_rejection = Some("h2 核验提醒".to_owned());
                tr.remote_create_verification_notice = Some(("h2".to_owned(), "sw2".to_owned()));
            }
            assert_eq!(
                acknowledge_unresolved_remote_creates(&ui_p26, "h1", "sw1"),
                1
            );
            assert_eq!(
                ui_p26.transient.borrow().last_submit_rejection.as_deref(),
                Some("h2 核验提醒")
            );
            assert_eq!(
                ui_p26.transient.borrow().remote_create_verification_notice,
                Some(("h2".to_owned(), "sw2".to_owned()))
            );

            // (c) `cleared > 0` with matching notice `(h1, sw1)` -> clear both copy and key!
            push_unresolved("h1", "sw1");
            {
                let mut tr = ui_p26.transient.borrow_mut();
                tr.last_submit_rejection = Some("h1 核验提醒".to_owned());
                tr.remote_create_verification_notice = Some(("h1".to_owned(), "sw1".to_owned()));
            }
            assert_eq!(
                acknowledge_unresolved_remote_creates(&ui_p26, "h1", "sw1"),
                1
            );
            assert!(ui_p26.transient.borrow().last_submit_rejection.is_none());
            assert!(
                ui_p26
                    .transient
                    .borrow()
                    .remote_create_verification_notice
                    .is_none()
            );
        }

        // 4. R-205h P1 core counterexample:
        //    U1 & U2 accepted -> Opened(U1) -> post-open Error("RemoteThreadStream(H/U)")
        //    -> switch to NewThread(H, W) -> Opened(U2) -> submit Y(v2) -> late Opened(X) -> Y fails!
        //    The post-open stream error MUST decrement `opened_unclosed_streams` ONLY and NEVER
        //    consume U2's accepted token!
        {
            update_ui_preferences(|p| *p = UiPreferences::default());
            let ui = Rc::new(make_test_ui_store(make_active_thread_store("thr-r7-p1")));
            let creates = Rc::new(Cell::new(0usize));
            let c_cnt = Rc::clone(&creates);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if matches!(cmd, UiCommand::CreateRemoteThread { .. }) {
                    c_cnt.set(c_cnt.get() + 1);
                }
                Ok(SendDisposition::Queued)
            }));
            let driver = Rc::new(RefCell::new(PumpDriver::new()));
            super::pump::install_driver_recovery_hooks(&driver, &ui, None);

            let mut seq = 0u64;
            let mut next_seq = || {
                seq += 1;
                seq
            };
            let host = "peer-r7-p1";
            let sw = "sw-r7-p1";
            let rkey = WorkbenchStore::remote_new_thread_draft_key(host, sw);
            let u_id = "rem-r7-p1-u";

            let _ = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteHostThreadsLoaded(
                        workbench_core::peer::RemoteHostThreadsPage {
                            host_id: host.to_owned(),
                            shared_workspace_id: Some(sw.to_owned()),
                            search: String::new(),
                            threads: vec![make_remote_summary(host, sw, "rem-p0")],
                            next_cursor: Some("p2".to_owned()),
                            has_more: true,
                            is_append: false,
                            shared_workspaces: None,
                        },
                    ),
                })],
                1,
            );
            handle_intent(
                &ui,
                UiIntent::NewThread {
                    workspace_id: None,
                    harness: Some(HarnessKind::Codex),
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                },
            );
            let v1_0 = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(v1_0),
                    mutation: DraftMutation::SetText("p1-x-v1".to_owned()),
                },
            );
            let v1 = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, "p1-x-v1", v1)),
            );
            std::thread::sleep(Duration::from_millis(2));
            let lag = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Lagged {
                    missed_from_seq: next_seq(),
                }],
                2,
            );
            assert!(dispatch_recovery_command(&ui, lag.post_ack_commands[0].clone()).is_ok());
            let _ = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::InitialStateLoaded(initial_snapshot_with_peers(&[host])),
                })],
                3,
            );
            assert!(ui.finish_expired_pending_create_verification());
            let _ = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteHostThreadsLoaded(
                        workbench_core::peer::RemoteHostThreadsPage {
                            host_id: host.to_owned(),
                            shared_workspace_id: Some(sw.to_owned()),
                            search: String::new(),
                            threads: vec![make_remote_summary(host, sw, u_id)],
                            next_cursor: None,
                            has_more: false,
                            is_append: true,
                            shared_workspaces: None,
                        },
                    ),
                })],
                4,
            );

            // Accept U1 and U2 back-to-back.
            handle_intent(
                &ui,
                UiIntent::SelectThread {
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                    thread_id: u_id.to_owned(),
                    target_seq: None,
                },
            );
            handle_intent(
                &ui,
                UiIntent::SelectThread {
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                    thread_id: u_id.to_owned(),
                    target_seq: None,
                },
            );
            let pair = (host.to_owned(), u_id.to_owned());
            assert_eq!(
                ui.accepted_remote_opens.borrow().get(&pair).copied(),
                Some(2)
            );

            // Opened(U1): accepted 2 -> 1, opened_unclosed_streams 0 -> 1.
            let _ = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, u_id),
                        snapshot: make_remote_snapshot(u_id, "m-p1-u1"),
                        pending_interactions: Vec::new(),
                        subscription_id: 801,
                    },
                })],
                5,
            );
            assert_eq!(
                ui.accepted_remote_opens.borrow().get(&pair).copied(),
                Some(1)
            );
            assert_eq!(
                ui.opened_unclosed_streams.borrow().get(&pair).copied(),
                Some(1)
            );

            // Post-open Error("RemoteThreadStream(H/U)") on U1's stream: MUST consume
            // opened_unclosed_streams 1 -> 0 and NEVER touch accepted_remote_opens (stays 1)!
            let _ = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::Error {
                        operation: format!("RemoteThreadStream({host}/{u_id})"),
                        message: "stream reconnect exhausted after Opened(U1)".to_owned(),
                    },
                })],
                6,
            );
            assert!(ui.opened_unclosed_streams.borrow().get(&pair).is_none());
            assert_eq!(
                ui.accepted_remote_opens.borrow().get(&pair).copied(),
                Some(1),
                "R-205h P1: post-open stream error on U1 must NEVER consume U2's accepted token"
            );

            // Switch back to NewThread(H, W), then deliver Opened(U2)!
            handle_intent(
                &ui,
                UiIntent::NewThread {
                    workspace_id: None,
                    harness: Some(HarnessKind::Codex),
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                },
            );
            let sel_nt = ui.latest_selection.borrow().clone();
            let _ = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, u_id),
                        snapshot: make_remote_snapshot(u_id, "m-p1-u2"),
                        pending_interactions: Vec::new(),
                        subscription_id: 802,
                    },
                })],
                7,
            );
            assert!(ui.accepted_remote_opens.borrow().get(&pair).is_none());
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(1),
                "R-205h P1: Opened(U2) must remain from_known_open and preserve unresolved X"
            );
            assert!(!ui.is_reconciled_expired_remote_id(host, sw, u_id));
            assert_eq!(*ui.latest_selection.borrow(), sel_nt);
            assert!(ui.model.borrow().active_remote_thread.is_none());

            // Submit Y(v2) -> tainted_at_creation == true -> late Opened(X) -> Y fails -> v2 safe!
            let v2_0 = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(v2_0),
                    mutation: DraftMutation::SetText("p1-y-v2-safe".to_owned()),
                },
            );
            let v2 = ui.model.borrow().draft_version_for(Some(&rkey));
            ui.mark_draft_dirty(rkey.clone(), v2);
            ui.confirmed_draft_versions.borrow_mut().remove(&rkey);
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, "p1-y-v2-safe", v2)),
            );
            assert!(
                ui.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.is_accepted() && p.tainted_at_creation)
            );
            let _ = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-p1-late-x"),
                        snapshot: make_remote_snapshot("rem-p1-late-x", "m-late-x"),
                        pending_interactions: Vec::new(),
                        subscription_id: 803,
                    },
                })],
                8,
            );
            let _ = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::Error {
                        operation: format!("CreateRemoteThread({host}/{sw})"),
                        message: "Y failed".to_owned(),
                    },
                })],
                9,
            );
            assert!(ui.pending_thread_create.borrow().is_none());
            assert_eq!(
                ui.model.borrow().draft_payload_for(Some(&rkey)).text,
                "p1-y-v2-safe"
            );
            assert_eq!(ui.dirty_draft_owners.borrow().get(&rkey).copied(), Some(v2));
            assert!(ui.confirmed_draft_versions.borrow().get(&rkey).is_none());
            assert!(ui.model.borrow().active_remote_thread.is_none());

            // Explicit acknowledge -> new create Z claims cleanly!
            assert_eq!(acknowledge_unresolved_remote_creates(&ui, host, sw), 1);
            let vz_0 = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(vz_0),
                    mutation: DraftMutation::SetText("p1-z-clean".to_owned()),
                },
            );
            let vz = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, "p1-z-clean", vz)),
            );
            let _ = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-p1-z-ok"),
                        snapshot: make_remote_snapshot("rem-p1-z-ok", "m-z"),
                        pending_interactions: Vec::new(),
                        subscription_id: 804,
                    },
                })],
                10,
            );
            assert_eq!(
                ui.model
                    .borrow()
                    .active_remote_thread
                    .as_ref()
                    .map(|v| v.summary.thread_id.as_str()),
                Some("rem-p1-z-ok")
            );
        }

        // 5. Existing active stream variant: U already has an opened stream U0 -> accept U1 & U2
        //    -> U0 emits Error("RemoteThreadStream(H/U)") -> switch to NewThread -> both Opened(U1)
        //    and Opened(U2) preserve `from_known_open` and never pop unresolved X!
        {
            update_ui_preferences(|p| *p = UiPreferences::default());
            let ui = make_test_ui_store(make_active_thread_store("thr-r7-u0"));
            *ui.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
            let mut drv = PumpDriver::new();
            let host = "peer-r7-u0";
            let sw = "sw-r7-u0";
            let u_id = "rem-u0";
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::InitialStateLoaded(initial_snapshot_with_peers(&[host])),
                })],
                1,
            );
            ui.unresolved_expired_remote_creates
                .borrow_mut()
                .entry((host.to_owned(), sw.to_owned()))
                .or_default()
                .push_back(crate::store::UnresolvedExpiredRemoteCreate {
                    preexisting_remote_thread_ids: std::collections::HashSet::new(),
                });

            // Establish already-opened stream U0.
            handle_intent(
                &ui,
                UiIntent::SelectThread {
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                    thread_id: u_id.to_owned(),
                    target_seq: None,
                },
            );
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, u_id),
                        snapshot: make_remote_snapshot(u_id, "m-u0"),
                        pending_interactions: Vec::new(),
                        subscription_id: 810,
                    },
                })],
                2,
            );
            let pair = (host.to_owned(), u_id.to_owned());
            assert!(ui.accepted_remote_opens.borrow().get(&pair).is_none());
            assert_eq!(
                ui.opened_unclosed_streams.borrow().get(&pair).copied(),
                Some(1)
            );

            // Accept U1 and U2 -> U0 emits RemoteThreadStream error -> switch to NewThread ->
            // both Opened(U1) and Opened(U2) arrive with `from_known_open == true`!
            handle_intent(
                &ui,
                UiIntent::SelectThread {
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                    thread_id: u_id.to_owned(),
                    target_seq: None,
                },
            );
            handle_intent(
                &ui,
                UiIntent::SelectThread {
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                    thread_id: u_id.to_owned(),
                    target_seq: None,
                },
            );
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 3,
                    event: CoreEvent::Error {
                        operation: format!("RemoteThreadStream({host}/{u_id})"),
                        message: "old U0 stream error".to_owned(),
                    },
                })],
                3,
            );
            assert_eq!(
                ui.accepted_remote_opens.borrow().get(&pair).copied(),
                Some(2)
            );
            handle_intent(
                &ui,
                UiIntent::NewThread {
                    workspace_id: None,
                    harness: Some(HarnessKind::Codex),
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                },
            );
            let _ = drv.process_frames(
                &ui,
                vec![
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 4,
                        event: CoreEvent::RemoteThreadOpened {
                            host_id: host.to_owned(),
                            thread: make_remote_summary(host, sw, u_id),
                            snapshot: make_remote_snapshot(u_id, "m-u1"),
                            pending_interactions: Vec::new(),
                            subscription_id: 811,
                        },
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 5,
                        event: CoreEvent::RemoteThreadOpened {
                            host_id: host.to_owned(),
                            thread: make_remote_summary(host, sw, u_id),
                            snapshot: make_remote_snapshot(u_id, "m-u2"),
                            pending_interactions: Vec::new(),
                            subscription_id: 812,
                        },
                    }),
                ],
                4,
            );
            assert!(ui.accepted_remote_opens.borrow().get(&pair).is_none());
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(1),
                "existing-stream Error must preserve both U1 and U2 accepted tokens"
            );
            assert!(ui.model.borrow().active_remote_thread.is_none());
        }

        // 6. Silent cancellation residue (U1 cancelled without terminal event, only Opened(U2)
        //    arrives -> after ack, new thread Z still claims cleanly), plus
        //    `prune_invalid_navigation_backpressure` release & global key cap!
        {
            update_ui_preferences(|p| *p = UiPreferences::default());
            let ui = make_test_ui_store(make_active_thread_store("thr-r7-cancel"));
            let full = Rc::new(Cell::new(false));
            let f_c = Rc::clone(&full);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if f_c.get() {
                    Err(CommandSendError::Backpressure {
                        command: Box::new(cmd),
                        capacity: 1,
                    })
                } else {
                    Ok(SendDisposition::Queued)
                }
            }));
            let mut drv = PumpDriver::new();
            let host = "peer-r7-cancel";
            let sw = "sw-r7-cancel";
            let rkey = WorkbenchStore::remote_new_thread_draft_key(host, sw);
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::InitialStateLoaded(initial_snapshot_with_peers(&[host])),
                })],
                1,
            );
            ui.unresolved_expired_remote_creates
                .borrow_mut()
                .entry((host.to_owned(), sw.to_owned()))
                .or_default()
                .push_back(crate::store::UnresolvedExpiredRemoteCreate {
                    preexisting_remote_thread_ids: std::collections::HashSet::new(),
                });

            // U1 + U2 accepted, U1 silently cancelled, switch to NewThread, only Opened(U2) arrives.
            handle_intent(
                &ui,
                UiIntent::SelectThread {
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                    thread_id: "rem-cancel-u".to_owned(),
                    target_seq: None,
                },
            );
            handle_intent(
                &ui,
                UiIntent::SelectThread {
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                    thread_id: "rem-cancel-u".to_owned(),
                    target_seq: None,
                },
            );
            // Also backpressure a 3rd open, then switch to NewThread -> prune releases bp ONLY!
            full.set(true);
            handle_intent(
                &ui,
                UiIntent::SelectThread {
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                    thread_id: "rem-cancel-u".to_owned(),
                    target_seq: None,
                },
            );
            let pair = (host.to_owned(), "rem-cancel-u".to_owned());
            assert_eq!(
                ui.accepted_remote_opens.borrow().get(&pair).copied(),
                Some(2)
            );
            assert_eq!(
                ui.backpressured_remote_opens.borrow().get(&pair).copied(),
                Some(1)
            );
            full.set(false);
            handle_intent(
                &ui,
                UiIntent::NewThread {
                    workspace_id: None,
                    harness: Some(HarnessKind::Codex),
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                },
            );
            assert!(
                ui.backpressured_remote_opens.borrow().is_empty(),
                "prune_invalid_navigation_backpressure must release backpressured_remote_opens"
            );
            assert_eq!(
                ui.accepted_remote_opens.borrow().get(&pair).copied(),
                Some(2),
                "prune_invalid_navigation_backpressure must preserve accepted_remote_opens"
            );

            // Only Opened(U2) arrives (2 -> 1 residue): still from_known_open, unresolved stays 1.
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-cancel-u"),
                        snapshot: make_remote_snapshot("rem-cancel-u", "m-u2"),
                        pending_interactions: Vec::new(),
                        subscription_id: 820,
                    },
                })],
                2,
            );
            assert_eq!(
                ui.accepted_remote_opens.borrow().get(&pair).copied(),
                Some(1)
            );
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(1)
            );

            // After explicit acknowledge, creating a brand-new thread Z (id != rem-cancel-u)
            // still claims cleanly even with U's residue!
            assert_eq!(acknowledge_unresolved_remote_creates(&ui, host, sw), 1);
            let vz_0 = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(vz_0),
                    mutation: DraftMutation::SetText("z-after-cancel".to_owned()),
                },
            );
            let vz = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, "z-after-cancel", vz)),
            );
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 3,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-cancel-z"),
                        snapshot: make_remote_snapshot("rem-cancel-z", "m-z"),
                        pending_interactions: Vec::new(),
                        subscription_id: 821,
                    },
                })],
                3,
            );
            assert_eq!(
                ui.model
                    .borrow()
                    .active_remote_thread
                    .as_ref()
                    .map(|v| v.summary.thread_id.as_str()),
                Some("rem-cancel-z")
            );

            // Global key cap guard (`MAX_ACCEPTED_REMOTE_OPEN_KEYS`) bounds long-session residue!
            let active_pair = (host.to_owned(), "rem-cancel-z".to_owned());
            ui.record_accepted_remote_open(active_pair.0.clone(), active_pair.1.clone());
            for i in 0..(crate::store::MAX_ACCEPTED_REMOTE_OPEN_KEYS + 32) {
                ui.record_accepted_remote_open(host.to_owned(), format!("rem-cap-{i}"));
            }
            assert!(
                ui.accepted_remote_opens.borrow().len()
                    <= crate::store::MAX_ACCEPTED_REMOTE_OPEN_KEYS
            );
            assert!(
                ui.accepted_remote_opens.borrow().contains_key(&active_pair),
                "global key cap eviction must protect the currently active remote thread key"
            );
        }

        // 7. R-205h R2 P1: extended 512-key eviction protection set (`active_key`, `selected_key`
        //    distinct from active, `backpressured`, `pending_effect`, `opened_unclosed_streams`,
        //    and hosts with pending/unresolved creates) + `evicted_remote_open_keys` conservative
        //    ring protecting late `Opened(U)` from popping `X` OR hijacking `Y(v2)`!
        {
            update_ui_preferences(|p| *p = UiPreferences::default());
            let ui_ev = make_test_ui_store(make_active_thread_store("thr-r7-evict"));
            *ui_ev.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
            let mut drv = PumpDriver::new();
            let host = "peer-evict";
            let other_host = "peer-filler";
            let sw = "sw-evict";
            let rkey = WorkbenchStore::remote_new_thread_draft_key(host, sw);
            let _ = drv.process_frames(
                &ui_ev,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::InitialStateLoaded(initial_snapshot_with_peers(&[
                        host, other_host,
                    ])),
                })],
                1,
            );

            // (a) Verify all protected keys survive full-cap eviction (and active != selected)!
            let k_active = (host.to_owned(), "rem-active".to_owned());
            let k_selected = (host.to_owned(), "rem-selected".to_owned());
            let k_bp = (host.to_owned(), "rem-bp".to_owned());
            let k_pend_eff = (host.to_owned(), "rem-pend-eff".to_owned());
            let k_opened = (host.to_owned(), "rem-opened".to_owned());
            let k_unres_host = ("peer-unres".to_owned(), "rem-unres".to_owned());

            ui_ev
                .model
                .borrow_mut()
                .apply_remote_thread_opened_with_pending(
                    k_active.0.clone(),
                    make_remote_summary(&k_active.0, sw, &k_active.1),
                    make_remote_snapshot(&k_active.1, "m-act"),
                    Vec::new(),
                    900,
                );
            *ui_ev.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
                host_id: Some(k_selected.0.clone()),
                shared_workspace_id: Some(sw.to_owned()),
                thread_id: k_selected.1.clone(),
                target_local_seq: None,
                generation: 99,
            });
            ui_ev.record_accepted_remote_open(k_active.0.clone(), k_active.1.clone());
            ui_ev.record_accepted_remote_open(k_selected.0.clone(), k_selected.1.clone());
            ui_ev.record_accepted_remote_open(k_bp.0.clone(), k_bp.1.clone());
            ui_ev.record_backpressured_remote_open(k_bp.0.clone(), k_bp.1.clone());
            ui_ev.record_accepted_remote_open(k_pend_eff.0.clone(), k_pend_eff.1.clone());
            ui_ev.record_pending_effect_remote_open(k_pend_eff.0.clone(), k_pend_eff.1.clone());
            ui_ev.record_accepted_remote_open(k_opened.0.clone(), k_opened.1.clone());
            ui_ev.record_opened_remote_stream(k_opened.0.clone(), k_opened.1.clone());
            ui_ev
                .unresolved_expired_remote_creates
                .borrow_mut()
                .entry((k_unres_host.0.clone(), "sw-u".to_owned()))
                .or_default()
                .push_back(crate::store::UnresolvedExpiredRemoteCreate {
                    preexisting_remote_thread_ids: std::collections::HashSet::new(),
                });
            ui_ev.record_accepted_remote_open(k_unres_host.0.clone(), k_unres_host.1.clone());

            // Also record an unprotected pending key `U` on `host` (currently switched away, no
            // pending/unresolved on `host` yet), then fill 512 unprotected keys on `other_host`!
            let k_u = (host.to_owned(), "rem-evicted-u".to_owned());
            ui_ev.record_accepted_remote_open(k_u.0.clone(), k_u.1.clone());
            for i in 0..(crate::store::MAX_ACCEPTED_REMOTE_OPEN_KEYS + 16) {
                ui_ev.record_accepted_remote_open(other_host.to_owned(), format!("rem-fill-{i}"));
            }
            // All 6 protected keys MUST remain in `accepted_remote_opens`, while unprotected `U`
            // was evicted into `evicted_remote_open_keys`!
            {
                let acc = ui_ev.accepted_remote_opens.borrow();
                assert!(acc.contains_key(&k_active));
                assert!(acc.contains_key(&k_selected));
                assert!(acc.contains_key(&k_bp));
                assert!(acc.contains_key(&k_pend_eff));
                assert!(acc.contains_key(&k_opened));
                assert!(acc.contains_key(&k_unres_host));
                assert!(!acc.contains_key(&k_u));
            }
            assert!(
                ui_ev.is_evicted_remote_open(host, "rem-evicted-u"),
                "R-205h R2 P1: evicted unprotected key U must be preserved in evicted_remote_open_keys"
            );

            // (b) Now switch to NewThread(host, sw) with unresolved X, then deliver late Opened(U):
            //     evicted ring MUST keep `from_known_open == true` -> never pop X!
            ui_ev
                .unresolved_expired_remote_creates
                .borrow_mut()
                .entry((host.to_owned(), sw.to_owned()))
                .or_default()
                .push_back(crate::store::UnresolvedExpiredRemoteCreate {
                    preexisting_remote_thread_ids: std::collections::HashSet::new(),
                });
            handle_intent(
                &ui_ev,
                UiIntent::NewThread {
                    workspace_id: None,
                    harness: Some(HarnessKind::Codex),
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                },
            );
            let _ = drv.process_frames(
                &ui_ev,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 2,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-evicted-u"),
                        snapshot: make_remote_snapshot("rem-evicted-u", "m-evicted-u"),
                        pending_interactions: Vec::new(),
                        subscription_id: 901,
                    },
                })],
                2,
            );
            assert_eq!(
                ui_ev
                    .unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(1),
                "R-205h R2 P1: late Opened(U) for evicted key MUST NOT pop unresolved X"
            );
            assert!(!ui_ev.is_reconciled_expired_remote_id(host, sw, "rem-evicted-u"));
            assert!(ui_ev.model.borrow().active_remote_thread.is_none());

            // (c) Even with NO unresolved X (`tainted_at_creation == false`), submitting Y(v2)
            //     MUST include evicted key `U` in `preexisting_remote_thread_ids` so a late
            //     Opened(U) can NEVER hijack Y or write a false `record_draft_saved`!
            assert_eq!(acknowledge_unresolved_remote_creates(&ui_ev, host, sw), 1);
            // Remove `rem-evicted-u` from sidebar state to isolate the `evicted_remote_open_keys`
            // snapshot contribution.
            if let Some(st) = ui_ev.model.borrow_mut().remote_host_states.get_mut(host) {
                st.threads.retain(|t| t.thread_id != "rem-evicted-u");
            }
            let vy0 = ui_ev.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui_ev,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(vy0),
                    mutation: DraftMutation::SetText("r2-evict-y-v2".to_owned()),
                },
            );
            let vy = ui_ev.model.borrow().draft_version_for(Some(&rkey));
            ui_ev.mark_draft_dirty(rkey.clone(), vy);
            ui_ev.confirmed_draft_versions.borrow_mut().remove(&rkey);
            handle_intent(
                &ui_ev,
                UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, "r2-evict-y-v2", vy)),
            );
            assert!(
                ui_ev
                    .pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.preexisting_remote_thread_ids.contains("rem-evicted-u")),
                "R-205h R2 P1: preexisting_remote_thread_ids must include evicted_remote_open_keys"
            );
            let _ = drv.process_frames(
                &ui_ev,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 3,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-evicted-u"),
                        snapshot: make_remote_snapshot("rem-evicted-u", "m-evicted-u2"),
                        pending_interactions: Vec::new(),
                        subscription_id: 902,
                    },
                })],
                3,
            );
            assert!(
                ui_ev.pending_thread_create.borrow().is_some(),
                "late Opened(U) must not hijack pending create Y"
            );
            assert_eq!(
                ui_ev.model.borrow().draft_payload_for(Some(&rkey)).text,
                "r2-evict-y-v2"
            );
            assert_eq!(
                ui_ev.dirty_draft_owners.borrow().get(&rkey).copied(),
                Some(vy)
            );
            assert!(ui_ev.confirmed_draft_versions.borrow().get(&rkey).is_none());
            assert!(ui_ev.model.borrow().active_remote_thread.is_none());

            // (d) Verify when ALL 512+ keys are protected, cap is temporarily exceeded rather than
            //     ever evicting a protected key!
            let ui_all_prot = make_test_ui_store(WorkbenchStore::empty_state());
            ui_all_prot
                .unresolved_expired_remote_creates
                .borrow_mut()
                .entry(("peer-prot-all".to_owned(), "sw-all".to_owned()))
                .or_default()
                .push_back(crate::store::UnresolvedExpiredRemoteCreate {
                    preexisting_remote_thread_ids: std::collections::HashSet::new(),
                });
            for i in 0..(crate::store::MAX_ACCEPTED_REMOTE_OPEN_KEYS + 5) {
                ui_all_prot
                    .record_accepted_remote_open("peer-prot-all".to_owned(), format!("rem-p-{i}"));
            }
            assert_eq!(
                ui_all_prot.accepted_remote_opens.borrow().len(),
                crate::store::MAX_ACCEPTED_REMOTE_OPEN_KEYS + 5,
                "must NEVER evict protected keys even when cap is reached"
            );
        }

        // 8. R-205h R2 P2: opened-stream mirror loss via recovery `DropStale` AND `Lagged` on a
        //    tokenless `CreateRemoteThread` result stream -> user accepts `SelectThread(H, U)` ->
        //    old stream emits `Error("RemoteThreadStream(H/U)")` -> switch to `NewThread` ->
        //    `Opened(U)` arrives: accepted token MUST NOT be consumed, X stays unresolved, Y(v2)
        //    stays protected!
        for via_lagged in [false, true] {
            update_ui_preferences(|p| *p = UiPreferences::default());
            let ui_m = Rc::new(make_test_ui_store(make_active_thread_store("thr-r7-mir")));
            *ui_m.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
            let driver = Rc::new(RefCell::new(PumpDriver::new()));
            super::pump::install_driver_recovery_hooks(&driver, &ui_m, None);

            let mut seq = 0u64;
            let mut next_seq = || {
                seq += 1;
                seq
            };
            let host = "peer-mirror";
            let sw = "sw-mirror";
            let rkey = WorkbenchStore::remote_new_thread_draft_key(host, sw);
            let u_id = "rem-mirror-u";

            if via_lagged {
                // Submit X -> tokenless Opened(H, U) lost inside `Lagged` -> InitialStateLoaded ->
                // finish(X) -> user opens U -> old stream emits Error("RemoteThreadStream(H/U)")!
                handle_intent(
                    &ui_m,
                    UiIntent::NewThread {
                        workspace_id: None,
                        harness: Some(HarnessKind::Codex),
                        host_id: Some(host.to_owned()),
                        shared_workspace_id: Some(sw.to_owned()),
                    },
                );
                let v1_0 = ui_m.model.borrow().draft_version_for(Some(&rkey));
                handle_intent(
                    &ui_m,
                    UiIntent::MutateDraft {
                        target_owner: Some(rkey.clone()),
                        expected_version: Some(v1_0),
                        mutation: DraftMutation::SetText("mirror-x-v1".to_owned()),
                    },
                );
                let v1 = ui_m.model.borrow().draft_version_for(Some(&rkey));
                handle_intent(
                    &ui_m,
                    UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, "mirror-x-v1", v1)),
                );
                std::thread::sleep(Duration::from_millis(2));
                let lag = driver.borrow_mut().process_frames(
                    &ui_m,
                    vec![SubscriberFrame::Lagged {
                        missed_from_seq: next_seq(),
                    }],
                    1,
                );
                assert!(ui_m.remote_stream_mirror_uncertain.get());
                assert!(dispatch_recovery_command(&ui_m, lag.post_ack_commands[0].clone()).is_ok());
                let _ = driver.borrow_mut().process_frames(
                    &ui_m,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: next_seq(),
                        event: CoreEvent::InitialStateLoaded(initial_snapshot_with_peers(&[host])),
                    })],
                    2,
                );
                assert!(ui_m.finish_expired_pending_create_verification());
            } else {
                // Recovery active (`AwaitingActiveThreadReload` for another thread) drops tokenless
                // `RemoteThreadOpened(H, U)` via `DropStale` -> records `uncertain_opened_streams`!
                let _ = driver.borrow_mut().process_frames(
                    &ui_m,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: next_seq(),
                        event: CoreEvent::InitialStateLoaded(initial_snapshot_with_peers(&[host])),
                    })],
                    1,
                );
                let lag = driver.borrow_mut().process_frames(
                    &ui_m,
                    vec![SubscriberFrame::Lagged {
                        missed_from_seq: next_seq(),
                    }],
                    2,
                );
                // Clear global lag uncertainty to isolate exact `DropStale` -> `uncertain_opened_streams`!
                ui_m.remote_stream_mirror_uncertain.set(false);
                assert!(dispatch_recovery_command(&ui_m, lag.post_ack_commands[0].clone()).is_ok());
                let init_out = driver.borrow_mut().process_frames(
                    &ui_m,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: next_seq(),
                        event: CoreEvent::InitialStateLoaded(initial_snapshot_with_peers(&[host])),
                    })],
                    3,
                );
                for rcmd in &init_out.recovery_commands {
                    let _ = dispatch_recovery_command(&ui_m, rcmd.clone());
                }
                // Tokenless `RemoteThreadOpened(H, U)` arrives while awaiting local `thr-r7-mir` ->
                // classified `DropStale` and recorded in `uncertain_opened_streams`!
                let _ = driver.borrow_mut().process_frames(
                    &ui_m,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: next_seq(),
                        event: CoreEvent::RemoteThreadOpened {
                            host_id: host.to_owned(),
                            thread: make_remote_summary(host, sw, u_id),
                            snapshot: make_remote_snapshot(u_id, "m-dropped-u"),
                            pending_interactions: Vec::new(),
                            subscription_id: 910,
                        },
                    })],
                    4,
                );
                assert!(
                    ui_m.uncertain_opened_streams
                        .borrow()
                        .contains(&(host.to_owned(), u_id.to_owned())),
                    "DropStale on RemoteThreadOpened must record uncertain_opened_streams"
                );
                // Finish local recovery to Idle, then seed unresolved X.
                let _ = driver.borrow_mut().process_frames(
                    &ui_m,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: next_seq(),
                        event: CoreEvent::ThreadSelected {
                            thread: make_active_thread_store("thr-r7-mir").threads.remove(0),
                            tail_page: make_remote_snapshot("thr-r7-mir", "m-mir-done"),
                            draft: None,
                            usage: None,
                        },
                    })],
                    5,
                );
                assert_eq!(driver.borrow().recovery.stage, RecoveryStage::Idle);
                ui_m.unresolved_expired_remote_creates
                    .borrow_mut()
                    .entry((host.to_owned(), sw.to_owned()))
                    .or_default()
                    .push_back(crate::store::UnresolvedExpiredRemoteCreate {
                        preexisting_remote_thread_ids: std::collections::HashSet::new(),
                    });
            }

            // User accepts `SelectThread(H, U)` (accepted == 1), then old stream emits
            // `Error("RemoteThreadStream(H/U)")` -> accepted MUST remain 1!
            handle_intent(
                &ui_m,
                UiIntent::SelectThread {
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                    thread_id: u_id.to_owned(),
                    target_seq: None,
                },
            );
            let pair = (host.to_owned(), u_id.to_owned());
            assert_eq!(
                ui_m.accepted_remote_opens.borrow().get(&pair).copied(),
                Some(1)
            );
            let _ = driver.borrow_mut().process_frames(
                &ui_m,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::Error {
                        operation: format!("RemoteThreadStream({host}/{u_id})"),
                        message: "old dropped-opened stream error".to_owned(),
                    },
                })],
                6,
            );
            assert_eq!(
                ui_m.accepted_remote_opens.borrow().get(&pair).copied(),
                Some(1),
                "R-205h R2 P2 (via_lagged={via_lagged}): uncertain stream error must NOT consume accepted token"
            );

            // Switch to NewThread(H, W) -> Opened(U) arrives -> X still unresolved, Y(v2) protected!
            handle_intent(
                &ui_m,
                UiIntent::NewThread {
                    workspace_id: None,
                    harness: Some(HarnessKind::Codex),
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                },
            );
            let _ = driver.borrow_mut().process_frames(
                &ui_m,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, u_id),
                        snapshot: make_remote_snapshot(u_id, "m-u-ok"),
                        pending_interactions: Vec::new(),
                        subscription_id: 911,
                    },
                })],
                7,
            );
            assert!(ui_m.accepted_remote_opens.borrow().get(&pair).is_none());
            assert_eq!(
                ui_m.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(1)
            );
            let v2_0 = ui_m.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui_m,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(v2_0),
                    mutation: DraftMutation::SetText("mirror-y-v2".to_owned()),
                },
            );
            let v2 = ui_m.model.borrow().draft_version_for(Some(&rkey));
            ui_m.mark_draft_dirty(rkey.clone(), v2);
            ui_m.confirmed_draft_versions.borrow_mut().remove(&rkey);
            handle_intent(
                &ui_m,
                UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, "mirror-y-v2", v2)),
            );
            assert!(
                ui_m.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.is_accepted() && p.tainted_at_creation),
                "R-205h R2 P2 (via_lagged={via_lagged}): Y(v2) must retain tainted_at_creation"
            );
        }

        // 9. R-205h R3 P1 & P2-1: forward sequence gap (`SeqCheck::AcceptedWithGap`, NO explicit
        //    `SubscriberFrame::Lagged`) marks `remote_stream_mirror_uncertain`, protecting
        //    accepted open tokens from a lost tokenless creation stream's `RemoteThreadStream`
        //    error; AND `maybe_reset_remote_stream_mirror_uncertain` does NOT reset prematurely
        //    while `backpressured_remote_opens` is non-empty!
        {
            update_ui_preferences(|p| *p = UiPreferences::default());
            let ui_gap = Rc::new(make_test_ui_store(make_active_thread_store("thr-r7-gap")));
            *ui_gap.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
            let driver = Rc::new(RefCell::new(PumpDriver::new()));
            super::pump::install_driver_recovery_hooks(&driver, &ui_gap, None);

            let host = "peer-gap";
            let sw = "sw-gap";
            let rkey = WorkbenchStore::remote_new_thread_draft_key(host, sw);
            let u_id = "rem-gap-u";

            // Establish seq=1 baseline without Lagged, then submit X.
            let _ = driver.borrow_mut().process_frames(
                &ui_gap,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::InitialStateLoaded(initial_snapshot_with_peers(&[host])),
                })],
                1,
            );
            assert!(!ui_gap.remote_stream_mirror_uncertain.get());
            handle_intent(
                &ui_gap,
                UiIntent::NewThread {
                    workspace_id: None,
                    harness: Some(HarnessKind::Codex),
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                },
            );
            let v1_0 = ui_gap.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui_gap,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(v1_0),
                    mutation: DraftMutation::SetText("gap-x-v1".to_owned()),
                },
            );
            let v1 = ui_gap.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui_gap,
                UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, "gap-x-v1", v1)),
            );
            std::thread::sleep(Duration::from_millis(2));

            // Forward seq jump 1 -> 5 (NO `SubscriberFrame::Lagged`!): missing seq 2..4 could
            // contain a tokenless `RemoteThreadOpened(host, u_id)` -> MUST mark mirror uncertain!
            let gap_out = driver.borrow_mut().process_frames(
                &ui_gap,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 5,
                    event: CoreEvent::CodexConfigWarning {
                        message: "forward-gap-event".to_owned(),
                    },
                })],
                2,
            );
            assert!(
                ui_gap.remote_stream_mirror_uncertain.get(),
                "R-205h R3 P1: forward SeqCheck::AcceptedWithGap must mark remote_stream_mirror_uncertain"
            );
            assert_eq!(gap_out.recovery_commands.len(), 1);
            assert!(
                dispatch_recovery_command(&ui_gap, gap_out.recovery_commands[0].clone()).is_ok()
            );
            let _ = driver.borrow_mut().process_frames(
                &ui_gap,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 6,
                    event: CoreEvent::InitialStateLoaded(initial_snapshot_with_peers(&[host])),
                })],
                3,
            );
            assert!(ui_gap.finish_expired_pending_create_verification());

            // Accept `SelectThread(host, u_id)` -> old stream emits `RemoteThreadStream` error ->
            // accepted MUST remain 1 -> switch to NewThread -> `Opened(u_id)` keeps X unresolved
            // and keeps `Y(v2)` tainted!
            handle_intent(
                &ui_gap,
                UiIntent::SelectThread {
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                    thread_id: u_id.to_owned(),
                    target_seq: None,
                },
            );
            let pair = (host.to_owned(), u_id.to_owned());
            assert_eq!(
                ui_gap.accepted_remote_opens.borrow().get(&pair).copied(),
                Some(1)
            );
            let _ = driver.borrow_mut().process_frames(
                &ui_gap,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 7,
                    event: CoreEvent::Error {
                        operation: format!("RemoteThreadStream({host}/{u_id})"),
                        message: "gap-lost opened stream error".to_owned(),
                    },
                })],
                4,
            );
            assert_eq!(
                ui_gap.accepted_remote_opens.borrow().get(&pair).copied(),
                Some(1),
                "R-205h R3 P1: stream error after AcceptedWithGap must NOT consume accepted token"
            );
            handle_intent(
                &ui_gap,
                UiIntent::NewThread {
                    workspace_id: None,
                    harness: Some(HarnessKind::Codex),
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                },
            );
            let _ = driver.borrow_mut().process_frames(
                &ui_gap,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 8,
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, u_id),
                        snapshot: make_remote_snapshot(u_id, "m-gap-u"),
                        pending_interactions: Vec::new(),
                        subscription_id: 920,
                    },
                })],
                5,
            );
            assert!(ui_gap.accepted_remote_opens.borrow().get(&pair).is_none());
            assert_eq!(
                ui_gap
                    .unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(1)
            );
            let v2_0 = ui_gap.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui_gap,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(v2_0),
                    mutation: DraftMutation::SetText("gap-y-v2".to_owned()),
                },
            );
            let v2 = ui_gap.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui_gap,
                UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, "gap-y-v2", v2)),
            );
            assert!(
                ui_gap
                    .pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.is_accepted() && p.tainted_at_creation),
                "R-205h R3 P1: Y(v2) must remain tainted_at_creation after AcceptedWithGap"
            );

            // P2-1: `maybe_reset_remote_stream_mirror_uncertain` must NOT reset while
            // `backpressured_remote_opens` is non-empty!
            let ui_reset = make_test_ui_store(WorkbenchStore::empty_state());
            ui_reset.mark_remote_stream_mirror_uncertain();
            ui_reset
                .record_backpressured_remote_open("peer-bp-r".to_owned(), "rem-bp-r".to_owned());
            ui_reset.maybe_reset_remote_stream_mirror_uncertain();
            assert!(
                ui_reset.remote_stream_mirror_uncertain.get(),
                "R-205h R3 P2-1: must not reset remote_stream_mirror_uncertain while backpressured_remote_opens is non-empty"
            );
            ui_reset.release_backpressured_remote_open("peer-bp-r", "rem-bp-r");
            ui_reset.maybe_reset_remote_stream_mirror_uncertain();
            assert!(!ui_reset.remote_stream_mirror_uncertain.get());
        }

        owner.dispose();
    }

    #[test]
    fn r7_r2_04_dedup_aware_strict_monotonic_paging_with_in_flight_requests() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());

        let mk_seq_items = |range: std::ops::RangeInclusive<i64>| {
            range
                .map(|s| SequencedTranscriptItem {
                    item_seq: s,
                    item: TranscriptItem::assistant(
                        format!("msg-{s}"),
                        format!("body {s}"),
                        "刚刚",
                        false,
                    ),
                })
                .collect::<Vec<_>>()
        };

        let make_window_ui = |tid: &str| {
            let mut store = make_active_thread_store(tid);
            store.threads[0].transcript = (42..=89)
                .map(|s| {
                    TranscriptItem::assistant(
                        format!("msg-{s}"),
                        format!("body {s}"),
                        "刚刚",
                        false,
                    )
                })
                .collect();
            for s in 42..=89i64 {
                store.active_thread_item_seqs.insert(format!("msg-{s}"), s);
            }
            store.threads[0].earliest_loaded_seq = Some(42);
            store.threads[0].latest_loaded_seq = Some(89);
            store.threads[0].total_transcript_items = 300;
            store.threads[0].has_older_history = true;
            store.threads[0].has_newer_history = true;
            store.threads[0].transcript_loaded = true;
            let ui = make_test_ui_store(store);
            *ui.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
            ui
        };

        let extract_seqs = |ui: &UiStore| -> Vec<i64> {
            let model = ui.model.borrow();
            model.threads[0]
                .transcript
                .iter()
                .map(|item| {
                    *model
                        .active_thread_item_seqs
                        .get(item.id())
                        .expect("seq recorded")
                })
                .collect()
        };

        // 1. R7 §2.2 negative case 1: window 42..=89 with IN-FLIGHT `LoadOlderTranscript(T, 261, 10)`
        //    returning 251..=260 MUST be rejected without corrupting order or metadata, and MUST
        //    release the single-flight slot!
        {
            let ui = make_window_ui("thr-r7-old-bad");
            let mut drv = PumpDriver::new();
            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::Transcript,
                    thread_id: "thr-r7-old-bad".to_owned(),
                    before_seq: 261,
                    limit: 10,
                },
            );
            assert!(ui.page_coordinator.borrow().older_in_flight.is_some());
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                        thread_id: "thr-r7-old-bad".to_owned(),
                        items: mk_seq_items(251..=260),
                        total_items: 300,
                        earliest_seq: Some(251),
                        latest_seq: Some(260),
                        has_more: false,
                        has_newer: false,
                        payload_blobs: Vec::new(),
                    }),
                })],
                1,
            );
            assert_eq!(extract_seqs(&ui), (42..=89).collect::<Vec<i64>>());
            let thr = &ui.model.borrow().threads[0];
            assert_eq!(thr.earliest_loaded_seq, Some(42));
            assert_eq!(thr.latest_loaded_seq, Some(89));
            assert!(thr.has_older_history);
            assert!(ui.page_coordinator.borrow().older_in_flight.is_none());
        }

        // 2. R7 §2.2 negative case 2: window 42..=89 with IN-FLIGHT `LoadNewerTranscript(T, 40, 10)`
        //    returning 41..=50 (where 42..=50 deduplicate and 41 is a new misplaced item < 89)
        //    MUST be rejected so item 41 is NEVER appended after 89!
        {
            let ui = make_window_ui("thr-r7-new-bad");
            let mut drv = PumpDriver::new();
            handle_intent(
                &ui,
                UiIntent::LoadNewerTranscript {
                    consumer: PageConsumer::Transcript,
                    thread_id: "thr-r7-new-bad".to_owned(),
                    after_seq: 40,
                    limit: 10,
                },
            );
            assert!(ui.page_coordinator.borrow().newer_in_flight.is_some());
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::NewerTranscriptPageLoaded(TranscriptPage {
                        thread_id: "thr-r7-new-bad".to_owned(),
                        items: mk_seq_items(41..=50),
                        total_items: 300,
                        earliest_seq: Some(41),
                        latest_seq: Some(50),
                        has_more: true,
                        has_newer: false,
                        payload_blobs: Vec::new(),
                    }),
                })],
                1,
            );
            assert_eq!(extract_seqs(&ui), (42..=89).collect::<Vec<i64>>());
            let thr = &ui.model.borrow().threads[0];
            assert_eq!(thr.earliest_loaded_seq, Some(42));
            assert_eq!(thr.latest_loaded_seq, Some(89));
            assert!(thr.has_newer_history);
            assert!(ui.page_coordinator.borrow().newer_in_flight.is_none());
        }

        // 3. Legal overlapping Older positive case (42..=89, before=47 -> 37..=46, PLUS opposite
        //    side `latest_loaded_seq` shifts 89 -> 90 mid-flight to verify P2-4)!
        {
            let ui = make_window_ui("thr-r7-old-ok");
            let mut drv = PumpDriver::new();
            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::Transcript,
                    thread_id: "thr-r7-old-ok".to_owned(),
                    before_seq: 47,
                    limit: 10,
                },
            );
            // Opposite-side boundary changes while Older is in-flight (P2-4).
            {
                let mut model = ui.model.borrow_mut();
                model.threads[0].transcript.push(TranscriptItem::assistant(
                    "msg-90", "body 90", "刚刚", false,
                ));
                model
                    .active_thread_item_seqs
                    .insert("msg-90".to_owned(), 90);
                model.threads[0].latest_loaded_seq = Some(90);
            }
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                        thread_id: "thr-r7-old-ok".to_owned(),
                        items: mk_seq_items(37..=46),
                        total_items: 300,
                        earliest_seq: Some(37),
                        latest_seq: Some(46),
                        has_more: true,
                        has_newer: true,
                        payload_blobs: Vec::new(),
                    }),
                })],
                1,
            );
            assert_eq!(extract_seqs(&ui), (37..=90).collect::<Vec<i64>>());
            let thr = &ui.model.borrow().threads[0];
            assert_eq!(thr.earliest_loaded_seq, Some(37));
            assert_eq!(thr.latest_loaded_seq, Some(90));
            assert!(ui.page_coordinator.borrow().older_in_flight.is_none());
        }

        // 4. Legal overlapping Newer positive case (42..=89, after=84 -> 85..=94, PLUS opposite
        //    side `earliest_loaded_seq` shifts 42 -> 41 mid-flight to verify P2-4)!
        {
            let ui = make_window_ui("thr-r7-new-ok");
            let mut drv = PumpDriver::new();
            handle_intent(
                &ui,
                UiIntent::LoadNewerTranscript {
                    consumer: PageConsumer::Transcript,
                    thread_id: "thr-r7-new-ok".to_owned(),
                    after_seq: 84,
                    limit: 10,
                },
            );
            // Opposite-side boundary changes while Newer is in-flight (P2-4).
            {
                let mut model = ui.model.borrow_mut();
                model.threads[0].transcript.insert(
                    0,
                    TranscriptItem::assistant("msg-41", "body 41", "刚刚", false),
                );
                model
                    .active_thread_item_seqs
                    .insert("msg-41".to_owned(), 41);
                model.threads[0].earliest_loaded_seq = Some(41);
            }
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::NewerTranscriptPageLoaded(TranscriptPage {
                        thread_id: "thr-r7-new-ok".to_owned(),
                        items: mk_seq_items(85..=94),
                        total_items: 300,
                        earliest_seq: Some(85),
                        latest_seq: Some(94),
                        has_more: true,
                        has_newer: true,
                        payload_blobs: Vec::new(),
                    }),
                })],
                1,
            );
            assert_eq!(extract_seqs(&ui), (41..=94).collect::<Vec<i64>>());
            let thr = &ui.model.borrow().threads[0];
            assert_eq!(thr.earliest_loaded_seq, Some(41));
            assert_eq!(thr.latest_loaded_seq, Some(94));
            assert!(ui.page_coordinator.borrow().newer_in_flight.is_none());
        }

        // 5. Pure-duplicate misplaced older page (`42..=49` already present, `has_more = false`)
        //    MUST NOT overwrite `has_older_history`!
        {
            let ui = make_window_ui("thr-r7-dup-old");
            let mut drv = PumpDriver::new();
            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::Transcript,
                    thread_id: "thr-r7-dup-old".to_owned(),
                    before_seq: 50,
                    limit: 10,
                },
            );
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                        thread_id: "thr-r7-dup-old".to_owned(),
                        items: mk_seq_items(42..=49),
                        total_items: 300,
                        earliest_seq: Some(42),
                        latest_seq: Some(49),
                        has_more: false,
                        has_newer: true,
                        payload_blobs: Vec::new(),
                    }),
                })],
                1,
            );
            assert_eq!(extract_seqs(&ui), (42..=89).collect::<Vec<i64>>());
            assert!(ui.model.borrow().threads[0].has_older_history);
        }

        // 6. Pure-duplicate misplaced newer page (`81..=89` already present, `has_newer = false`)
        //    MUST NOT overwrite `has_newer_history`!
        {
            let ui = make_window_ui("thr-r7-dup-new");
            let mut drv = PumpDriver::new();
            handle_intent(
                &ui,
                UiIntent::LoadNewerTranscript {
                    consumer: PageConsumer::Transcript,
                    thread_id: "thr-r7-dup-new".to_owned(),
                    after_seq: 80,
                    limit: 10,
                },
            );
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::NewerTranscriptPageLoaded(TranscriptPage {
                        thread_id: "thr-r7-dup-new".to_owned(),
                        items: mk_seq_items(81..=89),
                        total_items: 300,
                        earliest_seq: Some(81),
                        latest_seq: Some(89),
                        has_more: true,
                        has_newer: false,
                        payload_blobs: Vec::new(),
                    }),
                })],
                1,
            );
            assert_eq!(extract_seqs(&ui), (42..=89).collect::<Vec<i64>>());
            assert!(ui.model.borrow().threads[0].has_newer_history);
        }

        // 7. R-205h R2-04 P2-1: misaligned empty pages (`before=30` when `earliest=42`,
        //    `after=100` when `latest=89`, and unsolicited empty pages) MUST be rejected without
        //    clearing `has_older_history` / `has_newer_history`, while exact-boundary empty pages
        //    (`before=42`, `after=89`) legitimately clear the history flags!
        {
            // (a) Unsolicited empty pages -> rejected!
            let ui_unsol = make_window_ui("thr-r7-empty-unsol");
            let mut drv_unsol = PumpDriver::new();
            let _ = drv_unsol.process_frames(
                &ui_unsol,
                vec![
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 1,
                        event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                            thread_id: "thr-r7-empty-unsol".to_owned(),
                            items: Vec::new(),
                            total_items: 300,
                            earliest_seq: None,
                            latest_seq: None,
                            has_more: false,
                            has_newer: true,
                            payload_blobs: Vec::new(),
                        }),
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 2,
                        event: CoreEvent::NewerTranscriptPageLoaded(TranscriptPage {
                            thread_id: "thr-r7-empty-unsol".to_owned(),
                            items: Vec::new(),
                            total_items: 300,
                            earliest_seq: None,
                            latest_seq: None,
                            has_more: true,
                            has_newer: false,
                            payload_blobs: Vec::new(),
                        }),
                    }),
                ],
                1,
            );
            assert!(ui_unsol.model.borrow().threads[0].has_older_history);
            assert!(ui_unsol.model.borrow().threads[0].has_newer_history);

            // (b) Misaligned cursor empty pages (`before=30` / `after=100`) -> rejected!
            let ui_mis = make_window_ui("thr-r7-empty-mis");
            let mut drv_mis = PumpDriver::new();
            handle_intent(
                &ui_mis,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::Transcript,
                    thread_id: "thr-r7-empty-mis".to_owned(),
                    before_seq: 30,
                    limit: 10,
                },
            );
            handle_intent(
                &ui_mis,
                UiIntent::LoadNewerTranscript {
                    consumer: PageConsumer::Transcript,
                    thread_id: "thr-r7-empty-mis".to_owned(),
                    after_seq: 100,
                    limit: 10,
                },
            );
            let _ = drv_mis.process_frames(
                &ui_mis,
                vec![
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 1,
                        event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                            thread_id: "thr-r7-empty-mis".to_owned(),
                            items: Vec::new(),
                            total_items: 300,
                            earliest_seq: None,
                            latest_seq: None,
                            has_more: false,
                            has_newer: true,
                            payload_blobs: Vec::new(),
                        }),
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 2,
                        event: CoreEvent::NewerTranscriptPageLoaded(TranscriptPage {
                            thread_id: "thr-r7-empty-mis".to_owned(),
                            items: Vec::new(),
                            total_items: 300,
                            earliest_seq: None,
                            latest_seq: None,
                            has_more: true,
                            has_newer: false,
                            payload_blobs: Vec::new(),
                        }),
                    }),
                ],
                1,
            );
            assert!(ui_mis.model.borrow().threads[0].has_older_history);
            assert!(ui_mis.model.borrow().threads[0].has_newer_history);
            assert!(ui_mis.page_coordinator.borrow().older_in_flight.is_none());
            assert!(ui_mis.page_coordinator.borrow().newer_in_flight.is_none());

            // (c) Exact boundary empty pages (`before=42` / `after=89`) -> allowed & clear flags!
            handle_intent(
                &ui_mis,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::Transcript,
                    thread_id: "thr-r7-empty-mis".to_owned(),
                    before_seq: 42,
                    limit: 10,
                },
            );
            handle_intent(
                &ui_mis,
                UiIntent::LoadNewerTranscript {
                    consumer: PageConsumer::Transcript,
                    thread_id: "thr-r7-empty-mis".to_owned(),
                    after_seq: 89,
                    limit: 10,
                },
            );
            let _ = drv_mis.process_frames(
                &ui_mis,
                vec![
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 3,
                        event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                            thread_id: "thr-r7-empty-mis".to_owned(),
                            items: Vec::new(),
                            total_items: 300,
                            earliest_seq: None,
                            latest_seq: None,
                            has_more: false,
                            has_newer: true,
                            payload_blobs: Vec::new(),
                        }),
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: 4,
                        event: CoreEvent::NewerTranscriptPageLoaded(TranscriptPage {
                            thread_id: "thr-r7-empty-mis".to_owned(),
                            items: Vec::new(),
                            total_items: 300,
                            earliest_seq: None,
                            latest_seq: None,
                            has_more: true,
                            has_newer: false,
                            payload_blobs: Vec::new(),
                        }),
                    }),
                ],
                2,
            );
            assert!(!ui_mis.model.borrow().threads[0].has_older_history);
            assert!(!ui_mis.model.borrow().threads[0].has_newer_history);
        }

        owner.dispose();
    }

    #[test]
    fn r7_r2_05_ordinary_local_navigation_backpressure_exact_target_seq() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());

        let mk_seq_items = |range: std::ops::RangeInclusive<i64>, prefix: &str| {
            range
                .map(|s| SequencedTranscriptItem {
                    item_seq: s,
                    item: TranscriptItem::assistant(
                        format!("{prefix}-{s}"),
                        format!("{prefix} {s}"),
                        "刚刚",
                        false,
                    ),
                })
                .collect::<Vec<_>>()
        };

        // Cover all 3 states required by R7 §2.3:
        //   0 = Idle
        //   1 = AwaitingInitialState
        //   2 = AwaitingPinnedHydration
        for state_mode in 0..3u8 {
            update_ui_preferences(|p| *p = UiPreferences::default());
            let mut prefs = UiPreferences::default();
            if state_mode == 2 {
                prefs.open_session_tab("local:thr-r7-a".to_owned(), None);
                prefs.set_session_tab_active(Some("local:thr-r7-a".to_owned()));
                update_ui_preferences(|p| *p = prefs.clone());
            }

            let store = make_active_thread_store("thr-r7-a");
            let ui = Rc::new(UiStore::new(
                store,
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
            ));
            let channel_full = Rc::new(Cell::new(false));
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let cf = Rc::clone(&channel_full);
            let s_c = Rc::clone(&sent);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if cf.get() {
                    Err(CommandSendError::Backpressure {
                        command: Box::new(cmd),
                        capacity: 1,
                    })
                } else {
                    s_c.borrow_mut().push(cmd);
                    Ok(SendDisposition::Queued)
                }
            }));
            let driver = Rc::new(RefCell::new(PumpDriver::new()));
            super::pump::install_driver_recovery_hooks(&driver, &ui, None);

            let mut seq = 0u64;
            let mut next_seq = || {
                seq += 1;
                seq
            };

            if state_mode >= 1 {
                let lag = driver.borrow_mut().process_frames(
                    &ui,
                    vec![SubscriberFrame::Lagged {
                        missed_from_seq: next_seq(),
                    }],
                    0,
                );
                assert!(dispatch_recovery_command(&ui, lag.post_ack_commands[0].clone()).is_ok());
                assert!(matches!(
                    driver.borrow().recovery.stage,
                    RecoveryStage::AwaitingInitialState { .. }
                ));
            }
            if state_mode == 2 {
                let mut snap = empty_initial_snapshot();
                snap.threads_page
                    .threads
                    .push(make_active_thread_store("thr-r7-a").threads.remove(0));
                let init_out = driver.borrow_mut().process_frames(
                    &ui,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: next_seq(),
                        event: CoreEvent::InitialStateLoaded(snap),
                    })],
                    1,
                );
                assert_eq!(init_out.recovery_commands.len(), 1);
                assert!(matches!(
                    &init_out.recovery_commands[0].command,
                    UiCommand::HydratePinnedThreads { .. }
                ));
                assert!(
                    dispatch_recovery_command(&ui, init_out.recovery_commands[0].clone()).is_ok()
                );
                assert!(matches!(
                    driver.borrow().recovery.stage,
                    RecoveryStage::AwaitingPinnedHydration { .. }
                ));
            }
            sent.borrow_mut().clear();

            // Channel full: queue ordinary plain `SelectThread(A)` plus two mutating writes to
            // verify strict write FIFO is untouched.
            channel_full.set(true);
            handle_intent(
                &ui,
                UiIntent::SelectThread {
                    host_id: None,
                    shared_workspace_id: None,
                    thread_id: "thr-r7-a".to_owned(),
                    target_seq: None,
                },
            );
            let _ = dispatch_core_command(&ui, UiCommand::SetBackgroundHostMode { enabled: true });
            let _ = dispatch_core_command(&ui, UiCommand::SetBackgroundHostMode { enabled: false });
            assert_eq!(ui.pending_backpressure.borrow().len(), 3);

            // Channel capacity recovers -> user jumps to `SelectThreadAtSeq(A, 50)` and succeeds!
            channel_full.set(false);
            handle_intent(
                &ui,
                UiIntent::SelectThread {
                    host_id: None,
                    shared_workspace_id: None,
                    thread_id: "thr-r7-a".to_owned(),
                    target_seq: Some(50),
                },
            );
            let at_seq_pos = sent
                .borrow()
                .iter()
                .position(|c| {
                    matches!(
                        c,
                        UiCommand::SelectThreadAtSeq {
                            thread_id,
                            target_seq: 50,
                            ..
                        } if thread_id == "thr-r7-a"
                    )
                })
                .expect("SelectThreadAtSeq(A, 50) accepted");

            // Advance remaining recovery phases (InitialStateLoaded / PinnedThreadsHydrated) AND
            // run batch-tail + timer backpressure retries!
            if state_mode == 1 {
                let mut snap = empty_initial_snapshot();
                snap.threads_page
                    .threads
                    .push(make_active_thread_store("thr-r7-a").threads.remove(0));
                let out = driver.borrow_mut().process_frames(
                    &ui,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: next_seq(),
                        event: CoreEvent::InitialStateLoaded(snap),
                    })],
                    2,
                );
                for rcmd in &out.recovery_commands {
                    if driver.borrow().recovery.is_command_valid(rcmd) {
                        let _ = dispatch_recovery_command(&ui, rcmd.clone());
                    }
                }
            } else if state_mode == 2 {
                let out = driver.borrow_mut().process_frames(
                    &ui,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: next_seq(),
                        event: CoreEvent::PinnedThreadsHydrated {
                            threads: vec![make_active_thread_store("thr-r7-a").threads.remove(0)],
                        },
                    })],
                    2,
                );
                for rcmd in &out.recovery_commands {
                    if driver.borrow().recovery.is_command_valid(rcmd) {
                        let _ = dispatch_recovery_command(&ui, rcmd.clone());
                    }
                }
            }

            // Batch-tail retry + timer retry!
            let _ = retry_backpressured_commands(&ui);
            let _ = retry_backpressured_commands(&ui);

            // Assert ZERO plain `SelectThread(A)` sent after `SelectThreadAtSeq(A, 50)`, and both
            // mutating writes preserved strict FIFO order `[true, false]`!
            let all_sent = sent.borrow().clone();
            assert_eq!(
                all_sent[at_seq_pos + 1..]
                    .iter()
                    .filter(|c| matches!(
                        c,
                        UiCommand::SelectThread { thread_id, .. } if thread_id == "thr-r7-a"
                    ))
                    .count(),
                0,
                "R7 §2.3 (mode={state_mode}): old plain SelectThread(A) MUST NEVER retry after SelectThreadAtSeq(A, 50)"
            );
            let write_order: Vec<bool> = all_sent
                .iter()
                .filter_map(|c| match c {
                    UiCommand::SetBackgroundHostMode { enabled } => Some(*enabled),
                    _ => None,
                })
                .collect();
            assert_eq!(
                write_order,
                vec![true, false],
                "R7 §2.3 (mode={state_mode}): unrelated mutating writes must preserve strict FIFO"
            );

            // Drain Core FIFO replies for every sent SelectThreadAtSeq(A, 50) (and any hypothetical
            // plain SelectThread would produce 261..=300 and fail our assertion below).
            for cmd in &all_sent {
                match cmd {
                    UiCommand::SelectThreadAtSeq {
                        thread_id,
                        target_seq: 50,
                        ..
                    } if thread_id == "thr-r7-a" => {
                        let _ = driver.borrow_mut().process_frames(
                            &ui,
                            vec![SubscriberFrame::Event(SequencedEvent {
                                seq: next_seq(),
                                event: CoreEvent::ThreadSelected {
                                    thread: make_active_thread_store("thr-r7-a").threads.remove(0),
                                    tail_page: TranscriptPage {
                                        thread_id: "thr-r7-a".to_owned(),
                                        items: mk_seq_items(42..=89, "hit50"),
                                        total_items: 300,
                                        earliest_seq: Some(42),
                                        latest_seq: Some(89),
                                        has_more: true,
                                        has_newer: true,
                                        payload_blobs: Vec::new(),
                                    },
                                    draft: None,
                                    usage: None,
                                },
                            })],
                            3,
                        );
                    }
                    UiCommand::SelectThread { thread_id, .. } if thread_id == "thr-r7-a" => {
                        let _ = driver.borrow_mut().process_frames(
                            &ui,
                            vec![SubscriberFrame::Event(SequencedEvent {
                                seq: next_seq(),
                                event: CoreEvent::ThreadSelected {
                                    thread: make_active_thread_store("thr-r7-a").threads.remove(0),
                                    tail_page: TranscriptPage {
                                        thread_id: "thr-r7-a".to_owned(),
                                        items: mk_seq_items(261..=300, "tail"),
                                        total_items: 300,
                                        earliest_seq: Some(261),
                                        latest_seq: Some(300),
                                        has_more: true,
                                        has_newer: false,
                                        payload_blobs: Vec::new(),
                                    },
                                    draft: None,
                                    usage: None,
                                },
                            })],
                            3,
                        );
                    }
                    _ => {}
                }
            }
            assert_eq!(driver.borrow().recovery.stage, RecoveryStage::Idle);
            let model = ui.model.borrow();
            let thr = model
                .threads
                .iter()
                .find(|t| t.id == "thr-r7-a")
                .expect("thr-r7-a");
            let seqs: Vec<i64> = thr
                .transcript
                .iter()
                .map(|item| {
                    *model
                        .active_thread_item_seqs
                        .get(item.id())
                        .expect("seq recorded")
                })
                .collect();
            assert_eq!(
                seqs,
                (42..=89).collect::<Vec<i64>>(),
                "R7 §2.3 (mode={state_mode}): after draining all replies, transcript must stay 42..=89"
            );
            assert!(seqs.contains(&50));
        }

        // Also verify distinct jump targets `A(50)` backpressured -> `A(80)` accepted prunes `A(50)`.
        {
            update_ui_preferences(|p| *p = UiPreferences::default());
            let ui = make_test_ui_store(make_active_thread_store("thr-r7-jump"));
            let full = Rc::new(Cell::new(true));
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let f_c = Rc::clone(&full);
            let s_c = Rc::clone(&sent);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if f_c.get() {
                    Err(CommandSendError::Backpressure {
                        command: Box::new(cmd),
                        capacity: 1,
                    })
                } else {
                    s_c.borrow_mut().push(cmd);
                    Ok(SendDisposition::Queued)
                }
            }));
            handle_intent(
                &ui,
                UiIntent::SelectThread {
                    host_id: None,
                    shared_workspace_id: None,
                    thread_id: "thr-r7-jump".to_owned(),
                    target_seq: Some(50),
                },
            );
            assert_eq!(ui.pending_backpressure.borrow().len(), 1);
            full.set(false);
            handle_intent(
                &ui,
                UiIntent::SelectThread {
                    host_id: None,
                    shared_workspace_id: None,
                    thread_id: "thr-r7-jump".to_owned(),
                    target_seq: Some(80),
                },
            );
            let _ = retry_backpressured_commands(&ui);
            assert!(ui.pending_backpressure.borrow().is_empty());
            assert_eq!(
                sent.borrow()
                    .iter()
                    .filter(|c| matches!(c, UiCommand::SelectThreadAtSeq { target_seq: 50, .. }))
                    .count(),
                0,
                "backpressured A(50) must be pruned once A(80) is selected"
            );
            assert_eq!(
                sent.borrow()
                    .iter()
                    .filter(|c| matches!(c, UiCommand::SelectThreadAtSeq { target_seq: 80, .. }))
                    .count(),
                1
            );
        }

        owner.dispose();
    }

    #[test]
    fn r7_r2_06_revoked_removed_closed_tab_stack_first_send_and_inflight_local_b() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());

        // Part A: Closed-tab undo stack (`Ctrl+Shift+T`) purge across Lagged-swallowed removal,
        // Lagged-swallowed revocation, direct removal, and direct revocation + valid local undo!
        for variant in 0..4u8 {
            update_ui_preferences(|p| *p = UiPreferences::default());
            let bus: EventSubscriptionRegistry<SequencedEvent> = EventSubscriptionRegistry::new();
            let sub = bus.subscribe(1);

            let mut prefs = UiPreferences::default();
            prefs.open_session_tab("local:thr-l".to_owned(), None);
            prefs.open_session_tab("remote:peer-h:rem-t".to_owned(), None);
            prefs.open_session_tab("remote:peer-h:rem-u".to_owned(), None);
            prefs.set_session_tab_active(Some("remote:peer-h:rem-t".to_owned()));
            update_ui_preferences(|p| *p = prefs.clone());

            let mut model = WorkbenchStore::empty_state();
            model.set_paired_peers(vec![PairedPeerRecord {
                host_id: "peer-h".to_owned(),
                display_name: "Peer H".to_owned(),
                cert_sha256: "fp".to_owned(),
                endpoints: Vec::new(),
                relay_url: None,
                paired_at_ms: 1,
                revoked: false,
                updated_at_ms: 1,
            }]);
            model
                .threads
                .push(make_active_thread_store("thr-l").threads.remove(0));
            model.apply_remote_thread_opened_with_pending(
                "peer-h".to_owned(),
                make_remote_summary("peer-h", "sw-h", "rem-t"),
                make_remote_snapshot("rem-t", "m-rt"),
                Vec::new(),
                10,
            );

            let ui = Rc::new(UiStore::new(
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
            ));
            *ui.pending_initial_hydration.borrow_mut() = false;
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let s_c = Rc::clone(&sent);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                s_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }));
            *ui.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
                host_id: Some("peer-h".to_owned()),
                shared_workspace_id: Some("sw-h".to_owned()),
                thread_id: "rem-t".to_owned(),
                target_local_seq: None,
                generation: 1,
            });
            let driver = Rc::new(RefCell::new(PumpDriver::new()));
            super::pump::install_driver_recovery_hooks(&driver, &ui, None);

            // Close valid local `thr-l` first, then close `remote:peer-h:rem-u` so `rem-u` sits
            // at the top of `closed_stack` while `rem-t` stays active!
            handle_intent(
                &ui,
                UiIntent::CloseSessionTab {
                    tab_key: "local:thr-l".to_owned(),
                },
            );
            handle_intent(
                &ui,
                UiIntent::CloseSessionTab {
                    tab_key: "remote:peer-h:rem-u".to_owned(),
                },
            );
            assert_eq!(
                ui.session_tabs.borrow().closed_stack,
                vec!["local:thr-l".to_owned(), "remote:peer-h:rem-u".to_owned()]
            );
            sent.borrow_mut().clear();

            let is_revoked_case = variant == 1 || variant == 3;
            let is_lagged_case = variant == 0 || variant == 1;

            let peer_ev = if is_revoked_case {
                CoreEvent::PairedPeerRevocationUpdated {
                    host_id: "peer-h".to_owned(),
                    revoked: true,
                    peers: vec![PairedPeerRecord {
                        host_id: "peer-h".to_owned(),
                        display_name: "Peer H".to_owned(),
                        cert_sha256: "fp".to_owned(),
                        endpoints: Vec::new(),
                        relay_url: None,
                        paired_at_ms: 1,
                        revoked: true,
                        updated_at_ms: 2,
                    }],
                }
            } else {
                CoreEvent::PairedPeerRemoved {
                    host_id: "peer-h".to_owned(),
                    peers: Vec::new(),
                }
            };

            if is_lagged_case {
                let _ = bus.publish(
                    1,
                    &SequencedEvent {
                        seq: 1,
                        event: CoreEvent::CodexConfigWarning {
                            message: "fill-cap-1".to_owned(),
                        },
                    },
                );
                let stats = bus.publish(
                    2,
                    &SequencedEvent {
                        seq: 2,
                        event: peer_ev,
                    },
                );
                assert_eq!(stats.newly_lagged, 1);
                let lag_out = driver
                    .borrow_mut()
                    .process_frames(&ui, sub.drain_ready(), 1);
                assert!(lag_out.needs_ack_resync);
                sub.ack_resync();
                assert!(
                    dispatch_recovery_command(&ui, lag_out.post_ack_commands[0].clone()).is_ok()
                );

                let mut snap = empty_initial_snapshot();
                snap.threads_page
                    .threads
                    .push(make_active_thread_store("thr-l").threads.remove(0));
                if is_revoked_case {
                    snap.paired_peers.push(PairedPeerRecord {
                        host_id: "peer-h".to_owned(),
                        display_name: "Peer H".to_owned(),
                        cert_sha256: "fp".to_owned(),
                        endpoints: Vec::new(),
                        relay_url: None,
                        paired_at_ms: 1,
                        revoked: true,
                        updated_at_ms: 2,
                    });
                }
                let _ = bus.publish(
                    3,
                    &SequencedEvent {
                        seq: 3,
                        event: CoreEvent::InitialStateLoaded(snap),
                    },
                );
                let _ = driver
                    .borrow_mut()
                    .process_frames(&ui, sub.drain_ready(), 2);
            } else {
                let _ = driver.borrow_mut().process_frames(
                    &ui,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: 1,
                        event: peer_ev,
                    })],
                    1,
                );
            }
            assert_eq!(driver.borrow().recovery.stage, RecoveryStage::Idle);
            assert!(
                !ui.session_tabs
                    .borrow()
                    .closed_stack
                    .iter()
                    .any(|k| k.starts_with("remote:peer-h:")),
                "R7 §2.4 (variant={variant}): closed_stack must purge all invalid host tabs"
            );
            sent.borrow_mut().clear();

            // Simulate Ctrl+Shift+T (`ReopenClosedTab`) -> MUST restore valid `local:thr-l` and
            // NEVER resurrect `remote:peer-h:rem-u`!
            handle_intent(&ui, UiIntent::ReopenClosedTab);
            assert!(
                !ui.session_tabs
                    .borrow()
                    .tabs
                    .iter()
                    .any(|k| k.starts_with("remote:peer-h:"))
            );
            assert!(
                !current_ui_preferences()
                    .session_tabs
                    .iter()
                    .any(|k| k.starts_with("remote:peer-h:"))
            );
            assert_eq!(
                ui.session_tabs.borrow().active_tab.as_deref(),
                Some("local:thr-l"),
                "R7 §2.4 (variant={variant}): valid closed local tab L must still reopen cleanly"
            );
            assert_eq!(
                sent.borrow()
                    .iter()
                    .filter(|c| matches!(
                        c,
                        UiCommand::OpenRemoteThread { host_id, .. } if host_id == "peer-h"
                    ))
                    .count(),
                0
            );

            // Defense-in-depth: even if an invalid remote entry sits at the top of `closed_stack`,
            // `ReopenClosedTab` MUST discard it without writing preferences, selecting, or sending,
            // AND still bump `session_tabs_rev` (`R-205h P2-1`)!
            ui.session_tabs
                .borrow_mut()
                .closed_stack
                .push("remote:peer-h:rem-u".to_owned());
            let tabs_rev_before = ui.signals.session_tabs_rev.get_untracked();
            handle_intent(&ui, UiIntent::ReopenClosedTab);
            assert!(ui.session_tabs.borrow().closed_stack.is_empty());
            assert!(
                ui.signals.session_tabs_rev.get_untracked() > tabs_rev_before,
                "R-205h P2-1: purging invalid closed_stack entries must still bump session_tabs_rev"
            );
            assert!(
                !current_ui_preferences()
                    .session_tabs
                    .iter()
                    .any(|k| k.starts_with("remote:peer-h:"))
            );
            assert_eq!(
                sent.borrow()
                    .iter()
                    .filter(|c| matches!(
                        c,
                        UiCommand::OpenRemoteThread { host_id, .. } if host_id == "peer-h"
                    ))
                    .count(),
                0
            );
        }

        // Part B: First-send gate in Idle + `handle_intent(SelectThread)` pre-selection guard
        // (`R-205h P2-2`) for removed/revoked hosts vs startup unknown compatibility!
        {
            update_ui_preferences(|p| *p = UiPreferences::default());
            let ui_gate = make_test_ui_store(make_active_thread_store("thr-keep"));
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let s_c = Rc::clone(&sent);
            *ui_gate.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                s_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }));
            // Startup unknown (`!paired_peers_authoritative`) -> MUST still allow first-send!
            assert!(!ui_gate.paired_peers_authoritative.get());
            assert!(
                dispatch_core_command(
                    &ui_gate,
                    UiCommand::OpenRemoteThread {
                        host_id: "peer-boot-ok".to_owned(),
                        thread_id: "rem-boot-ok".to_owned(),
                        shared_workspace_id: None,
                        tail_limit: 50,
                        stream_queue_capacity: None,
                    }
                )
                .is_ok()
            );
            assert_eq!(sent.borrow().len(), 1);
            sent.borrow_mut().clear();

            // Establish a valid local selection before authoritative rejection check.
            handle_intent(
                &ui_gate,
                UiIntent::SelectThread {
                    host_id: None,
                    shared_workspace_id: None,
                    thread_id: "thr-keep".to_owned(),
                    target_seq: None,
                },
            );
            sent.borrow_mut().clear();

            // Once authoritative without `peer-h`:
            // 1. Direct `dispatch_core_command(OpenRemoteThread)` is blocked (sent == 0).
            // 2. `handle_intent(UiIntent::SelectThread(peer-h))` is blocked BEFORE mutating
            //    `latest_selection` or recovery target (`R-205h P2-2`)!
            ui_gate.paired_peers_authoritative.set(true);
            assert!(
                dispatch_core_command(
                    &ui_gate,
                    UiCommand::OpenRemoteThread {
                        host_id: "peer-h".to_owned(),
                        thread_id: "rem-u".to_owned(),
                        shared_workspace_id: None,
                        tail_limit: 50,
                        stream_queue_capacity: None,
                    }
                )
                .is_err()
            );
            handle_intent(
                &ui_gate,
                UiIntent::SelectThread {
                    host_id: Some("peer-h".to_owned()),
                    shared_workspace_id: Some("sw-h".to_owned()),
                    thread_id: "rem-u".to_owned(),
                    target_seq: None,
                },
            );
            assert!(
                ui_gate
                    .latest_selection
                    .borrow()
                    .as_ref()
                    .is_some_and(|s| s.matches_local("thr-keep")),
                "R-205h P2-2: invalid remote SelectThread must not overwrite latest_selection"
            );
            assert!(sent.borrow().is_empty());
            assert!(ui_gate.pending_backpressure.borrow().is_empty());
            assert!(
                !ui_gate
                    .accepted_remote_opens
                    .borrow()
                    .contains_key(&("peer-h".to_owned(), "rem-u".to_owned()))
            );
            assert!(
                !ui_gate
                    .in_flight_remote_opens
                    .borrow()
                    .contains(&("peer-h".to_owned(), "rem-u".to_owned()))
            );
        }

        // Part C: Stale `active_remote_thread = Some(H/T)` resident while user already clicked
        // valid off-tab local `B` (in-flight reply not yet arrived):
        //   0 = authoritative InitialStateLoaded without H
        //   1 = direct PairedPeerRemoved(H)
        //   2 = direct PairedPeerRevocationUpdated(H, revoked=true)
        // MUST clear `active_remote_thread` & emit `ClearRemoteStreamScope`, MUST preserve
        // `latest_selection = Local(B)`, and subsequent `ThreadSelected(B)` MUST land cleanly!
        for case_kind in 0..3u8 {
            update_ui_preferences(|p| *p = UiPreferences::default());
            let mut prefs = UiPreferences::default();
            prefs.open_session_tab("remote:peer-h:rem-t".to_owned(), None);
            prefs.set_session_tab_active(Some("remote:peer-h:rem-t".to_owned()));
            update_ui_preferences(|p| *p = prefs.clone());

            let mut model = WorkbenchStore::empty_state();
            model.set_paired_peers(vec![PairedPeerRecord {
                host_id: "peer-h".to_owned(),
                display_name: "Peer H".to_owned(),
                cert_sha256: "fp".to_owned(),
                endpoints: Vec::new(),
                relay_url: None,
                paired_at_ms: 1,
                revoked: false,
                updated_at_ms: 1,
            }]);
            model
                .threads
                .push(make_active_thread_store("thr-b").threads.remove(0));
            model.apply_remote_thread_opened_with_pending(
                "peer-h".to_owned(),
                make_remote_summary("peer-h", "sw-h", "rem-t"),
                make_remote_snapshot("rem-t", "m-rt"),
                Vec::new(),
                42,
            );

            let ui = Rc::new(UiStore::new(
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
            ));
            *ui.pending_initial_hydration.borrow_mut() = false;
            *ui.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
            let driver = Rc::new(RefCell::new(PumpDriver::new()));
            super::pump::install_driver_recovery_hooks(&driver, &ui, None);

            // User clicks valid local thread B (NOT in session_tabs) before peer snapshot/event!
            handle_intent(
                &ui,
                UiIntent::SelectThread {
                    host_id: None,
                    shared_workspace_id: None,
                    thread_id: "thr-b".to_owned(),
                    target_seq: None,
                },
            );
            assert!(
                ui.latest_selection
                    .borrow()
                    .as_ref()
                    .is_some_and(|s| s.matches_local("thr-b"))
            );
            assert!(ui.model.borrow().active_remote_thread.is_some());

            // Verify reducer directly emits `ClearRemoteStreamScope`, clears `active_remote_thread`,
            // and preserves `latest_selection = Local("thr-b")`!
            let ev = match case_kind {
                0 => {
                    let mut snap = empty_initial_snapshot();
                    snap.threads_page
                        .threads
                        .push(make_active_thread_store("thr-b").threads.remove(0));
                    CoreEvent::InitialStateLoaded(snap)
                }
                1 => CoreEvent::PairedPeerRemoved {
                    host_id: "peer-h".to_owned(),
                    peers: Vec::new(),
                },
                _ => CoreEvent::PairedPeerRevocationUpdated {
                    host_id: "peer-h".to_owned(),
                    revoked: true,
                    peers: vec![PairedPeerRecord {
                        host_id: "peer-h".to_owned(),
                        display_name: "Peer H".to_owned(),
                        cert_sha256: "fp".to_owned(),
                        endpoints: Vec::new(),
                        relay_url: None,
                        paired_at_ms: 1,
                        revoked: true,
                        updated_at_ms: 2,
                    }],
                },
            };
            let mut dirty = crate::store::DirtyFlags::default();
            let mut effects = Vec::new();
            reduce(&ui, ev, &mut dirty, &mut effects);
            ui.commit_dirty(&dirty);

            assert!(
                ui.model.borrow().active_remote_thread.is_none(),
                "R7 §2.4 (case={case_kind}): stale invalid remote view must be cleared"
            );
            assert!(
                effects
                    .iter()
                    .any(|e| matches!(e, EffectRequest::ClearRemoteStreamScope)),
                "R7 §2.4 (case={case_kind}): ClearRemoteStreamScope must be emitted"
            );
            assert!(
                !effects.iter().any(|e| matches!(
                    e,
                    EffectRequest::DispatchCommand(cmd)
                        if matches!(&**cmd, UiCommand::OpenRemoteThread { .. })
                )),
                "R-205h P2-4 (case={case_kind}): preserving in-flight B must never emit OpenRemoteThread"
            );
            assert!(
                ui.latest_selection
                    .borrow()
                    .as_ref()
                    .is_some_and(|s| s.matches_local("thr-b")),
                "R7 §2.4 (case={case_kind}): valid in-flight local selection B must NOT be overwritten with blank NewThread"
            );

            // Subsequent `ThreadSelected(B)` lands cleanly with B's transcript!
            let _ = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::ThreadSelected {
                        thread: make_active_thread_store("thr-b").threads.remove(0),
                        tail_page: make_remote_snapshot("thr-b", "m-b-landed"),
                        draft: None,
                        usage: None,
                    },
                })],
                1,
            );
            let model = ui.model.borrow();
            assert_eq!(model.active_thread_id.as_deref(), Some("thr-b"));
            assert!(
                model
                    .active_thread()
                    .is_some_and(|t| t.transcript.iter().any(|i| i.id() == "m-b-landed")),
                "R7 §2.4 (case={case_kind}): ThreadSelected(B) must land with B's transcript"
            );
        }

        // Part D (`R-205h P2-3 & P2-4`):
        //   1. Invalid remote entry on top of valid local + valid remote entries in `closed_stack`
        //      is skipped so both valid entries reopen cleanly (including valid remote undo!).
        //   2. At 64-tab cap (`MAX_SESSION_TABS`), `ReopenClosedTab` does NOT pop/lose the valid
        //      candidate on `closed_stack`.
        //   3. `PairedPeerRevocationUpdated { host_id, revoked: true, peers: [] }` (partial peers
        //      list) still purges `host_id` from tabs, closed_stack, and open counters!
        {
            update_ui_preferences(|p| *p = UiPreferences::default());
            let mut model = WorkbenchStore::empty_state();
            model.set_paired_peers(vec![PairedPeerRecord {
                host_id: "peer-ok".to_owned(),
                display_name: "Peer OK".to_owned(),
                cert_sha256: "fp-ok".to_owned(),
                endpoints: Vec::new(),
                relay_url: None,
                paired_at_ms: 1,
                revoked: false,
                updated_at_ms: 1,
            }]);
            model
                .threads
                .push(make_active_thread_store("thr-l2").threads.remove(0));
            let ui_d = make_test_ui_store(model);
            ui_d.paired_peers_authoritative.set(true);
            let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
            let s_c = Rc::clone(&sent);
            *ui_d.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                s_c.borrow_mut().push(cmd);
                Ok(SendDisposition::Queued)
            }));

            ui_d.session_tabs.borrow_mut().closed_stack = vec![
                "remote:peer-ok:rem-ok".to_owned(),
                "local:thr-l2".to_owned(),
                "remote:peer-dead:rem-bad".to_owned(),
            ];
            // 1st Ctrl+Shift+T skips `peer-dead/rem-bad` and restores `local:thr-l2`!
            handle_intent(&ui_d, UiIntent::ReopenClosedTab);
            assert_eq!(
                ui_d.session_tabs.borrow().active_tab.as_deref(),
                Some("local:thr-l2")
            );
            // 2nd Ctrl+Shift+T restores valid remote tab `remote:peer-ok:rem-ok`!
            handle_intent(&ui_d, UiIntent::ReopenClosedTab);
            assert_eq!(
                ui_d.session_tabs.borrow().active_tab.as_deref(),
                Some("remote:peer-ok:rem-ok")
            );
            assert_eq!(
                sent.borrow()
                    .iter()
                    .filter(|c| matches!(
                        c,
                        UiCommand::OpenRemoteThread { host_id, thread_id, .. }
                            if host_id == "peer-ok" && thread_id == "rem-ok"
                    ))
                    .count(),
                1
            );
            assert_eq!(
                sent.borrow()
                    .iter()
                    .filter(|c| matches!(
                        c,
                        UiCommand::OpenRemoteThread { host_id, .. } if host_id == "peer-dead"
                    ))
                    .count(),
                0
            );

            // 64-tab cap: valid candidate on `closed_stack` must NOT be popped when full!
            for idx in 0..crate::theme::MAX_SESSION_TABS {
                let _ = ui_d.open_and_activate_session_tab(format!("local:thr-cap-{idx}"));
            }
            assert_eq!(
                ui_d.session_tabs.borrow().tabs.len(),
                crate::theme::MAX_SESSION_TABS
            );
            ui_d.session_tabs
                .borrow_mut()
                .closed_stack
                .push("local:thr-cap-keep".to_owned());
            handle_intent(&ui_d, UiIntent::ReopenClosedTab);
            assert_eq!(
                ui_d.session_tabs
                    .borrow()
                    .closed_stack
                    .last()
                    .map(String::as_str),
                Some("local:thr-cap-keep"),
                "64-tab cap rejection must preserve valid candidate on closed_stack"
            );

            // Partial `PairedPeerRevocationUpdated` (`revoked: true`, `peers: []`) still purges
            // `host_id` from tabs, closed_stack, and tracked opens (`R-205h P2-3`)!
            update_ui_preferences(|p| *p = UiPreferences::default());
            let ui_part = make_test_ui_store(WorkbenchStore::empty_state());
            assert!(ui_part.open_and_activate_session_tab("remote:peer-part:rem-1".to_owned()));
            ui_part
                .session_tabs
                .borrow_mut()
                .closed_stack
                .push("remote:peer-part:rem-closed".to_owned());
            ui_part.record_accepted_remote_open("peer-part".to_owned(), "rem-1".to_owned());
            let mut dirty = crate::store::DirtyFlags::default();
            let mut effects = Vec::new();
            reduce(
                &ui_part,
                CoreEvent::PairedPeerRevocationUpdated {
                    host_id: "peer-part".to_owned(),
                    revoked: true,
                    peers: Vec::new(),
                },
                &mut dirty,
                &mut effects,
            );
            assert!(ui_part.session_tabs.borrow().tabs.is_empty());
            assert!(ui_part.session_tabs.borrow().closed_stack.is_empty());
            assert!(ui_part.accepted_remote_opens.borrow().is_empty());
            assert!(ui_part.in_flight_remote_opens.borrow().is_empty());
        }

        owner.dispose();
    }

    #[test]
    fn r8_r2_03_unobserved_auto_open_stream_error_after_ack_v_preserves_x_and_y_v2() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());

        let mk_remote_payload =
            |host: &str, sw: &str, key: &str, text: &str, ver: u64| SendDraftPayload {
                workspace_id: String::new(),
                thread_id: None,
                remote_host_id: Some(host.to_owned()),
                remote_shared_workspace_id: Some(sw.to_owned()),
                content: text.to_owned(),
                harness: HarnessKind::Codex,
                model_id: None,
                thinking_level: None,
                references: Vec::new(),
                annotations: Vec::new(),
                images: Vec::new(),
                files: Vec::new(),
                request_next_prompts: false,
                draft_key: key.to_owned(),
                draft_version: ver,
                submit_source: DraftSubmitSource::Direct,
            };

        // Cover R8 §2 exact `V -> X -> U -> Y -> Z` counterexample in both single-accept (`U1`)
        // and double-accept (`U1, U2` with `Opened(U1)` already published) variants.
        for double_accept_u1_u2 in [false, true] {
            update_ui_preferences(|p| *p = UiPreferences::default());
            let ui = Rc::new(make_test_ui_store(make_active_thread_store("thr-r8-base")));
            let creates = Rc::new(Cell::new(0usize));
            let c_cnt = Rc::clone(&creates);
            *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                if matches!(cmd, UiCommand::CreateRemoteThread { .. }) {
                    c_cnt.set(c_cnt.get() + 1);
                }
                Ok(SendDisposition::Queued)
            }));
            let driver = Rc::new(RefCell::new(PumpDriver::new()));
            super::pump::install_driver_recovery_hooks(&driver, &ui, None);

            let mut seq = 0u64;
            let mut next_seq = || {
                seq += 1;
                seq
            };
            let host = "peer-r8-03";
            let sw = "sw-r8-03";
            let rkey = WorkbenchStore::remote_new_thread_draft_key(host, sw);
            let u_id = format!("rem-r8-u-{}", usize::from(double_accept_u1_u2));

            // Establish authoritative valid host H.
            let _ = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::InitialStateLoaded(initial_snapshot_with_peers(&[host])),
                })],
                1,
            );
            assert!(ui.paired_peers_authoritative.get());

            // Step 1: Submit V -> Core auto-opens U0, but Opened(U0) is swallowed by Lagged ->
            // InitialStateLoaded recovery completes -> finish(V) -> acknowledge(V).
            handle_intent(
                &ui,
                UiIntent::NewThread {
                    workspace_id: None,
                    harness: Some(HarnessKind::Codex),
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                },
            );
            let vv_0 = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(vv_0),
                    mutation: DraftMutation::SetText("r8-v-draft".to_owned()),
                },
            );
            let vv = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, "r8-v-draft", vv)),
            );
            assert_eq!(creates.get(), 1);
            std::thread::sleep(Duration::from_millis(2));
            let lag = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Lagged {
                    missed_from_seq: next_seq(),
                }],
                2,
            );
            assert!(ui.remote_stream_mirror_uncertain.get());
            assert!(dispatch_recovery_command(&ui, lag.post_ack_commands[0].clone()).is_ok());
            let _ = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::InitialStateLoaded(initial_snapshot_with_peers(&[host])),
                })],
                3,
            );
            assert!(ui.finish_expired_pending_create_verification());
            assert_eq!(acknowledge_unresolved_remote_creates(&ui, host, sw), 1);

            // Confirm all 6 UI remote-open mirrors/rings, derived in-flight set, and global
            // uncertain flag are empty/reset!
            assert!(ui.accepted_remote_opens.borrow().is_empty());
            assert!(ui.opened_unclosed_streams.borrow().is_empty());
            assert!(ui.backpressured_remote_opens.borrow().is_empty());
            assert!(ui.pending_effect_remote_opens.borrow().is_empty());
            assert!(ui.uncertain_opened_streams.borrow().is_empty());
            assert!(ui.evicted_remote_open_keys.borrow().is_empty());
            assert!(ui.in_flight_remote_opens.borrow().is_empty());
            assert!(!ui.remote_stream_mirror_uncertain.get());

            // Step 2: Filtered list without U -> submit X -> X times out -> finish(X) -> list
            // shows U (reminder only, unresolved == 1).
            let _ = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteHostThreadsLoaded(
                        workbench_core::peer::RemoteHostThreadsPage {
                            host_id: host.to_owned(),
                            shared_workspace_id: Some(sw.to_owned()),
                            search: "filtered".to_owned(),
                            threads: vec![make_remote_summary(host, sw, "rem-r8-other")],
                            next_cursor: None,
                            has_more: false,
                            is_append: false,
                            shared_workspaces: None,
                        },
                    ),
                })],
                4,
            );
            let vx_0 = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(vx_0),
                    mutation: DraftMutation::SetText("r8-x-draft".to_owned()),
                },
            );
            let vx = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, "r8-x-draft", vx)),
            );
            assert_eq!(creates.get(), 2);
            assert!(check_pending_thread_create_timeout(
                &ui,
                Instant::now()
                    + crate::store::PENDING_THREAD_CREATE_TIMEOUT
                    + Duration::from_secs(1),
            ));
            assert!(ui.finish_expired_pending_create_verification());
            let _ = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteHostThreadsLoaded(
                        workbench_core::peer::RemoteHostThreadsPage {
                            host_id: host.to_owned(),
                            shared_workspace_id: Some(sw.to_owned()),
                            search: String::new(),
                            threads: vec![make_remote_summary(host, sw, &u_id)],
                            next_cursor: None,
                            has_more: false,
                            is_append: false,
                            shared_workspaces: None,
                        },
                    ),
                })],
                5,
            );
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(1)
            );

            // Step 3: Accept explicit open U1 (and U2 when `double_accept_u1_u2`), switch back to
            // NewThread(H, W), then deliver U0's `Error("RemoteThreadStream(H/U)")` ->
            // `Closed(U)` -> `Opened(U1)` (and `Opened(U2)` for the double-accept variant).
            handle_intent(
                &ui,
                UiIntent::SelectThread {
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                    thread_id: u_id.clone(),
                    target_seq: None,
                },
            );
            if double_accept_u1_u2 {
                handle_intent(
                    &ui,
                    UiIntent::SelectThread {
                        host_id: Some(host.to_owned()),
                        shared_workspace_id: Some(sw.to_owned()),
                        thread_id: u_id.clone(),
                        target_seq: None,
                    },
                );
            }
            let pair = (host.to_owned(), u_id.clone());
            let expected_accepted = if double_accept_u1_u2 { 2 } else { 1 };
            assert_eq!(
                ui.accepted_remote_opens.borrow().get(&pair).copied(),
                Some(expected_accepted)
            );

            handle_intent(
                &ui,
                UiIntent::NewThread {
                    workspace_id: None,
                    harness: Some(HarnessKind::Codex),
                    host_id: Some(host.to_owned()),
                    shared_workspace_id: Some(sw.to_owned()),
                },
            );
            let sel_new_thread = ui.latest_selection.borrow().clone();

            // Old unobserved U0 stream errors BEFORE U1/U2 reply -> MUST NOT consume accepted!
            let _ = driver.borrow_mut().process_frames(
                &ui,
                vec![
                    SubscriberFrame::Event(SequencedEvent {
                        seq: next_seq(),
                        event: CoreEvent::Error {
                            operation: format!("RemoteThreadStream({host}/{u_id})"),
                            message: "unobserved U0 stream reconnect exhausted".to_owned(),
                        },
                    }),
                    SubscriberFrame::Event(SequencedEvent {
                        seq: next_seq(),
                        event: CoreEvent::RemoteThreadClosed {
                            host_id: host.to_owned(),
                            thread_id: u_id.clone(),
                        },
                    }),
                ],
                6,
            );
            assert_eq!(
                ui.accepted_remote_opens.borrow().get(&pair).copied(),
                Some(expected_accepted),
                "R8 §2 (double={double_accept_u1_u2}): RemoteThreadStream error must NEVER consume accepted_remote_opens"
            );

            let _ = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, &u_id),
                        snapshot: make_remote_snapshot(&u_id, "m-r8-u1"),
                        pending_interactions: Vec::new(),
                        subscription_id: 801,
                    },
                })],
                7,
            );
            if double_accept_u1_u2 {
                let _ = driver.borrow_mut().process_frames(
                    &ui,
                    vec![
                        SubscriberFrame::Event(SequencedEvent {
                            seq: next_seq(),
                            event: CoreEvent::RemoteThreadClosed {
                                host_id: host.to_owned(),
                                thread_id: u_id.clone(),
                            },
                        }),
                        SubscriberFrame::Event(SequencedEvent {
                            seq: next_seq(),
                            event: CoreEvent::RemoteThreadOpened {
                                host_id: host.to_owned(),
                                thread: make_remote_summary(host, sw, &u_id),
                                snapshot: make_remote_snapshot(&u_id, "m-r8-u2"),
                                pending_interactions: Vec::new(),
                                subscription_id: 802,
                            },
                        }),
                    ],
                    8,
                );
            }
            assert!(!ui.accepted_remote_opens.borrow().contains_key(&pair));
            assert_eq!(
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(host.to_owned(), sw.to_owned()))
                    .map(|q| q.len()),
                Some(1),
                "R8 §2 (double={double_accept_u1_u2}): X must stay unresolved after U1/U2 open"
            );
            assert!(!ui.is_reconciled_expired_remote_id(host, sw, &u_id));
            assert_eq!(*ui.latest_selection.borrow(), sel_new_thread);
            assert!(ui.model.borrow().active_remote_thread.is_none());

            // Step 4: Edit dirty unconfirmed v2 and submit non-queued Y(v2) -> MUST be tainted!
            let v2_0 = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(v2_0),
                    mutation: DraftMutation::SetText("r8-y-v2-protected".to_owned()),
                },
            );
            let v2 = ui.model.borrow().draft_version_for(Some(&rkey));
            ui.mark_draft_dirty(rkey.clone(), v2);
            ui.confirmed_draft_versions.borrow_mut().remove(&rkey);
            let sel_y = ui.latest_selection.borrow().clone();

            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, "r8-y-v2-protected", v2)),
            );
            assert_eq!(creates.get(), 3);
            assert!(
                ui.pending_thread_create
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.is_accepted() && p.tainted_at_creation),
                "R8 §2 (double={double_accept_u1_u2}): Y(v2) must have tainted_at_creation == true"
            );

            // Late Opened(X) arrives -> MUST NOT hijack Y, wipe v2, clear dirty, or record false DraftSaved!
            let _ = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-r8-late-x"),
                        snapshot: make_remote_snapshot("rem-r8-late-x", "m-r8-late-x"),
                        pending_interactions: Vec::new(),
                        subscription_id: 803,
                    },
                })],
                9,
            );
            assert_eq!(
                ui.model.borrow().draft_payload_for(Some(&rkey)).text,
                "r8-y-v2-protected"
            );
            assert_eq!(ui.dirty_draft_owners.borrow().get(&rkey).copied(), Some(v2));
            assert!(ui.confirmed_draft_versions.borrow().get(&rkey).is_none());
            assert_eq!(*ui.latest_selection.borrow(), sel_y);
            assert!(ui.model.borrow().active_remote_thread.is_none());

            // Y fails -> v2 and dirty flag remain intact, no false DraftSaved!
            let _ = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::Error {
                        operation: format!("CreateRemoteThread({host}/{sw})"),
                        message: "Y create failed".to_owned(),
                    },
                })],
                10,
            );
            assert!(ui.pending_thread_create.borrow().is_none());
            assert_eq!(
                ui.model.borrow().draft_payload_for(Some(&rkey)).text,
                "r8-y-v2-protected"
            );
            assert_eq!(ui.dirty_draft_owners.borrow().get(&rkey).copied(), Some(v2));
            assert!(ui.confirmed_draft_versions.borrow().get(&rkey).is_none());

            // Step 5: Explicit acknowledge(X) -> submit Z -> Z claims cleanly!
            assert_eq!(acknowledge_unresolved_remote_creates(&ui, host, sw), 1);
            assert!(ui.unresolved_expired_remote_creates.borrow().is_empty());
            let vz_0 = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::MutateDraft {
                    target_owner: Some(rkey.clone()),
                    expected_version: Some(vz_0),
                    mutation: DraftMutation::SetText("r8-z-ok".to_owned()),
                },
            );
            let vz = ui.model.borrow().draft_version_for(Some(&rkey));
            handle_intent(
                &ui,
                UiIntent::SendDraft(mk_remote_payload(host, sw, &rkey, "r8-z-ok", vz)),
            );
            assert_eq!(creates.get(), 4);
            let _ = driver.borrow_mut().process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: next_seq(),
                    event: CoreEvent::RemoteThreadOpened {
                        host_id: host.to_owned(),
                        thread: make_remote_summary(host, sw, "rem-r8-z-ok"),
                        snapshot: make_remote_snapshot("rem-r8-z-ok", "m-r8-z"),
                        pending_interactions: Vec::new(),
                        subscription_id: 804,
                    },
                })],
                11,
            );
            assert!(ui.pending_thread_create.borrow().is_none());
            assert_eq!(
                ui.model
                    .borrow()
                    .active_remote_thread
                    .as_ref()
                    .map(|v| v.summary.thread_id.as_str()),
                Some("rem-r8-z-ok")
            );
        }

        owner.dispose();
    }

    #[test]
    fn r8_r2_04_reject_out_of_window_jump_cursors_and_allow_sparse_and_until_seq() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());

        let mk_seq_items = |seqs: &[i64]| {
            seqs.iter()
                .map(|&s| SequencedTranscriptItem {
                    item_seq: s,
                    item: TranscriptItem::assistant(
                        format!("msg-{s}"),
                        format!("body {s}"),
                        "刚刚",
                        false,
                    ),
                })
                .collect::<Vec<_>>()
        };

        let make_window_ui = |tid: &str, seqs: &[i64]| {
            let mut store = make_active_thread_store(tid);
            store.threads[0].transcript = seqs
                .iter()
                .map(|&s| {
                    TranscriptItem::assistant(
                        format!("msg-{s}"),
                        format!("body {s}"),
                        "刚刚",
                        false,
                    )
                })
                .collect();
            for &s in seqs {
                store.active_thread_item_seqs.insert(format!("msg-{s}"), s);
            }
            store.threads[0].earliest_loaded_seq = seqs.first().copied();
            store.threads[0].latest_loaded_seq = seqs.last().copied();
            store.threads[0].total_transcript_items = 300;
            store.threads[0].has_older_history = true;
            store.threads[0].has_newer_history = true;
            store.threads[0].transcript_loaded = true;
            let ui = make_test_ui_store(store);
            *ui.command_sink.borrow_mut() = Some(Rc::new(|_| Ok(SendDisposition::Queued)));
            ui
        };

        let extract_ids_and_seqs = |ui: &UiStore| -> (Vec<String>, Vec<i64>) {
            let model = ui.model.borrow();
            let ids = model.threads[0]
                .transcript
                .iter()
                .map(|item| item.id().to_owned())
                .collect();
            let seqs = model.threads[0]
                .transcript
                .iter()
                .map(|item| {
                    *model
                        .active_thread_item_seqs
                        .get(item.id())
                        .expect("seq recorded")
                })
                .collect();
            (ids, seqs)
        };

        let base_window: Vec<i64> = (42..=89).collect();
        let expected_ids: Vec<String> = (42..=89).map(|s| format!("msg-{s}")).collect();

        // 1. All 5 R8 §3 non-empty outer-cursor jump counterexamples:
        //    - First pass (`with_queued_followup = false`): pure single-request cases with NO
        //      queued follow-up so `in_flight.generation == current_generation` (`is_valid_gen ==
        //      true`), directly exercising the outer-cursor monotonic guard in `reducer.rs` and
        //      verifying single-flight + `active_page_request` slot release.
        //    - Second pass (`with_queued_followup = true`): queued stale follow-up behind the
        //      in-flight jump cursor is promoted and refreshed to the current boundary (42 / 89).
        for with_queued_followup in [false, true] {
            for case_idx in 0..5u8 {
                let tid = format!(
                    "thr-r8-jump-{}-{case_idx}",
                    usize::from(with_queued_followup)
                );
                let ui = make_window_ui(&tid, &base_window);
                let mut drv = PumpDriver::new();

                let is_older = case_idx < 3;
                match case_idx {
                    0 => {
                        // Older(30, 10) -> 20..=29
                        handle_intent(
                            &ui,
                            UiIntent::LoadOlderTranscript {
                                consumer: PageConsumer::Transcript,
                                thread_id: tid.clone(),
                                before_seq: 30,
                                limit: 10,
                            },
                        );
                    }
                    1 => {
                        // Older(30, 40) -> 1..=29 (has_more=false)
                        handle_intent(
                            &ui,
                            UiIntent::LoadOlderTranscript {
                                consumer: PageConsumer::Transcript,
                                thread_id: tid.clone(),
                                before_seq: 30,
                                limit: 40,
                            },
                        );
                    }
                    2 => {
                        // LoadTranscriptUntilSeq { target_seq: 10, before_seq: 30 } -> 10..=29
                        handle_intent(
                            &ui,
                            UiIntent::DispatchCore(Box::new(UiCommand::LoadTranscriptUntilSeq {
                                thread_id: tid.clone(),
                                target_seq: 10,
                                before_seq: 30,
                            })),
                        );
                    }
                    3 => {
                        // Newer(100, 10) -> 101..=110
                        handle_intent(
                            &ui,
                            UiIntent::LoadNewerTranscript {
                                consumer: PageConsumer::Transcript,
                                thread_id: tid.clone(),
                                after_seq: 100,
                                limit: 10,
                            },
                        );
                    }
                    _ => {
                        // Newer(100, 40) -> 101..=140 (has_newer=false)
                        handle_intent(
                            &ui,
                            UiIntent::LoadNewerTranscript {
                                consumer: PageConsumer::Transcript,
                                thread_id: tid.clone(),
                                after_seq: 100,
                                limit: 40,
                            },
                        );
                    }
                }

                if with_queued_followup {
                    // Queue a follow-up request behind the in-flight jump cursor (with stale outer
                    // cursor 25 / 105) to confirm promotion refreshes it to the current boundary
                    // (42 / 89)!
                    if is_older {
                        handle_intent(
                            &ui,
                            UiIntent::LoadOlderTranscript {
                                consumer: PageConsumer::Transcript,
                                thread_id: tid.clone(),
                                before_seq: 25,
                                limit: 10,
                            },
                        );
                        assert!(ui.page_coordinator.borrow().older_in_flight.is_some());
                        assert!(
                            ui.page_coordinator
                                .borrow()
                                .queued_older_transcript
                                .is_some()
                        );
                    } else {
                        handle_intent(
                            &ui,
                            UiIntent::LoadNewerTranscript {
                                consumer: PageConsumer::Transcript,
                                thread_id: tid.clone(),
                                after_seq: 105,
                                limit: 10,
                            },
                        );
                        assert!(ui.page_coordinator.borrow().newer_in_flight.is_some());
                        assert!(
                            ui.page_coordinator
                                .borrow()
                                .queued_newer_transcript
                                .is_some()
                        );
                    }
                } else {
                    // Pure single-request pass: verify `in_flight` holds the current generation so
                    // `is_valid_gen == true` and the outer-cursor monotonic guard MUST fire!
                    let coord = ui.page_coordinator.borrow();
                    if is_older {
                        let req = coord.older_in_flight.as_ref().expect("older in flight");
                        assert_eq!(
                            req.generation,
                            coord.current_generation(
                                PageConsumer::Transcript,
                                crate::store::PageDirection::Older
                            ),
                            "R8 §3 single-request case={case_idx}: in_flight must hold latest generation"
                        );
                        assert!(coord.queued_older_transcript.is_none());
                    } else {
                        let req = coord.newer_in_flight.as_ref().expect("newer in flight");
                        assert_eq!(
                            req.generation,
                            coord.current_generation(
                                PageConsumer::Transcript,
                                crate::store::PageDirection::Newer
                            ),
                            "R8 §3 single-request case={case_idx}: in_flight must hold latest generation"
                        );
                        assert!(coord.queued_newer_transcript.is_none());
                    }
                }

                let ev = match case_idx {
                    0 => {
                        let s: Vec<i64> = (20..=29).collect();
                        CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                            thread_id: tid.clone(),
                            items: mk_seq_items(&s),
                            total_items: 300,
                            earliest_seq: Some(20),
                            latest_seq: Some(29),
                            has_more: true,
                            has_newer: true,
                            payload_blobs: Vec::new(),
                        })
                    }
                    1 => {
                        let s: Vec<i64> = (1..=29).collect();
                        CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                            thread_id: tid.clone(),
                            items: mk_seq_items(&s),
                            total_items: 300,
                            earliest_seq: Some(1),
                            latest_seq: Some(29),
                            has_more: false,
                            has_newer: true,
                            payload_blobs: Vec::new(),
                        })
                    }
                    2 => {
                        let s: Vec<i64> = (10..=29).collect();
                        CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                            thread_id: tid.clone(),
                            items: mk_seq_items(&s),
                            total_items: 300,
                            earliest_seq: Some(10),
                            latest_seq: Some(29),
                            has_more: true,
                            has_newer: true,
                            payload_blobs: Vec::new(),
                        })
                    }
                    3 => {
                        let s: Vec<i64> = (101..=110).collect();
                        CoreEvent::NewerTranscriptPageLoaded(TranscriptPage {
                            thread_id: tid.clone(),
                            items: mk_seq_items(&s),
                            total_items: 300,
                            earliest_seq: Some(101),
                            latest_seq: Some(110),
                            has_more: true,
                            has_newer: true,
                            payload_blobs: Vec::new(),
                        })
                    }
                    _ => {
                        let s: Vec<i64> = (101..=140).collect();
                        CoreEvent::NewerTranscriptPageLoaded(TranscriptPage {
                            thread_id: tid.clone(),
                            items: mk_seq_items(&s),
                            total_items: 300,
                            earliest_seq: Some(101),
                            latest_seq: Some(140),
                            has_more: true,
                            has_newer: false,
                            payload_blobs: Vec::new(),
                        })
                    }
                };

                let out = drv.process_frames(
                    &ui,
                    vec![SubscriberFrame::Event(SequencedEvent { seq: 1, event: ev })],
                    1,
                );
                let (ids, seqs) = extract_ids_and_seqs(&ui);
                assert_eq!(
                    ids, expected_ids,
                    "R8 §3 (followup={with_queued_followup}, case={case_idx}): IDs must stay 42..=89"
                );
                assert_eq!(
                    seqs, base_window,
                    "R8 §3 (followup={with_queued_followup}, case={case_idx}): seqs must stay 42..=89"
                );
                {
                    let thr = &ui.model.borrow().threads[0];
                    assert_eq!(thr.earliest_loaded_seq, Some(42));
                    assert_eq!(thr.latest_loaded_seq, Some(89));
                    assert!(thr.has_older_history);
                    assert!(thr.has_newer_history);
                }
                if with_queued_followup {
                    if is_older {
                        assert!(ui.page_coordinator.borrow().older_in_flight.is_none());
                        assert!(
                            ui.page_coordinator
                                .borrow()
                                .queued_older_transcript
                                .is_none()
                        );
                        assert!(
                            out.commands.iter().any(|c| matches!(
                                c,
                                UiCommand::LoadOlderTranscriptPage {
                                    thread_id,
                                    before_seq: 42,
                                    limit: 10,
                                } if thread_id == &tid
                            )),
                            "R8 §3 case={case_idx}: promoted queued Older page must refresh cursor to 42"
                        );
                    } else {
                        assert!(ui.page_coordinator.borrow().newer_in_flight.is_none());
                        assert!(
                            ui.page_coordinator
                                .borrow()
                                .queued_newer_transcript
                                .is_none()
                        );
                        assert!(
                            out.commands.iter().any(|c| matches!(
                                c,
                                UiCommand::LoadNewerTranscriptPage {
                                    thread_id,
                                    after_seq: 89,
                                    limit: 10,
                                } if thread_id == &tid
                            )),
                            "R8 §3 case={case_idx}: promoted queued Newer page must refresh cursor to 89"
                        );
                    }
                } else {
                    assert!(ui.page_coordinator.borrow().older_in_flight.is_none());
                    assert!(
                        ui.page_coordinator
                            .borrow()
                            .older_pending_dispatch
                            .is_none()
                    );
                    assert!(ui.page_coordinator.borrow().newer_in_flight.is_none());
                    assert!(
                        ui.page_coordinator
                            .borrow()
                            .newer_pending_dispatch
                            .is_none()
                    );
                    assert!(
                        ui.active_page_request.borrow().is_none(),
                        "R8 §3 single-request case={case_idx}: active_page_request must be released"
                    );
                    assert!(out.commands.is_empty());
                }
            }
        }

        // 2. Positive case: LoadTranscriptUntilSeq { target_seq: 10, before_seq: 42 } -> 10..=41
        //    merges cleanly into 10..=89!
        {
            let tid = "thr-r8-until-ok";
            let ui = make_window_ui(tid, &base_window);
            let mut drv = PumpDriver::new();
            handle_intent(
                &ui,
                UiIntent::DispatchCore(Box::new(UiCommand::LoadTranscriptUntilSeq {
                    thread_id: tid.to_owned(),
                    target_seq: 10,
                    before_seq: 42,
                })),
            );
            let s: Vec<i64> = (10..=41).collect();
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                        thread_id: tid.to_owned(),
                        items: mk_seq_items(&s),
                        total_items: 300,
                        earliest_seq: Some(10),
                        latest_seq: Some(41),
                        has_more: true,
                        has_newer: true,
                        payload_blobs: Vec::new(),
                    }),
                })],
                1,
            );
            let (_, seqs) = extract_ids_and_seqs(&ui);
            assert_eq!(seqs, (10..=89).collect::<Vec<i64>>());
            assert_eq!(ui.model.borrow().threads[0].earliest_loaded_seq, Some(10));
            assert_eq!(ui.model.borrow().threads[0].latest_loaded_seq, Some(89));
            assert!(ui.page_coordinator.borrow().older_in_flight.is_none());
        }

        // 3. Positive case: Sparse DB seqs `[42, 89]` with exact-boundary `Older(42, 10)`
        //    returning `[10, 20]` merges cleanly into `[10, 20, 42, 89]`!
        {
            let tid = "thr-r8-sparse-ok";
            let ui = make_window_ui(tid, &[42, 89]);
            let mut drv = PumpDriver::new();
            handle_intent(
                &ui,
                UiIntent::LoadOlderTranscript {
                    consumer: PageConsumer::Transcript,
                    thread_id: tid.to_owned(),
                    before_seq: 42,
                    limit: 10,
                },
            );
            let _ = drv.process_frames(
                &ui,
                vec![SubscriberFrame::Event(SequencedEvent {
                    seq: 1,
                    event: CoreEvent::OlderTranscriptPageLoaded(TranscriptPage {
                        thread_id: tid.to_owned(),
                        items: mk_seq_items(&[10, 20]),
                        total_items: 4,
                        earliest_seq: Some(10),
                        latest_seq: Some(20),
                        has_more: false,
                        has_newer: true,
                        payload_blobs: Vec::new(),
                    }),
                })],
                1,
            );
            let (_, seqs) = extract_ids_and_seqs(&ui);
            assert_eq!(seqs, vec![10, 20, 42, 89]);
            assert_eq!(ui.model.borrow().threads[0].earliest_loaded_seq, Some(10));
            assert_eq!(ui.model.borrow().threads[0].latest_loaded_seq, Some(89));
            assert!(!ui.model.borrow().threads[0].has_older_history);
        }

        owner.dispose();
    }

    #[test]
    fn r8_r2_06_late_remote_thread_opened_after_host_invalidation_zero_side_effects() {
        let rt = Runtime::default();
        let _entered = rt.enter();
        let (owner, ()) = create_root(|| {});
        let _prefs_guard = PrefsTestGuard::with_prefs(UiPreferences::default());

        // Matrix: 3 invalidation triggers (PairedPeerRemoved(H), PairedPeerRevocationUpdated(H,
        // revoked=true), authoritative empty InitialStateLoaded(paired_peers=[])) x 2 selection
        // states (`latest_selection = None` vs `latest_selection = valid local B`).
        for invalidation_kind in 0..3u8 {
            for with_valid_local_b in [false, true] {
                update_ui_preferences(|p| *p = UiPreferences::default());
                let mut model = WorkbenchStore::empty_state();
                model.set_paired_peers(vec![
                    PairedPeerRecord {
                        host_id: "peer-h".to_owned(),
                        display_name: "Peer H".to_owned(),
                        cert_sha256: "fp-h".to_owned(),
                        endpoints: Vec::new(),
                        relay_url: None,
                        paired_at_ms: 1,
                        revoked: false,
                        updated_at_ms: 1,
                    },
                    PairedPeerRecord {
                        host_id: "peer-h2".to_owned(),
                        display_name: "Peer H2".to_owned(),
                        cert_sha256: "fp-h2".to_owned(),
                        endpoints: Vec::new(),
                        relay_url: None,
                        paired_at_ms: 1,
                        revoked: false,
                        updated_at_ms: 1,
                    },
                ]);
                model
                    .threads
                    .push(make_active_thread_store("thr-b").threads.remove(0));

                let ui = Rc::new(make_test_ui_store(model));
                ui.paired_peers_authoritative.set(true);
                let sent = Rc::new(RefCell::new(Vec::<UiCommand>::new()));
                let s_c = Rc::clone(&sent);
                *ui.command_sink.borrow_mut() = Some(Rc::new(move |cmd| {
                    s_c.borrow_mut().push(cmd);
                    Ok(SendDisposition::Queued)
                }));
                let driver = Rc::new(RefCell::new(PumpDriver::new()));
                super::pump::install_driver_recovery_hooks(&driver, &ui, None);

                // Step 1: While H is authoritatively valid, DispatchCore(OpenRemoteThread(H, U))
                // is accepted (leaving `latest_selection == None`).
                handle_intent(
                    &ui,
                    UiIntent::DispatchCore(Box::new(UiCommand::OpenRemoteThread {
                        host_id: "peer-h".to_owned(),
                        thread_id: "rem-u".to_owned(),
                        shared_workspace_id: Some("sw-h".to_owned()),
                        tail_limit: 50,
                        stream_queue_capacity: None,
                    })),
                );
                assert_eq!(sent.borrow().len(), 1);
                assert_eq!(
                    ui.accepted_remote_opens
                        .borrow()
                        .get(&("peer-h".to_owned(), "rem-u".to_owned()))
                        .copied(),
                    Some(1)
                );
                assert!(ui.latest_selection.borrow().is_none());

                if with_valid_local_b {
                    handle_intent(
                        &ui,
                        UiIntent::SelectThread {
                            host_id: None,
                            shared_workspace_id: None,
                            thread_id: "thr-b".to_owned(),
                            target_seq: None,
                        },
                    );
                    assert!(
                        ui.latest_selection
                            .borrow()
                            .as_ref()
                            .is_some_and(|s| s.matches_local("thr-b"))
                    );
                }

                // Step 2: Host H becomes invalid via PairedPeerRemoved / Revocation / Empty Snap.
                let invalidation_event = match invalidation_kind {
                    0 => CoreEvent::PairedPeerRemoved {
                        host_id: "peer-h".to_owned(),
                        peers: vec![PairedPeerRecord {
                            host_id: "peer-h2".to_owned(),
                            display_name: "Peer H2".to_owned(),
                            cert_sha256: "fp-h2".to_owned(),
                            endpoints: Vec::new(),
                            relay_url: None,
                            paired_at_ms: 1,
                            revoked: false,
                            updated_at_ms: 2,
                        }],
                    },
                    1 => CoreEvent::PairedPeerRevocationUpdated {
                        host_id: "peer-h".to_owned(),
                        revoked: true,
                        peers: vec![
                            PairedPeerRecord {
                                host_id: "peer-h".to_owned(),
                                display_name: "Peer H".to_owned(),
                                cert_sha256: "fp-h".to_owned(),
                                endpoints: Vec::new(),
                                relay_url: None,
                                paired_at_ms: 1,
                                revoked: true,
                                updated_at_ms: 2,
                            },
                            PairedPeerRecord {
                                host_id: "peer-h2".to_owned(),
                                display_name: "Peer H2".to_owned(),
                                cert_sha256: "fp-h2".to_owned(),
                                endpoints: Vec::new(),
                                relay_url: None,
                                paired_at_ms: 1,
                                revoked: false,
                                updated_at_ms: 2,
                            },
                        ],
                    },
                    _ => {
                        let mut snap = empty_initial_snapshot();
                        snap.threads_page
                            .threads
                            .push(make_active_thread_store("thr-b").threads.remove(0));
                        CoreEvent::InitialStateLoaded(snap)
                    }
                };
                let _ = driver.borrow_mut().process_frames(
                    &ui,
                    vec![SubscriberFrame::Event(SequencedEvent {
                        seq: 1,
                        event: invalidation_event,
                    })],
                    1,
                );
                assert!(!ui.is_remote_host_valid_for_open("peer-h"));
                assert!(!ui.model.borrow().remote_host_states.contains_key("peer-h"));

                // Pre-seed H2's pending_thread_create and unresolved_expired_remote_creates to
                // verify a late RemoteThreadOpened(H, U) NEVER touches them!
                let now = Instant::now();
                let h2_draft_key = WorkbenchStore::remote_new_thread_draft_key("peer-h2", "sw-h2");
                *ui.pending_thread_create.borrow_mut() = Some(crate::store::PendingThreadCreate {
                    origin: crate::store::PendingCreateOrigin::Remote,
                    lifecycle: crate::store::PendingCreateLifecycle::AcceptedAwaitingReply {
                        command_id: 777,
                        accepted_at: now,
                    },
                    selection_gen: 99,
                    prev_latest_selection: None,
                    host_id: Some("peer-h2".to_owned()),
                    shared_workspace_id: Some("sw-h2".to_owned()),
                    workspace_id: String::new(),
                    draft_key: h2_draft_key.clone(),
                    origin_draft_key: h2_draft_key,
                    draft_version: 7,
                    is_queued_submit: false,
                    created_at: now,
                    preexisting_remote_thread_ids: std::collections::HashSet::new(),
                    tainted_at_creation: false,
                    observed_tainted_remote_ids: std::collections::HashSet::new(),
                });
                ui.unresolved_expired_remote_creates
                    .borrow_mut()
                    .entry(("peer-h2".to_owned(), "sw-h2".to_owned()))
                    .or_default()
                    .push_back(crate::store::UnresolvedExpiredRemoteCreate {
                        preexisting_remote_thread_ids: std::collections::HashSet::new(),
                    });

                // Step 3: Direct reducer check confirms ZERO RebindRemoteStreamScope effect, and
                // real PumpDriver::process_frames delivers late RemoteThreadOpened(H, U) +
                // RemoteHostThreadsLoaded(H).
                {
                    let mut dirty = crate::store::DirtyFlags::default();
                    let mut effects = Vec::new();
                    reduce(
                        &ui,
                        CoreEvent::RemoteThreadOpened {
                            host_id: "peer-h".to_owned(),
                            thread: make_remote_summary("peer-h", "sw-h", "rem-u"),
                            snapshot: make_remote_snapshot("rem-u", "m-late-u-direct"),
                            pending_interactions: Vec::new(),
                            subscription_id: 900,
                        },
                        &mut dirty,
                        &mut effects,
                    );
                    assert!(
                        effects.is_empty(),
                        "R8 §5 (inv={invalidation_kind}, b={with_valid_local_b}): late opened for invalid host must emit ZERO effects"
                    );
                    assert!(
                        !effects
                            .iter()
                            .any(|e| matches!(e, EffectRequest::RebindRemoteStreamScope { .. })),
                        "R8 §5 (inv={invalidation_kind}, b={with_valid_local_b}): late opened for invalid host must emit ZERO RebindRemoteStreamScope"
                    );
                }

                let _ = driver.borrow_mut().process_frames(
                    &ui,
                    vec![
                        SubscriberFrame::Event(SequencedEvent {
                            seq: 2,
                            event: CoreEvent::RemoteThreadOpened {
                                host_id: "peer-h".to_owned(),
                                thread: make_remote_summary("peer-h", "sw-h", "rem-u"),
                                snapshot: make_remote_snapshot("rem-u", "m-late-u"),
                                pending_interactions: Vec::new(),
                                subscription_id: 901,
                            },
                        }),
                        SubscriberFrame::Event(SequencedEvent {
                            seq: 3,
                            event: CoreEvent::RemoteHostThreadsLoaded(
                                workbench_core::peer::RemoteHostThreadsPage {
                                    host_id: "peer-h".to_owned(),
                                    shared_workspace_id: Some("sw-h".to_owned()),
                                    search: String::new(),
                                    threads: vec![make_remote_summary("peer-h", "sw-h", "rem-u")],
                                    next_cursor: None,
                                    has_more: false,
                                    is_append: false,
                                    shared_workspaces: None,
                                },
                            ),
                        }),
                    ],
                    2,
                );

                // Assertions:
                // 1. H never re-enters session_tabs, UiPreferences, active_remote_thread, or
                //    remote_host_states.
                assert!(
                    !ui.session_tabs
                        .borrow()
                        .tabs
                        .iter()
                        .any(|k| k.starts_with("remote:peer-h:"))
                );
                assert!(
                    !current_ui_preferences()
                        .session_tabs
                        .iter()
                        .any(|k| k.starts_with("remote:peer-h:"))
                );
                assert!(ui.model.borrow().active_remote_thread.is_none());
                assert!(!ui.model.borrow().remote_host_states.contains_key("peer-h"));
                // 2. driver.remote_stream is NOT bound to H.
                assert!(
                    !driver
                        .borrow()
                        .remote_stream
                        .matches_scope("peer-h", "rem-u")
                );
                // 3. H2's pending_thread_create and unresolved_expired_remote_creates untouched.
                assert!(ui.pending_thread_create.borrow().as_ref().is_some_and(|p| {
                    p.host_id.as_deref() == Some("peer-h2") && p.command_id() == 777
                }));
                assert_eq!(
                    ui.unresolved_expired_remote_creates
                        .borrow()
                        .get(&("peer-h2".to_owned(), "sw-h2".to_owned()))
                        .map(|q| q.len()),
                    Some(1)
                );
                // 4. Recovery stage stays Idle (never wedged).
                assert_eq!(driver.borrow().recovery.stage, RecoveryStage::Idle);
                // 5. With valid local B, latest_selection remains B and ThreadSelected(B) lands!
                if with_valid_local_b {
                    assert!(
                        ui.latest_selection
                            .borrow()
                            .as_ref()
                            .is_some_and(|s| s.matches_local("thr-b"))
                    );
                    let _ = driver.borrow_mut().process_frames(
                        &ui,
                        vec![SubscriberFrame::Event(SequencedEvent {
                            seq: 4,
                            event: CoreEvent::ThreadSelected {
                                thread: make_active_thread_store("thr-b").threads.remove(0),
                                tail_page: make_remote_snapshot("thr-b", "m-r8-b-landed"),
                                draft: None,
                                usage: None,
                            },
                        })],
                        3,
                    );
                    let model = ui.model.borrow();
                    assert_eq!(model.active_thread_id.as_deref(), Some("thr-b"));
                    assert!(
                        model.active_thread().is_some_and(|t| t
                            .transcript
                            .iter()
                            .any(|i| i.id() == "m-r8-b-landed"))
                    );
                } else {
                    assert!(ui.latest_selection.borrow().is_none());
                }
            }
        }

        owner.dispose();
    }
}
