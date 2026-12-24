//! Single authoritative event reducer for `UiStore` (`WO-200 §6.2`, `P1-3`, `P1-7`, `P1-8`).
//!
//! All `CoreEvent` variants flow through an exhaustive `match` here, mutating
//! `UiStore::model` / `UiStore::transient` under short `RefCell` borrows, returning explicit
//! [`StreamFlushOutcome`] for stream flushes (never fabricating applied state on non-resident
//! threads), syncing preferences from the single authoritative store, and notifying registered
//! Stage 2 `EventObserverRegistry` observers after publication.

use workbench_core::command::{CoreEvent, UiCommand};
use workbench_core::lifecycle::DisconnectBannerState;
use workbench_core::model::{DEFAULT_TRANSCRIPT_PAGE_SIZE, StreamApplyResult};
use workbench_core::peer::RemoteThreadViewUpdate;
use workbench_core::process::LifecycleMode;

use crate::store::{
    BtwStreamState, DirtyFlags, LocalSessionsImportSummary, NextPromptsSnapshot, Origin,
    PermissionedPairingCodePayload, RemoteDelegationsReconciledSnapshot,
    RemoteWorkspaceDirSnapshot, RemoteWorkspaceFileSnapshot, RowKey, UiStore,
};
use crate::theme::{
    ToastTone, TurnOutcome, clear_thread_unread_preference, hydrate_harness_defaults_if_unset,
    local_thread_pref_key, remote_thread_pref_key, set_thread_unread_preference,
};
use crate::window::{TrayCommand, sync_quit_mode_for_lifecycle, tray::sync_nsh_tray};

use super::stream::{LocalStreamFlush, RemoteStreamFlush, StreamDeltaKind};

/// Explicit result of applying one coalesced streaming flush (`P1-3`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamFlushOutcome {
    /// Applied to an in-memory resident transcript item; safe to advance `last_applied`.
    Applied,
    /// Target thread or item was not resident; caller must NOT advance `last_applied` or
    /// `committed_chunks`, and `(origin, thread_id)` has been flagged for page reload.
    NeedsPageReload { origin: Origin, thread_id: String },
}

/// Ordered side-effect queued during pure model reduction and executed after `batch` publish.
#[derive(Debug, Clone, PartialEq)]
pub enum EffectRequest {
    DispatchCommand(Box<UiCommand>),
    ShowToast {
        tone: ToastTone,
        message: String,
        dedup_key: Option<String>,
    },
    SyncLifecycleMode(LifecycleMode),
    RebindRemoteStreamScope {
        host_id: String,
        thread_id: String,
    },
    ClearRemoteStreamScope,
    NotifyObservers(Box<CoreEvent>),
    StopPump,
    Tray(TrayCommand),
}

/// Commits one coalesced [`LocalStreamFlush`] into `UiStore::model` and marks only the
/// affected row's `content_rev` (or rebuilds the thread's row list on append).
///
/// Returns [`StreamFlushOutcome::NeedsPageReload`] when the target thread is non-resident (`P1-3`).
pub fn apply_local_stream_flush(
    ui: &UiStore,
    flush: &LocalStreamFlush,
    dirty: &mut DirtyFlags,
) -> StreamFlushOutcome {
    let apply_result = {
        let mut model = ui.model.borrow_mut();
        match flush.kind {
            StreamDeltaKind::AssistantText => model.apply_stream_batch(&flush.as_stream_batch()),
            StreamDeltaKind::ReasoningSummary => {
                model.apply_reasoning_delta(&flush.thread_id, &flush.item_id, &flush.delta, true)
            }
            StreamDeltaKind::ReasoningDetail => {
                model.apply_reasoning_delta(&flush.thread_id, &flush.item_id, &flush.delta, false)
            }
            StreamDeltaKind::ToolOutput => {
                model.apply_tool_output_delta(&flush.thread_id, &flush.item_id, &flush.delta)
            }
        }
    };

    let row_key = RowKey::local(flush.thread_id.clone(), flush.item_id.clone());
    match apply_result {
        Some(StreamApplyResult::UpdatedExisting { .. }) => {
            dirty.mark_row_content(row_key);
            StreamFlushOutcome::Applied
        }
        Some(StreamApplyResult::AppendedNew { .. }) => {
            dirty.mark_thread_list_rebuild(Origin::Local, flush.thread_id.clone());
            dirty.mark_row_content(row_key);
            StreamFlushOutcome::Applied
        }
        None => {
            // Non-resident thread: flag page reload explicitly, never fabricate blank transcript (`P1-3`).
            if ui.mark_thread_needs_page_reload(Origin::Local, flush.thread_id.clone()) {
                dirty.needs_page_reload = true;
            }
            StreamFlushOutcome::NeedsPageReload {
                origin: Origin::Local,
                thread_id: flush.thread_id.clone(),
            }
        }
    }
}

/// Commits one coalesced [`RemoteStreamFlush`] into the open remote thread view.
///
/// Returns [`StreamFlushOutcome::NeedsPageReload`] when the remote view is not resident (`P1-3`).
pub fn apply_remote_stream_flush(
    ui: &UiStore,
    flush: &RemoteStreamFlush,
    dirty: &mut DirtyFlags,
) -> StreamFlushOutcome {
    let update = flush.to_view_update();
    let apply_result = ui.model.borrow_mut().apply_remote_thread_stream_delta(
        &flush.host_id,
        &flush.thread_id,
        &update,
    );
    let origin = Origin::Remote {
        host: flush.host_id.clone(),
    };
    let row_key = RowKey::remote(
        flush.host_id.clone(),
        flush.thread_id.clone(),
        flush.item_id.clone(),
    );
    match apply_result {
        Some(StreamApplyResult::UpdatedExisting { .. }) => {
            dirty.mark_row_content(row_key);
            StreamFlushOutcome::Applied
        }
        Some(StreamApplyResult::AppendedNew { .. }) => {
            dirty.mark_thread_list_rebuild(origin, flush.thread_id.clone());
            dirty.mark_row_content(row_key);
            StreamFlushOutcome::Applied
        }
        None => {
            if ui.mark_thread_needs_page_reload(origin.clone(), flush.thread_id.clone()) {
                dirty.needs_page_reload = true;
            }
            StreamFlushOutcome::NeedsPageReload {
                origin,
                thread_id: flush.thread_id.clone(),
            }
        }
    }
}

/// Single authoritative reducer translating one [`CoreEvent`] into `WorkbenchStore` mutations,
/// Stage 2 transient payload updates, fine-grained [`DirtyFlags`], and ordered [`EffectRequest`] items.
pub fn reduce(
    ui: &UiStore,
    event: CoreEvent,
    dirty: &mut DirtyFlags,
    effects: &mut Vec<EffectRequest>,
) {
    let observer_clone = (!ui.event_observers.is_empty()).then(|| event.clone());

    match event {
        CoreEvent::InitialStateLoaded(snapshot) => {
            if !snapshot.harness_defaults.is_empty() {
                let _ = hydrate_harness_defaults_if_unset(&snapshot.harness_defaults);
            }
            let explicit_override = *ui.lifecycle_mode_explicit.borrow();
            let current_bg = ui.signals.background_host_mode.get_untracked();
            let effective_bg = {
                let mut model = ui.model.borrow_mut();
                model.apply_initial_snapshot(snapshot);
                if explicit_override {
                    model.set_background_host_mode(current_bg);
                }
                model.background_host_mode
            };
            *ui.initial_state_loaded.borrow_mut() = true;
            ui.signals.background_host_mode.set(effective_bg);
            let mode = if effective_bg {
                LifecycleMode::BackgroundHost
            } else {
                LifecycleMode::DesktopCoupled
            };
            effects.push(EffectRequest::SyncLifecycleMode(mode));

            // P1-7: always read latest authoritative persisted preferences instead of stale Signal.
            let authoritative_prefs = ui.sync_preferences_from_authoritative();
            {
                let model = ui.model.borrow();
                let mut tabs = ui.session_tabs.borrow_mut();
                tabs.sync_from_preferences(&authoritative_prefs);
                let _ = tabs.reconcile_with_store(&model);
            }

            dirty.app = true;
            dirty.sidebar = true;
            dirty.session_tabs = true;
            dirty.composer = true;
            dirty.workspace = true;
            dirty.peers = true;
            dirty.settings = true;
            dirty.active_thread_changed = true;
        }
        CoreEvent::PinnedThreadsHydrated { threads } => {
            {
                let mut model = ui.model.borrow_mut();
                model.apply_hydrated_pinned_threads(threads);
            }
            {
                let model = ui.model.borrow();
                let _ = ui.session_tabs.borrow_mut().reconcile_with_store(&model);
            }
            dirty.sidebar = true;
            dirty.session_tabs = true;
        }
        CoreEvent::WorkspaceOpened { project, projects } => {
            ui.model
                .borrow_mut()
                .apply_workspace_opened(project, projects);
            dirty.sidebar = true;
            dirty.workspace = true;
            dirty.composer = true;
            dirty.settings = true;
        }
        CoreEvent::WorkspaceRemoved {
            project_id,
            projects,
            shared_workspaces,
            ..
        } => {
            ui.model
                .borrow_mut()
                .apply_workspace_removed(&project_id, projects, shared_workspaces);
            dirty.sidebar = true;
            dirty.workspace = true;
            dirty.peers = true;
            dirty.settings = true;
        }
        CoreEvent::ThreadCreated { thread, tail_page } => {
            let tid = thread.id.clone();
            ui.model
                .borrow_mut()
                .apply_thread_tail_page(thread, tail_page, None);
            let _ = ui.clear_thread_needs_page_reload(&Origin::Local, &tid);
            let pref_key = local_thread_pref_key(&tid);
            let _ = clear_thread_unread_preference(&pref_key);
            let _ = ui.sync_preferences_from_authoritative();
            ui.session_tabs.borrow_mut().open_tab(pref_key);
            dirty.mark_thread_list_rebuild(Origin::Local, tid);
            dirty.sidebar = true;
            dirty.session_tabs = true;
            dirty.composer = true;
            dirty.workspace = true;
            dirty.prompt_rail = true;
            dirty.active_thread_changed = true;
        }
        CoreEvent::ThreadSelected {
            thread,
            tail_page,
            draft,
            usage,
        } => {
            let tid = thread.id.clone();
            {
                let mut model = ui.model.borrow_mut();
                model.apply_thread_tail_page(thread, tail_page, draft);
                if let Some(usage_snap) = usage {
                    model.apply_thread_usage_updated(&tid, usage_snap);
                }
            }
            let _ = ui.clear_thread_needs_page_reload(&Origin::Local, &tid);
            let pref_key = local_thread_pref_key(&tid);
            let _ = clear_thread_unread_preference(&pref_key);
            let _ = ui.sync_preferences_from_authoritative();
            ui.session_tabs.borrow_mut().open_tab(pref_key);
            effects.push(EffectRequest::ClearRemoteStreamScope);
            dirty.mark_thread_list_rebuild(Origin::Local, tid);
            dirty.sidebar = true;
            dirty.session_tabs = true;
            dirty.composer = true;
            dirty.workspace = true;
            dirty.usage = true;
            dirty.prompt_rail = true;
            dirty.active_thread_changed = true;
        }
        CoreEvent::ThreadTailPageLoaded { thread, tail_page } => {
            let tid = thread.id.clone();
            ui.model
                .borrow_mut()
                .apply_thread_tail_page(thread, tail_page, None);
            let _ = ui.clear_thread_needs_page_reload(&Origin::Local, &tid);
            dirty.mark_thread_list_rebuild(Origin::Local, tid);
            dirty.sidebar = true;
            dirty.workspace = true;
            dirty.prompt_rail = true;
            dirty.active_thread_changed = true;
        }
        CoreEvent::SearchResults(page) => {
            let append = page.page > 0;
            ui.model.borrow_mut().apply_search_page(page, append);
            dirty.sidebar = true;
        }
        CoreEvent::OlderTranscriptPageLoaded(page) => {
            let tid = page.thread_id.clone();
            let prepended = ui.model.borrow_mut().apply_older_transcript_page(page);
            if prepended > 0 {
                dirty.mark_thread_list_rebuild(Origin::Local, tid);
                dirty.prompt_rail = true;
            }
        }
        CoreEvent::NewerTranscriptPageLoaded(page) => {
            let tid = page.thread_id.clone();
            let appended = ui.model.borrow_mut().apply_newer_transcript_page(page);
            if appended > 0 {
                dirty.mark_thread_list_rebuild(Origin::Local, tid);
                dirty.prompt_rail = true;
            }
        }
        CoreEvent::ThreadPromptAnchorsLoaded { thread_id, anchors } => {
            ui.model
                .borrow_mut()
                .apply_thread_prompt_anchors(thread_id, anchors);
            dirty.prompt_rail = true;
        }
        CoreEvent::PayloadChunkLoaded(slice) => {
            let tid = slice.thread_id.clone();
            let item_id = slice.item_id.clone();
            if ui.model.borrow_mut().apply_payload_slice(slice).is_some() {
                dirty.mark_row_meta(RowKey::local(tid, item_id));
            }
        }
        CoreEvent::DraftSaved { .. } => {}
        CoreEvent::ThreadConfigUpdated {
            thread_id,
            model_id,
            thinking_level,
        } => {
            ui.model
                .borrow_mut()
                .apply_thread_config_updated(&thread_id, model_id, thinking_level);
            dirty.composer = true;
        }
        CoreEvent::NativeSessionUpdated {
            thread_id,
            native_session_id,
        } => {
            ui.model
                .borrow_mut()
                .apply_native_session_updated(&thread_id, native_session_id);
            dirty.workspace = true;
        }
        CoreEvent::NativeSessionFileUpdated {
            thread_id,
            native_session_file,
        } => {
            ui.model
                .borrow_mut()
                .apply_native_session_file_updated(&thread_id, native_session_file);
            dirty.workspace = true;
        }
        CoreEvent::ThreadTitleUpdated { thread_id, title } => {
            ui.model
                .borrow_mut()
                .apply_thread_title_updated(&thread_id, title);
            dirty.sidebar = true;
            dirty.session_tabs = true;
            dirty.settings = true;
        }
        CoreEvent::SessionModeUpdated { thread_id, mode_id } => {
            if ui
                .model
                .borrow_mut()
                .apply_session_mode_updated(&thread_id, mode_id)
            {
                dirty.composer = true;
            }
        }
        CoreEvent::AgyModesLoaded { modes } => {
            if ui.model.borrow_mut().apply_agy_modes_loaded(modes) {
                dirty.composer = true;
            }
        }
        CoreEvent::PromptSubmitted {
            thread,
            user_item,
            created_new_thread,
            origin,
        } => {
            let tid = thread.id.clone();
            ui.model.borrow_mut().apply_prompt_submitted(
                thread,
                user_item,
                created_new_thread,
                &origin,
            );
            dirty.mark_thread_list_rebuild(Origin::Local, tid);
            dirty.sidebar = true;
            dirty.session_tabs = true;
            dirty.composer = true;
            dirty.prompt_rail = true;
            dirty.active_thread_changed = true;
        }
        CoreEvent::TurnStopped {
            updated_thread,
            notice_item,
            ..
        } => {
            let tid = updated_thread.id.clone();
            let _ = ui
                .model
                .borrow_mut()
                .apply_turn_stopped(updated_thread, notice_item);
            dirty.mark_thread_list_rebuild(Origin::Local, tid);
            dirty.sidebar = true;
            dirty.composer = true;
            dirty.prompt_rail = true;
        }
        CoreEvent::InteractionRequested {
            updated_thread,
            item,
        } => {
            let tid = updated_thread.id.clone();
            let item_id = item.item.id().to_owned();
            let res = ui
                .model
                .borrow_mut()
                .apply_interaction_requested(updated_thread, item);
            match res {
                Some(StreamApplyResult::UpdatedExisting { .. }) => {
                    dirty.mark_row_meta(RowKey::local(tid, item_id));
                }
                Some(StreamApplyResult::AppendedNew { .. }) => {
                    dirty.mark_thread_list_rebuild(Origin::Local, tid);
                }
                None => {}
            }
            dirty.sidebar = true;
            dirty.workspace = true;
        }
        CoreEvent::InteractionResolved {
            updated_thread,
            interaction_id,
            resolution,
        } => {
            let tid = updated_thread.id.clone();
            if ui
                .model
                .borrow_mut()
                .apply_interaction_resolved(updated_thread, &interaction_id, resolution)
                .is_some()
            {
                dirty.mark_thread_list_rebuild(Origin::Local, tid);
            }
            dirty.sidebar = true;
            dirty.workspace = true;
        }
        CoreEvent::TurnChangesUpdated { thread_id, changes } => {
            let viewing_diff = matches!(
                ui.signals.right_panel_route.get_untracked(),
                crate::contracts::RightPanelRoute::Review(crate::contracts::ReviewSubTab::Diff)
            ) && ui.signals.right_panel_open.get_untracked();
            if ui
                .model
                .borrow_mut()
                .apply_turn_changes_updated(&thread_id, changes, viewing_diff)
            {
                dirty.workspace = true;
                dirty.sidebar = true;
            }
        }
        CoreEvent::TranscriptItemAppended { thread_id, item }
        | CoreEvent::TranscriptItemUpserted { thread_id, item } => {
            let item_id = item.item.id().to_owned();
            let res = ui
                .model
                .borrow_mut()
                .apply_transcript_item_upserted(&thread_id, item);
            match res {
                Some(StreamApplyResult::UpdatedExisting { .. }) => {
                    dirty.mark_row_content(RowKey::local(thread_id.clone(), item_id.clone()));
                    dirty.mark_row_meta(RowKey::local(thread_id, item_id));
                }
                Some(StreamApplyResult::AppendedNew { .. }) => {
                    dirty.mark_thread_list_rebuild(Origin::Local, thread_id);
                    dirty.prompt_rail = true;
                }
                None => {}
            }
        }
        CoreEvent::StreamTextDelta {
            thread_id,
            item_id,
            delta,
        } => {
            let flush = LocalStreamFlush {
                thread_id,
                item_id,
                kind: StreamDeltaKind::AssistantText,
                delta,
                merged_chunks: 1,
                min_seq: 0,
                max_seq: 0,
            };
            let _ = apply_local_stream_flush(ui, &flush, dirty);
        }
        CoreEvent::ReasoningDelta {
            thread_id,
            item_id,
            delta,
            is_summary,
        } => {
            let flush = LocalStreamFlush {
                thread_id,
                item_id,
                kind: if is_summary {
                    StreamDeltaKind::ReasoningSummary
                } else {
                    StreamDeltaKind::ReasoningDetail
                },
                delta,
                merged_chunks: 1,
                min_seq: 0,
                max_seq: 0,
            };
            let _ = apply_local_stream_flush(ui, &flush, dirty);
        }
        CoreEvent::ToolOutputDelta {
            thread_id,
            item_id,
            delta,
        } => {
            let flush = LocalStreamFlush {
                thread_id,
                item_id,
                kind: StreamDeltaKind::ToolOutput,
                delta,
                merged_chunks: 1,
                min_seq: 0,
                max_seq: 0,
            };
            let _ = apply_local_stream_flush(ui, &flush, dirty);
        }
        CoreEvent::PayloadBlobStored { meta } => {
            ui.model
                .borrow_mut()
                .payload_blob_metas
                .insert(meta.item_id.clone(), meta);
            dirty.workspace = true;
        }
        CoreEvent::ModelsLoaded { harness, models } => {
            ui.model.borrow_mut().apply_models_loaded(harness, models);
            dirty.composer = true;
            dirty.settings = true;
        }
        CoreEvent::ThinkingLevelsLoaded { harness, levels } => {
            ui.model
                .borrow_mut()
                .apply_thinking_levels_loaded(harness, levels);
            dirty.composer = true;
            dirty.settings = true;
        }
        CoreEvent::MemoryTelemetryUpdated(telemetry) => {
            let next_summary = {
                let mut model = ui.model.borrow_mut();
                model.apply_memory_telemetry(&telemetry);
                model
                    .memory_readings
                    .tree_current_kib
                    .or(model.memory_readings.app_private_ws_kib)
                    .map(|kib| format!("{:.0} MB", kib as f64 / 1024.0))
            };
            if ui.signals.memory_summary_label.get_untracked() != next_summary {
                ui.signals.memory_summary_label.set(next_summary);
            }
            dirty.monitor = true;
            dirty.settings = true;
        }
        CoreEvent::ProcessReclaimUpdated(report) => {
            ui.model.borrow_mut().apply_process_reclaim_updated(report);
            dirty.monitor = true;
            dirty.settings = true;
        }
        CoreEvent::AgyBackgroundStatusUpdated { thread_id, status } => {
            ui.model
                .borrow_mut()
                .apply_agy_background_status_updated(thread_id, status);
            dirty.workspace = true;
            dirty.sidebar = true;
        }
        CoreEvent::AgyPlanUpdated { thread_id, plan } => {
            if ui
                .model
                .borrow_mut()
                .apply_agy_plan_updated(thread_id, plan)
            {
                dirty.composer = true;
                dirty.workspace = true;
            }
        }
        CoreEvent::AgyCommandsUpdated {
            workspace_id,
            thread_id,
            commands,
        } => {
            ui.model
                .borrow_mut()
                .apply_agy_commands_updated(workspace_id, thread_id, commands);
            dirty.composer = true;
        }
        CoreEvent::SlashTemplatesUpdated { templates } => {
            ui.model.borrow_mut().set_slash_templates(templates);
            dirty.composer = true;
            dirty.settings = true;
        }
        CoreEvent::HarnessDefaultsUpdated { defaults } => {
            ui.model
                .borrow_mut()
                .apply_harness_defaults_updated(defaults);
            dirty.composer = true;
            dirty.settings = true;
        }
        CoreEvent::MentionPinnedMessagesLoaded { messages, .. } => {
            ui.model
                .borrow_mut()
                .apply_mention_pinned_messages_loaded(messages);
            dirty.composer = true;
        }
        CoreEvent::DisconnectCheckPending {
            thread_id,
            native_session_id,
            prompt_text,
            expected_turn_id,
            reason,
        } => {
            ui.model.borrow_mut().set_disconnect_banner(
                thread_id,
                DisconnectBannerState::PendingCheck {
                    native_session_id,
                    prompt_text,
                    expected_turn_id,
                    reason,
                },
            );
            dirty.composer = true;
        }
        CoreEvent::DisconnectRetryPrompt {
            thread_id,
            prompt_text,
            reason,
        } => {
            ui.model.borrow_mut().set_disconnect_banner(
                thread_id,
                DisconnectBannerState::RetryPrompt {
                    prompt_text,
                    reason,
                },
            );
            dirty.composer = true;
        }
        CoreEvent::DisconnectRecoveryResolved {
            thread_id, message, ..
        } => {
            ui.model.borrow_mut().clear_disconnect_banner(&thread_id);
            dirty.composer = true;
            if !message.trim().is_empty() {
                effects.push(EffectRequest::ShowToast {
                    tone: ToastTone::Info,
                    message,
                    dedup_key: Some(format!("disconnect-recovery:{thread_id}")),
                });
            }
        }
        CoreEvent::ThreadStateUpdated {
            thread_id,
            state,
            turn_metrics,
        } => {
            let (is_active, prev_running, was_user_stop) = {
                let model = ui.model.borrow();
                let active = model.active_thread_id.as_deref() == Some(thread_id.as_str());
                let prev_run = model
                    .threads
                    .iter()
                    .find(|t| t.id == thread_id)
                    .is_some_and(|t| t.state.is_running());
                let stopped = model.stopped_thread_ids.contains(&thread_id);
                (active, prev_run, stopped)
            };
            let terminal_outcome = if prev_running {
                match &state {
                    workbench_core::model::ThreadRunState::Completed => Some(TurnOutcome::Done),
                    workbench_core::model::ThreadRunState::Idle if !was_user_stop => {
                        Some(TurnOutcome::Failed)
                    }
                    _ => None,
                }
            } else {
                None
            };
            ui.model
                .borrow_mut()
                .apply_thread_state_updated(&thread_id, state, turn_metrics);
            if !is_active && let Some(outcome) = terminal_outcome {
                let key = local_thread_pref_key(&thread_id);
                let _ = set_thread_unread_preference(key, outcome);
                let _ = ui.sync_preferences_from_authoritative();
            }
            dirty.sidebar = true;
            dirty.session_tabs = true;
            dirty.composer = true;
        }
        CoreEvent::TurnMetricsUpdated {
            thread_id,
            turn_metrics,
        } => {
            ui.model
                .borrow_mut()
                .apply_turn_metrics_updated(&thread_id, turn_metrics);
            dirty.composer = true;
            dirty.usage = true;
        }
        CoreEvent::ThreadUsageUpdated { thread_id, usage } => {
            ui.model
                .borrow_mut()
                .apply_thread_usage_updated(&thread_id, usage);
            dirty.usage = true;
            dirty.composer = true;
            dirty.workspace = true;
        }
        CoreEvent::AgyQuotaUpdated {
            quota,
            refreshing,
            error,
        } => {
            ui.model
                .borrow_mut()
                .apply_agy_quota_updated(quota, refreshing, error);
            dirty.usage = true;
            dirty.composer = true;
            dirty.settings = true;
        }
        CoreEvent::ThreadReferenceExcerptReady(excerpt) => {
            ui.transient.borrow_mut().last_reference_excerpt = Some(excerpt);
            dirty.composer = true;
            dirty.transient = true;
        }
        CoreEvent::BackgroundHostModeChanged { enabled } => {
            ui.model.borrow_mut().set_background_host_mode(enabled);
            ui.signals.background_host_mode.set(enabled);
            let mode = if enabled {
                LifecycleMode::BackgroundHost
            } else {
                LifecycleMode::DesktopCoupled
            };
            effects.push(EffectRequest::SyncLifecycleMode(mode));
            dirty.settings = true;
        }
        CoreEvent::LongSessionPolicyUpdated(policy) => {
            ui.model
                .borrow_mut()
                .apply_long_session_policy_updated(policy);
            dirty.composer = true;
            dirty.settings = true;
        }
        CoreEvent::ThreadLongSessionEnabledUpdated { thread_id, enabled } => {
            ui.model
                .borrow_mut()
                .apply_thread_long_session_enabled(thread_id, enabled);
            dirty.composer = true;
        }
        CoreEvent::LongSessionPhaseUpdated {
            thread_id, phase, ..
        } => {
            ui.model
                .borrow_mut()
                .apply_long_session_phase_updated(thread_id, phase);
            dirty.composer = true;
        }
        CoreEvent::LocalHostIdentityLoaded(identity) => {
            ui.model.borrow_mut().set_local_host_identity(identity);
            dirty.peers = true;
            dirty.settings = true;
        }
        CoreEvent::PairingCodeGenerated(code) => {
            ui.transient.borrow_mut().last_pairing_code = Some(code);
            dirty.peers = true;
            dirty.settings = true;
            dirty.transient = true;
        }
        CoreEvent::PermissionedPairingCodeGenerated {
            invite_id,
            code,
            expires_at_ms,
            grant_digest,
        } => {
            ui.transient.borrow_mut().last_permissioned_pairing_code =
                Some(PermissionedPairingCodePayload {
                    invite_id,
                    code,
                    expires_at_ms,
                    grant_digest,
                });
            dirty.peers = true;
            dirty.settings = true;
            dirty.transient = true;
        }
        CoreEvent::PeerInviteCancelled {
            invite_id,
            cancelled,
        } => {
            ui.transient.borrow_mut().last_cancelled_invite = Some((invite_id, cancelled));
            dirty.peers = true;
            dirty.settings = true;
            dirty.transient = true;
        }
        CoreEvent::PeerGrantUpdated { grant } => {
            let mut tr = ui.transient.borrow_mut();
            if let Some(existing) = tr
                .peer_grants
                .iter_mut()
                .find(|g| g.peer_id == grant.peer_id)
            {
                *existing = grant;
            } else {
                tr.peer_grants.push(grant);
            }
            dirty.peers = true;
            dirty.settings = true;
            dirty.transient = true;
        }
        CoreEvent::PeerGrantRevoked { peer_id } => {
            ui.transient
                .borrow_mut()
                .peer_grants
                .retain(|g| g.peer_id != peer_id);
            dirty.peers = true;
            dirty.settings = true;
            dirty.transient = true;
        }
        CoreEvent::PeerGrantsLoaded { grants } => {
            ui.transient.borrow_mut().peer_grants = grants;
            dirty.peers = true;
            dirty.settings = true;
            dirty.transient = true;
        }
        CoreEvent::PeerPaired { peers, .. } | CoreEvent::PairedPeersLoaded(peers) => {
            ui.model.borrow_mut().set_paired_peers(peers);
            dirty.peers = true;
            dirty.sidebar = true;
            dirty.settings = true;
        }
        CoreEvent::PairedPeerRevocationUpdated { peers, .. } => {
            ui.model.borrow_mut().set_paired_peers(peers);
            dirty.peers = true;
            dirty.sidebar = true;
            dirty.settings = true;
        }
        CoreEvent::PairedPeerRemoved { host_id, peers } => {
            ui.model
                .borrow_mut()
                .apply_paired_peer_removed(&host_id, peers);
            effects.push(EffectRequest::ClearRemoteStreamScope);
            dirty.peers = true;
            dirty.sidebar = true;
            dirty.session_tabs = true;
            dirty.settings = true;
            dirty.active_thread_changed = true;
        }
        CoreEvent::ProjectWorktreePolicyUpdated { project, projects } => {
            let mut model = ui.model.borrow_mut();
            model.workspaces = projects;
            model.upsert_workspace_project(project);
            dirty.sidebar = true;
            dirty.settings = true;
        }
        CoreEvent::ThreadWorktreeUpdated {
            thread_id,
            worktree,
        } => {
            ui.model
                .borrow_mut()
                .set_thread_worktree(thread_id, worktree);
            dirty.workspace = true;
        }
        CoreEvent::SharedWorkspaceUpdated { workspaces, .. }
        | CoreEvent::SharedWorkspacesLoaded(workspaces) => {
            ui.model.borrow_mut().set_shared_workspaces(workspaces);
            dirty.peers = true;
            dirty.settings = true;
        }
        CoreEvent::PeerServerStarted { listen_addr, .. } => {
            ui.model
                .borrow_mut()
                .set_peer_server_listen_addr(Some(listen_addr));
            dirty.peers = true;
            dirty.settings = true;
        }
        CoreEvent::PeerRelayConfigUpdated { relay_url } => {
            ui.model.borrow_mut().set_peer_relay_url(relay_url);
            dirty.peers = true;
            dirty.settings = true;
        }
        CoreEvent::PeerRelayStatusUpdated {
            relay_url,
            connected,
            message,
        } => {
            let mut model = ui.model.borrow_mut();
            if relay_url.is_some() {
                model.peer_relay_url = relay_url;
            }
            model.peer_relay_connected = connected;
            model.peer_relay_status_message = Some(message);
            dirty.peers = true;
            dirty.settings = true;
        }
        CoreEvent::PeerTransportUpdated { host_id, transport } => {
            ui.model
                .borrow_mut()
                .set_peer_active_transport(&host_id, transport);
            dirty.peers = true;
            dirty.sidebar = true;
        }
        CoreEvent::RemoteHostThreadsLoaded(page) => {
            ui.model.borrow_mut().apply_remote_host_threads_loaded(page);
            dirty.sidebar = true;
            dirty.peers = true;
        }
        CoreEvent::RemoteThreadOpened {
            host_id,
            thread,
            snapshot,
            pending_interactions,
            subscription_id,
        } => {
            let tid = thread.thread_id.clone();
            let origin = Origin::Remote {
                host: host_id.clone(),
            };
            ui.model
                .borrow_mut()
                .apply_remote_thread_opened_with_pending(
                    host_id.clone(),
                    thread,
                    snapshot,
                    pending_interactions,
                    subscription_id,
                );
            let _ = ui.clear_thread_needs_page_reload(&origin, &tid);
            let pref_key = remote_thread_pref_key(&host_id, &tid);
            let _ = clear_thread_unread_preference(&pref_key);
            let _ = ui.sync_preferences_from_authoritative();
            ui.session_tabs.borrow_mut().open_tab(pref_key);
            effects.push(EffectRequest::RebindRemoteStreamScope {
                host_id: host_id.clone(),
                thread_id: tid.clone(),
            });
            dirty.mark_thread_list_rebuild(origin, tid);
            dirty.sidebar = true;
            dirty.session_tabs = true;
            dirty.composer = true;
            dirty.workspace = true;
            dirty.active_thread_changed = true;
        }
        CoreEvent::RemoteThreadUpdated {
            host_id,
            thread_id,
            update,
            ..
        } => {
            let is_delta = matches!(
                update,
                RemoteThreadViewUpdate::StreamTextDelta { .. }
                    | RemoteThreadViewUpdate::ReasoningDelta { .. }
                    | RemoteThreadViewUpdate::ToolOutputDelta { .. }
            );
            let res = if is_delta {
                ui.model
                    .borrow_mut()
                    .apply_remote_thread_stream_delta(&host_id, &thread_id, &update)
            } else {
                ui.model
                    .borrow_mut()
                    .apply_remote_thread_updated(&host_id, &thread_id, &update)
            };
            let origin = Origin::Remote {
                host: host_id.clone(),
            };
            match res {
                Some(StreamApplyResult::UpdatedExisting { .. }) => {
                    if let Some(item_id) = remote_update_item_id(&update) {
                        dirty.mark_row_content(RowKey::remote(
                            host_id,
                            thread_id,
                            item_id.to_owned(),
                        ));
                    }
                }
                Some(StreamApplyResult::AppendedNew { .. }) => {
                    dirty.mark_thread_list_rebuild(origin, thread_id);
                }
                None => {}
            }
            if !is_delta {
                dirty.sidebar = true;
                dirty.workspace = true;
            }
        }
        CoreEvent::RemoteThreadResynced {
            host_id,
            thread_id,
            items,
            thread,
            pending_interactions,
            reason,
            ..
        } => {
            let origin = Origin::Remote {
                host: host_id.clone(),
            };
            if ui
                .model
                .borrow_mut()
                .apply_remote_thread_resynced_with_meta(
                    &host_id,
                    &thread_id,
                    items,
                    thread,
                    Some(pending_interactions),
                    reason,
                )
            {
                let _ = ui.clear_thread_needs_page_reload(&origin, &thread_id);
                dirty.mark_thread_list_rebuild(origin, thread_id);
                dirty.sidebar = true;
                dirty.workspace = true;
            }
        }
        CoreEvent::RemoteThreadClosed { host_id, thread_id } => {
            if ui
                .model
                .borrow_mut()
                .apply_remote_thread_closed(&host_id, &thread_id)
            {
                effects.push(EffectRequest::ClearRemoteStreamScope);
                dirty.mark_dispose_thread(Origin::Remote { host: host_id }, thread_id);
                dirty.sidebar = true;
                dirty.composer = true;
                dirty.workspace = true;
                dirty.active_thread_changed = true;
            }
        }
        CoreEvent::RemotePromptSubmitted { .. } | CoreEvent::RemoteThreadStopped { .. } => {
            dirty.composer = true;
            dirty.sidebar = true;
        }
        CoreEvent::RemoteCapabilitiesLoaded(caps) => {
            ui.model.borrow_mut().apply_remote_capabilities_loaded(caps);
            dirty.composer = true;
            dirty.peers = true;
        }
        CoreEvent::RemoteThreadConfigUpdated {
            host_id,
            thread_id,
            model_id,
            thinking_level,
        } => {
            if ui.model.borrow_mut().apply_remote_thread_config_updated(
                &host_id,
                &thread_id,
                model_id,
                thinking_level,
            ) {
                dirty.composer = true;
            }
        }
        CoreEvent::RemoteWorkspaceDirLoaded {
            host_id,
            shared_workspace_id,
            relative_path,
            entries,
        } => {
            ui.transient.borrow_mut().remote_workspace_dir = Some(RemoteWorkspaceDirSnapshot {
                host_id,
                shared_workspace_id,
                relative_path,
                entries,
            });
            dirty.workspace = true;
            dirty.transient = true;
        }
        CoreEvent::RemoteWorkspaceFileLoaded {
            host_id,
            shared_workspace_id,
            relative_path,
            content,
            total_bytes,
            truncated,
            is_binary,
        } => {
            ui.transient.borrow_mut().remote_workspace_file = Some(RemoteWorkspaceFileSnapshot {
                host_id,
                shared_workspace_id,
                relative_path,
                content,
                total_bytes,
                truncated,
                is_binary,
            });
            dirty.workspace = true;
            dirty.transient = true;
        }
        CoreEvent::RemoteThreadChangesLoaded {
            host_id,
            thread_id,
            changes,
        } => {
            if ui
                .model
                .borrow_mut()
                .apply_remote_thread_changes_loaded(&host_id, &thread_id, changes)
            {
                dirty.workspace = true;
            }
        }
        CoreEvent::RemoteHostPendingInteractionsSynced {
            host_id,
            is_append,
            pending_interactions,
        } => {
            ui.model
                .borrow_mut()
                .apply_remote_host_pending_interactions_synced(
                    &host_id,
                    is_append,
                    pending_interactions,
                );
            dirty.sidebar = true;
            dirty.workspace = true;
        }
        CoreEvent::RemoteInteractionResolved {
            host_id,
            thread_id,
            interaction_id,
            resolution,
            state,
            pending_interactions,
            ..
        } => {
            if ui
                .model
                .borrow_mut()
                .apply_remote_interaction_resolved(
                    &host_id,
                    &thread_id,
                    &interaction_id,
                    resolution,
                    state,
                    pending_interactions,
                )
                .is_some()
            {
                dirty.mark_thread_list_rebuild(Origin::Remote { host: host_id }, thread_id);
            }
            dirty.sidebar = true;
            dirty.workspace = true;
        }
        CoreEvent::RemoteDelegationsReconciled { host_id, updated } => {
            ui.transient.borrow_mut().last_remote_delegations_reconciled =
                Some(RemoteDelegationsReconciledSnapshot { host_id, updated });
            dirty.sidebar = true;
            dirty.peers = true;
            dirty.transient = true;
        }
        CoreEvent::ThreadForked {
            thread,
            fork_info,
            excerpt_draft_text,
            worktree,
        } => {
            let tid = thread.id.clone();
            ui.model.borrow_mut().apply_thread_forked(
                thread,
                fork_info,
                excerpt_draft_text,
                worktree,
            );
            effects.push(EffectRequest::DispatchCommand(Box::new(
                UiCommand::SelectThread {
                    thread_id: tid,
                    tail_limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
                },
            )));
            dirty.sidebar = true;
            dirty.session_tabs = true;
        }
        CoreEvent::ThreadDescendantCount {
            thread_id,
            active_descendant_count,
        } => {
            ui.transient
                .borrow_mut()
                .thread_descendant_counts
                .insert(thread_id, active_descendant_count);
            dirty.overlay = true;
            dirty.transient = true;
        }
        CoreEvent::ThreadArchived {
            archived_thread_ids,
            archived_threads,
            ..
        } => {
            for tid in &archived_thread_ids {
                dirty.mark_dispose_thread(Origin::Local, tid.clone());
            }
            ui.model
                .borrow_mut()
                .apply_threads_archived(&archived_thread_ids, archived_threads);
            dirty.sidebar = true;
            dirty.session_tabs = true;
            dirty.settings = true;
            dirty.active_thread_changed = true;
        }
        CoreEvent::ThreadUnarchived {
            restored_threads,
            archived_threads,
            ..
        } => {
            ui.model
                .borrow_mut()
                .apply_threads_unarchived(restored_threads, archived_threads);
            dirty.sidebar = true;
            dirty.settings = true;
        }
        CoreEvent::ArchivedThreadsLoaded(archived_threads)
        | CoreEvent::ArchivedThreadsPurged {
            archived_threads, ..
        } => {
            ui.model
                .borrow_mut()
                .apply_archived_threads_loaded(archived_threads);
            dirty.settings = true;
        }
        CoreEvent::LocalSessionsScanned(summary) => {
            ui.transient.borrow_mut().last_local_sessions_scan = Some(summary);
            dirty.overlay = true;
            dirty.transient = true;
        }
        CoreEvent::LocalSessionsImported(outcome) => {
            ui.transient.borrow_mut().last_local_sessions_import =
                Some(LocalSessionsImportSummary {
                    imported_count: outcome.imported_count,
                    skipped_duplicate_count: outcome.skipped_duplicate_count,
                    failed_count: outcome.failed_count,
                    errors: outcome.errors,
                });
            ui.model
                .borrow_mut()
                .apply_local_sessions_imported(outcome.workspaces, outcome.imported_threads);
            dirty.sidebar = true;
            dirty.settings = true;
            dirty.overlay = true;
            dirty.transient = true;
        }
        CoreEvent::CodexConfigWarning { message } => {
            effects.push(EffectRequest::ShowToast {
                tone: ToastTone::Warning,
                message,
                dedup_key: Some("codex-config-warning".to_owned()),
            });
        }
        CoreEvent::CodexRateLimitsUpdated(snapshot) => {
            *ui.codex_rate_limits.borrow_mut() = snapshot;
            dirty.usage = true;
            dirty.composer = true;
        }
        CoreEvent::BtwExplainDelta {
            request_id,
            thread_id,
            delta,
        } => {
            let mut map = ui.btw_streams.borrow_mut();
            let entry = map
                .entry(request_id.clone())
                .or_insert_with(|| BtwStreamState {
                    request_id,
                    thread_id,
                    content: String::new(),
                    finished: false,
                    ok: true,
                    error: None,
                });
            entry.content.push_str(&delta);
            dirty.aux = true;
        }
        CoreEvent::BtwExplainFinished {
            request_id,
            thread_id,
            ok,
            error,
        } => {
            let mut map = ui.btw_streams.borrow_mut();
            let entry = map
                .entry(request_id.clone())
                .or_insert_with(|| BtwStreamState {
                    request_id,
                    thread_id,
                    content: String::new(),
                    finished: true,
                    ok,
                    error: error.clone(),
                });
            entry.finished = true;
            entry.ok = ok;
            entry.error = error;
            dirty.aux = true;
        }
        CoreEvent::McpBridgeStatusUpdated(status) => {
            ui.model.borrow_mut().apply_mcp_bridge_status(status);
            dirty.peers = true;
            dirty.settings = true;
        }
        CoreEvent::NextPromptsReady {
            thread_id,
            user_item_id,
            user_item_seq,
            candidates,
        } => {
            ui.transient.borrow_mut().next_prompts = Some(NextPromptsSnapshot {
                thread_id,
                user_item_id,
                user_item_seq,
                candidates,
            });
            dirty.composer = true;
            dirty.transient = true;
        }
        CoreEvent::PredictionTailPending { thread_id, pending } => {
            ui.transient
                .borrow_mut()
                .prediction_tail_pending
                .insert(thread_id, pending);
            dirty.composer = true;
            dirty.transient = true;
        }
        CoreEvent::WatchdogStatusUpdated { alerts } => {
            *ui.watchdog_alerts.borrow_mut() = alerts;
            dirty.sidebar = true;
            dirty.workspace = true;
        }
        CoreEvent::Error { operation, message } => {
            effects.push(EffectRequest::ShowToast {
                tone: ToastTone::Error,
                message: format!("{operation}: {message}"),
                dedup_key: Some(format!("core-error:{operation}")),
            });
        }
        CoreEvent::ShutdownComplete => {
            effects.push(EffectRequest::StopPump);
            dirty.app = true;
        }
    }

    if let Some(ev) = observer_clone {
        effects.push(EffectRequest::NotifyObservers(Box::new(ev)));
    }
}

fn remote_update_item_id(update: &RemoteThreadViewUpdate) -> Option<&str> {
    match update {
        RemoteThreadViewUpdate::StreamTextDelta { item_id, .. }
        | RemoteThreadViewUpdate::ReasoningDelta { item_id, .. }
        | RemoteThreadViewUpdate::ToolOutputDelta { item_id, .. } => Some(item_id.as_str()),
        RemoteThreadViewUpdate::TranscriptItemAppended { item }
        | RemoteThreadViewUpdate::TranscriptItemUpserted { item } => Some(item.item.id()),
        _ => None,
    }
}

/// Applies non-pump UI effects (Toast, lifecycle + tray sync, Stage 2 observers) after
/// signals have been published.
pub fn apply_ui_effect_immediate(ui: &UiStore, effect: EffectRequest) {
    match effect {
        EffectRequest::ShowToast {
            tone,
            message,
            dedup_key,
        } => {
            let now = std::time::Instant::now();
            if let Some(key) = dedup_key {
                let _ = ui.toast.borrow_mut().show_deduped(
                    key,
                    tone,
                    message,
                    crate::theme::TOAST_DEFAULT_DURATION,
                    now,
                );
            } else {
                let _ = ui.toast.borrow_mut().show(tone, message);
            }
            ui.signals.toast_action.set(None);
            let next = ui.signals.toast_rev.get_untracked().saturating_add(1);
            ui.signals.toast_rev.set(next);
        }
        EffectRequest::SyncLifecycleMode(mode) => {
            sync_quit_mode_for_lifecycle(mode);
            if let Some(tx) = ui.tray_tx.borrow().clone() {
                let hidden = ui.signals.main_window_hidden.get_untracked();
                sync_nsh_tray(mode, hidden, tx);
            }
        }
        EffectRequest::DispatchCommand(cmd) => {
            let _ = super::dispatch::dispatch_core_command(ui, *cmd);
        }
        EffectRequest::NotifyObservers(ev) => {
            ui.event_observers.notify(ui, &ev);
        }
        _ => {}
    }
}
