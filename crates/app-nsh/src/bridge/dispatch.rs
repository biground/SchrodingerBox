//! Non-blocking command dispatcher, causal-order backpressure retry policy, async `DraftSaved`
//! graceful exit sequence, and unified `UiIntent` router (`WO-200 §6.3–§6.5`, `F1`–`F7`).

use std::collections::BTreeSet;
use std::rc::Rc;
use std::time::{Duration, Instant};

use nsh_core::prelude::{batch, spawn, timer, use_context};
use workbench_core::command::{CommandSendError, SendDisposition, UiCommand};
use workbench_core::model::{
    DEFAULT_TRANSCRIPT_PAGE_SIZE, HarnessKind, SubmitOrigin, compose_prompt_with_file_paths,
};
use workbench_core::peer::RemoteInteractionAction;

use crate::bridge::recovery::{RecoveryCommand, RecoveryCommandMeta, RecoveryTarget};
use crate::contracts::ports::{PageOutcomeKind, PageOutcomeNotice};
use crate::contracts::{
    ApprovalDecision, DraftMutation, DraftMutationResult, DraftSubmitSource, DraftTarget,
    FilesSubTab, OverlayDismissTarget, PageConsumer, PreflightReviewOutcome,
    PreflightReviewRequest, QuestionSubmission, RevealAnnotationRequest, RightPanelRoute,
    SearchConsumer, SendDraftPayload, ToastActionIntent, UiIntent, UiPreferencePatch,
};
use crate::platform_open::{open_workspace_folder, open_workspace_terminal};
use crate::runtime::{clear_cli_lifecycle_override, shutdown_core};
use crate::shell::layout::{
    NARROW_DRAWER_BREAKPOINT, close_right_panel_with_intent, open_right_panel_with_intent,
};
use crate::shell::shortcuts::{collect_visible_f6_regions, cycle_f6_region};
use crate::store::{
    ActivePageRequest, ActiveSearchRequest, ApprovalDispatchOutcome, BackpressuredCommand,
    DirtyFlags, ImportDispatchOutcome, LatestSelectionTarget, PageDirection,
    PendingCreateLifecycle, PendingCreateOrigin, PendingPreflightReview, PendingThreadCreate,
    PreflightRequestContext, ReadTrackMeta, SharedInteractionKey, SharedInteractionKind,
    ShutdownReport, SubmitDispatchOutcome, UiStore, diff_annotations_fingerprint,
    local_thread_workspace_scope,
};
use crate::theme::{
    TOAST_ACTION_DURATION, TOAST_DEFAULT_DURATION, ToastAction, ToastTone, apply_theme_mode,
    preferences::update_ui_preferences, set_auto_check_updates, set_code_font_size,
    set_code_font_size_px, set_custom_public_addr_preference, set_default_approval_mode_preference,
    set_default_harness_preference, set_default_thinking_level_preference,
    set_harness_binary_override, set_hidden_workspace_preference, set_humorous_process_copy,
    set_main_content_width_preference, set_manual_default_model_preference, set_motion_preference,
    set_new_session_model_policy, set_peer_share_channel_preference, set_pinned_thread_preference,
    set_prompt_prediction_enabled, set_prose_font_size, set_prose_font_size_px,
    set_remote_access_enabled_preference, set_session_nav_mode_preference,
    set_sidebar_width_preference, set_ui_density, toggle_detached_thread_preference,
    toggle_pinned_thread_preference,
};
use crate::window::SettingsOpenAction;

/// Maximum retry attempts for idempotent load commands under sustained backpressure (`P1-6`).
pub const MAX_IDEMPOTENT_BACKPRESSURE_RETRIES: u8 = 5;
/// Maximum retry attempts for confirmed-unaccepted mutating commands (`P1-6`).
pub const MAX_MUTATING_BACKPRESSURE_RETRIES: u8 = 8;
/// Upper bound waiting for pending `CoreEvent::DraftSaved` acks during graceful exit (`F3`).
pub const GRACEFUL_EXIT_DRAFT_WAIT_MS: u64 = 250;
/// Upper bound waiting for off-engine `shutdown_core()` join before calling `desktop::quit()`.
pub const GRACEFUL_EXIT_CORE_JOIN_WAIT_MS: u64 = 1500;

/// Returns `true` when `cmd` is an idempotent read/load query safe for bounded delayed retry.
pub const fn is_idempotent_command(cmd: &UiCommand) -> bool {
    matches!(
        cmd,
        UiCommand::LoadInitialState { .. }
            | UiCommand::HydratePinnedThreads { .. }
            | UiCommand::SelectThread { .. }
            | UiCommand::SelectThreadAtSeq { .. }
            | UiCommand::SearchThreads { .. }
            | UiCommand::LoadOlderTranscriptPage { .. }
            | UiCommand::LoadNewerTranscriptPage { .. }
            | UiCommand::LoadTranscriptUntilSeq { .. }
            | UiCommand::LoadThreadPromptAnchors { .. }
            | UiCommand::LoadPayloadChunk { .. }
            | UiCommand::RefreshModels { .. }
            | UiCommand::SampleMemoryTelemetry
            | UiCommand::LoadWorkspaceAgyCommands { .. }
            | UiCommand::LoadMentionPinnedMessages { .. }
            | UiCommand::GetLocalHostIdentity
            | UiCommand::ListPeerGrants
            | UiCommand::ListPairedPeers { .. }
            | UiCommand::ListSharedWorkspaces { .. }
            | UiCommand::LoadRemoteHostThreads { .. }
            | UiCommand::OpenRemoteThread { .. }
            | UiCommand::LoadRemoteCapabilities { .. }
            | UiCommand::LoadRemoteTranscriptPage { .. }
            | UiCommand::LoadRemoteWorkspaceDir { .. }
            | UiCommand::ReadRemoteWorkspaceFile { .. }
            | UiCommand::LoadRemoteThreadChanges { .. }
            | UiCommand::ListArchivedThreads
            | UiCommand::ScanLocalSessions { .. }
            | UiCommand::RefreshAgyQuota { .. }
            | UiCommand::CountThreadDescendants { .. }
    )
}

fn has_live_command_transport(ui: &UiStore) -> bool {
    if ui.core.is_some() {
        return true;
    }
    #[cfg(test)]
    if ui.command_sink.borrow().is_some() {
        return true;
    }
    false
}

fn try_send_to_transport(
    ui: &UiStore,
    cmd: UiCommand,
) -> Result<SendDisposition, CommandSendError> {
    if let Some(core) = ui.core.as_ref() {
        return core.try_send(cmd);
    }
    #[cfg(test)]
    if let Some(sink) = ui.command_sink.borrow().clone() {
        return sink(cmd);
    }
    Err(CommandSendError::Disconnected)
}

/// Dispatches `cmd` to `CoreRuntime` without blocking the NSH engine thread while preserving
/// strict causal FIFO ordering for mutating writes under backpressure (`F3`, `R2-02`).
pub fn dispatch_core_command(
    ui: &UiStore,
    cmd: UiCommand,
) -> Result<SendDisposition, CommandSendError> {
    if !has_live_command_transport(ui) {
        fail_all_reads_on_disconnect(ui, "后台核心命令通道不可用");
        return Err(CommandSendError::Disconnected);
    }
    dispatch_core_command_with(ui, cmd, |c| try_send_to_transport(ui, c))
}

/// Dispatches a generation-tagged [`RecoveryCommand`], preserving its [`RecoveryCommandMeta`]
/// across backpressure queues until Core accepts it or a newer generation invalidates it (`R2-05`).
pub fn dispatch_recovery_command(
    ui: &UiStore,
    rcmd: RecoveryCommand,
) -> Result<SendDisposition, CommandSendError> {
    if !has_live_command_transport(ui) {
        fail_all_reads_on_disconnect(ui, "后台核心命令通道不可用");
        return Err(CommandSendError::Disconnected);
    }
    dispatch_recovery_command_with(ui, rcmd, |c| try_send_to_transport(ui, c))
}

/// Queries the active `AwaitingActiveThreadReload` metadata from `PumpDriver` (via read-only
/// hook) and returns `Some(meta)` strictly when `cmd` targets that exact local or remote thread
/// (`R2-05`).
pub(crate) fn query_active_reload_recovery_meta(
    ui: &UiStore,
    cmd: &UiCommand,
) -> Option<RecoveryCommandMeta> {
    let hook = ui.recovery_active_reload_meta_hook.borrow().clone()?;
    let meta = hook(ui)?;
    let matches = match (cmd, &meta.target) {
        (UiCommand::SelectThread { thread_id, .. }, RecoveryTarget::LocalThread(expected_tid)) => {
            thread_id == expected_tid && meta.target_local_seq.is_none()
        }
        (
            UiCommand::SelectThreadAtSeq {
                thread_id,
                target_seq,
                ..
            },
            RecoveryTarget::LocalThread(expected_tid),
        ) => thread_id == expected_tid && meta.target_local_seq == Some(*target_seq),
        (
            UiCommand::OpenRemoteThread {
                host_id, thread_id, ..
            },
            RecoveryTarget::RemoteThread {
                host_id: expected_host,
                thread_id: expected_tid,
            },
        ) => host_id == expected_host && thread_id == expected_tid,
        _ => false,
    };
    matches.then_some(meta)
}

/// Dispatches an ordinary navigation command (`SelectThread`, `SelectThreadAtSeq`, or
/// `OpenRemoteThread`), automatically attaching matching active-reload [`RecoveryCommandMeta`]
/// when mid-recovery so acceptance, backpressure validation, and bounded confirmation re-fetch
/// stay unified with recovery-originated commands (`R2-05`).
fn dispatch_navigation_command(
    ui: &UiStore,
    cmd: UiCommand,
) -> Result<SendDisposition, CommandSendError> {
    if !has_live_command_transport(ui) {
        fail_all_reads_on_disconnect(ui, "后台核心命令通道不可用");
        return Err(CommandSendError::Disconnected);
    }
    let recovery_meta = query_active_reload_recovery_meta(ui, &cmd);
    dispatch_core_command_with_tracking(ui, cmd, recovery_meta, None, None, |c| {
        try_send_to_transport(ui, c)
    })
}

/// Validates whether an ordinary (non-recovery, non-read-tracked) queued navigation command still
/// targets a valid, non-revoked, non-archived active selection (`R2-06`).
///
/// Non-navigation commands (all mutating writes, config updates, non-navigation reads) always
/// return `true` so write ordering and unrelated commands are never disturbed.
pub(crate) fn is_ordinary_navigation_command_valid(ui: &UiStore, cmd: &UiCommand) -> bool {
    match cmd {
        UiCommand::OpenRemoteThread {
            host_id, thread_id, ..
        } => {
            if !ui.is_remote_host_valid_for_open(host_id) {
                return false;
            }
            // E05: NEVER let a backpressured background reconcile `OpenRemoteThread` preempt a
            // different active session; if the user switched away, prune it and defer its ticket!
            match ui.latest_selection.borrow().as_ref() {
                Some(sel) => sel.matches_remote(host_id, thread_id),
                None => ui
                    .model
                    .borrow()
                    .active_remote_thread
                    .as_ref()
                    .is_some_and(|v| v.host_id == *host_id && v.summary.thread_id == *thread_id),
            }
        }
        UiCommand::SelectThread { thread_id, .. } => {
            if ui.model.borrow().is_thread_archived(thread_id) {
                return false;
            }
            match ui.latest_selection.borrow().as_ref() {
                Some(sel) => sel.matches_local_with_seq(thread_id, None),
                None => {
                    let model = ui.model.borrow();
                    model.active_remote_thread.is_none()
                        && model.active_thread_id.as_deref() == Some(thread_id.as_str())
                }
            }
        }
        UiCommand::SelectThreadAtSeq {
            thread_id,
            target_seq,
            ..
        } => {
            if ui.model.borrow().is_thread_archived(thread_id) {
                return false;
            }
            match ui.latest_selection.borrow().as_ref() {
                Some(sel) => sel.matches_local_with_seq(thread_id, Some(*target_seq)),
                None => false,
            }
        }
        _ => true,
    }
}

/// Synchronously prunes invalidated ordinary navigation commands (`OpenRemoteThread`,
/// `SelectThread`, `SelectThreadAtSeq`) from `ui.pending_backpressure` and cleans up their
/// `backpressured_remote_opens` counts without touching `accepted_remote_opens`, writes, or
/// unrelated commands (`R2-03`, `R2-05`, `R2-06`).
pub(crate) fn prune_invalid_navigation_backpressure(ui: &UiStore) -> usize {
    let mut removed_remote_opens: Vec<(String, String)> = Vec::new();
    let removed = {
        let mut pending = ui.pending_backpressure.borrow_mut();
        let before = pending.len();
        pending.retain(|entry| {
            if entry.recovery.is_some() || entry.read_track.is_some() {
                return true;
            }
            if is_ordinary_navigation_command_valid(ui, &entry.command) {
                true
            } else {
                if let UiCommand::OpenRemoteThread {
                    host_id, thread_id, ..
                } = &entry.command
                {
                    removed_remote_opens.push((host_id.clone(), thread_id.clone()));
                }
                false
            }
        });
        before.saturating_sub(pending.len())
    };
    for (host_id, thread_id) in removed_remote_opens {
        ui.release_backpressured_remote_open(&host_id, &thread_id);
        if ui.is_remote_host_valid_for_open(&host_id) {
            ui.defer_queued_remote_reconcile_opens_for_target(&host_id, &thread_id);
        } else {
            ui.clear_remote_reconcile_opens_for_target(&host_id, &thread_id);
        }
    }
    removed
}

/// Dispatches a tracked single-flight read command (`SearchThreads` / transcript pagination),
/// preserving [`ReadTrackMeta`] across backpressure retries so exhaustion, disconnect, or
/// cancellation cleanly releases the slot and advances valid successors (`R2-04`).
pub(crate) fn dispatch_tracked_read_command(
    ui: &UiStore,
    cmd: UiCommand,
    read_track: ReadTrackMeta,
) -> Result<SendDisposition, CommandSendError> {
    if !has_live_command_transport(ui) {
        fail_all_reads_on_disconnect(ui, "后台核心命令通道不可用");
        return Err(CommandSendError::Disconnected);
    }
    dispatch_tracked_read_command_with(ui, cmd, read_track, |c| try_send_to_transport(ui, c))
}

/// Builds a `PageOutcomeNotice::Failed` for one tracked page request (`B01` / `B02`).
pub(crate) fn failed_page_outcome(
    req: &ActivePageRequest,
    shared_workspace_id: Option<String>,
    reason: impl Into<String>,
) -> PageOutcomeNotice {
    PageOutcomeNotice {
        consumer: req.consumer,
        host_id: req.host_id.clone(),
        shared_workspace_id,
        thread_id: req.thread_id.clone(),
        direction: req.direction,
        cursor_seq: req.cursor_seq,
        generation: req.generation,
        outcome: PageOutcomeKind::Failed {
            reason: reason.into(),
        },
    }
}

pub(crate) fn notify_failed_pages(
    ui: &UiStore,
    pages: Vec<(ActivePageRequest, Option<String>)>,
    reason: &str,
) {
    for (req, sw_id) in pages {
        let notice = failed_page_outcome(&req, sw_id, reason);
        ui.page_outcomes.notify(ui, &notice);
    }
}

pub(crate) fn remote_page_direction_and_cursor(
    before_seq: Option<i64>,
    after_seq: Option<i64>,
) -> (PageDirection, i64) {
    if let Some(before) = before_seq {
        (PageDirection::Older, before)
    } else if let Some(after) = after_seq {
        (PageDirection::Newer, after)
    } else {
        (PageDirection::Older, 0)
    }
}

pub(crate) fn drain_remote_pages_and_prune_backpressure(
    ui: &UiStore,
    keep: Option<(&str, &str)>,
    record_abandoned: bool,
) -> Vec<(ActivePageRequest, Option<String>)> {
    let drained = ui
        .page_coordinator
        .borrow_mut()
        .drain_remote_pages_except(keep, record_abandoned);
    ui.pending_backpressure.borrow_mut().retain(|entry| {
        if let UiCommand::LoadRemoteTranscriptPage {
            host_id, thread_id, ..
        } = &entry.command
        {
            keep.is_some_and(|(kh, kt)| host_id == kh && thread_id == kt)
        } else {
            true
        }
    });
    drained
}

pub(crate) fn drain_remote_pages_for_hosts_and_prune_backpressure(
    ui: &UiStore,
    hosts: &[String],
    record_abandoned: bool,
) -> Vec<(ActivePageRequest, Option<String>)> {
    if hosts.is_empty() {
        return Vec::new();
    }
    let drained = ui
        .page_coordinator
        .borrow_mut()
        .drain_remote_pages_for_hosts(hosts, record_abandoned);
    ui.pending_backpressure.borrow_mut().retain(|entry| {
        if let UiCommand::LoadRemoteTranscriptPage { host_id, .. } = &entry.command {
            !hosts.iter().any(|h| h == host_id)
        } else {
            true
        }
    });
    drained
}

pub(crate) fn drain_remote_pages_for_target_and_prune_backpressure(
    ui: &UiStore,
    host_id: &str,
    thread_id: &str,
    record_abandoned: bool,
) -> Vec<(ActivePageRequest, Option<String>)> {
    let drained = ui
        .page_coordinator
        .borrow_mut()
        .drain_remote_pages_for_target(host_id, thread_id, record_abandoned);
    ui.pending_backpressure.borrow_mut().retain(|entry| {
        !matches!(
            &entry.command,
            UiCommand::LoadRemoteTranscriptPage {
                host_id: h,
                thread_id: t,
                ..
            } if h == host_id && t == thread_id
        )
    });
    drained
}

pub(crate) fn cancel_remote_pages_except(
    ui: &UiStore,
    keep: Option<(&str, &str)>,
    record_abandoned: bool,
    reason: &str,
) {
    let drained = drain_remote_pages_and_prune_backpressure(ui, keep, record_abandoned);
    if !drained.is_empty() {
        notify_failed_pages(ui, drained, reason);
    }
}

/// Dispatches targeted read-only reconciliation commands (`HydratePinnedThreads` for local
/// threads, `OpenRemoteThread` for remote threads) bound to `ticket` (`C04`, `C06`, `E04`, `E05`).
/// Permits are armed STRICTLY after Core accepts each command (never while backpressured).
pub(crate) fn dispatch_solicited_interaction_reconcile(
    ui: &UiStore,
    ticket: u64,
    local_thread_ids: Vec<String>,
    remote_targets: Vec<(String, Option<String>, String)>,
) {
    if !local_thread_ids.is_empty() {
        let mut deduped = Vec::with_capacity(local_thread_ids.len());
        let mut seen = std::collections::BTreeSet::new();
        for tid in local_thread_ids {
            if !tid.trim().is_empty() && seen.insert(tid.clone()) {
                deduped.push(tid);
            }
        }
        let is_manual = ui
            .transient
            .borrow()
            .manual_reconcile_tickets
            .contains(&ticket);
        for (chunk_idx, chunk) in deduped
            .chunks(super::recovery::MAX_CORE_HYDRATE_ROOT_BATCH)
            .enumerate()
        {
            let chunk_ticket = if chunk_idx == 0 {
                ticket
            } else {
                let next_t = ui.next_reconcile_ticket();
                if is_manual {
                    ui.record_manual_reconcile_ticket(next_t);
                }
                next_t
            };
            let chunk_vec = chunk.to_vec();
            let cmd = UiCommand::HydratePinnedThreads {
                thread_ids: chunk_vec.clone(),
            };
            match dispatch_core_command(ui, cmd) {
                Ok(SendDisposition::Queued | SendDisposition::Coalesced) => {
                    ui.record_accepted_solicited_hydrate_permit(chunk_ticket, chunk_vec);
                }
                Err(CommandSendError::Backpressure { .. }) => {
                    let mut tr = ui.transient.borrow_mut();
                    tr.queued_solicited_hydrate_tickets.push_back(chunk_ticket);
                    tr.queued_solicited_hydrate_permits.push_back(
                        crate::store::SolicitedHydratePermit {
                            ticket: chunk_ticket,
                            remaining_thread_ids: chunk_vec.into_iter().collect(),
                        },
                    );
                }
                Err(CommandSendError::Disconnected) => {}
            }
        }
    }
    for (host_id, shared_workspace_id, thread_id) in remote_targets {
        // E05: NEVER issue `OpenRemoteThread(H, A)` for a non-active background session — Core
        // cancels and closes the user's currently active remote view `B` before opening `A`!
        if !ui.is_currently_viewing_remote_thread(&host_id, &thread_id) {
            ui.defer_remote_reconcile_ticket(host_id, thread_id, ticket);
            continue;
        }
        let eff_sw = shared_workspace_id.or_else(|| {
            ui.model
                .borrow()
                .active_remote_thread
                .as_ref()
                .filter(|v| {
                    v.host_id == host_id
                        && v.summary.thread_id == thread_id
                        && !v.shared_workspace_id.is_empty()
                })
                .map(|v| v.shared_workspace_id.clone())
        });
        ui.record_pending_effect_remote_open(host_id.clone(), thread_id.clone());
        let cmd = UiCommand::OpenRemoteThread {
            host_id: host_id.clone(),
            thread_id: thread_id.clone(),
            shared_workspace_id: eff_sw,
            tail_limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
            stream_queue_capacity: None,
        };
        match dispatch_core_command(ui, cmd) {
            Ok(SendDisposition::Queued | SendDisposition::Coalesced) => {
                // F13 + E06: Core cancels any superseded open stream, so pass `skip_prior_opens = 0`;
                // E06's `remote_unsettled_write_counts` guard independently prevents premature
                // unlocks if a stale snapshot arrives while writes remain in flight.
                ui.record_accepted_remote_reconcile_open(host_id, thread_id, 0, ticket);
            }
            Err(CommandSendError::Backpressure { .. }) => {
                ui.transient
                    .borrow_mut()
                    .queued_remote_reconcile_opens
                    .entry((host_id, thread_id))
                    .or_default()
                    .push_back(ticket);
            }
            Err(CommandSendError::Disconnected) => {
                // J09: release any manual refresh ticket when dispatch fails due to disconnect.
                ui.remove_manual_reconcile_ticket(ticket);
            }
        }
    }
}

/// Safe read-only state verification trigger exposed to interaction cards (`C06`, `C07`, `E05`, `F13`).
/// Never replays any write command (`ResolveApproval` / `ResolveQuestion` / `ResolveRemoteInteraction`).
pub fn request_manual_interaction_reconcile(ui: &UiStore, key: &SharedInteractionKey) -> bool {
    if *ui.transport_disconnected.borrow()
        || *ui.event_channel_closed.borrow()
        || !has_live_command_transport(ui)
    {
        return false;
    }
    if let Some(ref host_id) = key.host_id
        && !ui.is_remote_host_valid_for_open(host_id)
    {
        return false;
    }
    let ticket = ui.next_reconcile_ticket();
    if let Some(ref host_id) = key.host_id {
        // J09: record `manual_reconcile_tickets` strictly for remote keys (local hydration does
        // not consume `manual_reconcile_tickets`).
        ui.record_manual_reconcile_ticket(ticket);
        // E05 + H11: when manually refreshing a remote card that is not the currently viewed remote
        // thread, explicitly switch `latest_selection` to `(host_id, thread_id)` and invalidate
        // both stale local Transcript pagination and remote pagination cleanly.
        if !ui.is_currently_viewing_remote_thread(host_id, &key.thread_id) {
            let generation = ui.next_request_generation();
            *ui.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
                host_id: Some(host_id.clone()),
                shared_workspace_id: key.shared_workspace_id.clone(),
                thread_id: key.thread_id.clone(),
                target_local_seq: None,
                generation,
            });
            ui.clear_reopening_remote_without_selection();
            invalidate_page_consumer_and_pump(ui, PageConsumer::Transcript);
            cancel_remote_pages_except(ui, None, true, "远端会话视图已切换或关闭，历史分页已取消");
            ui.notify_recovery_target(
                None,
                None,
                Some((
                    host_id.clone(),
                    key.thread_id.clone(),
                    key.shared_workspace_id.clone(),
                )),
            );
        }
        dispatch_solicited_interaction_reconcile(
            ui,
            ticket,
            Vec::new(),
            vec![(
                host_id.clone(),
                key.shared_workspace_id.clone(),
                key.thread_id.clone(),
            )],
        );
    } else {
        dispatch_solicited_interaction_reconcile(
            ui,
            ticket,
            vec![key.thread_id.clone()],
            Vec::new(),
        );
    }
    true
}

/// Advances the per-`(host_id, thread_id)` single-flight remote interaction write queue when the
/// previous accepted or queued write settles (`E06`).
pub(crate) fn pump_next_serialized_remote_interaction(
    ui: &UiStore,
    host_id: &str,
    thread_id: &str,
) {
    if *ui.shutdown_closing.borrow()
        || *ui.transport_disconnected.borrow()
        || *ui.event_channel_closed.borrow()
    {
        return;
    }
    if ui.has_accepted_remote_interaction_in_flight(host_id, thread_id) {
        return;
    }
    let has_bp_for_target = ui.pending_backpressure.borrow().iter().any(|e| {
        matches!(
            &e.command,
            UiCommand::ResolveRemoteInteraction {
                host_id: h,
                thread_id: t,
                ..
            } if h == host_id && t == thread_id
        )
    }) || ui.exhausted_backpressure.borrow().iter().any(|e| {
        matches!(
            &e.command,
            UiCommand::ResolveRemoteInteraction {
                host_id: h,
                thread_id: t,
                ..
            } if h == host_id && t == thread_id
        )
    });
    if has_bp_for_target {
        return;
    }
    let Some((key, attempt_seq, cmd)) =
        ui.take_next_serialized_remote_interaction(host_id, thread_id)
    else {
        return;
    };
    let is_question = is_question_interaction_command(ui, &key, Some(&cmd));
    let mut dirty = DirtyFlags::default();
    match dispatch_core_command_with_attempt(ui, cmd, Some(attempt_seq), None) {
        Ok(SendDisposition::Queued | SendDisposition::Coalesced) => {
            ui.mark_interaction_attempt_accepted(key, attempt_seq);
            dirty.workspace = true;
            dirty.transient = true;
        }
        Err(CommandSendError::Backpressure { .. }) => {
            dirty.workspace = true;
            dirty.transient = true;
        }
        Err(CommandSendError::Disconnected) => {
            let reason = if is_question {
                "后台核心通道已断开，问答未送达，请重连后重试"
            } else {
                "后台核心通道已断开，审批未送达，请重连后重试"
            };
            let _ = ui.fail_interaction_submission_if_attempt(&key, attempt_seq, reason.to_owned());
            let _ = ui.drain_all_serialized_remote_interactions(
                "后台核心通道已断开，排队等待中的交互未送达，请重连后重试",
            );
            dirty.workspace = true;
            dirty.transient = true;
        }
    }
    if !dirty.is_empty() {
        ui.commit_dirty(&dirty);
    }
}

fn is_question_interaction_command(
    ui: &UiStore,
    key: &SharedInteractionKey,
    cmd: Option<&UiCommand>,
) -> bool {
    if ui.interaction_kind(key) == Some(SharedInteractionKind::Question) {
        return true;
    }
    match cmd {
        Some(
            UiCommand::ResolveQuestion { .. }
            | UiCommand::ResolveMultiQuestion { .. }
            | UiCommand::CancelQuestion { .. },
        ) => true,
        Some(UiCommand::ResolveRemoteInteraction { action, .. }) => matches!(
            action,
            RemoteInteractionAction::Question { .. }
                | RemoteInteractionAction::MultiQuestion { .. }
        ),
        _ => false,
    }
}

/// Explicitly fails and drains all in-flight, pending-dispatch, and queued Search/Page slots
/// across both consumer domains when the Core command transport disconnects or a fenced recovery
/// aborts without a confirmed snapshot (`R2-04`, `B02`). Only records `last_error` on coordinators
/// that actually had pending/in-flight/queued work, and delivers one `PageOutcomeNotice::Failed`
/// per drained page request.
pub(crate) fn fail_all_reads_on_disconnect(ui: &UiStore, reason: &str) {
    let (search_had_work, sidebar_had_work, sidebar_gen, palette_had_work, palette_gen) = {
        let mut coord = ui.search_coordinator.borrow_mut();
        let sidebar_work = coord.consumer_has_pending_work(SearchConsumer::Sidebar);
        let palette_work = coord.consumer_has_pending_work(SearchConsumer::Palette);
        let s_gen = coord.sidebar_generation;
        let p_gen = coord.palette_generation;
        let had = coord.clear_all_with_error(reason);
        *ui.active_search.borrow_mut() = None;
        (had, sidebar_work, s_gen, palette_work, p_gen)
    };
    if sidebar_had_work || palette_had_work {
        let mut tr = ui.transient.borrow_mut();
        if sidebar_had_work {
            tr.sidebar_search_error = Some((sidebar_gen, reason.to_owned()));
        }
        if palette_had_work {
            tr.palette_search_error = Some((palette_gen, reason.to_owned()));
        }
    }
    let (page_had_work, drained_pages) = {
        let mut coord = ui.page_coordinator.borrow_mut();
        let res = coord.drain_all_with_error(reason);
        *ui.active_page_request.borrow_mut() = None;
        res
    };
    ui.pending_backpressure.borrow_mut().retain(|entry| {
        entry.read_track.is_none()
            && !matches!(entry.command, UiCommand::LoadRemoteTranscriptPage { .. })
    });
    if search_had_work || page_had_work {
        let mut dirty = DirtyFlags::default();
        dirty.sidebar = sidebar_had_work || search_had_work;
        dirty.overlay = palette_had_work || search_had_work;
        dirty.workspace = page_had_work;
        dirty.transient = true;
        ui.commit_dirty(&dirty);
    }
    if !drained_pages.is_empty() {
        notify_failed_pages(ui, drained_pages, reason);
    }
}

/// Explicitly fails and drains all in-flight, pending-dispatch, and queued Search/Page slots
/// on a non-disconnect recovery abort (timeout / error / retry exhaustion) when no confirmed
/// post-`Lagged` `InitialStateLoaded` arrived on the still-live channel (`R2-04`, `B02`). Clears
/// stale fence notices while preserving `unconfirmed_live_channel_lag = true` so late pre-`Lagged`
/// replies still sitting in Core's queue cannot hijack freshly issued reads!
pub(crate) fn fail_reads_on_unconfirmed_recovery_abort(ui: &UiStore, reason: &str) {
    let (search_had_work, sidebar_had_work, sidebar_gen, palette_had_work, palette_gen) = {
        let mut coord = ui.search_coordinator.borrow_mut();
        let sidebar_work = coord.consumer_has_pending_work(SearchConsumer::Sidebar);
        let palette_work = coord.consumer_has_pending_work(SearchConsumer::Palette);
        let s_gen = coord.sidebar_generation;
        let p_gen = coord.palette_generation;
        let had = coord.clear_work_on_unconfirmed_abort(reason);
        *ui.active_search.borrow_mut() = None;
        (had, sidebar_work, s_gen, palette_work, p_gen)
    };
    if sidebar_had_work || palette_had_work {
        let mut tr = ui.transient.borrow_mut();
        if sidebar_had_work {
            tr.sidebar_search_error = Some((sidebar_gen, reason.to_owned()));
        }
        if palette_had_work {
            tr.palette_search_error = Some((palette_gen, reason.to_owned()));
        }
    }
    let (page_had_work, drained_pages) = {
        let mut coord = ui.page_coordinator.borrow_mut();
        let res = coord.drain_work_on_unconfirmed_abort(reason);
        *ui.active_page_request.borrow_mut() = None;
        res
    };
    ui.pending_backpressure.borrow_mut().retain(|entry| {
        entry.read_track.is_none()
            && !matches!(entry.command, UiCommand::LoadRemoteTranscriptPage { .. })
    });
    if search_had_work || page_had_work {
        let mut dirty = DirtyFlags::default();
        dirty.sidebar = sidebar_had_work || search_had_work;
        dirty.overlay = palette_had_work || search_had_work;
        dirty.workspace = page_had_work;
        dirty.transient = true;
        ui.commit_dirty(&dirty);
    }
    if !drained_pages.is_empty() {
        notify_failed_pages(ui, drained_pages, reason);
    }
}

fn is_read_track_fenced(ui: &UiStore, meta: &ReadTrackMeta) -> bool {
    match meta {
        ReadTrackMeta::Search { .. } => ui.search_coordinator.borrow().is_read_isolated(),
        ReadTrackMeta::Page {
            consumer,
            direction,
            generation,
        } => {
            let coord = ui.page_coordinator.borrow();
            if coord.is_read_isolated() {
                return true;
            }
            if *consumer == PageConsumer::Transcript {
                let slot = match direction {
                    PageDirection::Older => coord.older_pending_dispatch.as_ref(),
                    PageDirection::Newer => coord.newer_pending_dispatch.as_ref(),
                };
                if slot.is_some_and(|r| {
                    r.consumer == PageConsumer::Transcript
                        && r.generation == *generation
                        && coord.is_transcript_deferred(&r.thread_id)
                }) {
                    return true;
                }
            }
            false
        }
    }
}

/// Parameterized tracked read dispatch preserving [`ReadTrackMeta`] (testable, `R2-04`).
pub(crate) fn dispatch_tracked_read_command_with<F>(
    ui: &UiStore,
    cmd: UiCommand,
    read_track: ReadTrackMeta,
    try_send: F,
) -> Result<SendDisposition, CommandSendError>
where
    F: FnMut(UiCommand) -> Result<SendDisposition, CommandSendError>,
{
    if is_read_track_fenced(ui, &read_track) {
        return Err(CommandSendError::Disconnected);
    }
    dispatch_core_command_with_tracking(ui, cmd, None, Some(read_track), None, try_send)
}

/// Parameterized recovery command dispatch preserving [`RecoveryCommandMeta`] (testable, `R2-05`).
pub(crate) fn dispatch_recovery_command_with<F>(
    ui: &UiStore,
    rcmd: RecoveryCommand,
    try_send: F,
) -> Result<SendDisposition, CommandSendError>
where
    F: FnMut(UiCommand) -> Result<SendDisposition, CommandSendError>,
{
    let meta = rcmd.meta();
    dispatch_core_command_with_tracking(ui, rcmd.command, Some(meta), None, None, try_send)
}

/// Parameterized core command dispatch preserving causal order under backpressure (testable).
pub(crate) fn dispatch_core_command_with<F>(
    ui: &UiStore,
    cmd: UiCommand,
    try_send: F,
) -> Result<SendDisposition, CommandSendError>
where
    F: FnMut(UiCommand) -> Result<SendDisposition, CommandSendError>,
{
    dispatch_core_command_with_tracking(ui, cmd, None, None, None, try_send)
}

fn is_recovery_meta_valid(ui: &UiStore, meta: &RecoveryCommandMeta) -> bool {
    if let RecoveryTarget::RemoteThread { host_id, .. } = &meta.target
        && !ui.is_remote_host_valid_for_open(host_id)
    {
        return false;
    }
    ui.recovery_validator_hook
        .borrow()
        .clone()
        .is_none_or(|validate| validate(meta))
}

fn is_read_track_valid(ui: &UiStore, meta: &ReadTrackMeta) -> bool {
    match meta {
        ReadTrackMeta::Search {
            consumer,
            generation,
        } => ui.search_coordinator.borrow().current_generation(*consumer) == *generation,
        ReadTrackMeta::Page {
            consumer,
            direction,
            generation,
        } => ui
            .page_coordinator
            .borrow()
            .is_generation_valid(*consumer, *direction, *generation),
    }
}

fn on_read_track_accepted(ui: &UiStore, meta: &ReadTrackMeta) {
    match meta {
        ReadTrackMeta::Search {
            consumer,
            generation,
        } => {
            let mut coord = ui.search_coordinator.borrow_mut();
            let matches_pending = coord
                .pending_dispatch
                .as_ref()
                .is_some_and(|r| r.consumer == *consumer && r.generation == *generation);
            if matches_pending && let Some(req) = coord.pending_dispatch.take() {
                coord.in_flight = Some(req.clone());
                coord.fence_notice_active = false;
                coord.last_error = None;
                let mut tr = ui.transient.borrow_mut();
                match consumer {
                    SearchConsumer::Sidebar => tr.sidebar_search_error = None,
                    SearchConsumer::Palette => tr.palette_search_error = None,
                }
                *ui.active_search.borrow_mut() = Some(req);
            }
        }
        ReadTrackMeta::Page {
            consumer,
            direction,
            generation,
        } => {
            let mut coord = ui.page_coordinator.borrow_mut();
            let coord = &mut *coord;
            let (pending_slot, inflight_slot) = match direction {
                PageDirection::Older => (
                    &mut coord.older_pending_dispatch,
                    &mut coord.older_in_flight,
                ),
                PageDirection::Newer => (
                    &mut coord.newer_pending_dispatch,
                    &mut coord.newer_in_flight,
                ),
            };
            let matches_pending = pending_slot
                .as_ref()
                .is_some_and(|r| r.consumer == *consumer && r.generation == *generation);
            if matches_pending && let Some(req) = pending_slot.take() {
                *inflight_slot = Some(req.clone());
                coord.fence_notice_active = false;
                coord.last_error = None;
                *ui.active_page_request.borrow_mut() = Some(req);
            }
        }
    }
}

fn on_read_track_released(
    ui: &UiStore,
    meta: &ReadTrackMeta,
    reason: Option<&str>,
    allow_promote_queued: bool,
) -> Option<(UiCommand, ReadTrackMeta)> {
    match meta {
        ReadTrackMeta::Search {
            consumer,
            generation,
        } => {
            let mut coord = ui.search_coordinator.borrow_mut();
            if coord
                .pending_dispatch
                .as_ref()
                .is_some_and(|r| r.consumer == *consumer && r.generation == *generation)
            {
                coord.pending_dispatch = None;
            } else if coord
                .in_flight
                .as_ref()
                .is_some_and(|r| r.consumer == *consumer && r.generation == *generation)
            {
                coord.in_flight = None;
            }
            if let Some(msg) = reason {
                coord.fence_notice_active = false;
                coord.last_error = Some(msg.to_owned());
                let mut tr = ui.transient.borrow_mut();
                match consumer {
                    SearchConsumer::Sidebar => {
                        tr.sidebar_search_error = Some((*generation, msg.to_owned()));
                    }
                    SearchConsumer::Palette => {
                        tr.palette_search_error = Some((*generation, msg.to_owned()));
                    }
                }
            }
            if allow_promote_queued
                && !coord.is_read_isolated()
                && !coord.is_busy()
                && let Some(next) = coord.take_next_queued()
            {
                let next_meta = ReadTrackMeta::Search {
                    consumer: next.consumer,
                    generation: next.generation,
                };
                let cmd = UiCommand::SearchThreads {
                    query: next.query.clone(),
                    inbox_only: next.inbox_only,
                    page: next.page,
                    page_size: next.page_size,
                };
                coord.pending_dispatch = Some(next.clone());
                *ui.active_search.borrow_mut() = Some(next);
                return Some((cmd, next_meta));
            }
            if !coord.is_busy() {
                *ui.active_search.borrow_mut() = None;
            }
            None
        }
        ReadTrackMeta::Page {
            consumer,
            direction,
            generation,
        } => {
            let (released_req, promoted) = {
                let mut coord = ui.page_coordinator.borrow_mut();
                let released_req =
                    match direction {
                        PageDirection::Older => {
                            if coord.older_pending_dispatch.as_ref().is_some_and(|r| {
                                r.consumer == *consumer && r.generation == *generation
                            }) {
                                coord.older_pending_dispatch.take()
                            } else if coord.older_in_flight.as_ref().is_some_and(|r| {
                                r.consumer == *consumer && r.generation == *generation
                            }) {
                                coord.older_in_flight.take()
                            } else {
                                None
                            }
                        }
                        PageDirection::Newer => {
                            if coord.newer_pending_dispatch.as_ref().is_some_and(|r| {
                                r.consumer == *consumer && r.generation == *generation
                            }) {
                                coord.newer_pending_dispatch.take()
                            } else if coord.newer_in_flight.as_ref().is_some_and(|r| {
                                r.consumer == *consumer && r.generation == *generation
                            }) {
                                coord.newer_in_flight.take()
                            } else {
                                None
                            }
                        }
                    };
                if let Some(ref req) = released_req {
                    coord.remove_request_tracking(req.consumer, req.direction, req.generation);
                }
                if let Some(msg) = reason {
                    coord.fence_notice_active = false;
                    coord.last_error = Some(msg.to_owned());
                }
                let dir_busy = match direction {
                    PageDirection::Older => {
                        coord.older_in_flight.is_some() || coord.older_pending_dispatch.is_some()
                    }
                    PageDirection::Newer => {
                        coord.newer_in_flight.is_some() || coord.newer_pending_dispatch.is_some()
                    }
                };
                let promoted = if allow_promote_queued
                    && !coord.is_read_isolated()
                    && !dir_busy
                    && let Some(next) = coord.take_next_queued(*direction)
                {
                    let next_meta = ReadTrackMeta::Page {
                        consumer: next.consumer,
                        direction: next.direction,
                        generation: next.generation,
                    };
                    let cmd = build_page_command(&next);
                    match direction {
                        PageDirection::Older => coord.older_pending_dispatch = Some(next.clone()),
                        PageDirection::Newer => coord.newer_pending_dispatch = Some(next.clone()),
                    }
                    *ui.active_page_request.borrow_mut() = Some(next);
                    Some((cmd, next_meta))
                } else {
                    *ui.active_page_request.borrow_mut() = coord
                        .older_in_flight
                        .clone()
                        .or_else(|| coord.older_pending_dispatch.clone())
                        .or_else(|| coord.newer_in_flight.clone())
                        .or_else(|| coord.newer_pending_dispatch.clone());
                    None
                };
                (released_req, promoted)
            };
            if let Some(req) = released_req {
                let notice = failed_page_outcome(
                    &req,
                    None,
                    reason.unwrap_or("分页请求已被新请求或取消动作取代"),
                );
                ui.page_outcomes.notify(ui, &notice);
            }
            promoted
        }
    }
}

fn invalidate_search_consumer_and_pump(ui: &UiStore, consumer: SearchConsumer) {
    let (cancelled_gen, promoted) = {
        let mut coord = ui.search_coordinator.borrow_mut();
        coord.invalidate_consumer(consumer);
        let cancelled = if coord
            .pending_dispatch
            .as_ref()
            .is_some_and(|r| r.consumer == consumer)
        {
            coord.pending_dispatch.take().map(|r| r.generation)
        } else {
            None
        };
        let promoted = if !coord.is_read_isolated() && !coord.is_busy() {
            coord.take_next_queued().map(|next| {
                let meta = ReadTrackMeta::Search {
                    consumer: next.consumer,
                    generation: next.generation,
                };
                let cmd = UiCommand::SearchThreads {
                    query: next.query.clone(),
                    inbox_only: next.inbox_only,
                    page: next.page,
                    page_size: next.page_size,
                };
                coord.pending_dispatch = Some(next.clone());
                *ui.active_search.borrow_mut() = Some(next);
                (cmd, meta)
            })
        } else {
            None
        };
        if !coord.is_busy() {
            *ui.active_search.borrow_mut() = None;
        }
        (cancelled, promoted)
    };
    if let Some(gen_id) = cancelled_gen {
        ui.pending_backpressure.borrow_mut().retain(|entry| {
            !matches!(
                entry.read_track,
                Some(ReadTrackMeta::Search {
                    consumer: c,
                    generation: g,
                }) if c == consumer && g == gen_id
            )
        });
    }
    if let Some((cmd, meta)) = promoted {
        let _ = dispatch_tracked_read_command(ui, cmd, meta);
    }
}

fn invalidate_page_consumer_and_pump(ui: &UiStore, consumer: PageConsumer) {
    let (cancelled, cancelled_pages, promoted) = {
        let mut coord = ui.page_coordinator.borrow_mut();
        let mut cancelled_pages: Vec<(ActivePageRequest, Option<String>)> = coord
            .drain_and_invalidate_consumer(consumer)
            .into_iter()
            .map(|r| (r, None))
            .collect();
        let mut cancelled = Vec::new();
        if coord
            .older_pending_dispatch
            .as_ref()
            .is_some_and(|r| r.consumer == consumer)
            && let Some(req) = coord.older_pending_dispatch.take()
        {
            coord.remove_request_tracking(req.consumer, req.direction, req.generation);
            cancelled.push((PageDirection::Older, req.generation));
            cancelled_pages.push((req, None));
        }
        if coord
            .newer_pending_dispatch
            .as_ref()
            .is_some_and(|r| r.consumer == consumer)
            && let Some(req) = coord.newer_pending_dispatch.take()
        {
            coord.remove_request_tracking(req.consumer, req.direction, req.generation);
            cancelled.push((PageDirection::Newer, req.generation));
            cancelled_pages.push((req, None));
        }
        let mut promoted = Vec::new();
        if !coord.is_read_isolated()
            && coord.older_in_flight.is_none()
            && coord.older_pending_dispatch.is_none()
            && let Some(next) = coord.take_next_queued(PageDirection::Older)
        {
            let meta = ReadTrackMeta::Page {
                consumer: next.consumer,
                direction: next.direction,
                generation: next.generation,
            };
            let cmd = build_page_command(&next);
            coord.older_pending_dispatch = Some(next);
            promoted.push((cmd, meta));
        }
        if !coord.is_read_isolated()
            && coord.newer_in_flight.is_none()
            && coord.newer_pending_dispatch.is_none()
            && let Some(next) = coord.take_next_queued(PageDirection::Newer)
        {
            let meta = ReadTrackMeta::Page {
                consumer: next.consumer,
                direction: next.direction,
                generation: next.generation,
            };
            let cmd = build_page_command(&next);
            coord.newer_pending_dispatch = Some(next);
            promoted.push((cmd, meta));
        }
        *ui.active_page_request.borrow_mut() = coord
            .older_in_flight
            .clone()
            .or_else(|| coord.older_pending_dispatch.clone())
            .or_else(|| coord.newer_in_flight.clone())
            .or_else(|| coord.newer_pending_dispatch.clone());
        (cancelled, cancelled_pages, promoted)
    };
    if !cancelled.is_empty() {
        ui.pending_backpressure.borrow_mut().retain(|entry| {
            !matches!(
                entry.read_track,
                Some(ReadTrackMeta::Page {
                    consumer: c,
                    direction: d,
                    generation: g,
                }) if c == consumer && cancelled.iter().any(|(cd, cg)| *cd == d && *cg == g)
            )
        });
    }
    if !cancelled_pages.is_empty() {
        notify_failed_pages(ui, cancelled_pages, "分页请求已取消");
    }
    for (cmd, meta) in promoted {
        let _ = dispatch_tracked_read_command(ui, cmd, meta);
    }
}

fn on_pending_create_accepted(ui: &UiStore, command_id: u64) {
    if let Some(ref mut pending) = *ui.pending_thread_create.borrow_mut()
        && pending.command_id() == command_id
    {
        pending.mark_accepted(Instant::now());
    }
}

fn clear_pending_create_if_matches(ui: &UiStore, command_id: u64) {
    let removed = {
        let mut slot = ui.pending_thread_create.borrow_mut();
        if slot.as_ref().is_some_and(|p| p.command_id() == command_id) {
            slot.take()
        } else {
            None
        }
    };
    // R2-03: atomically roll back `latest_selection` to `prev_latest_selection` whenever an
    // unaccepted/disconnected creation is cancelled and selection still points at its `NewThread`.
    if let Some(pending) = removed {
        let rolled_back = {
            let mut sel = ui.latest_selection.borrow_mut();
            if sel
                .as_ref()
                .is_some_and(|s| s.is_new_thread_with_gen(pending.selection_gen))
            {
                *sel = pending.prev_latest_selection;
                true
            } else {
                false
            }
        };
        if rolled_back {
            ui.clear_reopening_remote_without_selection();
            let _ = prune_invalid_navigation_backpressure(ui);
        }
    }
}

/// Coalesces a newer `SaveDraft` for the same `draft_key` into an existing pending `SaveDraft`
/// ONLY when no non-`SaveDraft` mutating command (or manual-blocked head barrier) sits between
/// them (`R2-02`: never overtakes causal writes).
fn try_coalesce_tail_save_draft(
    pending: &mut [BackpressuredCommand],
    payload: &workbench_core::model::DraftPayload,
) -> bool {
    for entry in pending.iter_mut().rev() {
        if entry.idempotent {
            continue;
        }
        if entry.waiting_manual {
            return false;
        }
        match &mut entry.command {
            UiCommand::SaveDraft { payload: existing } => {
                if existing.draft_key == payload.draft_key {
                    if payload.version >= existing.version {
                        *existing = payload.clone();
                    }
                    return true;
                }
            }
            // Non-SaveDraft mutating command acts as an immovable causal barrier.
            _ => return false,
        }
    }
    false
}

fn shared_interaction_key_for_command(cmd: &UiCommand) -> Option<SharedInteractionKey> {
    match cmd {
        UiCommand::ResolveApproval {
            thread_id,
            interaction_id,
            ..
        }
        | UiCommand::ResolveApprovalForSession {
            thread_id,
            interaction_id,
            ..
        }
        | UiCommand::ResolveQuestion {
            thread_id,
            interaction_id,
            ..
        }
        | UiCommand::ResolveMultiQuestion {
            thread_id,
            interaction_id,
            ..
        }
        | UiCommand::CancelQuestion {
            thread_id,
            interaction_id,
        } => Some(SharedInteractionKey {
            host_id: None,
            shared_workspace_id: None,
            thread_id: thread_id.clone(),
            interaction_id: interaction_id.clone(),
        }),
        UiCommand::ResolveRemoteInteraction {
            host_id,
            shared_workspace_id,
            thread_id,
            interaction_id,
            ..
        } => Some(SharedInteractionKey {
            host_id: Some(host_id.clone()),
            shared_workspace_id: shared_workspace_id.clone(),
            thread_id: thread_id.clone(),
            interaction_id: interaction_id.clone(),
        }),
        _ => None,
    }
}

fn release_terminal_command_locks(
    ui: &UiStore,
    cmd: &UiCommand,
    exhausted_import_ordinal: Option<usize>,
    reason: &str,
) {
    let mut dirty = DirtyFlags::default();
    if let Some(key) = shared_interaction_key_for_command(cmd) {
        let unlocked = if let Some(attempt_seq) = ui.take_queued_approval_attempt(&key) {
            ui.fail_interaction_submission_if_attempt(&key, attempt_seq, reason.to_owned())
        } else {
            ui.fail_interaction_submission(&key, reason.to_owned())
        };
        if unlocked {
            dirty.workspace = true;
            dirty.transient = true;
        }
    }
    if matches!(cmd, UiCommand::ImportLocalSessions { .. }) {
        let batch_seq = exhausted_import_ordinal
            .and_then(|ord| ui.remove_exhausted_import_batch_at(ord))
            .unwrap_or_else(|| ui.transient.borrow().import_dispatch_seq);
        let active_receipt_matches = ui
            .transient
            .borrow()
            .last_import_dispatch_receipt
            .as_ref()
            .is_none_or(|r| r.seq == batch_seq);
        ui.clear_import_dispatch_receipt_if_seq(batch_seq);
        if active_receipt_matches {
            ui.record_import_terminal_failure(batch_seq, reason.to_owned());
            dirty.overlay = true;
        }
        dirty.transient = true;
    }
    if !dirty.is_empty() {
        ui.commit_dirty(&dirty);
    }
}

/// Atomically removes ONLY queued unaccepted approval & import commands (leaving Core-accepted
/// in-flight writes intact for `OutcomeUncertain` handling) when the event channel closes (`B05`).
pub(crate) fn fail_only_queued_import_and_approvals_on_channel_closed(ui: &UiStore, reason: &str) {
    let mut dirty = DirtyFlags::default();
    let mut removed_approval_keys: Vec<SharedInteractionKey> = Vec::new();
    {
        let mut pending = ui.pending_backpressure.borrow_mut();
        let mut kept = Vec::with_capacity(pending.len());
        for entry in pending.drain(..) {
            if let Some(key) = shared_interaction_key_for_command(&entry.command) {
                removed_approval_keys.push(key);
            } else if matches!(entry.command, UiCommand::ImportLocalSessions { .. }) {
                // dropped below via `drain_all_queued_import_batches`
            } else {
                kept.push(entry);
            }
        }
        *pending = kept;
    }
    let removed_exhausted = {
        let mut exhausted = ui.exhausted_backpressure.borrow_mut();
        let before = exhausted.len();
        let mut kept = Vec::with_capacity(before);
        for entry in exhausted.drain(..) {
            if let Some(key) = shared_interaction_key_for_command(&entry.command) {
                removed_approval_keys.push(key);
            } else if matches!(entry.command, UiCommand::ImportLocalSessions { .. }) {
                // dropped below
            } else {
                kept.push(entry);
            }
        }
        let changed = kept.len() != before;
        *exhausted = kept;
        changed
    };
    if removed_exhausted {
        dirty.exhausted_commands = true;
    }
    for key in removed_approval_keys {
        let unlocked = if let Some(attempt_seq) = ui.take_queued_approval_attempt(&key) {
            ui.fail_interaction_submission_if_attempt(&key, attempt_seq, reason.to_owned())
        } else {
            ui.fail_interaction_submission(&key, reason.to_owned())
        };
        if unlocked {
            dirty.workspace = true;
            dirty.transient = true;
        }
    }
    if ui.drain_all_serialized_remote_interactions(reason) > 0 {
        dirty.workspace = true;
        dirty.transient = true;
    }
    let removed_import_seqs = ui.drain_all_queued_import_batches();
    if let Some(&batch_seq) = removed_import_seqs.last() {
        ui.clear_import_dispatch_receipt_if_seq(batch_seq);
        ui.record_import_terminal_failure(batch_seq, reason.to_owned());
        dirty.overlay = true;
        dirty.transient = true;
    }
    if !dirty.is_empty() {
        ui.commit_dirty(&dirty);
    }
}

/// Atomically withdraws an unaccepted `ImportLocalSessions` batch from `pending_backpressure`
/// without disturbing earlier waiting-manual writes (`exhausted_backpressure`) or other queued
/// commands' FIFO order (`B04`).
pub fn withdraw_queued_import_batch(ui: &UiStore, batch_seq: u64) -> bool {
    if !ui.is_import_batch_queued_unaccepted(batch_seq) {
        return false;
    }
    let batch_ordinal = {
        let mut tr = ui.transient.borrow_mut();
        let Some(pos) = tr
            .pending_import_batches
            .iter()
            .position(|&seq| seq == batch_seq)
        else {
            return false;
        };
        tr.pending_import_batches.remove(pos);
        pos
    };
    let removed_cmd = {
        let mut pending = ui.pending_backpressure.borrow_mut();
        let mut seen = 0usize;
        let mut target_idx = None;
        for (idx, entry) in pending.iter().enumerate() {
            if matches!(entry.command, UiCommand::ImportLocalSessions { .. }) {
                if seen == batch_ordinal {
                    target_idx = Some(idx);
                    break;
                }
                seen += 1;
            }
        }
        if let Some(idx) = target_idx {
            pending.remove(idx);
            true
        } else {
            false
        }
    };
    if !removed_cmd {
        return false;
    }
    ui.clear_import_dispatch_receipt_if_seq(batch_seq);
    ui.record_import_terminal_failure(batch_seq, "已撤回排队等待中的导入请求".to_owned());
    let mut dirty = DirtyFlags::default();
    dirty.overlay = true;
    dirty.transient = true;
    ui.commit_dirty(&dirty);
    true
}

/// Atomically withdraws an unaccepted queued approval or question command from
/// `pending_backpressure` or `serialized_remote_interactions` without disturbing earlier
/// waiting-manual writes or other queued commands' FIFO order (`B04`, `E06`, `F12`).
pub fn withdraw_queued_approval(ui: &UiStore, key: &SharedInteractionKey) -> bool {
    if !ui.is_approval_queued_unaccepted(key) {
        return false;
    }
    let is_question = is_question_interaction_command(ui, key, None);
    let mut removed_from_bp = false;
    let removed_cmd = {
        let mut pending = ui.pending_backpressure.borrow_mut();
        if let Some(pos) = pending.iter().position(|entry| {
            shared_interaction_key_for_command(&entry.command).as_ref() == Some(key)
        }) {
            pending.remove(pos);
            removed_from_bp = true;
            true
        } else {
            false
        }
    } || ui.remove_serialized_remote_interaction(key);
    if !removed_cmd {
        return false;
    }
    let reason = if is_question {
        "已撤回排队等待中的问答提交，可重新选择".to_owned()
    } else {
        "已撤回排队等待中的审批决定，可重新选择".to_owned()
    };
    let _ = if let Some(token) = ui.take_queued_approval_attempt(key) {
        ui.fail_interaction_submission_if_attempt(key, token, reason)
    } else {
        ui.fail_interaction_submission(key, reason)
    };
    let mut dirty = DirtyFlags::default();
    dirty.workspace = true;
    dirty.transient = true;
    ui.commit_dirty(&dirty);
    if removed_from_bp && let Some(ref host_id) = key.host_id {
        pump_next_serialized_remote_interaction(ui, host_id, &key.thread_id);
    }
    true
}

fn fail_queued_import_and_approvals_on_disconnect(ui: &UiStore, reason: &str) {
    let mut dirty = DirtyFlags::default();

    // P1-1 / P1-2: atomically REMOVE undelivered queued approval & import commands from BOTH
    // `pending_backpressure` and `exhausted_backpressure` BEFORE unlocking their locks/modal,
    // guaranteeing old commands can NEVER replay after retry or produce duplicate/opposite actions.
    let mut removed_approval_keys: Vec<SharedInteractionKey> = Vec::new();
    let mut removed_import_count = 0usize;
    {
        let mut pending = ui.pending_backpressure.borrow_mut();
        let mut kept = Vec::with_capacity(pending.len());
        for entry in pending.drain(..) {
            if let Some(key) = shared_interaction_key_for_command(&entry.command) {
                removed_approval_keys.push(key);
            } else if matches!(entry.command, UiCommand::ImportLocalSessions { .. }) {
                removed_import_count += 1;
            } else {
                kept.push(entry);
            }
        }
        *pending = kept;
    }
    let removed_exhausted = {
        let mut exhausted = ui.exhausted_backpressure.borrow_mut();
        let before = exhausted.len();
        let mut kept = Vec::with_capacity(before);
        for entry in exhausted.drain(..) {
            if let Some(key) = shared_interaction_key_for_command(&entry.command) {
                removed_approval_keys.push(key);
            } else if matches!(entry.command, UiCommand::ImportLocalSessions { .. }) {
                removed_import_count += 1;
            } else {
                kept.push(entry);
            }
        }
        let changed = kept.len() != before;
        *exhausted = kept;
        changed
    };
    if removed_exhausted {
        dirty.exhausted_commands = true;
    }

    for key in removed_approval_keys {
        let unlocked = if let Some(attempt_seq) = ui.take_queued_approval_attempt(&key) {
            ui.fail_interaction_submission_if_attempt(&key, attempt_seq, reason.to_owned())
        } else {
            ui.fail_interaction_submission(&key, reason.to_owned())
        };
        if unlocked {
            dirty.workspace = true;
            dirty.transient = true;
        }
    }

    if ui.drain_all_serialized_remote_interactions(reason) > 0 {
        dirty.workspace = true;
        dirty.transient = true;
    }

    let removed_import_seqs = ui.drain_all_queued_import_batches();
    let in_flight_accepted_import_seq = ui
        .transient
        .borrow()
        .last_import_dispatch_receipt
        .as_ref()
        .and_then(|r| {
            matches!(
                r.outcome,
                ImportDispatchOutcome::Accepted | ImportDispatchOutcome::QueuedBackpressure
            )
            .then_some(r.seq)
        });
    let fail_import_seq = removed_import_seqs.last().copied().or_else(|| {
        if removed_import_count > 0 {
            in_flight_accepted_import_seq
                .or_else(|| Some(ui.transient.borrow().import_dispatch_seq))
        } else {
            in_flight_accepted_import_seq
        }
    });
    if let Some(batch_seq) = fail_import_seq {
        ui.clear_import_dispatch_receipt();
        ui.record_import_terminal_failure(batch_seq, reason.to_owned());
        dirty.overlay = true;
        dirty.transient = true;
    }

    if !dirty.is_empty() {
        ui.commit_dirty(&dirty);
    }
}

fn dispatch_core_command_with_attempt(
    ui: &UiStore,
    cmd: UiCommand,
    approval_attempt_seq: Option<u64>,
    import_batch_seq: Option<u64>,
) -> Result<SendDisposition, CommandSendError> {
    if !has_live_command_transport(ui) {
        fail_all_reads_on_disconnect(ui, "后台核心命令通道不可用");
        return Err(CommandSendError::Disconnected);
    }
    let approval_key = approval_attempt_seq
        .and_then(|seq| shared_interaction_key_for_command(&cmd).map(|k| (k, seq)));
    let res = dispatch_core_command_with(ui, cmd, |c| try_send_to_transport(ui, c));
    if matches!(res, Err(CommandSendError::Backpressure { .. })) {
        if let Some((key, attempt_seq)) = approval_key {
            ui.record_queued_approval_attempt(key, attempt_seq);
        }
        if let Some(batch_seq) = import_batch_seq {
            ui.push_pending_import_batch(batch_seq);
        }
    }
    res
}

fn dispatch_core_command_with_tracking<F>(
    ui: &UiStore,
    cmd: UiCommand,
    recovery: Option<RecoveryCommandMeta>,
    read_track: Option<ReadTrackMeta>,
    pending_create_id: Option<u64>,
    mut try_send: F,
) -> Result<SendDisposition, CommandSendError>
where
    F: FnMut(UiCommand) -> Result<SendDisposition, CommandSendError>,
{
    if *ui.shutdown_closing.borrow()
        && !matches!(cmd, UiCommand::SaveDraft { .. } | UiCommand::Shutdown)
    {
        if let UiCommand::OpenRemoteThread {
            host_id, thread_id, ..
        } = &cmd
        {
            ui.release_pending_effect_remote_open(host_id, thread_id);
        }
        if let Some(cid) = pending_create_id {
            clear_pending_create_if_matches(ui, cid);
        }
        if let Some(ref rmeta) = read_track {
            let _ = on_read_track_released(ui, rmeta, Some("应用正在退出，已取消读请求"), false);
        }
        return Err(CommandSendError::Disconnected);
    }

    // R2-05: reject stale recovery command BEFORE touching the Core channel (sent count == 0).
    if let Some(ref meta) = recovery
        && !is_recovery_meta_valid(ui, meta)
    {
        if let UiCommand::OpenRemoteThread {
            host_id, thread_id, ..
        } = &cmd
        {
            ui.release_pending_effect_remote_open(host_id, thread_id);
        }
        return Err(CommandSendError::Disconnected);
    }

    // R2-06: block opening a remote thread on a removed/revoked host BEFORE first-send so
    // Idle or recovery paths NEVER send, backpressure-queue, or track invalid remote opens once
    // paired peers are authoritative (startup unknown state stays compatible).
    if let UiCommand::OpenRemoteThread {
        host_id, thread_id, ..
    } = &cmd
        && !ui.is_remote_host_valid_for_open(host_id)
    {
        ui.release_pending_effect_remote_open(host_id, thread_id);
        return Err(CommandSendError::Disconnected);
    }

    // R2-04: reject already-superseded or fenced read command BEFORE touching the Core channel.
    if let Some(ref rmeta) = read_track {
        if is_read_track_fenced(ui, rmeta) {
            return Err(CommandSendError::Disconnected);
        }
        if !is_read_track_valid(ui, rmeta) {
            let _ = on_read_track_released(ui, rmeta, None, false);
            return Err(CommandSendError::Disconnected);
        }
    }

    // G01 + R-213m P1-1: before sending any `LoadRemoteTranscriptPage` (including disambiguation
    // confirm reads or queued successors), verify its pending slot still exists in
    // `remote_pending_dispatch_pages`. If already settled or drained, silently skip as a no-op
    // (`0` sends, NEVER returning `Disconnected` or triggering global transport-disconnect cleanup!).
    if let UiCommand::LoadRemoteTranscriptPage {
        host_id,
        thread_id,
        before_seq,
        after_seq,
        ..
    } = &cmd
    {
        let (dir, cursor) = remote_page_direction_and_cursor(*before_seq, *after_seq);
        if !ui
            .page_coordinator
            .borrow()
            .has_remote_pending_slot(host_id, thread_id, dir, cursor)
        {
            return Ok(SendDisposition::Coalesced);
        }
    }

    let idempotent = is_idempotent_command(&cmd);
    let has_manual_head = !ui.exhausted_backpressure.borrow().is_empty();
    let has_pending_mutating = !idempotent
        && (has_manual_head
            || ui
                .pending_backpressure
                .borrow()
                .iter()
                .any(|entry| !entry.idempotent));

    // F3 / R2-02: never allow a newer mutating command B or C to jump ahead of a pending or
    // exhausted-waiting-manual mutating command A.
    if has_pending_mutating {
        let kind = cmd.kind_name();
        {
            let mut pending = ui.pending_backpressure.borrow_mut();
            let coalesced = match &cmd {
                UiCommand::SaveDraft { payload } => {
                    try_coalesce_tail_save_draft(&mut pending, payload)
                }
                _ => false,
            };
            if !coalesced {
                pending.push(BackpressuredCommand {
                    command: cmd.clone(),
                    idempotent: false,
                    attempts: 0,
                    waiting_manual: false,
                    recovery,
                    read_track,
                    pending_create_id,
                });
            }
        }
        if has_manual_head {
            show_backpressure_toast(
                ui,
                format!("cmd-backpressure-blocked:{kind}"),
                ToastTone::Warning,
                format!("前序写命令等待人工处理，已按顺序阻断并暂存 {kind}"),
            );
        } else {
            show_backpressure_toast(
                ui,
                format!("cmd-backpressure:{kind}"),
                ToastTone::Warning,
                format!("核心命令队列繁忙，已按顺序暂存 {kind} 等待重试"),
            );
            if let Some(hook) = ui.backpressure_retry_hook.borrow().clone() {
                hook();
            }
        }
        return Err(CommandSendError::Backpressure {
            command: Box::new(cmd),
            capacity: 0,
        });
    }

    let open_remote_key = match &cmd {
        UiCommand::OpenRemoteThread {
            host_id, thread_id, ..
        } => Some((host_id.clone(), thread_id.clone())),
        _ => None,
    };
    let remote_page_key = match &cmd {
        UiCommand::LoadRemoteTranscriptPage {
            host_id,
            thread_id,
            before_seq,
            after_seq,
            ..
        } => {
            let (dir, cursor) = remote_page_direction_and_cursor(*before_seq, *after_seq);
            Some((host_id.clone(), thread_id.clone(), dir, cursor))
        }
        _ => None,
    };
    let local_select_tid = match &cmd {
        UiCommand::SelectThread { thread_id, .. }
        | UiCommand::SelectThreadAtSeq { thread_id, .. } => Some(thread_id.clone()),
        _ => None,
    };

    let result = try_send(cmd);
    match &result {
        Ok(SendDisposition::Queued | SendDisposition::Coalesced) => {
            *ui.transport_disconnected.borrow_mut() = false;
            if let Some((host_id, thread_id)) = open_remote_key {
                ui.record_accepted_remote_open(host_id.clone(), thread_id.clone());
                // E05: when the user navigates back to a remote thread with a deferred reconcile
                // ticket, arm this open immediately (`skip = 0`).
                if let Some(deferred_ticket) =
                    ui.take_deferred_remote_reconcile_ticket(&host_id, &thread_id)
                {
                    ui.record_accepted_remote_reconcile_open(
                        host_id,
                        thread_id,
                        0,
                        deferred_ticket,
                    );
                }
            }
            if let Some((host_id, thread_id, dir, cursor)) = remote_page_key {
                let _ = ui
                    .page_coordinator
                    .borrow_mut()
                    .promote_remote_pending_to_in_flight(&host_id, &thread_id, dir, cursor);
            }
            if let Some(tid) = local_select_tid {
                ui.record_accepted_local_select_reconcile_if_uncertain(&tid);
            }
            if let Some(ref meta) = recovery
                && let Some(hook) = ui.recovery_accepted_hook.borrow().clone()
            {
                hook(meta);
            }
            if let Some(ref rmeta) = read_track {
                on_read_track_accepted(ui, rmeta);
            }
            if let Some(cid) = pending_create_id {
                on_pending_create_accepted(ui, cid);
            }
        }
        Err(CommandSendError::Backpressure { command, capacity }) => {
            *ui.transport_disconnected.borrow_mut() = false;
            let kind = command.kind_name();
            if let Some((host_id, thread_id)) = open_remote_key {
                ui.record_backpressured_remote_open(host_id, thread_id);
            }
            if let Some(ref meta) = recovery
                && let Some(hook) = ui.recovery_backpressured_hook.borrow().clone()
            {
                hook(meta);
            }
            ui.pending_backpressure
                .borrow_mut()
                .push(BackpressuredCommand {
                    command: (**command).clone(),
                    idempotent,
                    attempts: 0,
                    waiting_manual: false,
                    recovery,
                    read_track,
                    pending_create_id,
                });
            show_backpressure_toast(
                ui,
                format!("cmd-backpressure:{kind}"),
                ToastTone::Warning,
                format!("核心命令队列繁忙（上限 {capacity}），已暂存 {kind} 等待自动重试"),
            );
            if (idempotent || !has_manual_head)
                && !*ui.shutdown_closing.borrow()
                && !*ui.transport_disconnected.borrow()
                && let Some(hook) = ui.backpressure_retry_hook.borrow().clone()
            {
                hook();
            }
        }
        Err(CommandSendError::Disconnected) => {
            *ui.transport_disconnected.borrow_mut() = true;
            ui.clear_pending_solicited_reconcile_tickets();
            if let Some((ref host_id, ref thread_id)) = open_remote_key {
                ui.release_pending_effect_remote_open(host_id, thread_id);
            }
            if let Some(cid) = pending_create_id {
                clear_pending_create_if_matches(ui, cid);
            }
            // R2-04: any command observing transport disconnect (even a non-read command in Idle)
            // immediately fails and drains all in-flight / queued Search & Page readers!
            fail_all_reads_on_disconnect(ui, "后台核心命令通道已断开");
            fail_queued_import_and_approvals_on_disconnect(
                ui,
                "后台核心命令通道已断开，请重连后重试",
            );
            if recovery.is_some()
                && let Some(hook) = ui.recovery_failure_hook.borrow().clone()
            {
                hook("CoreDisconnected", "后台核心命令通道已断开");
            }
            let id = ui.toast.borrow_mut().show_deduped(
                "core-disconnected",
                ToastTone::Error,
                "后台核心已断开，本地草稿已保留",
                TOAST_DEFAULT_DURATION,
                Instant::now(),
            );
            ui.signals.toast_action.set(None);
            ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
            let next = ui.signals.toast_rev.get_untracked().saturating_add(1);
            ui.signals.toast_rev.set(next);
        }
    }
    result
}

fn show_backpressure_toast(ui: &UiStore, dedup_key: String, tone: ToastTone, message: String) {
    // F3: always set BOTH text action button AND typed `ToastActionIntent`, plus expiry timer.
    let id = ui.toast.borrow_mut().show_action_at(
        tone,
        message,
        ToastAction::new("重试"),
        Some(dedup_key),
        TOAST_ACTION_DURATION,
        Instant::now(),
    );
    ui.signals
        .toast_action
        .set(Some(ToastActionIntent::RetryBackpressuredCommands));
    ui.schedule_toast_expiry(id, TOAST_ACTION_DURATION);
    let next = ui.signals.toast_rev.get_untracked().saturating_add(1);
    ui.signals.toast_rev.set(next);
}

/// Retries previously backpressured commands in strict FIFO order (`F3`, `R2-02`, `R2-05`).
pub fn retry_backpressured_commands(ui: &UiStore) -> usize {
    if !has_live_command_transport(ui) {
        let has_tracked_reads = ui
            .pending_backpressure
            .borrow()
            .iter()
            .any(|e| e.read_track.is_some())
            || ui.search_coordinator.borrow().has_pending_work()
            || ui.page_coordinator.borrow().has_pending_work();
        if has_tracked_reads {
            fail_all_reads_on_disconnect(ui, "后台核心命令通道不可用");
        }
        return 0;
    }
    retry_backpressured_with(ui, |cmd| try_send_to_transport(ui, cmd))
}

/// Core FIFO backpressure retry implementation parameterized by sender for deterministic testing.
///
/// Invariants (`R2-02`, `R2-05`):
/// - When mutating head A reaches auto-retry cap, A enters `waiting_manual` (`exhausted_backpressure`)
///   and **head-of-line blocks ALL subsequent mutating writes (B, C, ...)** while stopping
///   automatic retry spinning until the user manually retries or cancels A.
/// - Queued recovery commands re-validate their [`RecoveryCommandMeta`] before every retry; stale
///   recovery commands are dropped immediately (sent count == 0), and exhausted/disconnected
///   recovery commands notify `RecoveryCoordinator` via `recovery_failure_hook`.
/// - `Disconnected` halts automatic delivery immediately while preserving pending entries.
pub(crate) fn retry_backpressured_with<F>(ui: &UiStore, mut try_send: F) -> usize
where
    F: FnMut(UiCommand) -> Result<SendDisposition, CommandSendError>,
{
    if *ui.shutdown_closing.borrow() {
        return 0;
    }
    let queued: Vec<BackpressuredCommand> =
        std::mem::take(&mut *ui.pending_backpressure.borrow_mut());
    if queued.is_empty() {
        return 0;
    }

    let mut manual_head_blocked = !ui.exhausted_backpressure.borrow().is_empty();
    let mut sent = 0usize;
    let mut remaining = Vec::new();
    let mut blocked = false;
    let mut disconnected = false;
    let mut newly_exhausted: Vec<BackpressuredCommand> = Vec::new();
    let mut recovery_exhausted = false;
    let mut recovery_disconnected = false;
    let mut stale_reads_dropped: Vec<ReadTrackMeta> = Vec::new();
    let mut exhausted_reads: Vec<ReadTrackMeta> = Vec::new();
    let mut disconnected_reads: Vec<ReadTrackMeta> = Vec::new();
    let mut exhausted_remote_pages: Vec<(ActivePageRequest, Option<String>)> = Vec::new();
    let mut isolated_remote_pages: Vec<(ActivePageRequest, Option<String>)> = Vec::new();
    let mut promoted_remote_pages: Vec<(ActivePageRequest, Option<String>)> = Vec::new();
    let mut accepted_approval_or_import = false;

    for mut entry in queued {
        // B03: before attempting to deliver any queued approval command, verify that its original
        // `attempt_seq` token is STILL the active `InFlight` lock; stale/withdrawn/unlocked
        // entries are dropped immediately so old decisions can NEVER be sent!
        if let Some(key) = shared_interaction_key_for_command(&entry.command) {
            let queued_token = ui.peek_queued_approval_attempt(&key);
            let still_active = match queued_token {
                Some(token) => ui.is_interaction_attempt_active(&key, token),
                None => ui.is_interaction_submitting(&key),
            };
            if !still_active {
                if queued_token.is_some() {
                    let _ = ui.take_queued_approval_attempt(&key);
                }
                continue;
            }
        }
        // R2-05: drop stale recovery commands immediately before attempting retry.
        if let Some(ref meta) = entry.recovery
            && !is_recovery_meta_valid(ui, meta)
        {
            if let UiCommand::OpenRemoteThread {
                host_id, thread_id, ..
            } = &entry.command
            {
                ui.release_backpressured_remote_open(host_id, thread_id);
            }
            continue;
        }
        // R2-04: drop fenced or superseded/cancelled read commands immediately without sending.
        if let Some(ref rmeta) = entry.read_track {
            if is_read_track_fenced(ui, rmeta) {
                continue;
            }
            if !is_read_track_valid(ui, rmeta) {
                stale_reads_dropped.push(rmeta.clone());
                continue;
            }
        }
        // B01/B02/P1-1/G01: atomically remove and fail fenced remote page retries while
        // read-isolated, and drop any remote page whose pending slot was already settled/drained!
        if let UiCommand::LoadRemoteTranscriptPage {
            host_id,
            thread_id,
            before_seq,
            after_seq,
            ..
        } = &entry.command
        {
            let (dir, cursor) = remote_page_direction_and_cursor(*before_seq, *after_seq);
            let (is_isolated, has_pending) = {
                let coord = ui.page_coordinator.borrow();
                (
                    coord.is_read_isolated(),
                    coord.has_remote_pending_slot(host_id, thread_id, dir, cursor),
                )
            };
            if is_isolated {
                if let Some(pair) = ui
                    .page_coordinator
                    .borrow_mut()
                    .take_remote_pending(host_id, thread_id, dir, cursor)
                {
                    isolated_remote_pages.push(pair);
                }
                continue;
            }
            if !has_pending {
                continue;
            }
        }
        // R2-06: drop invalidated ordinary navigation commands before retrying so revoked,
        // removed, archived, or superseded targets are NEVER sent at batch tail or timer retry.
        if entry.recovery.is_none()
            && entry.read_track.is_none()
            && !is_ordinary_navigation_command_valid(ui, &entry.command)
        {
            if let UiCommand::OpenRemoteThread {
                host_id, thread_id, ..
            } = &entry.command
            {
                ui.release_backpressured_remote_open(host_id, thread_id);
                if ui.is_remote_host_valid_for_open(host_id) {
                    ui.defer_queued_remote_reconcile_opens_for_target(host_id, thread_id);
                } else {
                    ui.clear_remote_reconcile_opens_for_target(host_id, thread_id);
                }
            }
            continue;
        }
        // R2-02: head-of-line block ALL mutating commands while any earlier mutating write is
        // waiting for manual retry or cancellation.
        if !entry.idempotent && manual_head_blocked {
            remaining.push(entry);
            continue;
        }
        if blocked {
            remaining.push(entry);
            continue;
        }
        let max_attempts = if entry.idempotent {
            MAX_IDEMPOTENT_BACKPRESSURE_RETRIES
        } else {
            MAX_MUTATING_BACKPRESSURE_RETRIES
        };
        if entry.attempts >= max_attempts {
            if !entry.idempotent {
                entry.waiting_manual = true;
                newly_exhausted.push(entry);
                manual_head_blocked = true;
                blocked = true;
            } else {
                if let UiCommand::OpenRemoteThread {
                    host_id, thread_id, ..
                } = &entry.command
                {
                    ui.release_backpressured_remote_open(host_id, thread_id);
                    if entry.recovery.is_none() {
                        let mut tr = ui.transient.borrow_mut();
                        if let Some(q) = tr
                            .queued_remote_reconcile_opens
                            .get_mut(&(host_id.clone(), thread_id.clone()))
                        {
                            let _ = q.pop_front();
                            if q.is_empty() {
                                tr.queued_remote_reconcile_opens
                                    .remove(&(host_id.clone(), thread_id.clone()));
                            }
                        }
                    }
                }
                if matches!(entry.command, UiCommand::HydratePinnedThreads { .. })
                    && entry.recovery.is_none()
                {
                    let mut tr = ui.transient.borrow_mut();
                    let _ = tr.queued_solicited_hydrate_tickets.pop_front();
                    let _ = tr.queued_solicited_hydrate_permits.pop_front();
                }
                if let UiCommand::LoadRemoteTranscriptPage {
                    host_id,
                    thread_id,
                    before_seq,
                    after_seq,
                    ..
                } = &entry.command
                {
                    let (dir, cursor) = remote_page_direction_and_cursor(*before_seq, *after_seq);
                    let mut coord = ui.page_coordinator.borrow_mut();
                    if let Some(pair) = coord.take_remote_pending(host_id, thread_id, dir, cursor) {
                        exhausted_remote_pages.push(pair);
                    }
                    if !coord.is_read_isolated()
                        && let Some(next_pair) =
                            coord.take_next_remote_queued_for(host_id, thread_id)
                    {
                        coord
                            .remote_pending_dispatch_pages
                            .push_back(next_pair.clone());
                        promoted_remote_pages.push(next_pair);
                    }
                }
                if entry.recovery.is_some() {
                    recovery_exhausted = true;
                }
                if let Some(rmeta) = entry.read_track {
                    exhausted_reads.push(rmeta);
                }
            }
            continue;
        }
        entry.attempts = entry.attempts.saturating_add(1);
        match try_send(entry.command.clone()) {
            Ok(_) => {
                *ui.transport_disconnected.borrow_mut() = false;
                sent += 1;
                if let Some(key) = shared_interaction_key_for_command(&entry.command)
                    && let Some(token) = ui.take_queued_approval_attempt(&key)
                {
                    ui.mark_interaction_attempt_accepted(key, token);
                    accepted_approval_or_import = true;
                }
                if let UiCommand::ImportLocalSessions { ref items, .. } = entry.command
                    && let Some(batch_seq) = ui.pop_pending_import_batch()
                {
                    ui.mark_import_batch_accepted_with_items(batch_seq, items);
                    accepted_approval_or_import = true;
                }
                if let UiCommand::LoadRemoteTranscriptPage {
                    host_id,
                    thread_id,
                    before_seq,
                    after_seq,
                    ..
                } = &entry.command
                {
                    let (dir, cursor) = remote_page_direction_and_cursor(*before_seq, *after_seq);
                    let _ = ui
                        .page_coordinator
                        .borrow_mut()
                        .promote_remote_pending_to_in_flight(host_id, thread_id, dir, cursor);
                }
                if let UiCommand::OpenRemoteThread {
                    host_id, thread_id, ..
                } = &entry.command
                {
                    ui.promote_backpressured_remote_open_to_accepted(
                        host_id.clone(),
                        thread_id.clone(),
                    );
                    if entry.recovery.is_none() {
                        let queued_ticket = {
                            let mut tr = ui.transient.borrow_mut();
                            let key = (host_id.clone(), thread_id.clone());
                            let t = tr
                                .queued_remote_reconcile_opens
                                .get_mut(&key)
                                .and_then(std::collections::VecDeque::pop_front);
                            if tr
                                .queued_remote_reconcile_opens
                                .get(&key)
                                .is_some_and(std::collections::VecDeque::is_empty)
                            {
                                tr.queued_remote_reconcile_opens.remove(&key);
                            }
                            t
                        };
                        let deferred_ticket =
                            ui.take_deferred_remote_reconcile_ticket(host_id, thread_id);
                        let effective_ticket = match (queued_ticket, deferred_ticket) {
                            (Some(a), Some(b)) => Some(ui.merge_remote_reconcile_tickets(a, b)),
                            (Some(a), None) => Some(a),
                            (None, Some(b)) => Some(b),
                            (None, None) => None,
                        };
                        if let Some(ticket) = effective_ticket {
                            ui.record_accepted_remote_reconcile_open(
                                host_id.clone(),
                                thread_id.clone(),
                                0,
                                ticket,
                            );
                        }
                    }
                }
                if let UiCommand::HydratePinnedThreads { ref thread_ids } = entry.command
                    && entry.recovery.is_none()
                {
                    let (queued_permit, queued_ticket) = {
                        let mut tr = ui.transient.borrow_mut();
                        (
                            tr.queued_solicited_hydrate_permits.pop_front(),
                            tr.queued_solicited_hydrate_tickets.pop_front(),
                        )
                    };
                    if let Some(permit) = queued_permit {
                        ui.record_accepted_solicited_hydrate_permit(
                            permit.ticket,
                            permit.remaining_thread_ids.into_iter().collect(),
                        );
                    } else if let Some(ticket) = queued_ticket {
                        ui.record_accepted_solicited_hydrate_permit(ticket, thread_ids.clone());
                    }
                }
                if let UiCommand::SelectThread { thread_id, .. }
                | UiCommand::SelectThreadAtSeq { thread_id, .. } = &entry.command
                {
                    ui.record_accepted_local_select_reconcile_if_uncertain(thread_id);
                }
                if let Some(ref meta) = entry.recovery
                    && let Some(hook) = ui.recovery_accepted_hook.borrow().clone()
                {
                    hook(meta);
                }
                if let Some(ref rmeta) = entry.read_track {
                    on_read_track_accepted(ui, rmeta);
                }
                if let Some(cid) = entry.pending_create_id {
                    on_pending_create_accepted(ui, cid);
                }
            }
            Err(CommandSendError::Backpressure { command, .. }) => {
                *ui.transport_disconnected.borrow_mut() = false;
                entry.command = *command;
                if entry.attempts >= max_attempts {
                    if !entry.idempotent {
                        entry.waiting_manual = true;
                        newly_exhausted.push(entry);
                        manual_head_blocked = true;
                        blocked = true;
                    } else {
                        if let UiCommand::OpenRemoteThread {
                            host_id, thread_id, ..
                        } = &entry.command
                        {
                            ui.release_backpressured_remote_open(host_id, thread_id);
                            if entry.recovery.is_none() {
                                let mut tr = ui.transient.borrow_mut();
                                if let Some(q) = tr
                                    .queued_remote_reconcile_opens
                                    .get_mut(&(host_id.clone(), thread_id.clone()))
                                {
                                    let _ = q.pop_front();
                                    if q.is_empty() {
                                        tr.queued_remote_reconcile_opens
                                            .remove(&(host_id.clone(), thread_id.clone()));
                                    }
                                }
                            }
                        }
                        if matches!(entry.command, UiCommand::HydratePinnedThreads { .. })
                            && entry.recovery.is_none()
                        {
                            let mut tr = ui.transient.borrow_mut();
                            let _ = tr.queued_solicited_hydrate_tickets.pop_front();
                            let _ = tr.queued_solicited_hydrate_permits.pop_front();
                        }
                        if let UiCommand::LoadRemoteTranscriptPage {
                            host_id,
                            thread_id,
                            before_seq,
                            after_seq,
                            ..
                        } = &entry.command
                        {
                            let (dir, cursor) =
                                remote_page_direction_and_cursor(*before_seq, *after_seq);
                            let mut coord = ui.page_coordinator.borrow_mut();
                            if let Some(pair) =
                                coord.take_remote_pending(host_id, thread_id, dir, cursor)
                            {
                                exhausted_remote_pages.push(pair);
                            }
                            if !coord.is_read_isolated()
                                && let Some(next_pair) =
                                    coord.take_next_remote_queued_for(host_id, thread_id)
                            {
                                coord
                                    .remote_pending_dispatch_pages
                                    .push_back(next_pair.clone());
                                promoted_remote_pages.push(next_pair);
                            }
                        }
                        if entry.recovery.is_some() {
                            recovery_exhausted = true;
                        }
                        if let Some(rmeta) = entry.read_track {
                            exhausted_reads.push(rmeta);
                        }
                    }
                } else {
                    remaining.push(entry);
                    blocked = true;
                }
            }
            Err(CommandSendError::Disconnected) => {
                entry.attempts = entry.attempts.saturating_sub(1);
                if entry.recovery.is_some() {
                    recovery_disconnected = true;
                }
                if entry.idempotent
                    && let Some(rmeta) = entry.read_track.take()
                {
                    // R2-04: release disconnected single-flight read slots immediately instead of
                    // leaving search/page coordinators deadlocked.
                    disconnected_reads.push(rmeta);
                } else {
                    remaining.push(entry);
                }
                blocked = true;
                disconnected = true;
            }
        }
    }

    // P2-12 + R2-04: when transport disconnected, scan ALL remaining queued entries so a recovery
    // command reports `CoreDisconnected` and any queued single-flight read releases its slot.
    if disconnected {
        *ui.transport_disconnected.borrow_mut() = true;
        if !recovery_disconnected && remaining.iter().any(|e| e.recovery.is_some()) {
            recovery_disconnected = true;
        }
        let mut kept = Vec::with_capacity(remaining.len());
        for mut entry in remaining {
            if entry.idempotent
                && let Some(rmeta) = entry.read_track.take()
            {
                disconnected_reads.push(rmeta);
            } else {
                kept.push(entry);
            }
        }
        remaining = kept;
    }

    if !remaining.is_empty() {
        let mut slot = ui.pending_backpressure.borrow_mut();
        remaining.extend(slot.drain(..));
        if disconnected && !recovery_disconnected && remaining.iter().any(|e| e.recovery.is_some())
        {
            recovery_disconnected = true;
        }
        *slot = remaining;
    }

    // R2-04: release dropped/exhausted/disconnected read slots and enqueue valid successors.
    if disconnected {
        ui.clear_pending_solicited_reconcile_tickets();
        fail_all_reads_on_disconnect(ui, "后台核心在读重试期间断开");
        fail_queued_import_and_approvals_on_disconnect(ui, "后台核心在重试期间断开，请重连后重试");
    } else {
        for rmeta in disconnected_reads {
            let _ = on_read_track_released(ui, &rmeta, Some("后台核心在读重试期间断开"), false);
        }
    }
    let mut promoted_reads: Vec<(UiCommand, ReadTrackMeta)> = Vec::new();
    for rmeta in stale_reads_dropped {
        if let Some(next) = on_read_track_released(ui, &rmeta, None, !disconnected) {
            promoted_reads.push(next);
        }
    }
    for rmeta in exhausted_reads {
        if let Some(next) = on_read_track_released(
            ui,
            &rmeta,
            Some("读请求重试次数耗尽，已释放单飞槽并推进后继"),
            !disconnected,
        ) {
            promoted_reads.push(next);
        }
    }
    if !isolated_remote_pages.is_empty() {
        notify_failed_pages(
            ui,
            isolated_remote_pages,
            "事件流恢复隔离中，远端分页请求已取消",
        );
    }
    if !exhausted_remote_pages.is_empty() {
        notify_failed_pages(
            ui,
            exhausted_remote_pages,
            "远端分页请求重试次数耗尽，未送达",
        );
    }
    if !disconnected && !promoted_remote_pages.is_empty() {
        let mut slot = ui.pending_backpressure.borrow_mut();
        for (req, sw) in promoted_remote_pages {
            slot.push(BackpressuredCommand {
                command: build_remote_page_command(&req, sw),
                idempotent: true,
                attempts: 0,
                waiting_manual: false,
                recovery: None,
                read_track: None,
                pending_create_id: None,
            });
        }
    }
    if accepted_approval_or_import {
        let mut dirty = DirtyFlags::default();
        dirty.workspace = true;
        dirty.overlay = true;
        dirty.transient = true;
        ui.commit_dirty(&dirty);
    }
    if !promoted_reads.is_empty() {
        let mut slot = ui.pending_backpressure.borrow_mut();
        for (cmd, rmeta) in promoted_reads {
            slot.push(BackpressuredCommand {
                command: cmd,
                idempotent: true,
                attempts: 0,
                waiting_manual: false,
                recovery: None,
                read_track: Some(rmeta),
                pending_create_id: None,
            });
        }
    }

    if !newly_exhausted.is_empty() {
        // P1-B: `ImportLocalSessions` and approval commands have no dedicated cancel UI inside
        // their locked modal/card views; on backpressure exhaustion, atomically drop them instead
        // of stranding them in `exhausted_backpressure`, unlock their exact batch/attempt lock,
        // and surface an explicit error Toast so the user can cleanly dismiss or retry once.
        let mut terminal_exhausted: Vec<BackpressuredCommand> = Vec::new();
        let mut manual_exhausted: Vec<BackpressuredCommand> = Vec::new();
        for entry in newly_exhausted {
            if matches!(entry.command, UiCommand::ImportLocalSessions { .. })
                || shared_interaction_key_for_command(&entry.command).is_some()
            {
                terminal_exhausted.push(entry);
            } else {
                manual_exhausted.push(entry);
            }
        }

        if !terminal_exhausted.is_empty() {
            let mut dirty = DirtyFlags::default();
            let mut toast_msg: Option<(&'static str, String)> = None;
            let mut remote_targets_to_pump: Vec<(String, String)> = Vec::new();
            for entry in terminal_exhausted {
                if let Some(key) = shared_interaction_key_for_command(&entry.command) {
                    let is_question =
                        is_question_interaction_command(ui, &key, Some(&entry.command));
                    let (dedup_key, reason) = if is_question {
                        (
                            "cmd-backpressure-exhausted:question",
                            "命令队列背压已耗尽，问答未送达，请重试".to_owned(),
                        )
                    } else {
                        (
                            "cmd-backpressure-exhausted:approval",
                            "命令队列背压已耗尽，审批未送达，请重试".to_owned(),
                        )
                    };
                    let unlocked = if let Some(attempt_seq) = ui.take_queued_approval_attempt(&key)
                    {
                        ui.fail_interaction_submission_if_attempt(&key, attempt_seq, reason.clone())
                    } else {
                        ui.fail_interaction_submission(&key, reason.clone())
                    };
                    if unlocked {
                        dirty.workspace = true;
                        dirty.transient = true;
                    }
                    if let Some(ref h) = key.host_id {
                        remote_targets_to_pump.push((h.clone(), key.thread_id.clone()));
                    }
                    toast_msg = Some((dedup_key, reason));
                } else if matches!(entry.command, UiCommand::ImportLocalSessions { .. }) {
                    let reason = "命令队列背压已耗尽，导入未送达，请重试".to_owned();
                    let batch_seq = ui
                        .pop_pending_import_batch()
                        .unwrap_or_else(|| ui.transient.borrow().import_dispatch_seq);
                    let active_receipt_matches = ui
                        .transient
                        .borrow()
                        .last_import_dispatch_receipt
                        .as_ref()
                        .is_none_or(|r| r.seq == batch_seq);
                    ui.clear_import_dispatch_receipt_if_seq(batch_seq);
                    if active_receipt_matches {
                        ui.record_import_terminal_failure(batch_seq, reason.clone());
                    }
                    dirty.overlay = true;
                    dirty.transient = true;
                    toast_msg = Some(("cmd-backpressure-exhausted:import", reason));
                }
            }
            if let Some((dedup_key, msg)) = toast_msg {
                let id = ui.toast.borrow_mut().show_deduped(
                    dedup_key,
                    ToastTone::Error,
                    msg,
                    TOAST_DEFAULT_DURATION,
                    Instant::now(),
                );
                ui.signals.toast_action.set(None);
                ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
                dirty.toast = true;
            }
            if !dirty.is_empty() {
                ui.commit_dirty(&dirty);
            }
            for (h, t) in remote_targets_to_pump {
                pump_next_serialized_remote_interaction(ui, &h, &t);
            }
        }

        if !manual_exhausted.is_empty() {
            let last_kind = manual_exhausted
                .last()
                .map(|e| e.command.kind_name())
                .unwrap_or("Command");
            ui.exhausted_backpressure
                .borrow_mut()
                .extend(manual_exhausted);
            let next_ex = ui
                .signals
                .exhausted_commands_rev
                .get_untracked()
                .saturating_add(1);
            ui.signals.exhausted_commands_rev.set(next_ex);
            show_backpressure_toast(
                ui,
                format!("cmd-backpressure-exhausted:{last_kind}"),
                ToastTone::Error,
                format!(
                    "命令 {last_kind} 重试多次仍拥塞，已保留原内容并暂停后续写入，可手动重试或取消"
                ),
            );
        }
        manual_head_blocked = !ui.exhausted_backpressure.borrow().is_empty();
    }

    if recovery_disconnected {
        if let Some(hook) = ui.recovery_failure_hook.borrow().clone() {
            hook("CoreDisconnected", "后台核心在恢复重试期间断开");
        }
    } else if recovery_exhausted && let Some(hook) = ui.recovery_failure_hook.borrow().clone() {
        hook("RecoveryRetryExhausted", "恢复命令重试次数耗尽");
    }

    if disconnected {
        let id = ui.toast.borrow_mut().show_deduped(
            "core-disconnected",
            ToastTone::Error,
            "后台核心已断开，未决命令已保留且停止自动投递",
            TOAST_DEFAULT_DURATION,
            Instant::now(),
        );
        ui.signals.toast_action.set(None);
        ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
        let next = ui.signals.toast_rev.get_untracked().saturating_add(1);
        ui.signals.toast_rev.set(next);
        return sent;
    }

    // R2-02: stop useless timer spinning when all remaining entries are mutating commands blocked
    // behind a waiting-manual head.
    let has_auto_retryable = ui
        .pending_backpressure
        .borrow()
        .iter()
        .any(|entry| entry.idempotent || !manual_head_blocked);
    if has_auto_retryable
        && !*ui.shutdown_closing.borrow()
        && let Some(hook) = ui.backpressure_retry_hook.borrow().clone()
    {
        hook();
    }

    sent
}

/// Moves preserved exhausted commands back into the active FIFO queue (resetting attempts to 0)
/// and immediately performs one retry pass (`F3`, `R2-02`).
pub fn retry_exhausted_commands(ui: &UiStore) -> usize {
    if !has_live_command_transport(ui) {
        return 0;
    }
    retry_exhausted_commands_with(ui, |cmd| try_send_to_transport(ui, cmd))
}

/// Parameterized manual retry of exhausted commands in strict FIFO order (`R2-02`, testable).
pub(crate) fn retry_exhausted_commands_with<F>(ui: &UiStore, try_send: F) -> usize
where
    F: FnMut(UiCommand) -> Result<SendDisposition, CommandSendError>,
{
    let mut restored: Vec<BackpressuredCommand> =
        std::mem::take(&mut *ui.exhausted_backpressure.borrow_mut());
    if restored.is_empty() {
        return retry_backpressured_with(ui, try_send);
    }
    for entry in &mut restored {
        entry.attempts = 0;
        entry.waiting_manual = false;
    }
    {
        let mut pending = ui.pending_backpressure.borrow_mut();
        restored.extend(pending.drain(..));
        *pending = restored;
    }
    ui.prepend_exhausted_import_batches_to_pending();
    let next_ex = ui
        .signals
        .exhausted_commands_rev
        .get_untracked()
        .saturating_add(1);
    ui.signals.exhausted_commands_rev.set(next_ex);
    retry_backpressured_with(ui, try_send)
}

/// Cancels one waiting-manual exhausted command and, once no waiting-manual head remains,
/// immediately releases queued successor writes in original FIFO order (`R2-02`).
pub(crate) fn cancel_exhausted_command_with<F>(
    ui: &UiStore,
    index: usize,
    try_send: F,
) -> (bool, usize)
where
    F: FnMut(UiCommand) -> Result<SendDisposition, CommandSendError>,
{
    let (removed, import_ordinal) = {
        let mut list = ui.exhausted_backpressure.borrow_mut();
        if index < list.len() {
            let ord = list[..index]
                .iter()
                .filter(|e| matches!(e.command, UiCommand::ImportLocalSessions { .. }))
                .count();
            let entry = list.remove(index);
            let is_imp = matches!(entry.command, UiCommand::ImportLocalSessions { .. });
            (Some(entry), is_imp.then_some(ord))
        } else {
            (None, None)
        }
    };
    let Some(removed_entry) = removed else {
        return (false, 0);
    };
    // R2-03: cancelling an unaccepted creation in manual backpressure atomically clears its
    // associated `PendingThreadCreate` so queue state and single-flight creation identity match.
    if let Some(cid) = removed_entry.pending_create_id {
        clear_pending_create_if_matches(ui, cid);
    }
    release_terminal_command_locks(
        ui,
        &removed_entry.command,
        import_ordinal,
        "命令背压队列已取消，未送达后台核心",
    );
    let next_ex = ui
        .signals
        .exhausted_commands_rev
        .get_untracked()
        .saturating_add(1);
    ui.signals.exhausted_commands_rev.set(next_ex);
    let sent = if ui.exhausted_backpressure.borrow().is_empty()
        && !ui.pending_backpressure.borrow().is_empty()
    {
        retry_backpressured_with(ui, try_send)
    } else {
        0
    };
    (true, sent)
}

/// Flushes `UiCommand::SaveDraft` for every dirty draft owner (local, empty-state, and remote
/// keys) plus the active composer draft if unconfirmed, strictly obeying FIFO write queue ordering
/// (`F2`, `F3`, `R2-01`, `R2-02`).
///
/// Returns `(accepted_drafts, rejected_keys)`. Rejected drafts are NEVER treated as saved.
pub fn flush_all_dirty_drafts_detailed(ui: &UiStore) -> (Vec<(String, u64)>, Vec<String>) {
    if !has_live_command_transport(ui) {
        return flush_all_dirty_drafts_with(ui, |_| Err(CommandSendError::Disconnected));
    }
    flush_all_dirty_drafts_with(ui, |cmd| try_send_to_transport(ui, cmd))
}

/// Parameterized dirty-draft flush strictly routed through [`dispatch_core_command_with`] (`R2-01`, `R2-02`).
pub(crate) fn flush_all_dirty_drafts_with<F>(
    ui: &UiStore,
    mut try_send: F,
) -> (Vec<(String, u64)>, Vec<String>)
where
    F: FnMut(UiCommand) -> Result<SendDisposition, CommandSendError>,
{
    let mut candidate_keys: BTreeSet<String> =
        ui.dirty_draft_owners.borrow().keys().cloned().collect();
    {
        let model = ui.model.borrow();
        let active_owner = model.active_composer_draft_key();
        let active_key = active_owner.clone().unwrap_or_default();
        let payload = model.draft_payload_for(active_owner.as_deref());
        let already_confirmed = ui
            .confirmed_draft_versions
            .borrow()
            .get(&active_key)
            .is_some_and(|(v, applied)| *applied && *v >= payload.version);
        if !already_confirmed && (payload.version > 0 || !payload.is_empty()) {
            candidate_keys.insert(active_key);
        }
    }

    if candidate_keys.is_empty() {
        return (Vec::new(), Vec::new());
    }

    let payloads: Vec<_> = {
        let model = ui.model.borrow();
        candidate_keys
            .into_iter()
            .map(|key| {
                let owner_opt = (!key.is_empty()).then_some(key.as_str());
                model.draft_payload_for(owner_opt)
            })
            .collect()
    };

    let mut flushed = Vec::new();
    let mut rejected = Vec::new();
    for payload in payloads {
        let dk = payload.draft_key.clone();
        let ver = payload.version;
        // R2-02: NEVER bypass the ordered write queue with raw `core.try_send`!
        let res = dispatch_core_command_with(ui, UiCommand::SaveDraft { payload }, &mut try_send);
        if res.is_ok() {
            flushed.push((dk, ver));
        } else {
            rejected.push(dk);
        }
    }
    if !rejected.is_empty() && *ui.shutdown_closing.borrow() {
        let msg = format!("退出时草稿未能立即发送保存：{}", rejected.join(", "));
        eprintln!("[sb-nsh][shutdown] {msg}");
        ui.transient.borrow_mut().startup_error = Some(msg);
    }
    (flushed, rejected)
}

/// Flushes `UiCommand::SaveDraft` for every dirty draft owner and returns accepted `(key, version)` pairs.
pub fn flush_all_dirty_drafts(ui: &UiStore) -> Vec<(String, u64)> {
    flush_all_dirty_drafts_detailed(ui).0
}

fn emit_single_quit(ui: &UiStore) -> bool {
    {
        let mut emitted = ui.quit_emitted.borrow_mut();
        if *emitted {
            return false;
        }
        *emitted = true;
    }
    batch(|| {
        ui.signals.settings_open.set(false);
        ui.signals.workbench_open.set(false);
        ui.signals.workbench_window_active.set(false);
    });
    let quit_fn = ui.quit_executor.borrow_mut().take();
    ui.dispose_dynamic_rows();
    ui.clear_runtime_hooks();
    if let Some(exec) = quit_fn {
        exec();
    } else if nsh_core::element::try_os().is_some() {
        nsh_core::element::desktop::quit();
    }
    true
}

fn claim_core_shutdown_once(ui: &UiStore) -> bool {
    let mut ran = ui.shutdown_core_executed.borrow_mut();
    if *ran {
        false
    } else {
        *ran = true;
        true
    }
}

/// Executes the `F3` / `R2-01` unified graceful shutdown sequence:
/// 1. Idempotent guard (`shutdown_closing`): repeated exit triggers run teardown at most once;
/// 2. Seals new business commands while keeping the App root, event pump, and `DraftSaved`
///    receipt waiters alive (and keeping tray alive until draft wait finishes);
/// 3. Flushes buffered stream deltas synchronously (`try_borrow_mut` safe);
/// 4. Flushes ALL dirty draft owners via ordered queue (`rejected` drafts are NEVER treated as saved)
///    and registers `(draft_key, expected_version)` ack waiters;
/// 5. Awaits `DraftSaved { version >= expected && applied == true }` up to `250 ms`, producing a
///    structured [`ShutdownReport`] (and stderr diagnostic on any rejection/timeout/failure);
/// 6. Withdraws tray (`tray_withdrawn_for_shutdown = true` / `set_tray(None)`);
/// 7. Executes `shutdown_core()` off-engine at most once (bounded to `1500 ms`);
/// 8. Disposes dynamic rows & runtime hooks, then emits `Quit` ONCE via the single testable
///    `QuitExecutor` / `nsh_core::element::desktop::quit()` exit.
pub fn begin_graceful_quit(ui: &UiStore, call_nsh_quit: bool) {
    let already_closing = {
        let mut closing = ui.shutdown_closing.borrow_mut();
        let prev = *closing;
        *closing = true;
        prev
    };
    ui.signals.shutdown_closing.set(true);

    if already_closing {
        return;
    }

    // 1. Flush any pending stream deltas into UiStore immediately (re-entrancy safe).
    if let Some(flush_hook) = ui.pump_flush_hook.borrow().clone() {
        flush_hook();
    }

    // 2. Flush every dirty draft owner through ordered dispatch (distinguishing live Core vs offline).
    let had_core = has_live_command_transport(ui);
    let (sent_drafts, rejected_drafts) = if had_core {
        flush_all_dirty_drafts_detailed(ui)
    } else {
        (Vec::new(), Vec::new())
    };
    let waiters: Vec<(String, u64, flume::Receiver<bool>)> = sent_drafts
        .iter()
        .map(|(dk, ver)| {
            let rx = ui.register_draft_save_waiter(dk.clone(), *ver);
            (dk.clone(), *ver, rx)
        })
        .collect();

    let initial_report = ShutdownReport {
        had_core,
        flushed_drafts: sent_drafts,
        confirmed_drafts: Vec::new(),
        rejected_drafts,
        failed_drafts: Vec::new(),
        core_shutdown_invoked: false,
        core_shutdown_completed: false,
        core_shutdown_error: None,
        quit_emitted: false,
    };
    *ui.shutdown_report.borrow_mut() = Some(initial_report.clone());

    let core_opt = ui.core.clone();
    let has_test_quit_exec = ui.quit_executor.borrow().is_some();
    let can_run_async_engine =
        call_nsh_quit && (nsh_core::element::try_os().is_some() || has_test_quit_exec);

    // 3. Live NSH engine or real-root test harness async teardown.
    if can_run_async_engine {
        let ui_rc_opt = ui.app_owner.run(|| use_context::<Rc<UiStore>>());
        if let Some(store_rc) = ui_rc_opt {
            run_graceful_quit_async(store_rc, waiters, initial_report, core_opt);
            return;
        }
    }

    // 4. Synchronous / fallback teardown path (unit tests without NSH engine context or `on_app_quit`).
    let mut report = initial_report;
    if !waiters.is_empty() {
        let deadline = Instant::now() + Duration::from_millis(GRACEFUL_EXIT_DRAFT_WAIT_MS);
        for (dk, ver, rx) in waiters {
            let rem = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(rem) {
                Ok(true) => report.confirmed_drafts.push((dk, ver)),
                Ok(false) => report.failed_drafts.push(format!("{dk}(applied=false)")),
                Err(flume::RecvTimeoutError::Timeout) => {
                    report.failed_drafts.push(format!("{dk}(timeout)"));
                }
                Err(flume::RecvTimeoutError::Disconnected) => {
                    report.failed_drafts.push(format!("{dk}(disconnected)"));
                }
            }
        }
    }
    if let Some(diag) = report.diagnostic_summary() {
        eprintln!("[sb-nsh][shutdown] {diag}");
        ui.transient.borrow_mut().startup_error = Some(diag);
    }

    // Withdraw tray AFTER draft confirmation/failure.
    ui.signals.tray_withdrawn_for_shutdown.set(true);
    if nsh_core::element::try_os().is_some() {
        nsh_core::element::desktop::set_tray(None);
    }

    // Execute shutdown_core() at most once.
    if claim_core_shutdown_once(ui) {
        report.core_shutdown_invoked = true;
        if let Some(core) = core_opt {
            core.request_shutdown();
        }
        if let Some(runner) = ui.core_shutdown_runner.borrow().clone() {
            report.core_shutdown_completed = runner();
        } else {
            let (done_tx, done_rx) = flume::bounded::<bool>(1);
            match std::thread::Builder::new()
                .name("sb-nsh-shutdown".into())
                .spawn(move || {
                    let stopped = shutdown_core();
                    let _ = done_tx.try_send(stopped);
                }) {
                Ok(_) => match done_rx
                    .recv_timeout(Duration::from_millis(GRACEFUL_EXIT_CORE_JOIN_WAIT_MS))
                {
                    Ok(stopped) => {
                        report.core_shutdown_completed = stopped || !report.had_core;
                    }
                    Err(_) => {
                        report.core_shutdown_error = Some("后台核心关停等待超过 1500ms".to_owned());
                    }
                },
                Err(err) => {
                    report.core_shutdown_error = Some(format!("后台关停线程启动失败：{err}"));
                }
            }
        }
    }

    if let Some(diag) = report.diagnostic_summary() {
        eprintln!("[sb-nsh][shutdown] {diag}");
        ui.transient.borrow_mut().startup_error = Some(diag);
    }

    if call_nsh_quit {
        report.quit_emitted = true;
        *ui.shutdown_report.borrow_mut() = Some(report);
        let _ = emit_single_quit(ui);
    } else {
        *ui.shutdown_report.borrow_mut() = Some(report);
    }
}

/// Starts the `R2-01` graceful quit workflow directly on an explicit `Rc<UiStore>`
/// (usable both from live `render_app_root` and from headless NSH `Core` regression tests).
///
/// When `call_nsh_quit == false`, delegates to the full synchronous bounded `DraftSaved` +
/// `shutdown_core()` path (`P2-11`) rather than only claiming the shutdown guard.
pub fn begin_graceful_quit_rc(ui: &Rc<UiStore>, call_nsh_quit: bool) {
    if !call_nsh_quit {
        begin_graceful_quit(ui, false);
        return;
    }
    let already_closing = {
        let mut closing = ui.shutdown_closing.borrow_mut();
        let prev = *closing;
        *closing = true;
        prev
    };
    ui.signals.shutdown_closing.set(true);
    if already_closing {
        return;
    }
    if let Some(flush_hook) = ui.pump_flush_hook.borrow().clone() {
        flush_hook();
    }
    let had_core = has_live_command_transport(ui);
    let (sent_drafts, rejected_drafts) = if had_core {
        flush_all_dirty_drafts_detailed(ui)
    } else {
        (Vec::new(), Vec::new())
    };
    let waiters: Vec<(String, u64, flume::Receiver<bool>)> = sent_drafts
        .iter()
        .map(|(dk, ver)| {
            let rx = ui.register_draft_save_waiter(dk.clone(), *ver);
            (dk.clone(), *ver, rx)
        })
        .collect();
    let report = ShutdownReport {
        had_core,
        flushed_drafts: sent_drafts,
        confirmed_drafts: Vec::new(),
        rejected_drafts,
        failed_drafts: Vec::new(),
        core_shutdown_invoked: false,
        core_shutdown_completed: false,
        core_shutdown_error: None,
        quit_emitted: false,
    };
    *ui.shutdown_report.borrow_mut() = Some(report.clone());
    run_graceful_quit_async(Rc::clone(ui), waiters, report, ui.core.clone());
}

fn run_graceful_quit_async(
    store_rc: Rc<UiStore>,
    waiters: Vec<(String, u64, flume::Receiver<bool>)>,
    mut report: ShutdownReport,
    core_opt: Option<std::sync::Arc<workbench_core::command::CoreHandle>>,
) {
    let owner = store_rc.app_owner;
    owner.run(move || {
        spawn(async move {
            let deadline = Instant::now() + Duration::from_millis(GRACEFUL_EXIT_DRAFT_WAIT_MS);
            for (dk, ver, rx) in waiters {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    report.failed_drafts.push(format!("{dk}(timeout)"));
                    continue;
                }
                loop {
                    match rx.try_recv() {
                        Ok(true) => {
                            report.confirmed_drafts.push((dk, ver));
                            break;
                        }
                        Ok(false) => {
                            report.failed_drafts.push(format!("{dk}(applied=false)"));
                            break;
                        }
                        Err(flume::TryRecvError::Disconnected) => {
                            report.failed_drafts.push(format!("{dk}(disconnected)"));
                            break;
                        }
                        Err(flume::TryRecvError::Empty) => {
                            let rem = deadline.saturating_duration_since(Instant::now());
                            if rem.is_zero() {
                                report.failed_drafts.push(format!("{dk}(timeout)"));
                                break;
                            }
                            timer(rem.min(Duration::from_millis(10))).await;
                        }
                    }
                }
            }

            if let Some(diag) = report.diagnostic_summary() {
                eprintln!("[sb-nsh][shutdown] {diag}");
                store_rc.transient.borrow_mut().startup_error = Some(diag);
            }

            // Step 1 post-draft: withdraw tray icon (`R2-01`).
            store_rc.signals.tray_withdrawn_for_shutdown.set(true);
            if nsh_core::element::try_os().is_some() {
                nsh_core::element::desktop::set_tray(None);
            }

            // Step 2 post-draft: execute `shutdown_core()` at most once (bounded to 1500 ms).
            if claim_core_shutdown_once(&store_rc) {
                report.core_shutdown_invoked = true;
                if let Some(core) = core_opt {
                    core.request_shutdown();
                }
                if let Some(runner) = store_rc.core_shutdown_runner.borrow().clone() {
                    report.core_shutdown_completed = runner();
                } else {
                    let (done_tx, done_rx) = flume::bounded::<bool>(1);
                    match std::thread::Builder::new()
                        .name("sb-nsh-shutdown".into())
                        .spawn(move || {
                            let stopped = shutdown_core();
                            let _ = done_tx.try_send(stopped);
                        }) {
                        Ok(_) => {
                            let join_deadline = Instant::now()
                                + Duration::from_millis(GRACEFUL_EXIT_CORE_JOIN_WAIT_MS);
                            loop {
                                match done_rx.try_recv() {
                                    Ok(stopped) => {
                                        report.core_shutdown_completed =
                                            stopped || !report.had_core;
                                        break;
                                    }
                                    Err(flume::TryRecvError::Disconnected) => {
                                        report.core_shutdown_error =
                                            Some("后台关停线程异常退出".to_owned());
                                        break;
                                    }
                                    Err(flume::TryRecvError::Empty) => {
                                        let rem =
                                            join_deadline.saturating_duration_since(Instant::now());
                                        if rem.is_zero() {
                                            report.core_shutdown_error =
                                                Some("后台核心关停等待超过 1500ms".to_owned());
                                            break;
                                        }
                                        timer(rem.min(Duration::from_millis(15))).await;
                                    }
                                }
                            }
                        }
                        Err(err) => {
                            report.core_shutdown_error =
                                Some(format!("后台关停线程启动失败：{err}"));
                        }
                    }
                }
            }

            if let Some(diag) = report.diagnostic_summary() {
                eprintln!("[sb-nsh][shutdown] {diag}");
                store_rc.transient.borrow_mut().startup_error = Some(diag);
            }

            report.quit_emitted = true;
            *store_rc.shutdown_report.borrow_mut() = Some(report);

            // Step 3 post-draft: dispose dynamic rows/hooks and emit Quit ONCE via sole exit.
            let _ = emit_single_quit(&store_rc);
        });
    });
}

/// Bounded best-effort OS forced-termination fallback invoked by `on_app_quit` (`R2-01`).
/// Never re-runs `shutdown_core()` if graceful exit has already claimed it.
pub fn begin_forced_app_quit_fallback(ui: &UiStore) {
    if !*ui.shutdown_closing.borrow() {
        begin_graceful_quit(ui, false);
    } else if claim_core_shutdown_once(ui) {
        if let Some(core) = ui.core.as_ref() {
            core.request_shutdown();
        }
        if let Some(runner) = ui.core_shutdown_runner.borrow().clone() {
            let _ = runner();
        } else {
            let _ = shutdown_core();
        }
    }
    ui.dispose_dynamic_rows();
    ui.clear_runtime_hooks();
}

/// Applies one typed single-writer composer draft mutation (`F2`, `R2-03`).
///
/// Uses [`DraftTarget::from_target_owner`] so an explicit `Some("")` maps strictly to the local
/// blank new-thread draft (`None` in `WorkbenchStore`) and **NEVER** falls back to the currently
/// active thread!
pub fn apply_draft_mutation(
    ui: &UiStore,
    target_owner: Option<&str>,
    expected_version: Option<u64>,
    mutation: DraftMutation,
    dirty: &mut DirtyFlags,
) -> DraftMutationResult {
    apply_draft_mutation_target(
        ui,
        DraftTarget::from_target_owner(target_owner),
        expected_version,
        mutation,
        dirty,
    )
}

/// Applies one typed single-writer composer draft mutation to an explicit [`DraftTarget`] (`R2-03`).
pub fn apply_draft_mutation_target(
    ui: &UiStore,
    target: DraftTarget,
    expected_version: Option<u64>,
    mutation: DraftMutation,
    dirty: &mut DirtyFlags,
) -> DraftMutationResult {
    let resolved_owner: Option<String> = match target {
        DraftTarget::Current => ui.model.borrow().active_composer_draft_key(),
        DraftTarget::LocalNewThread => None,
        DraftTarget::Thread(owner) => Some(owner),
    };
    let owner_ref = resolved_owner.as_deref();
    let draft_key = resolved_owner.clone().unwrap_or_default();

    // Shutdown seal guard: reject late business draft mutations once graceful exit has begun,
    // without touching `model`, `dirty_draft_owners`, or dispatching new `SaveDraft` commands
    // (internal `flush_all_dirty_drafts` and `DraftSaved` ack reception remain unaffected).
    if *ui.shutdown_closing.borrow() {
        let current_ver = ui.model.borrow().draft_version_for(owner_ref);
        let result = DraftMutationResult {
            draft_key,
            version: current_ver,
            applied: false,
            error: Some("应用正在退出，已封口拒绝新的草稿编辑".to_owned()),
        };
        ui.transient.borrow_mut().last_draft_mutation = Some(result.clone());
        dirty.transient = true;
        return result;
    }

    if let Some(expected) = expected_version {
        let current_ver = ui.model.borrow().draft_version_for(owner_ref);
        if current_ver != expected {
            let result = DraftMutationResult {
                draft_key,
                version: current_ver,
                applied: false,
                error: Some(format!(
                    "草稿版本已变化（期望 {expected}，当前 {current_ver}）"
                )),
            };
            ui.transient.borrow_mut().last_draft_mutation = Some(result.clone());
            dirty.transient = true;
            return result;
        }
    }

    let outcome: Result<Option<workbench_core::model::DraftPayload>, String> = {
        let mut model = ui.model.borrow_mut();
        match mutation {
            DraftMutation::SetText(text) => Ok(Some(model.set_draft_text(owner_ref, text))),
            DraftMutation::AttachReference(reference) => {
                Ok(model.attach_draft_reference(owner_ref, reference))
            }
            DraftMutation::RemoveReference(uri_or_id) => {
                Ok(model.remove_draft_reference(owner_ref, &uri_or_id))
            }
            DraftMutation::UpsertAnnotation(annotation) => {
                Ok(Some(model.upsert_draft_annotation(owner_ref, annotation)))
            }
            DraftMutation::UpdateAnnotationNote {
                annotation_id,
                note,
            } => Ok(model.update_draft_annotation_note(owner_ref, &annotation_id, note)),
            DraftMutation::RemoveAnnotation(annotation_id) => {
                Ok(model.remove_draft_annotation(owner_ref, &annotation_id))
            }
            DraftMutation::AttachImage(image) => {
                model.attach_draft_image(owner_ref, image).map(Some)
            }
            DraftMutation::RemoveImage(attachment_id) => {
                Ok(model.remove_draft_image(owner_ref, &attachment_id))
            }
            DraftMutation::AttachFile(file) => Ok(model.attach_draft_file(owner_ref, file)),
            DraftMutation::RemoveFile(path) => Ok(model.remove_draft_file(owner_ref, &path)),
            DraftMutation::ClearIfVersionMatches { expected_version } => {
                let cleared = model.clear_draft_if_version_matches(owner_ref, expected_version);
                if cleared {
                    Ok(Some(model.draft_payload_for(owner_ref)))
                } else {
                    Ok(None)
                }
            }
        }
    };

    let result = match outcome {
        Ok(Some(payload)) => {
            let ver = payload.version;
            let key = payload.draft_key.clone();
            // Prep-B: editing a draft invalidates any pending preflight review bound to its prior version.
            {
                let mut tr = ui.transient.borrow_mut();
                if tr
                    .pending_preflight_review
                    .as_ref()
                    .is_some_and(|p| p.draft_key == key && p.draft_version != ver)
                {
                    tr.pending_preflight_review = None;
                }
            }
            ui.mark_draft_dirty(key.clone(), ver);
            let _ = dispatch_core_command(ui, UiCommand::SaveDraft { payload });
            dirty.composer = true;
            DraftMutationResult {
                draft_key: key,
                version: ver,
                applied: true,
                error: None,
            }
        }
        Ok(None) => {
            let ver = ui.model.borrow().draft_version_for(owner_ref);
            DraftMutationResult {
                draft_key,
                version: ver,
                applied: false,
                error: None,
            }
        }
        Err(err) => {
            let ver = ui.model.borrow().draft_version_for(owner_ref);
            let id = ui.toast.borrow_mut().show(ToastTone::Warning, err.clone());
            ui.signals.toast_action.set(None);
            ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
            dirty.toast = true;
            DraftMutationResult {
                draft_key,
                version: ver,
                applied: false,
                error: Some(err),
            }
        }
    };

    ui.transient.borrow_mut().last_draft_mutation = Some(result.clone());
    dirty.transient = true;
    result
}

fn is_blocked_during_shutdown(intent: &UiIntent) -> bool {
    match intent {
        UiIntent::AttachReference { .. }
        | UiIntent::CiteBtwConclusion { .. }
        | UiIntent::SendDraft(_)
        | UiIntent::QueueDraft(_)
        | UiIntent::SteerDraft(_)
        | UiIntent::SteerOrQueue(_)
        | UiIntent::ResolveApproval(_)
        | UiIntent::SubmitQuestion(_)
        | UiIntent::SubmitRollbackEdit(_)
        | UiIntent::ForkFromMessage { .. }
        | UiIntent::SelectThread { .. }
        | UiIntent::NewThread { .. }
        | UiIntent::UpdatePreferencePatch(_)
        | UiIntent::UpdatePreferences(_)
        | UiIntent::SwitchSessionTab { .. }
        | UiIntent::CycleSessionTab { .. }
        | UiIntent::JumpSessionTab { .. }
        | UiIntent::CloseSessionTab { .. }
        | UiIntent::ReopenClosedTab => true,
        UiIntent::DispatchCore(cmd) => {
            !matches!(&**cmd, UiCommand::SaveDraft { .. } | UiCommand::Shutdown)
        }
        _ => false,
    }
}

/// Central intent handler owned by `205` — the sole write entry point for all 11 Stage 2 features.
pub fn handle_intent(ui: &UiStore, intent: UiIntent) {
    if *ui.shutdown_closing.borrow()
        && (matches!(intent, UiIntent::Custom { .. }) || is_blocked_during_shutdown(&intent))
    {
        if matches!(intent, UiIntent::SendDraft(_)) {
            let reason = "应用正在退出，已封口拒绝发送".to_owned();
            let _ = ui.record_submit_dispatch_receipt(SubmitDispatchOutcome::Rejected(reason));
        }
        return;
    }
    if let UiIntent::Custom {
        domain,
        action,
        payload,
    } = &intent
    {
        if *domain == "composer" && action == "finish_expired_create_verification" {
            let _ = finish_expired_pending_create_verification(ui);
        } else if *domain == "composer" && action == "acknowledge_unresolved_remote_creates" {
            let target = match payload.as_deref() {
                Some(raw) => parse_remote_workspace_payload(Some(raw)),
                None => current_remote_draft_workspace_target(ui),
            };
            if let Some((host_id, shared_workspace_id)) = target {
                let _ = acknowledge_unresolved_remote_creates(ui, &host_id, &shared_workspace_id);
            }
        } else if *domain == "commands" && action == "withdraw_queued_import" {
            let batch_seq = payload
                .as_deref()
                .and_then(|raw| raw.trim().parse::<u64>().ok())
                .or_else(|| ui.transient.borrow().pending_import_batches.back().copied());
            if let Some(seq) = batch_seq {
                let _ = withdraw_queued_import_batch(ui, seq);
            }
        } else if *domain == "cards" && action == "withdraw_queued_approval" {
            if let Some(raw) = payload.as_deref()
                && let Ok(val) = serde_json::from_str::<serde_json::Value>(raw)
                && let Some(obj) = val.as_object()
                && let (Some(thread_id), Some(interaction_id)) = (
                    obj.get("thread_id").and_then(|v| v.as_str()),
                    obj.get("interaction_id").and_then(|v| v.as_str()),
                )
            {
                let key = SharedInteractionKey {
                    host_id: obj
                        .get("host_id")
                        .and_then(|v| v.as_str())
                        .map(str::to_owned),
                    shared_workspace_id: obj
                        .get("shared_workspace_id")
                        .and_then(|v| v.as_str())
                        .map(str::to_owned),
                    thread_id: thread_id.to_owned(),
                    interaction_id: interaction_id.to_owned(),
                };
                let _ = withdraw_queued_approval(ui, &key);
            }
        }
        let _ = ui.intent_handlers.dispatch(ui, &intent);
        return;
    }

    let mut dirty = DirtyFlags::default();
    match &intent {
        UiIntent::SelectThread {
            host_id,
            shared_workspace_id,
            thread_id,
            target_seq,
        } => {
            // R2-06 / R-205h P2-2: reject authoritative removed/revoked remote hosts BEFORE
            // writing `latest_selection`, flushing drafts, or mutating recovery targets (startup
            // unknown `!paired_peers_authoritative` stays permitted).
            // R2-P2-02: evaluate remote create single-flight guard BEFORE mutating
            // `latest_selection`, `page_coordinator`, or `recovery_target` so a blocked
            // open never corrupts the active creation selection or recovery state!
            if let Some(host_id) = host_id {
                if !ui.is_remote_host_valid_for_open(host_id) {
                    return;
                }
                let _ = check_pending_thread_create_timeout(ui, Instant::now());
                if is_remote_open_blocked_by_pending_create(
                    ui,
                    host_id,
                    shared_workspace_id.as_deref(),
                ) {
                    let msg =
                        "该远端共享工作区正在创建新会话，请稍候完成后再打开其他远端会话".to_owned();
                    let id = ui.toast.borrow_mut().show(ToastTone::Warning, msg);
                    ui.signals.toast_action.set(None);
                    ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
                    dirty.toast = true;
                    ui.commit_dirty(&dirty);
                    return;
                }
            }
            // F2: flush dirty drafts before switching target so unconfirmed edits are saved.
            let _ = flush_all_dirty_drafts(ui);
            let _ = ui.invalidate_local_new_draft_permission();
            if ui.clear_pending_preflight_review() {
                dirty.transient = true;
            }
            let generation = ui.next_request_generation();
            let target_local_seq = if host_id.is_none() { *target_seq } else { None };
            *ui.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
                host_id: host_id.clone(),
                shared_workspace_id: shared_workspace_id.clone(),
                thread_id: thread_id.clone(),
                target_local_seq,
                generation,
            });
            ui.clear_reopening_remote_without_selection();
            // R2-04: switching active transcript invalidates in-flight/queued Transcript
            // pagination without disturbing LibraryInspector pagination.
            invalidate_page_consumer_and_pump(ui, PageConsumer::Transcript);
            // C01: switching to a local thread or opening/reopening a remote view drains any
            // previous remote pagination wait (Core RemoteViewManager only retains one active
            // remote view and drops silent success replies on switched/closed views).
            cancel_remote_pages_except(ui, None, true, "远端会话视图已切换或关闭，历史分页已取消");
            // F4 / R2-04 / R2-05: notify recovery coordinator immediately (preserving `target_seq`).
            if let Some(hid) = host_id {
                ui.notify_recovery_target(
                    None,
                    None,
                    Some((hid.clone(), thread_id.clone(), shared_workspace_id.clone())),
                );
            } else {
                ui.notify_recovery_target(Some(thread_id.clone()), *target_seq, None);
            }
            if let Some(host_id) = host_id {
                if ui.has_uncertain_remote_interaction(host_id, thread_id) {
                    let ticket = ui.next_reconcile_ticket();
                    ui.defer_remote_reconcile_ticket(host_id.clone(), thread_id.clone(), ticket);
                }
                let _ = dispatch_navigation_command(
                    ui,
                    UiCommand::OpenRemoteThread {
                        host_id: host_id.clone(),
                        thread_id: thread_id.clone(),
                        shared_workspace_id: shared_workspace_id.clone(),
                        tail_limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
                        stream_queue_capacity: None,
                    },
                );
            } else if let Some(seq) = target_seq {
                let _ = dispatch_navigation_command(
                    ui,
                    UiCommand::SelectThreadAtSeq {
                        thread_id: thread_id.clone(),
                        target_seq: *seq,
                        tail_limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
                    },
                );
            } else {
                let _ = dispatch_navigation_command(
                    ui,
                    UiCommand::SelectThread {
                        thread_id: thread_id.clone(),
                        tail_limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
                    },
                );
            }
        }
        UiIntent::NewThread {
            workspace_id,
            harness,
            host_id,
            shared_workspace_id,
        } => {
            let clean_host = host_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let clean_sw = shared_workspace_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);

            // P1-01: when explicitly switching harness (`harness = Some(target_h)`) on the SAME
            // remote new-thread draft `(hid, sw_id)`, validate remote capabilities and update
            // `(harness, model_id)` strictly IN PLACE without losing `(hid, sw_id)` or draft text.
            // When `harness` is `None`, always fall through to the full `NewThread` path so
            // `latest_selection` generation, pagination invalidation, and recovery target update
            // cleanly cancel any in-flight `OpenRemoteThread`.
            if let (Some(hid), Some(sw_id), Some(target_h)) =
                (clean_host.as_ref(), clean_sw.as_ref(), *harness)
            {
                enum RemoteInPlaceAction {
                    NotSameRemoteDraft,
                    Noop,
                    Unsupported(HarnessKind),
                    SwitchInPlace {
                        harness: HarnessKind,
                        model_id: Option<String>,
                    },
                }
                let action = {
                    let latest_is_same_remote_new = matches!(
                        ui.latest_selection.borrow().as_ref(),
                        Some(LatestSelectionTarget::NewThread {
                            host_id: Some(h),
                            shared_workspace_id: Some(s),
                            ..
                        }) if h == hid && s == sw_id
                    );
                    let model = ui.model.borrow();
                    let same_draft = latest_is_same_remote_new
                        && model.active_thread_id.is_none()
                        && model.active_remote_thread.is_none()
                        && model
                            .remote_new_thread_draft
                            .as_ref()
                            .is_some_and(|d| d.host_id == *hid && d.shared_workspace_id == *sw_id);
                    if !same_draft {
                        RemoteInPlaceAction::NotSameRemoteDraft
                    } else {
                        let cur_h = model
                            .remote_new_thread_draft
                            .as_ref()
                            .map(|d| d.harness)
                            .unwrap_or(target_h);
                        if cur_h == target_h {
                            RemoteInPlaceAction::Noop
                        } else if let Some(caps) =
                            model.remote_capabilities_for(hid, Some(sw_id.as_str()))
                            && caps.harnesses.contains(&target_h)
                        {
                            let aligned_model = caps
                                .models_by_harness
                                .get(&target_h)
                                .and_then(|list| list.first())
                                .cloned();
                            RemoteInPlaceAction::SwitchInPlace {
                                harness: target_h,
                                model_id: aligned_model,
                            }
                        } else {
                            RemoteInPlaceAction::Unsupported(target_h)
                        }
                    }
                };
                match action {
                    RemoteInPlaceAction::Noop => {
                        return;
                    }
                    RemoteInPlaceAction::Unsupported(target_h) => {
                        let msg = format!(
                            "远端共享工作区暂不支持 {} 引擎，已保留原远端目标与草稿",
                            target_h.label()
                        );
                        let id = ui.toast.borrow_mut().show(ToastTone::Warning, msg);
                        ui.signals.toast_action.set(None);
                        ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
                        dirty.toast = true;
                        ui.commit_dirty(&dirty);
                        return;
                    }
                    RemoteInPlaceAction::SwitchInPlace {
                        harness: target_h,
                        model_id,
                    } => {
                        let _ = ui.invalidate_local_new_draft_permission();
                        if ui.clear_pending_preflight_review() {
                            dirty.transient = true;
                        }
                        if let Some(ref mut draft) = ui.model.borrow_mut().remote_new_thread_draft {
                            draft.harness = target_h;
                            draft.model_id = model_id;
                        }
                        dirty.composer = true;
                        ui.commit_dirty(&dirty);
                        return;
                    }
                    RemoteInPlaceAction::NotSameRemoteDraft => {
                        // If a specific harness is requested for a brand-new remote draft and
                        // capabilities are already cached without that harness, reject cleanly.
                        let explicitly_disallowed = ui
                            .model
                            .borrow()
                            .remote_capabilities_for(hid, Some(sw_id.as_str()))
                            .is_some_and(|caps| !caps.harnesses.contains(&target_h));
                        if explicitly_disallowed {
                            let msg = format!(
                                "远端共享工作区暂不支持 {} 引擎，已阻止切换",
                                target_h.label()
                            );
                            let id = ui.toast.borrow_mut().show(ToastTone::Warning, msg);
                            ui.signals.toast_action.set(None);
                            ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
                            dirty.toast = true;
                            ui.commit_dirty(&dirty);
                            return;
                        }
                    }
                }
            }

            let _ = flush_all_dirty_drafts(ui);
            let _ = ui.invalidate_local_new_draft_permission();
            if ui.clear_pending_preflight_review() {
                dirty.transient = true;
            }
            let generation = ui.next_request_generation();
            *ui.latest_selection.borrow_mut() = Some(LatestSelectionTarget::NewThread {
                generation,
                host_id: clean_host.clone(),
                shared_workspace_id: clean_sw.clone(),
            });
            ui.clear_reopening_remote_without_selection();
            // R2-03 / R2-05 / R2-04: invalidate Transcript pagination BEFORE cancelling stale
            // thread recovery reload so `recovery_target_hook` never promotes a deferred page for
            // the old session during the transition to blank NewThread.
            invalidate_page_consumer_and_pump(ui, PageConsumer::Transcript);
            cancel_remote_pages_except(ui, None, true, "远端会话视图已切换或关闭，历史分页已取消");
            ui.notify_recovery_target(None, None, None);
            {
                let mut model = ui.model.borrow_mut();
                if let (Some(hid), Some(sw_id)) = (clean_host, clean_sw) {
                    model.start_remote_new_thread_draft(hid.clone(), sw_id.clone(), None);
                    if let Some(h) = harness {
                        let aligned_model = model
                            .remote_capabilities_for(&hid, Some(sw_id.as_str()))
                            .and_then(|caps| caps.models_by_harness.get(h))
                            .and_then(|list| list.first())
                            .cloned();
                        if let Some(ref mut draft) = model.remote_new_thread_draft {
                            draft.harness = *h;
                            if aligned_model.is_some() {
                                draft.model_id = aligned_model;
                            }
                        }
                    }
                } else {
                    let _ = model.clear_remote_new_thread_draft();
                    if let Some(ws) = workspace_id {
                        model.active_workspace_id = ws.clone();
                    }
                    if let Some(h) = harness {
                        model.set_new_thread_harness(*h);
                    }
                    model.active_thread_id = None;
                    let _ = model.close_active_remote_thread();
                }
            }
            dirty.active_thread_changed = true;
            dirty.composer = true;
            dirty.sidebar = true;
            dirty.session_tabs = true;
        }
        UiIntent::SearchThreads {
            consumer,
            query,
            inbox_only,
            page,
            page_size,
        } => {
            enqueue_or_dispatch_search(
                ui,
                *consumer,
                query.clone(),
                *inbox_only,
                *page,
                *page_size,
            );
        }
        UiIntent::LoadOlderTranscript {
            consumer,
            thread_id,
            before_seq,
            limit,
        } => {
            enqueue_or_dispatch_page(
                ui,
                *consumer,
                None,
                thread_id.clone(),
                PageDirection::Older,
                *before_seq,
                *limit,
                None,
            );
        }
        UiIntent::LoadNewerTranscript {
            consumer,
            thread_id,
            after_seq,
            limit,
        } => {
            enqueue_or_dispatch_page(
                ui,
                *consumer,
                None,
                thread_id.clone(),
                PageDirection::Newer,
                *after_seq,
                *limit,
                None,
            );
        }
        UiIntent::OpenNewThreadMenu => {
            {
                let mut overlays = ui.overlays.borrow_mut();
                overlays.new_thread_menu_open = true;
                overlays.add_workspace_menu_open = false;
                overlays.workspace_quick_menu_open = false;
                overlays.header_more_menu_open = false;
                overlays.composer_menu_open = false;
            }
            dirty.overlay = true;
            let _ = ui.intent_handlers.dispatch(ui, &intent);
        }
        UiIntent::OpenWorkspacePicker => {
            {
                let mut overlays = ui.overlays.borrow_mut();
                overlays.add_workspace_menu_open = true;
                overlays.new_thread_menu_open = false;
            }
            dirty.overlay = true;
            let _ = ui.intent_handlers.dispatch(ui, &intent);
        }
        UiIntent::MutateDraft {
            target_owner,
            expected_version,
            mutation,
        } => {
            let _ = apply_draft_mutation(
                ui,
                target_owner.as_deref(),
                *expected_version,
                mutation.clone(),
                &mut dirty,
            );
        }
        UiIntent::FlushDirtyDrafts => {
            let _ = flush_all_dirty_drafts(ui);
        }
        UiIntent::SendDraft(payload) => {
            handle_submit_draft(ui, payload.clone(), &mut dirty);
        }
        UiIntent::QueueDraft(payload) => {
            // F2: route to 208 queue handler if registered; if dispatched directly, force Queued
            // submit_source so receipts never clear live composer edits.
            if !ui.intent_handlers.dispatch(ui, &intent) {
                let mut queued_payload = payload.clone();
                if !queued_payload.submit_source.is_queued() {
                    queued_payload.submit_source = DraftSubmitSource::Queued {
                        queue_item_id: format!("q-{}", ui.next_reveal_request_id()),
                    };
                }
                handle_submit_draft(ui, queued_payload, &mut dirty);
            }
        }
        UiIntent::SteerDraft(payload) | UiIntent::SteerOrQueue(payload) => {
            if !ui.intent_handlers.dispatch(ui, &intent) {
                let mut steer_payload = payload.clone();
                if matches!(steer_payload.submit_source, DraftSubmitSource::Direct) {
                    steer_payload.submit_source = DraftSubmitSource::Steer;
                }
                handle_submit_draft(ui, steer_payload, &mut dirty);
            }
        }
        UiIntent::AttachReference {
            target_thread_id,
            reference,
        } => {
            let _ = apply_draft_mutation(
                ui,
                target_thread_id.as_deref(),
                None,
                DraftMutation::AttachReference(reference.clone()),
                &mut dirty,
            );
        }
        UiIntent::OpenRightRoute(route) => {
            // P2-07: switching the right panel away from Library invalidates in-flight
            // `LibraryInspector` page requests so stale inspector pages cannot backfill later.
            let prev_route = ui.signals.right_panel_route.get_untracked();
            if matches!(prev_route, RightPanelRoute::Files(FilesSubTab::Library))
                && !matches!(route, RightPanelRoute::Files(FilesSubTab::Library))
            {
                invalidate_page_consumer_and_pump(ui, PageConsumer::LibraryInspector);
            }
            // F7 / Prep-C: preserve explicit user intent across all breakpoints (680 <-> 760 <-> 1280).
            let vw = ui.signals.viewport_width.get_untracked();
            let vh = ui.signals.viewport_height.get_untracked();
            let visible = {
                let mut layout = ui.layout.borrow_mut();
                layout.right_panel_tab = route.tab();
                open_right_panel_with_intent(&mut layout, vw, vh)
            };
            batch(|| {
                if vw < NARROW_DRAWER_BREAKPOINT {
                    ui.signals.narrow_sidebar_drawer_open.set(false);
                }
                ui.signals.right_panel_route.set(*route);
                ui.signals.right_panel_open.set(visible);
            });
            dirty.workspace = true;
        }
        UiIntent::CloseRightPanel => {
            invalidate_page_consumer_and_pump(ui, PageConsumer::LibraryInspector);
            let vw = ui.signals.viewport_width.get_untracked();
            let vh = ui.signals.viewport_height.get_untracked();
            let visible = {
                let mut layout = ui.layout.borrow_mut();
                close_right_panel_with_intent(&mut layout, vw, vh)
            };
            ui.signals.right_panel_open.set(visible);
            dirty.workspace = true;
        }
        UiIntent::ToggleSidebar => {
            let vw = ui.signals.viewport_width.get_untracked();
            if vw < NARROW_DRAWER_BREAKPOINT {
                // Prep-C: in narrow 640-759 DIP mode, toggle the unclipped full-window sidebar
                // overlay drawer for `206` (and close overlapping right drawer when opening).
                let next_open = !ui.signals.narrow_sidebar_drawer_open.get_untracked();
                if next_open {
                    invalidate_page_consumer_and_pump(ui, PageConsumer::LibraryInspector);
                    let vh = ui.signals.viewport_height.get_untracked();
                    let right_vis = {
                        let mut layout = ui.layout.borrow_mut();
                        close_right_panel_with_intent(&mut layout, vw, vh)
                    };
                    batch(|| {
                        ui.signals.right_panel_open.set(right_vis);
                        ui.signals.narrow_sidebar_drawer_open.set(true);
                    });
                } else {
                    ui.signals.narrow_sidebar_drawer_open.set(false);
                }
                dirty.overlay = true;
            } else {
                let collapsed = !ui.signals.sidebar_collapsed.get_untracked();
                ui.layout.borrow_mut().sidebar_user_open = !collapsed;
                batch(|| {
                    ui.signals.sidebar_collapsed.set(collapsed);
                    ui.signals.narrow_sidebar_drawer_open.set(false);
                });
            }
            dirty.sidebar = true;
        }
        UiIntent::OpenSettings(section) => {
            // F6: NEVER optimistically call `finish_open(true, true)` before window mount;
            // if a live `WindowRef` exists, restore/show/focus it directly!
            let action = ui
                .settings_coordinator
                .borrow_mut()
                .request_open(Some(*section));
            match action {
                SettingsOpenAction::FocusAndSwitch(target) => {
                    ui.signals.settings_section.set(target);
                    if let Some(win) = ui.settings_window_ref.borrow().as_ref() {
                        win.restore();
                        win.show();
                        win.focus();
                    } else {
                        ui.signals.settings_open.set(true);
                    }
                }
                SettingsOpenAction::CoalescedInFlight(target)
                | SettingsOpenAction::SpawnWindow(target) => {
                    batch(|| {
                        ui.signals.settings_section.set(target);
                        ui.signals.settings_open.set(true);
                    });
                }
            }
            dirty.settings = true;
        }
        UiIntent::CloseSettings => {
            ui.signals.settings_open.set(false);
            *ui.settings_window_ref.borrow_mut() = None;
            ui.settings_coordinator.borrow_mut().on_closed();
            dirty.settings = true;
        }
        UiIntent::OpenPalette { initial_query } => {
            let mut overlays = ui.overlays.borrow_mut();
            overlays.palette_open = true;
            overlays.palette_initial_query = initial_query.clone();
            dirty.overlay = true;
        }
        UiIntent::ClosePalette => {
            {
                let mut overlays = ui.overlays.borrow_mut();
                overlays.palette_open = false;
                overlays.palette_initial_query = None;
            }
            // R2-04: closing palette immediately invalidates its search generation and cancels
            // any unaccepted queued Palette search so late replies cannot backfill after reopen.
            invalidate_search_consumer_and_pump(ui, SearchConsumer::Palette);
            {
                let mut tr = ui.transient.borrow_mut();
                tr.palette_search_results = None;
                tr.palette_search_error = None;
            }
            dirty.overlay = true;
            dirty.transient = true;
        }
        UiIntent::OpenImportModal => {
            ui.overlays.borrow_mut().import_sessions_open = true;
            dirty.overlay = true;
        }
        UiIntent::CloseImportModal => {
            ui.overlays.borrow_mut().import_sessions_open = false;
            dirty.overlay = true;
        }
        UiIntent::DismissOverlay(target) => {
            if matches!(target, OverlayDismissTarget::ResponsiveDrawer) {
                invalidate_page_consumer_and_pump(ui, PageConsumer::LibraryInspector);
                let vw = ui.signals.viewport_width.get_untracked();
                let vh = ui.signals.viewport_height.get_untracked();
                let visible = {
                    let mut layout = ui.layout.borrow_mut();
                    close_right_panel_with_intent(&mut layout, vw, vh)
                };
                ui.signals.right_panel_open.set(visible);
                dirty.workspace = true;
            } else if matches!(target, OverlayDismissTarget::NarrowSidebarDrawer) {
                ui.signals.narrow_sidebar_drawer_open.set(false);
            } else {
                let mut closed_palette = false;
                {
                    let mut overlays = ui.overlays.borrow_mut();
                    match target {
                        OverlayDismissTarget::CommandPalette => {
                            overlays.palette_open = false;
                            overlays.palette_initial_query = None;
                            closed_palette = true;
                        }
                        OverlayDismissTarget::ImportSessionsModal => {
                            overlays.import_sessions_open = false;
                        }
                        OverlayDismissTarget::Lightbox => {
                            overlays.lightbox_open = false;
                        }
                        OverlayDismissTarget::ScratchpadConflict => {
                            overlays.scratchpad_conflict_open = false;
                        }
                        OverlayDismissTarget::MentionMenu => overlays.mention_menu_open = false,
                        OverlayDismissTarget::SlashMenu => overlays.slash_menu_open = false,
                        OverlayDismissTarget::HeaderMoreMenu => {
                            overlays.header_more_menu_open = false
                        }
                        OverlayDismissTarget::WorkspaceQuickMenu => {
                            overlays.workspace_quick_menu_open = false
                        }
                        OverlayDismissTarget::NewThreadMenu => {
                            overlays.new_thread_menu_open = false
                        }
                        OverlayDismissTarget::AddWorkspaceMenu => {
                            overlays.add_workspace_menu_open = false
                        }
                        OverlayDismissTarget::WorkspaceContextMenu => {
                            overlays.workspace_context_menu_open = false
                        }
                        OverlayDismissTarget::ThreadContextMenu => {
                            overlays.thread_context_menu_open = false
                        }
                        OverlayDismissTarget::ComposerMenu => overlays.composer_menu_open = false,
                        OverlayDismissTarget::DangerousConfirm => {
                            overlays.dangerous_confirm_open = false
                        }
                        OverlayDismissTarget::SlashTemplateModal => {
                            overlays.slash_template_modal_open = false
                        }
                        OverlayDismissTarget::PeerManagerModal => {
                            overlays.peer_manager_open = false
                        }
                        OverlayDismissTarget::AnnotationPopover => {
                            overlays.annotation_popover_open = false
                        }
                        OverlayDismissTarget::ResponsiveDrawer
                        | OverlayDismissTarget::NarrowSidebarDrawer => unreachable!(),
                    }
                }
                if closed_palette {
                    invalidate_search_consumer_and_pump(ui, SearchConsumer::Palette);
                    {
                        let mut tr = ui.transient.borrow_mut();
                        tr.palette_search_results = None;
                        tr.palette_search_error = None;
                    }
                    dirty.transient = true;
                }
            }
            dirty.overlay = true;
            let _ = ui.intent_handlers.dispatch(ui, &intent);
        }
        UiIntent::ClearSelection => {
            ui.overlays.borrow_mut().has_clearable_selection = false;
            dirty.overlay = true;
            let _ = ui.intent_handlers.dispatch(ui, &intent);
        }
        UiIntent::SwitchSessionTab { tab_key } => {
            if switch_to_session_tab_key(ui, tab_key) {
                dirty.session_tabs = true;
            }
        }
        UiIntent::CycleSessionTab { reverse } => {
            let next = ui.session_tabs.borrow_mut().cycle_tab(*reverse);
            if let Some(tab_key) = next {
                if switch_to_session_tab_key(ui, &tab_key) {
                    dirty.session_tabs = true;
                } else {
                    let prefs = ui.preferences.get_untracked();
                    ui.session_tabs.borrow_mut().sync_from_preferences(&prefs);
                }
            }
        }
        UiIntent::JumpSessionTab { one_based } => {
            let next = ui.session_tabs.borrow_mut().jump_to_shortcut(*one_based);
            if let Some(tab_key) = next {
                if switch_to_session_tab_key(ui, &tab_key) {
                    dirty.session_tabs = true;
                } else {
                    let prefs = ui.preferences.get_untracked();
                    ui.session_tabs.borrow_mut().sync_from_preferences(&prefs);
                }
            }
        }
        UiIntent::CloseSessionTab { tab_key } => {
            let next_active = ui.close_session_tab_authoritative(tab_key);
            if let Some(next_key) = next_active.as_deref() {
                dispatch_select_for_tab_key(ui, next_key);
            }
            let id =
                ui.toast
                    .borrow_mut()
                    .show_with_action(ToastTone::Info, "已关闭会话标签页", "撤销");
            ui.signals
                .toast_action
                .set(Some(ToastActionIntent::ReopenClosedTab));
            ui.schedule_toast_expiry(id, TOAST_ACTION_DURATION);
            dirty.session_tabs = true;
            dirty.toast = true;
        }
        UiIntent::ReopenClosedTab => {
            let (restored, changed) = ui.reopen_closed_session_tab_authoritative_with_change();
            if let Some(restored) = restored {
                dispatch_select_for_tab_key(ui, &restored);
            }
            if changed {
                dirty.session_tabs = true;
            }
        }
        UiIntent::StepF6Region { reverse } => {
            let has_active_thread = !ui.signals.active_thread.get_untracked().is_empty_state();
            let right_visible = ui.signals.right_panel_open.get_untracked();
            let visible = collect_visible_f6_regions(true, has_active_thread, right_visible);
            let current = ui.signals.active_focus_region.get_untracked();
            let next = cycle_f6_region(&visible, current, *reverse);
            ui.signals.active_focus_region.set(next);
            // F7: invoke registered real focus consumer for the active landmark.
            if let Some(region) = next {
                let _ = ui.focus_consumers.focus_region(region);
            }
            let _ = ui.intent_handlers.dispatch(ui, &intent);
        }
        UiIntent::TriggerSelectionAction(_) => {
            let _ = ui.intent_handlers.dispatch(ui, &intent);
        }
        UiIntent::ResolveApproval(decision) => {
            let key = SharedInteractionKey {
                host_id: decision.host_id.clone(),
                shared_workspace_id: decision.shared_workspace_id.clone(),
                thread_id: decision.thread_id.clone(),
                interaction_id: decision.interaction_id.clone(),
            };
            let Some(attempt_seq) = ui.begin_interaction_submission_with_token(key.clone()) else {
                let _ = ui.record_approval_dispatch_receipt(
                    key,
                    ApprovalDispatchOutcome::Rejected("审批提交中".to_owned()),
                );
                dirty.transient = true;
                ui.commit_dirty(&dirty);
                return;
            };
            let cmd = build_approval_command(decision.clone());
            // E06: serialize remote interaction writes per `(host_id, thread_id)` so at most one
            // `ResolveRemoteInteraction` is ever in flight on Core per remote thread.
            if let Some(ref host_id) = key.host_id
                && ui.has_pending_remote_interaction_for(host_id, &key.thread_id)
            {
                ui.enqueue_serialized_remote_interaction(
                    host_id.clone(),
                    key.thread_id.clone(),
                    key.clone(),
                    attempt_seq,
                    cmd,
                );
                let _ = ui.record_approval_dispatch_receipt(
                    key,
                    ApprovalDispatchOutcome::QueuedBackpressure,
                );
            } else {
                match dispatch_core_command_with_attempt(ui, cmd, Some(attempt_seq), None) {
                    Ok(SendDisposition::Queued | SendDisposition::Coalesced) => {
                        ui.mark_interaction_attempt_accepted(key.clone(), attempt_seq);
                        let _ = ui.record_approval_dispatch_receipt(
                            key,
                            ApprovalDispatchOutcome::Accepted,
                        );
                    }
                    Err(CommandSendError::Backpressure { .. }) => {
                        let _ = ui.record_approval_dispatch_receipt(
                            key,
                            ApprovalDispatchOutcome::QueuedBackpressure,
                        );
                    }
                    Err(CommandSendError::Disconnected) => {
                        let reason = "后台核心通道已断开，审批未送达，请重连后重试".to_owned();
                        let _ =
                            ui.fail_interaction_submission_if_attempt(&key, attempt_seq, reason);
                        let _ = ui.record_approval_dispatch_receipt(
                            key,
                            ApprovalDispatchOutcome::Disconnected,
                        );
                    }
                }
            }
            dirty.workspace = true;
            dirty.transient = true;
        }
        UiIntent::SubmitQuestion(submission) => {
            let key = SharedInteractionKey {
                host_id: submission.host_id.clone(),
                shared_workspace_id: submission.shared_workspace_id.clone(),
                thread_id: submission.thread_id.clone(),
                interaction_id: submission.interaction_id.clone(),
            };
            let Some(attempt_seq) =
                ui.begin_interaction_submission_typed(key.clone(), SharedInteractionKind::Question)
            else {
                let _ = ui.record_approval_dispatch_receipt(
                    key,
                    ApprovalDispatchOutcome::Rejected("问答提交中".to_owned()),
                );
                dirty.transient = true;
                ui.commit_dirty(&dirty);
                return;
            };
            let cmd = build_question_command(submission.clone());
            // E06: serialize remote interaction writes per `(host_id, thread_id)`.
            if let Some(ref host_id) = key.host_id
                && ui.has_pending_remote_interaction_for(host_id, &key.thread_id)
            {
                ui.enqueue_serialized_remote_interaction(
                    host_id.clone(),
                    key.thread_id.clone(),
                    key.clone(),
                    attempt_seq,
                    cmd,
                );
                let _ = ui.record_approval_dispatch_receipt(
                    key,
                    ApprovalDispatchOutcome::QueuedBackpressure,
                );
            } else {
                match dispatch_core_command_with_attempt(ui, cmd, Some(attempt_seq), None) {
                    Ok(SendDisposition::Queued | SendDisposition::Coalesced) => {
                        ui.mark_interaction_attempt_accepted(key.clone(), attempt_seq);
                        let _ = ui.record_approval_dispatch_receipt(
                            key,
                            ApprovalDispatchOutcome::Accepted,
                        );
                    }
                    Err(CommandSendError::Backpressure { .. }) => {
                        let _ = ui.record_approval_dispatch_receipt(
                            key,
                            ApprovalDispatchOutcome::QueuedBackpressure,
                        );
                    }
                    Err(CommandSendError::Disconnected) => {
                        let reason = "后台核心通道已断开，问答未送达，请重连后重试".to_owned();
                        let _ =
                            ui.fail_interaction_submission_if_attempt(&key, attempt_seq, reason);
                        let _ = ui.record_approval_dispatch_receipt(
                            key,
                            ApprovalDispatchOutcome::Disconnected,
                        );
                    }
                }
            }
            dirty.workspace = true;
            dirty.transient = true;
        }
        UiIntent::SubmitRollbackEdit(payload) => {
            let _ = dispatch_core_command(
                ui,
                UiCommand::EditAndRerunAgyMessage {
                    thread_id: payload.thread_id.clone(),
                    item_id: payload.item_id.clone(),
                    new_content: payload.new_content.clone(),
                },
            );
        }
        UiIntent::ForkFromMessage {
            source_thread_id,
            fork_from_item_seq,
            fork_from_item_id,
            remote_host_id,
        } => {
            let _ = dispatch_core_command(
                ui,
                UiCommand::ForkThread {
                    source_thread_id: source_thread_id.clone(),
                    fork_from_item_seq: *fork_from_item_seq,
                    fork_from_item_id: fork_from_item_id.clone(),
                    remote_host_id: remote_host_id.clone(),
                },
            );
        }
        UiIntent::RevealAnnotation {
            host_id,
            thread_id,
            item_id,
            annotation_id,
        } => {
            let request = RevealAnnotationRequest {
                request_id: ui.next_reveal_request_id(),
                host_id: host_id.clone(),
                thread_id: thread_id.clone(),
                item_id: item_id.clone(),
                annotation_id: annotation_id.clone(),
            };
            ui.signals.pending_reveal_annotation.set(Some(request));
            dirty.workspace = true;
            let _ = ui.intent_handlers.dispatch(ui, &intent);
        }
        UiIntent::CiteBtwConclusion {
            thread_id,
            conclusion_markdown,
        } => {
            let target_id = thread_id
                .clone()
                .or_else(|| ui.model.borrow().active_composer_draft_key());
            let next_text = {
                let model = ui.model.borrow();
                let mut text = model.draft_payload_for(target_id.as_deref()).text;
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push_str("\n\n");
                }
                text.push_str(conclusion_markdown);
                text
            };
            let _ = apply_draft_mutation(
                ui,
                target_id.as_deref(),
                None,
                DraftMutation::SetText(next_text),
                &mut dirty,
            );
        }
        UiIntent::UpdatePreferencePatch(patch) => {
            apply_preference_patch(ui, patch.clone(), &mut dirty);
        }
        UiIntent::SetThemeMode(mode) => {
            // F6: single source of truth updating both `tokens.rs` revision & `UiStore::theme_mode`.
            apply_theme_mode(*mode);
            ui.signals.theme_mode.set(*mode);
            dirty.settings = true;
        }
        UiIntent::UpdatePreferences(prefs) => {
            let prev_watchdog = ui.preferences.get_untracked().watchdog_config();
            let next_prefs = (**prefs).clone();
            let next_watchdog = next_prefs.watchdog_config();
            // P2-14: preserve authoritative `session_tabs` and `session_tab_active` so an older
            // Settings `UiPreferences` snapshot can never roll back concurrently opened/closed tabs.
            update_ui_preferences(|slot| {
                let keep_tabs = slot.session_tabs.clone();
                let keep_active = slot.session_tab_active.clone();
                *slot = next_prefs.clone();
                slot.session_tabs = keep_tabs;
                slot.session_tab_active = keep_active;
            });
            let synced = ui.sync_preferences_from_authoritative();
            ui.session_tabs.borrow_mut().sync_from_preferences(&synced);
            if prev_watchdog != next_watchdog {
                let _ = dispatch_core_command(
                    ui,
                    UiCommand::SetWatchdogConfig {
                        config: next_watchdog,
                    },
                );
            }
            dirty.settings = true;
            dirty.session_tabs = true;
            dirty.composer = true;
        }
        UiIntent::ToggleBackgroundMode => {
            let next_enabled = !ui.signals.background_host_mode.get_untracked();
            let hidden = ui.signals.main_window_hidden.get_untracked();
            let explicit_exit = *ui.explicit_exit_requested.borrow();
            clear_cli_lifecycle_override();
            *ui.lifecycle_mode_explicit.borrow_mut() = false;
            ui.model.borrow_mut().set_background_host_mode(next_enabled);

            // F1 (1002): when disabling BackgroundHost while the main window is hidden (and not
            // explicitly quitting), restore/reopen & focus the main window FIRST before the App
            // root's reactive tray effect removes the tray icon (prevents windowless zombie).
            if !next_enabled && hidden && !explicit_exit {
                batch(|| {
                    ui.signals.main_window_hidden.set(false);
                    ui.signals.workbench_open.set(true);
                    ui.signals.background_host_mode.set(false);
                });
                if let Some(restore) = ui.restore_workbench_hook.borrow().clone() {
                    restore();
                }
            } else {
                ui.signals.background_host_mode.set(next_enabled);
            }

            let _ = dispatch_core_command(
                ui,
                UiCommand::SetBackgroundHostMode {
                    enabled: next_enabled,
                },
            );
            dirty.settings = true;
        }
        UiIntent::ExplicitQuit => {
            *ui.explicit_exit_requested.borrow_mut() = true;
            // R2-01: keep App root, windows, event pump, and receipt waiters intact during the
            // 250ms DraftSaved window; `emit_single_quit` closes windows and emits the sole Quit
            // only after draft confirmation/failure + tray withdrawal + `shutdown_core()`.
            begin_graceful_quit(ui, true);
            return;
        }
        UiIntent::RetryExhaustedCommands => {
            let _ = retry_exhausted_commands(ui);
        }
        UiIntent::CancelBackpressuredCommand { index } => {
            let (removed, _) = if has_live_command_transport(ui) {
                cancel_exhausted_command_with(ui, *index, |cmd| try_send_to_transport(ui, cmd))
            } else {
                let (removed, import_ordinal) = {
                    let mut list = ui.exhausted_backpressure.borrow_mut();
                    if *index < list.len() {
                        let ord = list[..*index]
                            .iter()
                            .filter(|e| matches!(e.command, UiCommand::ImportLocalSessions { .. }))
                            .count();
                        let entry = list.remove(*index);
                        let is_imp = matches!(entry.command, UiCommand::ImportLocalSessions { .. });
                        (Some(entry), is_imp.then_some(ord))
                    } else {
                        (None, None)
                    }
                };
                if let Some(ref entry) = removed {
                    if let Some(cid) = entry.pending_create_id {
                        clear_pending_create_if_matches(ui, cid);
                    }
                    release_terminal_command_locks(
                        ui,
                        &entry.command,
                        import_ordinal,
                        "命令背压队列已取消，未送达后台核心",
                    );
                }
                (removed.is_some(), 0)
            };
            if removed {
                dirty.exhausted_commands = true;
            }
        }
        UiIntent::DismissToast => {
            if ui.toast.borrow_mut().dismiss() {
                ui.signals.toast_action.set(None);
                dirty.toast = true;
            }
        }
        UiIntent::InvokeToastAction => {
            let action = ui.signals.toast_action.get_untracked();
            let _ = ui.toast.borrow_mut().dismiss();
            ui.signals.toast_action.set(None);
            dirty.toast = true;
            ui.commit_dirty(&dirty);
            if let Some(act) = action {
                match act {
                    ToastActionIntent::ReopenClosedTab => {
                        handle_intent(ui, UiIntent::ReopenClosedTab);
                    }
                    ToastActionIntent::RetryBackpressuredCommands => {
                        let _ = retry_exhausted_commands(ui);
                    }
                    ToastActionIntent::Custom { domain, action } => {
                        handle_intent(
                            ui,
                            UiIntent::Custom {
                                domain,
                                action,
                                payload: None,
                            },
                        );
                    }
                }
            }
            return;
        }
        UiIntent::OpenWorkspaceInOs { open_terminal } => {
            let path = {
                let model = ui.model.borrow();
                model
                    .active_thread_workspace()
                    .or_else(|| model.active_workspace())
                    .map(|ws| ws.path.clone())
            };
            if let Some(raw_path) = path {
                let res = if *open_terminal {
                    open_workspace_terminal(&raw_path)
                } else {
                    open_workspace_folder(&raw_path)
                };
                if let Err(err) = res {
                    let id = ui.toast.borrow_mut().show(ToastTone::Error, err);
                    ui.signals.toast_action.set(None);
                    ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
                    dirty.toast = true;
                }
            }
        }
        UiIntent::DispatchCore(cmd) => match &**cmd {
            // R2-04: route raw `SearchThreads` through `SearchCoordinatorState` (never bypass).
            UiCommand::SearchThreads {
                query,
                inbox_only,
                page,
                page_size,
            } => {
                enqueue_or_dispatch_search(
                    ui,
                    SearchConsumer::Sidebar,
                    query.clone(),
                    *inbox_only,
                    *page,
                    *page_size,
                );
            }
            // R2-04 / P2-07: route ALL transcript pagination commands (including raw DispatchCore
            // `LoadOlderTranscriptPage`, `LoadNewerTranscriptPage`, and `LoadTranscriptUntilSeq`)
            // through `PageCoordinatorState` so nothing can bypass single-flight consumer isolation.
            UiCommand::LoadTranscriptUntilSeq {
                thread_id,
                target_seq,
                before_seq,
            } => {
                enqueue_or_dispatch_page(
                    ui,
                    PageConsumer::Transcript,
                    None,
                    thread_id.clone(),
                    PageDirection::Older,
                    *before_seq,
                    DEFAULT_TRANSCRIPT_PAGE_SIZE,
                    Some(*target_seq),
                );
            }
            UiCommand::LoadOlderTranscriptPage {
                thread_id,
                before_seq,
                limit,
            } => {
                enqueue_or_dispatch_page(
                    ui,
                    PageConsumer::Transcript,
                    None,
                    thread_id.clone(),
                    PageDirection::Older,
                    *before_seq,
                    *limit,
                    None,
                );
            }
            UiCommand::LoadNewerTranscriptPage {
                thread_id,
                after_seq,
                limit,
            } => {
                enqueue_or_dispatch_page(
                    ui,
                    PageConsumer::Transcript,
                    None,
                    thread_id.clone(),
                    PageDirection::Newer,
                    *after_seq,
                    *limit,
                    None,
                );
            }
            UiCommand::LoadRemoteTranscriptPage {
                host_id,
                shared_workspace_id,
                thread_id,
                before_seq,
                after_seq,
                limit,
            } => {
                enqueue_or_dispatch_remote_page(
                    ui,
                    host_id.clone(),
                    shared_workspace_id.clone(),
                    thread_id.clone(),
                    *before_seq,
                    *after_seq,
                    *limit,
                );
            }
            UiCommand::SelectThread { .. } | UiCommand::SelectThreadAtSeq { .. } => {
                let _ = ui.invalidate_local_new_draft_permission();
                cancel_remote_pages_except(
                    ui,
                    None,
                    true,
                    "远端会话视图已切换或关闭，历史分页已取消",
                );
                let _ = dispatch_navigation_command(ui, (**cmd).clone());
            }
            UiCommand::OpenRemoteThread {
                host_id,
                shared_workspace_id,
                ..
            } => {
                let _ = check_pending_thread_create_timeout(ui, Instant::now());
                if is_remote_open_blocked_by_pending_create(
                    ui,
                    host_id,
                    shared_workspace_id.as_deref(),
                ) {
                    let msg =
                        "该远端共享工作区正在创建新会话，请稍候完成后再打开其他远端会话".to_owned();
                    let id = ui.toast.borrow_mut().show(ToastTone::Warning, msg);
                    ui.signals.toast_action.set(None);
                    ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
                    dirty.toast = true;
                } else {
                    let _ = ui.invalidate_local_new_draft_permission();
                    cancel_remote_pages_except(
                        ui,
                        None,
                        true,
                        "远端会话视图已切换或关闭，历史分页已取消",
                    );
                    let _ = dispatch_navigation_command(ui, (**cmd).clone());
                }
            }
            UiCommand::CloseRemoteThread => {
                let _ = ui.invalidate_local_new_draft_permission();
                cancel_remote_pages_except(
                    ui,
                    None,
                    true,
                    "远端会话视图已切换或关闭，历史分页已取消",
                );
                let _ = dispatch_core_command(ui, (**cmd).clone());
            }
            UiCommand::ImportLocalSessions { items, .. } => {
                let batch_seq = ui.allocate_import_dispatch_seq();
                match dispatch_core_command_with_attempt(ui, (**cmd).clone(), None, Some(batch_seq))
                {
                    Ok(SendDisposition::Queued | SendDisposition::Coalesced) => {
                        ui.mark_import_batch_accepted_with_items(batch_seq, items);
                        let _ = ui.record_import_dispatch_receipt_with_seq(
                            batch_seq,
                            ImportDispatchOutcome::Accepted,
                        );
                    }
                    Err(CommandSendError::Backpressure { .. }) => {
                        let _ = ui.record_import_dispatch_receipt_with_seq(
                            batch_seq,
                            ImportDispatchOutcome::QueuedBackpressure,
                        );
                    }
                    Err(CommandSendError::Disconnected) => {
                        let _ = ui.record_import_dispatch_receipt_with_seq(
                            batch_seq,
                            ImportDispatchOutcome::Disconnected,
                        );
                        ui.record_import_terminal_failure(
                            batch_seq,
                            "后台核心通道已断开，导入请求未送达，请重连后重试".to_owned(),
                        );
                        dirty.overlay = true;
                    }
                }
                dirty.transient = true;
            }
            UiCommand::MarkChangesRead { thread_id } => {
                let prev_unread = ui
                    .model
                    .borrow()
                    .threads
                    .iter()
                    .find(|t| t.id == *thread_id)
                    .map(|t| t.has_unread_changes)
                    .unwrap_or(false);
                let changed = ui.model.borrow_mut().mark_thread_changes_read(thread_id);
                let res = dispatch_core_command(ui, (**cmd).clone());
                if matches!(res, Err(CommandSendError::Disconnected)) && changed && prev_unread {
                    if let Some(thread) = ui
                        .model
                        .borrow_mut()
                        .threads
                        .iter_mut()
                        .find(|t| t.id == *thread_id)
                    {
                        thread.has_unread_changes = true;
                    }
                } else if changed {
                    dirty.workspace = true;
                    dirty.sidebar = true;
                }
            }
            _ => {
                let _ = dispatch_core_command(ui, (**cmd).clone());
            }
        },
        UiIntent::Custom { .. } => unreachable!(),
    }
    ui.commit_dirty(&dirty);
}

fn handle_submit_draft(ui: &UiStore, payload: SendDraftPayload, dirty: &mut DirtyFlags) {
    // 1. F2 / P1-01: register immutable preflight identity context before invoking reviewers so
    //    both live drafts and queued submissions carry stable `(draft_key, draft_version,
    //    queue_item_id, annotations_fingerprint)` even after live composer input is cleared.
    let req = PreflightReviewRequest {
        request_id: ui.next_reveal_request_id(),
        draft_key: payload.draft_key.clone(),
        draft_version: payload.draft_version,
        host_id: payload.remote_host_id.clone(),
        thread_id: payload.thread_id.clone(),
        annotations: payload.annotations.clone(),
    };
    let queue_item_id = match &payload.submit_source {
        DraftSubmitSource::Queued { queue_item_id } => Some(queue_item_id.clone()),
        DraftSubmitSource::Direct | DraftSubmitSource::Steer => None,
    };
    let registered_preflight_ctx = !payload.annotations.is_empty() || queue_item_id.is_some();
    if registered_preflight_ctx {
        ui.register_preflight_context(PreflightRequestContext {
            request_id: req.request_id,
            draft_key: req.draft_key.clone(),
            draft_version: req.draft_version,
            queue_item_id,
            annotations_fingerprint: diff_annotations_fingerprint(&req.annotations),
        });
    }
    let reviewer: Rc<dyn crate::contracts::PreflightReviewPort> =
        Rc::clone(&*ui.preflight_review.borrow());
    let preflight = reviewer.review_before_submit(ui, &req);
    if !preflight.is_ready() {
        let reason = match &preflight {
            PreflightReviewOutcome::Ready => String::new(),
            PreflightReviewOutcome::NeedPage { thread_id, .. } => {
                format!("批注目标消息页尚未加载（{thread_id}），请加载后再发送")
            }
            PreflightReviewOutcome::Loading { .. } => {
                "正在后台复核批注引用内容，请稍候再发送".to_owned()
            }
            PreflightReviewOutcome::StaleLocked { reason, .. }
            | PreflightReviewOutcome::Blocked { reason } => reason.clone(),
        };
        if matches!(
            preflight,
            PreflightReviewOutcome::StaleLocked { .. } | PreflightReviewOutcome::Blocked { .. }
        ) {
            let _ = ui.remove_preflight_context(req.request_id);
        }
        {
            let mut tr = ui.transient.borrow_mut();
            tr.last_submit_rejection = Some(reason.clone());
            tr.remote_create_verification_notice = None;
            tr.pending_preflight_review = Some(PendingPreflightReview {
                request_id: req.request_id,
                draft_key: req.draft_key,
                draft_version: req.draft_version,
                host_id: req.host_id,
                thread_id: req.thread_id,
                annotations: req.annotations,
                outcome: preflight,
            });
        }
        let _ = ui.record_submit_dispatch_receipt(SubmitDispatchOutcome::PendingPreflight);
        let id = ui.toast.borrow_mut().show(ToastTone::Warning, reason);
        ui.signals.toast_action.set(None);
        ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
        dirty.composer = true;
        dirty.toast = true;
        dirty.transient = true;
        return;
    }
    if registered_preflight_ctx {
        let _ = ui.remove_preflight_context(req.request_id);
    }
    if ui.clear_pending_preflight_review() {
        dirty.transient = true;
    }

    // 2. Validate & build Core command (preserving files, remote creation validation, queued origin).
    let is_first_create = payload
        .thread_id
        .as_deref()
        .map(str::trim)
        .is_none_or(str::is_empty);
    let (pending_create, pending_new_selection) = if is_first_create {
        let origin = if payload.remote_host_id.is_some() {
            PendingCreateOrigin::Remote
        } else {
            PendingCreateOrigin::Local
        };
        let prev_latest_selection = ui.latest_selection.borrow().clone();
        let (selection_gen, new_sel_candidate) = {
            match prev_latest_selection.as_ref() {
                Some(LatestSelectionTarget::NewThread { generation, .. }) => (*generation, None),
                _ => {
                    let next_gen = ui.next_request_generation();
                    (
                        next_gen,
                        Some(LatestSelectionTarget::NewThread {
                            generation: next_gen,
                            host_id: payload.remote_host_id.clone(),
                            shared_workspace_id: payload.remote_shared_workspace_id.clone(),
                        }),
                    )
                }
            }
        };
        let host_id = payload
            .remote_host_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let shared_workspace_id = payload
            .remote_shared_workspace_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        // R2-P2-01 / R2-P2-05: snapshot pre-existing remote thread IDs for `host_id` (both
        // known sidebar entries and any already-dispatched in-flight `OpenRemoteThread` calls)
        // at creation dispatch time so pre-existing opens can never hijack creation, while a
        // brand-new thread `T` that arrives in `RemoteHostThreadsLoaded` before `RemoteThreadOpened`
        // is still claimed properly!
        let mut preexisting_remote_thread_ids = std::collections::HashSet::new();
        if origin == PendingCreateOrigin::Remote
            && let Some(ref hid) = host_id
        {
            if let Some(st) = ui.model.borrow().remote_host_states.get(hid) {
                for t in &st.threads {
                    preexisting_remote_thread_ids.insert(t.thread_id.clone());
                }
            }
            for (h, tid) in ui.in_flight_remote_opens.borrow().iter() {
                if h == hid {
                    preexisting_remote_thread_ids.insert(tid.clone());
                }
            }
            for (h, tid) in ui.evicted_remote_open_keys.borrow().iter() {
                if h == hid {
                    preexisting_remote_thread_ids.insert(tid.clone());
                }
            }
        }
        // R2-03 / R3 P2-3: `build_submit_command` rejects empty/None `remote_shared_workspace_id`
        // on real remote creates; normalizing `shared_workspace_id.as_deref().unwrap_or("")`
        // guarantees uniform conservative `(host_id, sw_key)` tainting even for synthetic states.
        let tainted_at_creation = origin == PendingCreateOrigin::Remote
            && host_id.as_deref().is_some_and(|h| {
                let sw = shared_workspace_id.as_deref().unwrap_or("");
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(h.to_owned(), sw.to_owned()))
                    .is_some_and(|q| !q.is_empty())
            });
        let command_id = ui.next_request_generation();
        let origin_draft_key = payload
            .submit_source
            .effective_draft_key(&payload.draft_key);
        (
            Some(PendingThreadCreate {
                origin,
                lifecycle: PendingCreateLifecycle::QueuedUnaccepted { command_id },
                selection_gen,
                prev_latest_selection,
                host_id,
                shared_workspace_id,
                workspace_id: payload.workspace_id.clone(),
                draft_key: payload.draft_key.clone(),
                origin_draft_key,
                draft_version: payload.draft_version,
                is_queued_submit: payload.submit_source.is_queued(),
                created_at: Instant::now(),
                preexisting_remote_thread_ids,
                tainted_at_creation,
                observed_tainted_remote_ids: std::collections::HashSet::new(),
            }),
            new_sel_candidate,
        )
    } else {
        (None, None)
    };

    // P2-09 / R2-03: transition accepted creations whose reply wait exceeded 15 s into
    // `ExpiredAwaitingVerification` (retaining identity); queued unaccepted creations NEVER expire.
    let _ = check_pending_thread_create_timeout(ui, Instant::now());

    // R2-03: strict single-slot serialization across ALL pending creations (local & remote,
    // same-host & cross-host, including `ExpiredAwaitingVerification`) so a concurrent create can
    // NEVER overwrite the single slot or place an indistinguishable duplicate into the write queue!
    let is_local_codex_create = is_first_create
        && payload.remote_host_id.is_none()
        && payload.harness == HarnessKind::Codex;
    let local_create_workspace_id = payload.workspace_id.clone();
    let local_create_draft_key = payload.draft_key.clone();

    if pending_create.is_some()
        && let Some(existing) = ui.pending_thread_create.borrow().as_ref()
    {
        if is_local_codex_create {
            let _ = ui.clear_staged_local_codex_permission();
        }
        let reason = match &existing.lifecycle {
            PendingCreateLifecycle::QueuedUnaccepted { .. } => {
                "当前已有排队待发送的新会话创建请求，请先等待发送完成或取消队列项后再发送"
                    .to_owned()
            }
            PendingCreateLifecycle::AcceptedAwaitingReply { .. } => {
                "当前已有创建中的新会话，请等待当前创建完成后再发送".to_owned()
            }
            PendingCreateLifecycle::ExpiredAwaitingVerification { .. } => {
                "前序新建会话结果尚待核验，已阻止不可区分的新建并保留当前草稿，请先完成核验后再发送"
                    .to_owned()
            }
        };
        {
            let mut tr = ui.transient.borrow_mut();
            tr.last_submit_rejection = Some(reason.clone());
            tr.remote_create_verification_notice = None;
        }
        let _ = ui.record_submit_dispatch_receipt(SubmitDispatchOutcome::Rejected(reason.clone()));
        let id = ui.toast.borrow_mut().show(ToastTone::Warning, reason);
        ui.signals.toast_action.set(None);
        ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
        dirty.composer = true;
        dirty.toast = true;
        dirty.transient = true;
        return;
    }

    match build_submit_command(payload) {
        Ok(cmd) => {
            {
                let mut tr = ui.transient.borrow_mut();
                tr.last_submit_rejection = None;
                tr.remote_create_verification_notice = None;
            }
            // P2-02: only commit `latest_selection = NewThread` AFTER single-slot validation AND
            // `build_submit_command` succeed so rejected/invalid submits never taint selection!
            if let Some(new_sel) = pending_new_selection {
                *ui.latest_selection.borrow_mut() = Some(new_sel);
                ui.clear_reopening_remote_without_selection();
                let _ = prune_invalid_navigation_backpressure(ui);
            }
            let pending_create_id = pending_create.as_ref().map(|p| p.command_id());
            if let Some(pending) = pending_create {
                *ui.pending_thread_create.borrow_mut() = Some(pending);
            }
            if has_live_command_transport(ui) {
                // P0-01: for local Codex new-thread creates ONLY, atomically consume scoped
                // permission matching `(workspace_id, draft_key, local_new_draft_generation)` and
                // emit `StageNewCodexThreadPermission { mode_id }` immediately before `Submit*`
                // (explicitly clearing Core's slot to `None` whenever unauthorized or mismatched).
                // Remote creates (`CreateRemoteThread`) NEVER read or send this command!
                if is_local_codex_create {
                    let effective_mode = {
                        let mut tr = ui.transient.borrow_mut();
                        let current_gen = tr.local_new_draft_generation;
                        tr.staged_local_codex_permission.take().and_then(|perm| {
                            if perm.workspace_id == local_create_workspace_id
                                && perm.draft_key == local_create_draft_key
                                && perm.draft_generation == current_gen
                            {
                                Some(perm.mode_id)
                            } else {
                                None
                            }
                        })
                    };
                    let stage_res = dispatch_core_command_with_tracking(
                        ui,
                        UiCommand::StageNewCodexThreadPermission {
                            mode_id: effective_mode,
                        },
                        None,
                        None,
                        None,
                        |c| try_send_to_transport(ui, c),
                    );
                    if matches!(stage_res, Err(CommandSendError::Disconnected)) {
                        if let Some(cid) = pending_create_id {
                            clear_pending_create_if_matches(ui, cid);
                        }
                        let reason =
                            "后台核心命令通道已断开，未能发送消息，原草稿已完整保留".to_owned();
                        {
                            let mut tr = ui.transient.borrow_mut();
                            tr.last_submit_rejection = Some(reason.clone());
                            tr.remote_create_verification_notice = None;
                        }
                        let _ = ui.record_submit_dispatch_receipt(SubmitDispatchOutcome::Rejected(
                            reason,
                        ));
                        dirty.composer = true;
                        dirty.transient = true;
                        return;
                    }
                }

                let send_res = dispatch_core_command_with_tracking(
                    ui,
                    cmd,
                    None,
                    None,
                    pending_create_id,
                    |c| try_send_to_transport(ui, c),
                );
                match send_res {
                    Ok(_) => {
                        let _ = ui.record_submit_dispatch_receipt(SubmitDispatchOutcome::Accepted);
                    }
                    Err(CommandSendError::Backpressure { .. }) => {
                        let _ = ui.record_submit_dispatch_receipt(
                            SubmitDispatchOutcome::QueuedBackpressure,
                        );
                    }
                    Err(CommandSendError::Disconnected) => {
                        let reason = "后台核心已断开，本地草稿已保留".to_owned();
                        {
                            let mut tr = ui.transient.borrow_mut();
                            tr.last_submit_rejection = Some(reason.clone());
                            tr.remote_create_verification_notice = None;
                        }
                        let _ = ui.record_submit_dispatch_receipt(SubmitDispatchOutcome::Rejected(
                            reason,
                        ));
                        dirty.transient = true;
                    }
                }
            } else {
                // R2-03: without a live command transport, NEVER falsely mark accepted! Release
                // `pending_thread_create` and roll back `latest_selection` atomically.
                if is_local_codex_create {
                    let _ = ui.clear_staged_local_codex_permission();
                }
                if let Some(cid) = pending_create_id {
                    clear_pending_create_if_matches(ui, cid);
                }
                let reason = "后台核心命令通道不可用，未能发送消息，原草稿已完整保留".to_owned();
                {
                    let mut tr = ui.transient.borrow_mut();
                    tr.last_submit_rejection = Some(reason.clone());
                    tr.remote_create_verification_notice = None;
                }
                let _ = ui.record_submit_dispatch_receipt(SubmitDispatchOutcome::Rejected(
                    reason.clone(),
                ));
                let id = ui.toast.borrow_mut().show(ToastTone::Error, reason);
                ui.signals.toast_action.set(None);
                ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
                dirty.toast = true;
                dirty.transient = true;
            }
            dirty.composer = true;
        }
        Err(reason) => {
            if is_local_codex_create {
                let _ = ui.clear_staged_local_codex_permission();
            }
            {
                let mut tr = ui.transient.borrow_mut();
                tr.last_submit_rejection = Some(reason.clone());
                tr.remote_create_verification_notice = None;
            }
            let _ =
                ui.record_submit_dispatch_receipt(SubmitDispatchOutcome::Rejected(reason.clone()));
            let id = ui.toast.borrow_mut().show(ToastTone::Error, reason);
            ui.signals.toast_action.set(None);
            ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
            dirty.composer = true;
            dirty.toast = true;
            dirty.transient = true;
        }
    }
}

fn is_remote_open_blocked_by_pending_create(
    ui: &UiStore,
    host_id: &str,
    shared_workspace_id: Option<&str>,
) -> bool {
    ui.pending_thread_create.borrow().as_ref().is_some_and(|p| {
        p.origin == PendingCreateOrigin::Remote
            && p.host_id.as_deref() == Some(host_id)
            && match shared_workspace_id {
                Some(sw) => p.shared_workspace_id.as_deref() == Some(sw),
                None => true,
            }
    })
}

/// Checks whether an unresolved [`PendingThreadCreate`] has exceeded
/// [`crate::store::PENDING_THREAD_CREATE_TIMEOUT`]; if so:
/// - when a remote creation already observed new non-preexisting remote thread(s) via the
///   disambiguation queue (`!observed_tainted_remote_ids.is_empty()`), directly reconciles and
///   clears the slot (preserving the user's draft and preventing a self-sustaining timeout loop);
/// - otherwise transitions it into [`PendingCreateLifecycle::ExpiredAwaitingVerification`]
///   (retaining its full identity and blocking indistinguishable duplicate creates), preserves the
///   user's draft (never auto-resending), and records a user-visible verification notice (`R2-03`).
pub fn check_pending_thread_create_timeout(ui: &UiStore, now: Instant) -> bool {
    let reason =
        "新建会话结果不明确（等待超时），已进入待核验状态并保留当前草稿，未自动重发".to_owned();
    enum TimeoutOutcome {
        None,
        ReconciledViaObservedTainted(Option<(String, String)>),
        EnteredExpiredVerification,
    }
    let outcome = {
        let mut slot = ui.pending_thread_create.borrow_mut();
        if slot.as_ref().is_some_and(|p| p.is_timed_out(now)) {
            let has_observed_tainted = slot.as_ref().is_some_and(|p| {
                p.origin == PendingCreateOrigin::Remote && !p.observed_tainted_remote_ids.is_empty()
            });
            if has_observed_tainted {
                let notice_key = slot.take().and_then(|p| {
                    p.host_id
                        .map(|h| (h, p.shared_workspace_id.unwrap_or_default()))
                });
                TimeoutOutcome::ReconciledViaObservedTainted(notice_key)
            } else if slot
                .as_mut()
                .is_some_and(|p| p.mark_expired_awaiting_verification(now, reason.clone()))
            {
                TimeoutOutcome::EnteredExpiredVerification
            } else {
                TimeoutOutcome::None
            }
        } else {
            TimeoutOutcome::None
        }
    };
    let (tone, notice, verification_notice_key) = match outcome {
        TimeoutOutcome::None => return false,
        TimeoutOutcome::ReconciledViaObservedTainted(key) => (
            ToastTone::Warning,
            "远端工作区仍有未确认的旧创建结果；已保留当前草稿，请核对侧栏新增会话并确认无残留后再新建"
                .to_owned(),
            key,
        ),
        TimeoutOutcome::EnteredExpiredVerification => (ToastTone::Warning, reason, None),
    };
    {
        let mut tr = ui.transient.borrow_mut();
        tr.last_submit_rejection = Some(notice.clone());
        tr.remote_create_verification_notice = verification_notice_key;
    }
    let id = ui.toast.borrow_mut().show(tone, notice);
    ui.signals.toast_action.set(None);
    ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
    let mut dirty = DirtyFlags::default();
    dirty.composer = true;
    dirty.toast = true;
    dirty.transient = true;
    ui.commit_dirty(&dirty);
    true
}

/// Alias for [`check_pending_thread_create_timeout`] (`R2-03`).
pub fn expire_timed_out_pending_thread_create(ui: &UiStore, now: Instant) -> bool {
    check_pending_thread_create_timeout(ui, now)
}

/// Marks an unresolved [`PendingThreadCreate`] accepted at or before `recovery_started_at` as
/// [`PendingCreateLifecycle::ExpiredAwaitingVerification`] after `Lagged` recovery completes
/// without delivering its creation reply, retaining its identity and preserving the draft while
/// leaving creations submitted **during** recovery untouched (`R2-03`, `P2-09`, `R2-P2-04`).
pub(crate) fn mark_pending_thread_create_uncertain_on_recovery(
    ui: &UiStore,
    recovery_started_at: Instant,
    now: Instant,
) -> bool {
    let reason =
        "同步恢复完成但未收到新建会话回包（结果不明确），已进入待核验状态并保留当前草稿，未自动重发"
            .to_owned();
    let transitioned = {
        let mut slot = ui.pending_thread_create.borrow_mut();
        slot.as_mut().is_some_and(|p| {
            p.is_accepted()
                && p.accepted_at()
                    .is_some_and(|accepted_at| accepted_at <= recovery_started_at)
                && p.mark_expired_awaiting_verification(now, reason.clone())
        })
    };
    if !transitioned {
        return false;
    }
    {
        let mut tr = ui.transient.borrow_mut();
        tr.last_submit_rejection = Some(reason.clone());
        tr.remote_create_verification_notice = None;
    }
    let id = ui.toast.borrow_mut().show(ToastTone::Warning, reason);
    ui.signals.toast_action.set(None);
    ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
    let mut dirty = DirtyFlags::default();
    dirty.composer = true;
    dirty.toast = true;
    dirty.transient = true;
    ui.commit_dirty(&dirty);
    true
}

/// Explicitly ends verification for an [`PendingCreateLifecycle::ExpiredAwaitingVerification`]
/// creation so the single creation slot cannot remain permanently deadlocked (`R2-03`).
///
/// When manually releasing an unconfirmed **remote** creation on `(host_id, shared_workspace_id)`
/// before receiving its `RemoteThreadOpened` or `CoreEvent::Error`, increments
/// `ui.unresolved_expired_remote_creates[(host_id, shared_workspace_id)]` so any subsequent
/// unassociated late `RemoteThreadOpened` from the expired creation is disambiguated as a
/// background summary and NEVER steals a newer create `Y` or wipes `v2`!
pub fn finish_expired_pending_create_verification(ui: &UiStore) -> bool {
    let at_cap = {
        let slot = ui.pending_thread_create.borrow();
        let Some(p) = slot.as_ref() else {
            return false;
        };
        if !p.is_expired_awaiting_verification() {
            return false;
        }
        // R3 P2-3: use `shared_workspace_id.as_deref().unwrap_or("")` so even synthetic remote
        // creations without a shared workspace ID obey the same conservative queue cap & keying.
        p.origin == PendingCreateOrigin::Remote
            && p.host_id.as_deref().is_some_and(|h| {
                let sw = p.shared_workspace_id.as_deref().unwrap_or("");
                ui.unresolved_expired_remote_creates
                    .borrow()
                    .get(&(h.to_owned(), sw.to_owned()))
                    .is_some_and(|q| {
                        q.len() >= crate::store::MAX_UNRESOLVED_EXPIRED_REMOTE_CREATES_PER_WORKSPACE
                    })
            })
    };
    if at_cap {
        let notice =
            "该远端工作区未决过期创建已达上限（16），请先刷新远端列表或等待旧结果对账后再放行"
                .to_owned();
        {
            let mut tr = ui.transient.borrow_mut();
            tr.last_submit_rejection = Some(notice.clone());
            tr.remote_create_verification_notice = None;
        }
        let id = ui.toast.borrow_mut().show(ToastTone::Warning, notice);
        ui.signals.toast_action.set(None);
        ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
        let mut dirty = DirtyFlags::default();
        dirty.composer = true;
        dirty.toast = true;
        dirty.transient = true;
        ui.commit_dirty(&dirty);
        return false;
    }

    let released = {
        let mut slot = ui.pending_thread_create.borrow_mut();
        if slot
            .as_ref()
            .is_some_and(|p| p.is_expired_awaiting_verification())
        {
            slot.take()
        } else {
            None
        }
    };
    let Some(pending) = released else {
        return false;
    };
    if pending.origin == PendingCreateOrigin::Remote
        && let Some(host_id) = pending.host_id
    {
        let sw_id = pending.shared_workspace_id.unwrap_or_default();
        let mut unresolved = ui.unresolved_expired_remote_creates.borrow_mut();
        let queue = unresolved.entry((host_id, sw_id)).or_default();
        queue.push_back(crate::store::UnresolvedExpiredRemoteCreate {
            preexisting_remote_thread_ids: pending.preexisting_remote_thread_ids,
        });
    }
    {
        let mut tr = ui.transient.borrow_mut();
        tr.last_submit_rejection = None;
        tr.remote_create_verification_notice = None;
    }
    let mut dirty = DirtyFlags::default();
    dirty.composer = true;
    dirty.transient = true;
    ui.commit_dirty(&dirty);
    true
}

/// Explicitly acknowledges and clears all queued [`crate::store::UnresolvedExpiredRemoteCreate`]
/// entries for `(host_id, shared_workspace_id)` once the user has confirmed the sidebar has no
/// remaining orphaned creations, restoring clean automatic creation claiming (`R2-03`, `R3-1`).
pub fn acknowledge_unresolved_remote_creates(
    ui: &UiStore,
    host_id: &str,
    shared_workspace_id: &str,
) -> usize {
    let key = (host_id.to_owned(), shared_workspace_id.to_owned());
    let cleared = ui
        .unresolved_expired_remote_creates
        .borrow_mut()
        .remove(&key)
        .map_or(0, |q| q.len());
    let cleared_notice = {
        let mut tr = ui.transient.borrow_mut();
        if tr.remote_create_verification_notice.as_ref() == Some(&key) {
            tr.last_submit_rejection = None;
            tr.remote_create_verification_notice = None;
            true
        } else {
            false
        }
    };
    ui.maybe_reset_remote_stream_mirror_uncertain();
    if cleared > 0 || cleared_notice {
        let mut dirty = DirtyFlags::default();
        dirty.composer = true;
        dirty.transient = true;
        ui.commit_dirty(&dirty);
    }
    cleared
}

/// Parses `(host_id, shared_workspace_id)` from a `UiIntent::Custom` payload supporting either
/// JSON (`{"host_id":"...","shared_workspace_id":"..."}`) or `host_id/shared_workspace_id` /
/// `host_id:shared_workspace_id` (`R2-03`).
fn parse_remote_workspace_payload(payload: Option<&str>) -> Option<(String, String)> {
    let raw = payload?.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.starts_with('{')
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(raw)
        && let Some(host_id) = val
            .get("host_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        let sw_id = val
            .get("shared_workspace_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        return Some((host_id.to_owned(), sw_id.to_owned()));
    }
    if let Some((host, sw)) = raw.split_once('/').or_else(|| raw.split_once(':')) {
        let host = host.trim();
        if !host.is_empty() {
            return Some((host.to_owned(), sw.trim().to_owned()));
        }
    }
    None
}

/// Resolves the active remote composer/selection target `(host_id, shared_workspace_id)` when
/// `acknowledge_unresolved_remote_creates` is invoked without an explicit payload (`R2-03`).
fn current_remote_draft_workspace_target(ui: &UiStore) -> Option<(String, String)> {
    if let Some(draft) = ui.model.borrow().remote_new_thread_draft.as_ref()
        && !draft.host_id.trim().is_empty()
    {
        return Some((
            draft.host_id.trim().to_owned(),
            draft.shared_workspace_id.trim().to_owned(),
        ));
    }
    if let Some(sel) = ui.latest_selection.borrow().as_ref() {
        match sel {
            LatestSelectionTarget::NewThread {
                host_id: Some(h),
                shared_workspace_id,
                ..
            }
            | LatestSelectionTarget::Thread {
                host_id: Some(h),
                shared_workspace_id,
                ..
            } if !h.trim().is_empty() => {
                return Some((
                    h.trim().to_owned(),
                    shared_workspace_id
                        .as_deref()
                        .map(str::trim)
                        .unwrap_or("")
                        .to_owned(),
                ));
            }
            _ => {}
        }
    }
    ui.model
        .borrow()
        .active_remote_thread
        .as_ref()
        .filter(|v| !v.host_id.trim().is_empty())
        .map(|v| {
            (
                v.host_id.trim().to_owned(),
                v.shared_workspace_id.trim().to_owned(),
            )
        })
}

fn enqueue_or_dispatch_search(
    ui: &UiStore,
    consumer: SearchConsumer,
    query: String,
    inbox_only: bool,
    page: usize,
    page_size: usize,
) {
    // R2-04: normalize `page_size == 0` -> `1` at shared coordinator entry to match Core's
    // `K/store/search.rs` so search replies can never fail parameter matching permanently.
    // P1-14: clear ONLY the initiating consumer's error slot, never clearing sibling consumer errors.
    {
        let mut tr = ui.transient.borrow_mut();
        match consumer {
            SearchConsumer::Sidebar => tr.sidebar_search_error = None,
            SearchConsumer::Palette => tr.palette_search_error = None,
        }
    }
    let page_size = page_size.max(1);
    let (cancelled_gen, to_send, trigger_resync) = {
        let mut coord = ui.search_coordinator.borrow_mut();
        // R2-04: if this same consumer already has an unaccepted request waiting for capacity,
        // cancel it immediately so the newer query can dispatch without waiting.
        let cancelled = if coord
            .pending_dispatch
            .as_ref()
            .is_some_and(|r| r.consumer == consumer)
        {
            coord.pending_dispatch.take().map(|r| r.generation)
        } else {
            None
        };
        let generation = coord.bump_generation(consumer);
        let req = ActiveSearchRequest {
            consumer,
            query,
            inbox_only,
            page,
            page_size,
            generation,
        };
        if !coord.is_read_isolated() && !coord.is_busy() {
            coord.pending_dispatch = Some(req.clone());
            *ui.active_search.borrow_mut() = Some(req.clone());
            (cancelled, Some(req), false)
        } else {
            let needs_resync =
                coord.unconfirmed_live_channel_lag && !coord.lagged_fence_until_initial_snapshot;
            match consumer {
                SearchConsumer::Sidebar => coord.queued_sidebar = Some(req),
                SearchConsumer::Palette => coord.queued_palette = Some(req),
            }
            (cancelled, None, needs_resync)
        }
    };
    if let Some(gen_id) = cancelled_gen {
        ui.pending_backpressure.borrow_mut().retain(|entry| {
            !matches!(
                entry.read_track,
                Some(ReadTrackMeta::Search {
                    consumer: c,
                    generation: g,
                }) if c == consumer && g == gen_id
            )
        });
    }
    if trigger_resync && let Some(hook) = ui.read_resync_hook.borrow().clone() {
        hook(ui);
    }
    if let Some(req) = to_send {
        let meta = ReadTrackMeta::Search {
            consumer: req.consumer,
            generation: req.generation,
        };
        let _ = dispatch_tracked_read_command(
            ui,
            UiCommand::SearchThreads {
                query: req.query,
                inbox_only: req.inbox_only,
                page: req.page,
                page_size: req.page_size,
            },
            meta,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn enqueue_or_dispatch_page(
    ui: &UiStore,
    consumer: PageConsumer,
    host_id: Option<String>,
    thread_id: String,
    direction: PageDirection,
    cursor_seq: i64,
    limit: usize,
    until_seq: Option<i64>,
) {
    let current_scope = if host_id.is_none() {
        local_thread_workspace_scope(&ui.model.borrow(), &thread_id)
    } else {
        None
    };
    let (
        deduplicated,
        cancelled_gens,
        root_cancelled_pages,
        replaced_pages,
        to_send,
        trigger_resync,
    ) = {
        let mut coord = ui.page_coordinator.borrow_mut();
        let coord = &mut *coord;
        // C02: never deduplicate a local pagination request onto an older workspace/worktree root!
        let (mut cancelled_gens, root_cancelled_reqs) = if host_id.is_none() {
            coord.invalidate_mismatched_workspace_root_requests(
                consumer,
                &thread_id,
                direction,
                current_scope.as_deref(),
            )
        } else {
            (Vec::new(), Vec::new())
        };
        let root_cancelled_pages: Vec<(ActivePageRequest, Option<String>)> =
            root_cancelled_reqs.into_iter().map(|r| (r, None)).collect();

        // B01 + C02: deduplicate identical active requests ONLY within the same workspace scope.
        if coord.is_exact_page_active_in_scope(
            consumer,
            host_id.as_deref(),
            &thread_id,
            direction,
            cursor_seq,
            until_seq,
            current_scope.as_deref(),
        ) {
            (
                true,
                cancelled_gens,
                root_cancelled_pages,
                Vec::new(),
                None,
                false,
            )
        } else {
            let mut replaced_pages: Vec<(ActivePageRequest, Option<String>)> = Vec::new();
            // Only replace an unaccepted `pending_dispatch` request when it belongs to the EXACT
            // same `(consumer, host_id, thread_id)` (never drop another thread's queued page!).
            match direction {
                PageDirection::Older => {
                    if coord.older_pending_dispatch.as_ref().is_some_and(|r| {
                        r.consumer == consumer && r.host_id == host_id && r.thread_id == thread_id
                    }) && let Some(prev) = coord.older_pending_dispatch.take()
                    {
                        let gen_id = prev.generation;
                        coord.remove_request_tracking(
                            prev.consumer,
                            prev.direction,
                            prev.generation,
                        );
                        replaced_pages.push((prev, None));
                        cancelled_gens.push(gen_id);
                    }
                }
                PageDirection::Newer => {
                    if coord.newer_pending_dispatch.as_ref().is_some_and(|r| {
                        r.consumer == consumer && r.host_id == host_id && r.thread_id == thread_id
                    }) && let Some(prev) = coord.newer_pending_dispatch.take()
                    {
                        let gen_id = prev.generation;
                        coord.remove_request_tracking(
                            prev.consumer,
                            prev.direction,
                            prev.generation,
                        );
                        replaced_pages.push((prev, None));
                        cancelled_gens.push(gen_id);
                    }
                }
            };
            // B01: bump monotonic generation WITHOUT advancing `min_valid_gen`, so an already
            // in-flight request for another thread (e.g. thread A at gen 1) remains valid when B
            // (gen 2) or C (gen 3) is enqueued behind it!
            let generation = coord.bump_generation(consumer, direction);
            let req = ActivePageRequest {
                consumer,
                host_id,
                thread_id,
                direction,
                cursor_seq,
                limit,
                until_seq,
                generation,
            };
            coord.record_request_scope(&req, current_scope);
            let isolated = coord.is_read_isolated();
            let deferred = consumer == PageConsumer::Transcript
                && coord.is_transcript_deferred(&req.thread_id);
            let needs_resync =
                coord.unconfirmed_live_channel_lag && !coord.lagged_fence_until_initial_snapshot;
            let (in_flight_slot, pending_slot) = match direction {
                PageDirection::Older => (
                    &mut coord.older_in_flight,
                    &mut coord.older_pending_dispatch,
                ),
                PageDirection::Newer => (
                    &mut coord.newer_in_flight,
                    &mut coord.newer_pending_dispatch,
                ),
            };
            if !isolated && !deferred && in_flight_slot.is_none() && pending_slot.is_none() {
                *pending_slot = Some(req.clone());
                *ui.active_page_request.borrow_mut() = Some(req.clone());
                (
                    false,
                    cancelled_gens,
                    root_cancelled_pages,
                    replaced_pages,
                    Some(req),
                    false,
                )
            } else {
                if let Some(replaced) = coord.push_queued_request(req) {
                    coord.remove_request_tracking(
                        replaced.consumer,
                        replaced.direction,
                        replaced.generation,
                    );
                    replaced_pages.push((replaced, None));
                }
                (
                    false,
                    cancelled_gens,
                    root_cancelled_pages,
                    replaced_pages,
                    None,
                    needs_resync,
                )
            }
        }
    };
    if !cancelled_gens.is_empty() {
        ui.pending_backpressure.borrow_mut().retain(|entry| {
            !matches!(
                entry.read_track,
                Some(ReadTrackMeta::Page {
                    consumer: c,
                    direction: d,
                    generation: g,
                }) if c == consumer && d == direction && cancelled_gens.contains(&g)
            )
        });
    }
    if !root_cancelled_pages.is_empty() {
        notify_failed_pages(
            ui,
            root_cancelled_pages,
            "会话工作区根已变更，旧分页请求已失效",
        );
    }
    if deduplicated {
        return;
    }
    if !replaced_pages.is_empty() {
        notify_failed_pages(ui, replaced_pages, "被更新的同会话分页请求取代");
    }
    if trigger_resync && let Some(hook) = ui.read_resync_hook.borrow().clone() {
        hook(ui);
    }
    if let Some(req) = to_send {
        let meta = ReadTrackMeta::Page {
            consumer: req.consumer,
            direction: req.direction,
            generation: req.generation,
        };
        let cmd = build_page_command(&req);
        let _ = dispatch_tracked_read_command(ui, cmd, meta);
    }
}

/// Tracks and dispatches `UiCommand::LoadRemoteTranscriptPage` with per-`(host_id, thread_id)`
/// strict single-flight serialization, same-cursor deduplication, backpressure tracking, and
/// guaranteed terminal `PageOutcomeNotice` delivery (`B01`, `B02`, `C01`).
#[allow(clippy::too_many_arguments)]
fn enqueue_or_dispatch_remote_page(
    ui: &UiStore,
    host_id: String,
    shared_workspace_id: Option<String>,
    thread_id: String,
    before_seq: Option<i64>,
    after_seq: Option<i64>,
    limit: usize,
) {
    let (direction, cursor_seq) = remote_page_direction_and_cursor(before_seq, after_seq);
    let (already_active, immediate_fail_req, should_send) = {
        let mut coord = ui.page_coordinator.borrow_mut();
        if coord.is_exact_page_active(
            PageConsumer::Transcript,
            Some(host_id.as_str()),
            &thread_id,
            direction,
            cursor_seq,
            None,
        ) {
            (true, None, false)
        } else {
            let generation = coord.bump_generation(PageConsumer::Transcript, direction);
            let req = ActivePageRequest {
                consumer: PageConsumer::Transcript,
                host_id: Some(host_id.clone()),
                thread_id: thread_id.clone(),
                direction,
                cursor_seq,
                limit,
                until_seq: None,
                generation,
            };
            if *ui.shutdown_closing.borrow() {
                (
                    false,
                    Some((req, "应用正在退出，已取消远端分页请求")),
                    false,
                )
            } else if coord.is_read_isolated() {
                (
                    false,
                    Some((req, "事件流恢复隔离中，远端分页请求已拒绝，请稍后重试")),
                    false,
                )
            } else if !has_live_command_transport(ui) {
                (false, Some((req, "后台核心命令通道不可用")), false)
            } else if coord.has_active_remote_slot_for(&host_id, &thread_id) {
                // C01: enforce strict per-`(host_id, thread_id)` single-flight serialization.
                coord
                    .remote_queued_pages
                    .push_back((req, shared_workspace_id.clone()));
                (false, None, false)
            } else {
                coord
                    .remote_pending_dispatch_pages
                    .push_back((req, shared_workspace_id.clone()));
                (false, None, true)
            }
        }
    };
    if already_active {
        return;
    }
    if let Some((req, reason)) = immediate_fail_req {
        let notice = failed_page_outcome(&req, shared_workspace_id, reason);
        ui.page_outcomes.notify(ui, &notice);
        return;
    }
    if !should_send {
        return;
    }
    let cmd = UiCommand::LoadRemoteTranscriptPage {
        host_id: host_id.clone(),
        shared_workspace_id: shared_workspace_id.clone(),
        thread_id: thread_id.clone(),
        before_seq,
        after_seq,
        limit,
    };
    match dispatch_core_command_with_tracking(ui, cmd, None, None, None, |c| {
        try_send_to_transport(ui, c)
    }) {
        Ok(SendDisposition::Queued | SendDisposition::Coalesced) => {
            // Promoted to `remote_in_flight_pages` inside `dispatch_core_command_with_tracking`.
        }
        Err(CommandSendError::Backpressure { .. }) => {
            // Kept in `remote_pending_dispatch_pages`; `retry_backpressured_with` promotes or fails it.
        }
        Err(CommandSendError::Disconnected) => {
            // `dispatch_core_command_with_tracking` normally already drained & notified via
            // `fail_all_reads_on_disconnect`; only emit if the entry still remained unnotified.
            let leftover = ui
                .page_coordinator
                .borrow_mut()
                .take_remote_pending(&host_id, &thread_id, direction, cursor_seq);
            if let Some((left_req, left_sw)) = leftover {
                let notice = failed_page_outcome(&left_req, left_sw, "后台核心命令通道已断开");
                ui.page_outcomes.notify(ui, &notice);
            }
        }
    }
}

pub(crate) fn build_remote_page_command(
    req: &ActivePageRequest,
    shared_workspace_id: Option<String>,
) -> UiCommand {
    let (before_seq, after_seq) = match req.direction {
        PageDirection::Older => (Some(req.cursor_seq), None),
        PageDirection::Newer => (None, Some(req.cursor_seq)),
    };
    UiCommand::LoadRemoteTranscriptPage {
        host_id: req.host_id.clone().unwrap_or_default(),
        shared_workspace_id,
        thread_id: req.thread_id.clone(),
        before_seq,
        after_seq,
        limit: req.limit,
    }
}

pub(crate) fn build_page_command(req: &ActivePageRequest) -> UiCommand {
    if let Some(target_seq) = req.until_seq {
        return UiCommand::LoadTranscriptUntilSeq {
            thread_id: req.thread_id.clone(),
            target_seq,
            before_seq: req.cursor_seq,
        };
    }
    match req.direction {
        PageDirection::Older => UiCommand::LoadOlderTranscriptPage {
            thread_id: req.thread_id.clone(),
            before_seq: req.cursor_seq,
            limit: req.limit,
        },
        PageDirection::Newer => UiCommand::LoadNewerTranscriptPage {
            thread_id: req.thread_id.clone(),
            after_seq: req.cursor_seq,
            limit: req.limit,
        },
    }
}

fn apply_preference_patch(ui: &UiStore, patch: UiPreferencePatch, dirty: &mut DirtyFlags) {
    let prev_watchdog = ui.preferences.get_untracked().watchdog_config();
    match patch {
        UiPreferencePatch::ProseFontSize(sz) => {
            set_prose_font_size(sz);
        }
        UiPreferencePatch::ProseFontSizePxX10(v) => match v {
            Some(val) => set_prose_font_size_px(f32::from(val) / 10.0),
            None => update_ui_preferences(|prefs| prefs.prose_size_px_x10 = None),
        },
        UiPreferencePatch::CodeFontSize(sz) => {
            set_code_font_size(sz);
        }
        UiPreferencePatch::CodeFontSizePxX10(v) => match v {
            Some(val) => set_code_font_size_px(f32::from(val) / 10.0),
            None => update_ui_preferences(|prefs| prefs.code_size_px_x10 = None),
        },
        UiPreferencePatch::Density(d) => {
            set_ui_density(d);
        }
        UiPreferencePatch::Motion(m) => {
            set_motion_preference(m);
        }
        UiPreferencePatch::HumorousProcessCopy(v) => {
            set_humorous_process_copy(v);
        }
        UiPreferencePatch::PromptPredictionEnabled(v) => {
            set_prompt_prediction_enabled(v);
        }
        UiPreferencePatch::AutoCheckUpdates(v) => {
            set_auto_check_updates(v);
        }
        UiPreferencePatch::WatchdogConfig {
            timeout_secs,
            judge_harness,
            judge_model,
            auto_wake_parent,
        } => {
            update_ui_preferences(|prefs| {
                prefs.watchdog_timeout_secs = timeout_secs;
                prefs.watchdog_judge_harness = judge_harness;
                prefs.watchdog_judge_model = judge_model;
                prefs.watchdog_auto_wake_parent = auto_wake_parent;
            });
        }
        UiPreferencePatch::DefaultHarness(h) => {
            set_default_harness_preference(h);
        }
        UiPreferencePatch::DefaultApprovalMode(m) => {
            let _ = set_default_approval_mode_preference(m);
        }
        UiPreferencePatch::HarnessBinaryOverride { harness, path } => {
            let _ = set_harness_binary_override(harness, path);
        }
        UiPreferencePatch::NewSessionModelPolicy(p) => {
            set_new_session_model_policy(p);
        }
        UiPreferencePatch::ManualDefaultModel { harness, model_id } => {
            let _ = set_manual_default_model_preference(harness, model_id);
        }
        UiPreferencePatch::DefaultThinkingLevel { harness, level } => {
            let _ = set_default_thinking_level_preference(harness, level);
        }
        UiPreferencePatch::SessionNavMode(mode) => {
            let _ = set_session_nav_mode_preference(mode);
            dirty.session_tabs = true;
        }
        UiPreferencePatch::RemoteAccessEnabled(enabled) => {
            set_remote_access_enabled_preference(enabled);
            if !enabled {
                let _ = dispatch_core_command(ui, UiCommand::StopPeerServer);
            }
            dirty.peers = true;
        }
        UiPreferencePatch::PeerShareChannel(ch) => {
            set_peer_share_channel_preference(&ch);
            dirty.peers = true;
        }
        UiPreferencePatch::CustomPublicAddr(addr) => {
            set_custom_public_addr_preference(addr);
            dirty.peers = true;
        }
        UiPreferencePatch::TogglePinnedThread(key) => {
            let _ = toggle_pinned_thread_preference(key);
            dirty.sidebar = true;
        }
        UiPreferencePatch::SetPinnedThread { key, pinned } => {
            let _ = set_pinned_thread_preference(key, pinned);
            dirty.sidebar = true;
        }
        UiPreferencePatch::ToggleDetachedThread(key) => {
            let _ = toggle_detached_thread_preference(key);
            dirty.sidebar = true;
        }
        UiPreferencePatch::SetHiddenWorkspace {
            workspace_id,
            hidden,
        } => {
            let _ = set_hidden_workspace_preference(workspace_id, hidden);
            dirty.sidebar = true;
        }
        UiPreferencePatch::SidebarWidth(width) => {
            let _ = set_sidebar_width_preference(width.map(|w| w as f32));
            dirty.sidebar = true;
        }
        UiPreferencePatch::MainContentWidth(width) => {
            let _ = set_main_content_width_preference(width.map(|w| w as f32));
            dirty.workspace = true;
        }
    }

    let synced = ui.sync_preferences_from_authoritative();
    let next_watchdog = synced.watchdog_config();
    if prev_watchdog != next_watchdog {
        let _ = dispatch_core_command(
            ui,
            UiCommand::SetWatchdogConfig {
                config: next_watchdog,
            },
        );
    }
    dirty.settings = true;
    dirty.composer = true;
}

fn switch_to_session_tab_key(ui: &UiStore, tab_key: &str) -> bool {
    // R2-06: evaluate remote creation single-flight guard BEFORE persisting `activate_session_tab`
    // so a blocked switch NEVER tampers with `session_tab_active` in memory or preferences!
    if let Some(rest) = tab_key.strip_prefix("remote:")
        && let Some((host_id, _)) = rest.split_once(':')
    {
        if !ui.is_remote_host_valid_for_open(host_id) {
            return false;
        }
        let _ = check_pending_thread_create_timeout(ui, Instant::now());
        if is_remote_open_blocked_by_pending_create(ui, host_id, None) {
            let msg = "该远端主机正在创建新会话，请稍候完成后再切换其他远端标签页".to_owned();
            let id = ui.toast.borrow_mut().show(ToastTone::Warning, msg);
            ui.signals.toast_action.set(None);
            ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
            let mut dirty = DirtyFlags::default();
            dirty.toast = true;
            ui.commit_dirty(&dirty);
            return false;
        }
    }
    let _ = flush_all_dirty_drafts(ui);
    let _ = ui.invalidate_local_new_draft_permission();
    let _ = ui.clear_pending_preflight_review();
    if ui.activate_session_tab(tab_key) {
        dispatch_select_for_tab_key(ui, tab_key);
        true
    } else {
        false
    }
}

fn dispatch_select_for_tab_key(ui: &UiStore, tab_key: &str) {
    if let Some(local_id) = tab_key.strip_prefix("local:") {
        let _ = ui.invalidate_local_new_draft_permission();
        let generation = ui.next_request_generation();
        *ui.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
            host_id: None,
            shared_workspace_id: None,
            thread_id: local_id.to_owned(),
            target_local_seq: None,
            generation,
        });
        ui.clear_reopening_remote_without_selection();
        invalidate_page_consumer_and_pump(ui, PageConsumer::Transcript);
        ui.notify_recovery_target(Some(local_id.to_owned()), None, None);
        let _ = dispatch_navigation_command(
            ui,
            UiCommand::SelectThread {
                thread_id: local_id.to_owned(),
                tail_limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
            },
        );
    } else if let Some(rest) = tab_key.strip_prefix("remote:")
        && let Some((host_id, thread_id)) = rest.split_once(':')
    {
        if !ui.is_remote_host_valid_for_open(host_id) {
            return;
        }
        let _ = check_pending_thread_create_timeout(ui, Instant::now());
        if is_remote_open_blocked_by_pending_create(ui, host_id, None) {
            let msg = "该远端主机正在创建新会话，请稍候完成后再切换其他远端标签页".to_owned();
            let id = ui.toast.borrow_mut().show(ToastTone::Warning, msg);
            ui.signals.toast_action.set(None);
            ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
            let mut dirty = DirtyFlags::default();
            dirty.toast = true;
            ui.commit_dirty(&dirty);
            return;
        }
        let _ = ui.invalidate_local_new_draft_permission();
        let generation = ui.next_request_generation();
        *ui.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
            host_id: Some(host_id.to_owned()),
            shared_workspace_id: None,
            thread_id: thread_id.to_owned(),
            target_local_seq: None,
            generation,
        });
        ui.clear_reopening_remote_without_selection();
        invalidate_page_consumer_and_pump(ui, PageConsumer::Transcript);
        ui.notify_recovery_target(
            None,
            None,
            Some((host_id.to_owned(), thread_id.to_owned(), None)),
        );
        let _ = dispatch_navigation_command(
            ui,
            UiCommand::OpenRemoteThread {
                host_id: host_id.to_owned(),
                thread_id: thread_id.to_owned(),
                shared_workspace_id: None,
                tail_limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
                stream_queue_capacity: None,
            },
        );
    }
}

pub(crate) fn build_submit_command(payload: SendDraftPayload) -> Result<UiCommand, String> {
    let composed_content = compose_prompt_with_file_paths(&payload.content, &payload.files);
    let effective_draft_key = payload
        .submit_source
        .effective_draft_key(&payload.draft_key);

    if let Some(host_id) = payload.remote_host_id {
        let host_trimmed = host_id.trim();
        if host_trimmed.is_empty() {
            return Err("远端发送缺少有效的目标主机 ID，已保留草稿".to_owned());
        }
        let thread_id_opt = payload
            .thread_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        // F2: remote new-thread creation routes strictly through `CreateRemoteThread` with
        // non-empty `host_id` + `shared_workspace_id` validation (never empty `thread_id`).
        let Some(thread_id) = thread_id_opt else {
            let shared_ws = payload
                .remote_shared_workspace_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "远端新建会话缺少 shared_workspace_id，已保留草稿".to_owned())?;
            if !payload.references.is_empty() {
                return Err("远端新建会话暂不支持会话引用，已阻止发送并保留完整草稿".to_owned());
            }
            if !payload.images.is_empty() {
                return Err("远端新建会话暂不支持图片附件，已保留完整草稿".to_owned());
            }
            return Ok(UiCommand::CreateRemoteThread {
                host_id: host_trimmed.to_owned(),
                shared_workspace_id: shared_ws.to_owned(),
                harness: payload.harness,
                model_id: payload.model_id,
                thinking_level: payload.thinking_level,
                first_prompt: composed_content,
                annotations: payload.annotations,
            });
        };

        if !payload.images.is_empty() {
            return Ok(UiCommand::SendRemoteMediaPrompt {
                host_id: host_trimmed.to_owned(),
                thread_id: thread_id.to_owned(),
                shared_workspace_id: payload.remote_shared_workspace_id,
                content: composed_content,
                references: payload.references,
                annotations: payload.annotations,
                images: payload.images,
                draft_key: effective_draft_key,
                draft_version: payload.draft_version,
            });
        }
        if !payload.annotations.is_empty() {
            return Ok(UiCommand::SendRemoteAnnotatedPrompt {
                host_id: host_trimmed.to_owned(),
                thread_id: thread_id.to_owned(),
                shared_workspace_id: payload.remote_shared_workspace_id,
                content: composed_content,
                references: payload.references,
                annotations: payload.annotations,
                draft_key: effective_draft_key,
                draft_version: payload.draft_version,
            });
        }
        return Ok(UiCommand::SendRemoteThreadPrompt {
            host_id: host_trimmed.to_owned(),
            thread_id: thread_id.to_owned(),
            shared_workspace_id: payload.remote_shared_workspace_id,
            content: composed_content,
            references: payload.references,
            draft_key: effective_draft_key,
            draft_version: payload.draft_version,
        });
    }

    let origin = SubmitOrigin::User {
        draft_key: effective_draft_key,
        draft_version: payload.draft_version,
    };
    if !payload.images.is_empty() {
        return Ok(UiCommand::SubmitMediaPrompt {
            workspace_id: payload.workspace_id,
            thread_id: payload.thread_id,
            content: composed_content,
            harness: payload.harness,
            model_id: payload.model_id,
            thinking_level: payload.thinking_level,
            origin,
            references: payload.references,
            annotations: payload.annotations,
            images: payload.images,
        });
    }
    if !payload.annotations.is_empty() {
        return Ok(UiCommand::SubmitAnnotatedPrompt {
            workspace_id: payload.workspace_id,
            thread_id: payload.thread_id,
            content: composed_content,
            harness: payload.harness,
            model_id: payload.model_id,
            thinking_level: payload.thinking_level,
            origin,
            references: payload.references,
            annotations: payload.annotations,
        });
    }
    Ok(UiCommand::SubmitPrompt {
        request_next_prompts: payload.request_next_prompts,
        workspace_id: payload.workspace_id,
        thread_id: payload.thread_id,
        content: composed_content,
        harness: payload.harness,
        model_id: payload.model_id,
        thinking_level: payload.thinking_level,
        origin,
        references: payload.references,
    })
}

fn build_approval_command(decision: ApprovalDecision) -> UiCommand {
    if let Some(host_id) = decision.host_id {
        return UiCommand::ResolveRemoteInteraction {
            host_id,
            thread_id: decision.thread_id,
            shared_workspace_id: decision.shared_workspace_id,
            interaction_id: decision.interaction_id,
            action: RemoteInteractionAction::Approval {
                approved: decision.approved,
                note: decision.note,
            },
        };
    }
    if decision.for_session && decision.approved {
        UiCommand::ResolveApprovalForSession {
            thread_id: decision.thread_id,
            interaction_id: decision.interaction_id,
            note: decision.note,
        }
    } else {
        UiCommand::ResolveApproval {
            thread_id: decision.thread_id,
            interaction_id: decision.interaction_id,
            approved: decision.approved,
            note: decision.note,
        }
    }
}

fn build_question_command(submission: QuestionSubmission) -> UiCommand {
    if let Some(host_id) = submission.host_id {
        let action = if !submission.multi_answers.is_empty() {
            RemoteInteractionAction::MultiQuestion {
                answers: submission.multi_answers,
                cancel: submission.cancelled,
            }
        } else {
            RemoteInteractionAction::Question {
                selected_options: submission.selected_options,
                free_text: submission.free_text,
                cancel: submission.cancelled,
            }
        };
        return UiCommand::ResolveRemoteInteraction {
            host_id,
            thread_id: submission.thread_id,
            shared_workspace_id: submission.shared_workspace_id,
            interaction_id: submission.interaction_id,
            action,
        };
    }
    if submission.cancelled {
        UiCommand::CancelQuestion {
            thread_id: submission.thread_id,
            interaction_id: submission.interaction_id,
        }
    } else if !submission.multi_answers.is_empty() {
        UiCommand::ResolveMultiQuestion {
            thread_id: submission.thread_id,
            interaction_id: submission.interaction_id,
            answers: submission.multi_answers,
        }
    } else {
        UiCommand::ResolveQuestion {
            thread_id: submission.thread_id,
            interaction_id: submission.interaction_id,
            selected_options: submission.selected_options,
            free_text: submission.free_text,
        }
    }
}
