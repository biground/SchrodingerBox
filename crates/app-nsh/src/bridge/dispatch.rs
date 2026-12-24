//! Non-blocking command dispatcher, causal-order backpressure retry policy, async `DraftSaved`
//! graceful exit sequence, and unified `UiIntent` router (`WO-200 §6.3–§6.5`, `F1`–`F7`).

use std::collections::BTreeSet;
use std::rc::Rc;
use std::time::{Duration, Instant};

use nsh_core::prelude::{batch, spawn, timer, use_context};
use workbench_core::command::{CommandSendError, SendDisposition, UiCommand};
use workbench_core::model::{
    DEFAULT_TRANSCRIPT_PAGE_SIZE, SubmitOrigin, compose_prompt_with_file_paths,
};
use workbench_core::peer::RemoteInteractionAction;

use crate::contracts::{
    ApprovalDecision, DraftMutation, DraftMutationResult, DraftSubmitSource, OverlayDismissTarget,
    PreflightReviewOutcome, PreflightReviewRequest, QuestionSubmission, RevealAnnotationRequest,
    SendDraftPayload, ToastActionIntent, UiIntent, UiPreferencePatch,
};
use crate::platform_open::{open_workspace_folder, open_workspace_terminal};
use crate::runtime::{clear_cli_lifecycle_override, shutdown_core};
use crate::shell::layout::compute_shell_metrics;
use crate::shell::shortcuts::{collect_visible_f6_regions, cycle_f6_region};
use crate::store::{
    ActivePageRequest, ActiveSearchRequest, BackpressuredCommand, DirtyFlags,
    LatestSelectionTarget, UiStore,
};
use crate::theme::{
    TOAST_ACTION_DURATION, TOAST_DEFAULT_DURATION, ToastAction, ToastTone, apply_theme_mode,
    close_session_tab_preference, open_session_tab_preference, preferences::update_ui_preferences,
    set_auto_check_updates, set_code_font_size, set_code_font_size_px,
    set_custom_public_addr_preference, set_default_approval_mode_preference,
    set_default_harness_preference, set_default_thinking_level_preference,
    set_harness_binary_override, set_hidden_workspace_preference, set_humorous_process_copy,
    set_main_content_width_preference, set_manual_default_model_preference, set_motion_preference,
    set_new_session_model_policy, set_peer_share_channel_preference, set_pinned_thread_preference,
    set_prompt_prediction_enabled, set_prose_font_size, set_prose_font_size_px,
    set_remote_access_enabled_preference, set_session_nav_mode_preference,
    set_session_tab_active_preference, set_sidebar_width_preference, set_ui_density,
    toggle_detached_thread_preference, toggle_pinned_thread_preference,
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

/// Dispatches `cmd` to `CoreRuntime` without blocking the NSH engine thread while preserving
/// strict causal FIFO ordering for mutating writes under backpressure (`F3`).
pub fn dispatch_core_command(
    ui: &UiStore,
    cmd: UiCommand,
) -> Result<SendDisposition, CommandSendError> {
    let Some(core) = ui.core.as_ref() else {
        return Err(CommandSendError::Disconnected);
    };
    dispatch_core_command_with(ui, cmd, |c| core.try_send(c))
}

/// Parameterized core command dispatch preserving causal order under backpressure (testable).
pub(crate) fn dispatch_core_command_with<F>(
    ui: &UiStore,
    cmd: UiCommand,
    mut try_send: F,
) -> Result<SendDisposition, CommandSendError>
where
    F: FnMut(UiCommand) -> Result<SendDisposition, CommandSendError>,
{
    if *ui.shutdown_closing.borrow()
        && !matches!(cmd, UiCommand::SaveDraft { .. } | UiCommand::Shutdown)
    {
        return Err(CommandSendError::Disconnected);
    }

    let idempotent = is_idempotent_command(&cmd);
    let has_pending_mutating = !idempotent
        && ui
            .pending_backpressure
            .borrow()
            .iter()
            .any(|entry| !entry.idempotent);

    // F3: never allow a newer mutating command B to jump ahead of an unaccepted mutating command A.
    if has_pending_mutating {
        let kind = cmd.kind_name();
        ui.pending_backpressure
            .borrow_mut()
            .push(BackpressuredCommand {
                command: cmd.clone(),
                idempotent: false,
                attempts: 0,
            });
        show_backpressure_toast(
            ui,
            format!("cmd-backpressure:{kind}"),
            ToastTone::Warning,
            format!("核心命令队列繁忙，已按顺序暂存 {kind} 等待重试"),
        );
        if let Some(hook) = ui.backpressure_retry_hook.borrow().clone() {
            hook();
        }
        return Err(CommandSendError::Backpressure {
            command: Box::new(cmd),
            capacity: 0,
        });
    }

    let result = try_send(cmd);
    match &result {
        Ok(SendDisposition::Queued | SendDisposition::Coalesced) => {}
        Err(CommandSendError::Backpressure { command, capacity }) => {
            let kind = command.kind_name();
            ui.pending_backpressure
                .borrow_mut()
                .push(BackpressuredCommand {
                    command: (**command).clone(),
                    idempotent,
                    attempts: 0,
                });
            show_backpressure_toast(
                ui,
                format!("cmd-backpressure:{kind}"),
                ToastTone::Warning,
                format!("核心命令队列繁忙（上限 {capacity}），已暂存 {kind} 等待自动重试"),
            );
            if let Some(hook) = ui.backpressure_retry_hook.borrow().clone() {
                hook();
            }
        }
        Err(CommandSendError::Disconnected) => {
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

/// Retries previously backpressured commands in strict FIFO order (`F3`).
pub fn retry_backpressured_commands(ui: &UiStore) -> usize {
    let Some(core) = ui.core.as_ref() else {
        return 0;
    };
    retry_backpressured_with(ui, |cmd| core.try_send(cmd))
}

/// Core FIFO backpressure retry implementation parameterized by sender for deterministic testing.
///
/// Exhausted mutating commands are NEVER dropped: their full original [`UiCommand`] payload is
/// moved into `ui.exhausted_backpressure` so automatic spinning stops while the user can manually
/// retry or cancel them (`F3`).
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

    let mut sent = 0usize;
    let mut remaining = Vec::new();
    let mut blocked = false;
    let mut newly_exhausted: Vec<BackpressuredCommand> = Vec::new();

    for mut entry in queued {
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
                newly_exhausted.push(entry);
            }
            continue;
        }
        entry.attempts = entry.attempts.saturating_add(1);
        match try_send(entry.command.clone()) {
            Ok(_) => sent += 1,
            Err(CommandSendError::Backpressure { command, .. }) => {
                entry.command = *command;
                if entry.attempts >= max_attempts {
                    if !entry.idempotent {
                        newly_exhausted.push(entry);
                    }
                    // Stop spinning on this exhausted command; preserve causal order by pausing
                    // any subsequent mutating commands until user retries/cancels or next turn.
                    blocked = true;
                } else {
                    remaining.push(entry);
                    blocked = true;
                }
            }
            Err(CommandSendError::Disconnected) => {
                remaining.push(entry);
                blocked = true;
            }
        }
    }

    if !remaining.is_empty() {
        let mut slot = ui.pending_backpressure.borrow_mut();
        remaining.extend(slot.drain(..));
        *slot = remaining;
    }

    if !newly_exhausted.is_empty() {
        let last_kind = newly_exhausted
            .last()
            .map(|e| e.command.kind_name())
            .unwrap_or("Command");
        ui.exhausted_backpressure
            .borrow_mut()
            .extend(newly_exhausted);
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
            format!("命令 {last_kind} 重试多次仍拥塞，已保留原内容，可手动重试或取消"),
        );
    }

    if !ui.pending_backpressure.borrow().is_empty()
        && !*ui.shutdown_closing.borrow()
        && let Some(hook) = ui.backpressure_retry_hook.borrow().clone()
    {
        hook();
    }

    sent
}

/// Moves preserved exhausted commands back into the active FIFO queue (resetting attempts to 0)
/// and immediately performs one retry pass (`F3`).
pub fn retry_exhausted_commands(ui: &UiStore) -> usize {
    let mut restored: Vec<BackpressuredCommand> =
        std::mem::take(&mut *ui.exhausted_backpressure.borrow_mut());
    if restored.is_empty() {
        return retry_backpressured_commands(ui);
    }
    for entry in &mut restored {
        entry.attempts = 0;
    }
    {
        let mut pending = ui.pending_backpressure.borrow_mut();
        restored.extend(pending.drain(..));
        *pending = restored;
    }
    let next_ex = ui
        .signals
        .exhausted_commands_rev
        .get_untracked()
        .saturating_add(1);
    ui.signals.exhausted_commands_rev.set(next_ex);
    retry_backpressured_commands(ui)
}

/// Flushes `UiCommand::SaveDraft` for every dirty draft owner (local, empty-state, and remote
/// keys) plus the active composer draft if unconfirmed (`F2`, `F3`).
///
/// Returns `(draft_key, target_version)` pairs for every `SaveDraft` accepted by `CoreRuntime`.
pub fn flush_all_dirty_drafts(ui: &UiStore) -> Vec<(String, u64)> {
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
        return Vec::new();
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
    let mut unsent_keys = Vec::new();
    for payload in payloads {
        let dk = payload.draft_key.clone();
        let ver = payload.version;
        let sent = if let Some(core) = ui.core.as_ref() {
            if core
                .try_send(UiCommand::SaveDraft {
                    payload: payload.clone(),
                })
                .is_ok()
            {
                true
            } else {
                // P2-2: fall back to `dispatch_core_command` so backpressured `SaveDraft` is
                // retained in the FIFO queue instead of silently dropped.
                dispatch_core_command(ui, UiCommand::SaveDraft { payload }).is_ok()
            }
        } else {
            false
        };
        if sent {
            flushed.push((dk, ver));
        } else {
            unsent_keys.push(dk);
        }
    }
    if !unsent_keys.is_empty() && *ui.shutdown_closing.borrow() {
        ui.transient.borrow_mut().startup_error = Some(format!(
            "退出时草稿未能立即发送保存：{}",
            unsent_keys.join(", ")
        ));
    }
    flushed
}

/// Executes the `F3` unified graceful shutdown sequence:
/// 1. Seals new business commands (`shutdown_closing = true` + signal so root tray effect removes tray);
/// 2. Flushes buffered stream deltas synchronously (`try_borrow_mut` safe, never re-entering `PumpDriver`);
/// 3. Flushes **all** dirty draft owners (including remote keys) via `SaveDraft` and registers
///    `(draft_key, target_version)` ack waiters;
/// 4. When running inside the live NSH engine (`call_nsh_quit == true` & `try_os().is_some()`),
///    awaits matching `CoreEvent::DraftSaved { applied: true }` receipts while the event pump stays
///    alive (bounded to `250 ms`), requests `core.request_shutdown()`, awaits off-engine
///    `shutdown_core()` completion, cleans up hooks/rows, and ONLY THEN calls `desktop::quit()`
///    (Windows `process::exit` safe!);
/// 5. Outside a live engine (unit tests / `on_app_quit` fallback), performs non-blocking teardown
///    on a background thread immediately.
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

    // 2. Flush every dirty draft owner (local + remote keys) and register ack waiters.
    let sent_drafts = flush_all_dirty_drafts(ui);
    let waiters: Vec<(String, u64, flume::Receiver<bool>)> = sent_drafts
        .into_iter()
        .map(|(dk, ver)| {
            let rx = ui.register_draft_save_waiter(dk.clone(), ver);
            (dk, ver, rx)
        })
        .collect();

    let core_opt = ui.core.clone();

    // 3. Live NSH async teardown: keep pump alive to observe `DraftSaved`, then wait off-engine
    //    `shutdown_core()` completion before calling `desktop::quit()` (`F3`, `P2-2`).
    if call_nsh_quit && nsh_core::element::try_os().is_some() {
        let ui_weak_waiters = waiters;
        let core_async = core_opt;
        let shutdown_sig = ui.signals.shutdown_closing;
        let ui_weak = ui
            .app_owner
            .run(|| use_context::<Rc<UiStore>>().map(|arc| Rc::downgrade(&arc)));
        ui.app_owner.run(move || {
            spawn(async move {
                let deadline = Instant::now() + Duration::from_millis(GRACEFUL_EXIT_DRAFT_WAIT_MS);
                let mut unconfirmed: Vec<String> = Vec::new();
                for (dk, _ver, rx) in ui_weak_waiters {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        unconfirmed.push(format!("{dk}(timeout)"));
                        continue;
                    }
                    // Poll non-blockingly in short slices while the event pump remains alive on
                    // the engine thread to receive `CoreEvent::DraftSaved`.
                    loop {
                        match rx.try_recv() {
                            Ok(true) => break,
                            Ok(false) => {
                                unconfirmed.push(format!("{dk}(applied=false)"));
                                break;
                            }
                            Err(flume::TryRecvError::Disconnected) => {
                                unconfirmed.push(format!("{dk}(disconnected)"));
                                break;
                            }
                            Err(flume::TryRecvError::Empty) => {
                                let rem = deadline.saturating_duration_since(Instant::now());
                                if rem.is_zero() {
                                    unconfirmed.push(format!("{dk}(timeout)"));
                                    break;
                                }
                                timer(rem.min(Duration::from_millis(10))).await;
                            }
                        }
                    }
                }
                if !unconfirmed.is_empty()
                    && let Some(store) = ui_weak.as_ref().and_then(std::rc::Weak::upgrade)
                {
                    store.transient.borrow_mut().startup_error = Some(format!(
                        "退出时部分草稿未确认落盘：{}",
                        unconfirmed.join(", ")
                    ));
                }

                if let Some(core) = core_async {
                    core.request_shutdown();
                }

                // Run synchronous `shutdown_core()` off the engine thread and await completion
                // before invoking `desktop::quit()` (prevents Windows `process::exit` races).
                let (done_tx, done_rx) = flume::bounded::<bool>(1);
                let _ = std::thread::Builder::new()
                    .name("sb-nsh-shutdown".into())
                    .spawn(move || {
                        let stopped = shutdown_core();
                        let _ = done_tx.try_send(stopped);
                    });
                let join_deadline =
                    Instant::now() + Duration::from_millis(GRACEFUL_EXIT_CORE_JOIN_WAIT_MS);
                loop {
                    match done_rx.try_recv() {
                        Ok(_) | Err(flume::TryRecvError::Disconnected) => break,
                        Err(flume::TryRecvError::Empty) => {
                            let rem = join_deadline.saturating_duration_since(Instant::now());
                            if rem.is_zero() {
                                break;
                            }
                            timer(rem.min(Duration::from_millis(15))).await;
                        }
                    }
                }

                let _ = shutdown_sig;
                if nsh_core::element::try_os().is_some() {
                    nsh_core::element::desktop::quit();
                }
            });
        });
        return;
    }

    // Non-engine / `on_app_quit` fallback teardown off the engine thread.
    let _ = std::thread::Builder::new()
        .name("sb-nsh-shutdown".into())
        .spawn(move || {
            if !waiters.is_empty() {
                let deadline = Instant::now() + Duration::from_millis(GRACEFUL_EXIT_DRAFT_WAIT_MS);
                for (_, _, rx) in waiters {
                    let rem = deadline.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        break;
                    }
                    let _ = rx.recv_timeout(rem);
                }
            }
            if let Some(core) = core_opt {
                core.request_shutdown();
            }
            let _ = shutdown_core();
        });
}

/// Applies one typed single-writer composer draft mutation (`F2`).
pub fn apply_draft_mutation(
    ui: &UiStore,
    target_owner: Option<&str>,
    expected_version: Option<u64>,
    mutation: DraftMutation,
    dirty: &mut DirtyFlags,
) -> DraftMutationResult {
    let resolved_owner: Option<String> = target_owner
        .map(str::to_owned)
        .filter(|s| !s.is_empty())
        .or_else(|| ui.model.borrow().active_composer_draft_key());
    let owner_ref = resolved_owner.as_deref();
    let draft_key = resolved_owner.clone().unwrap_or_default();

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

/// Central intent handler owned by `205` — the sole write entry point for all 11 Stage 2 features.
pub fn handle_intent(ui: &UiStore, intent: UiIntent) {
    if matches!(intent, UiIntent::Custom { .. }) {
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
            // F2: flush dirty drafts before switching target so unconfirmed edits are saved.
            let _ = flush_all_dirty_drafts(ui);
            let generation = ui.next_request_generation();
            *ui.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
                host_id: host_id.clone(),
                shared_workspace_id: shared_workspace_id.clone(),
                thread_id: thread_id.clone(),
                generation,
            });
            // F4: notify recovery coordinator immediately when switching threads mid-recovery.
            if let Some(hook) = ui.recovery_target_hook.borrow().clone() {
                if let Some(hid) = host_id {
                    hook(
                        None,
                        Some((hid.clone(), thread_id.clone(), shared_workspace_id.clone())),
                    );
                } else {
                    hook(Some(thread_id.clone()), None);
                }
            }
            if let Some(host_id) = host_id {
                let _ = dispatch_core_command(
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
                let _ = dispatch_core_command(
                    ui,
                    UiCommand::SelectThreadAtSeq {
                        thread_id: thread_id.clone(),
                        target_seq: *seq,
                        tail_limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
                    },
                );
            } else {
                let _ = dispatch_core_command(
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
        } => {
            let _ = flush_all_dirty_drafts(ui);
            let generation = ui.next_request_generation();
            *ui.latest_selection.borrow_mut() =
                Some(LatestSelectionTarget::NewThread { generation });
            {
                let mut model = ui.model.borrow_mut();
                if let Some(ws) = workspace_id {
                    model.active_workspace_id = ws.clone();
                }
                if let Some(h) = harness {
                    model.set_new_thread_harness(*h);
                }
                model.active_thread_id = None;
                let _ = model.close_active_remote_thread();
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
            let generation = ui.next_request_generation();
            *ui.active_search.borrow_mut() = Some(ActiveSearchRequest {
                consumer: *consumer,
                query: query.clone(),
                inbox_only: *inbox_only,
                page: *page,
                generation,
            });
            let _ = dispatch_core_command(
                ui,
                UiCommand::SearchThreads {
                    query: query.clone(),
                    inbox_only: *inbox_only,
                    page: *page,
                    page_size: *page_size,
                },
            );
        }
        UiIntent::LoadOlderTranscript {
            consumer,
            thread_id,
            before_seq,
            limit,
        } => {
            let generation = ui.next_request_generation();
            *ui.active_page_request.borrow_mut() = Some(ActivePageRequest {
                consumer: *consumer,
                thread_id: thread_id.clone(),
                generation,
            });
            let _ = dispatch_core_command(
                ui,
                UiCommand::LoadOlderTranscriptPage {
                    thread_id: thread_id.clone(),
                    before_seq: *before_seq,
                    limit: *limit,
                },
            );
        }
        UiIntent::LoadNewerTranscript {
            consumer,
            thread_id,
            after_seq,
            limit,
        } => {
            let generation = ui.next_request_generation();
            *ui.active_page_request.borrow_mut() = Some(ActivePageRequest {
                consumer: *consumer,
                thread_id: thread_id.clone(),
                generation,
            });
            let _ = dispatch_core_command(
                ui,
                UiCommand::LoadNewerTranscriptPage {
                    thread_id: thread_id.clone(),
                    after_seq: *after_seq,
                    limit: *limit,
                },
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
            // F7: route through `LayoutState::ensure_right_panel_visible(vw)` so 640-759 DIP
            // drawer mode becomes reachable instead of staying hidden.
            let vw = ui.signals.viewport_width.get_untracked();
            let vh = ui.signals.viewport_height.get_untracked();
            let visible = {
                let mut layout = ui.layout.borrow_mut();
                layout.right_panel_tab = route.tab();
                layout.ensure_right_panel_visible(vw);
                compute_shell_metrics(&layout, vw, vh).right_panel_visible
            };
            batch(|| {
                ui.signals.right_panel_route.set(*route);
                ui.signals.right_panel_open.set(visible);
            });
            dirty.workspace = true;
        }
        UiIntent::CloseRightPanel => {
            let vw = ui.signals.viewport_width.get_untracked();
            let vh = ui.signals.viewport_height.get_untracked();
            let visible = {
                let mut layout = ui.layout.borrow_mut();
                layout.close_right_panel(vw);
                compute_shell_metrics(&layout, vw, vh).right_panel_visible
            };
            ui.signals.right_panel_open.set(visible);
            dirty.workspace = true;
        }
        UiIntent::ToggleSidebar => {
            let collapsed = !ui.signals.sidebar_collapsed.get_untracked();
            ui.layout.borrow_mut().sidebar_user_open = !collapsed;
            ui.signals.sidebar_collapsed.set(collapsed);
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
            ui.transient.borrow_mut().palette_search_results = None;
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
                let vw = ui.signals.viewport_width.get_untracked();
                let vh = ui.signals.viewport_height.get_untracked();
                let visible = {
                    let mut layout = ui.layout.borrow_mut();
                    layout.close_right_panel(vw);
                    compute_shell_metrics(&layout, vw, vh).right_panel_visible
                };
                ui.signals.right_panel_open.set(visible);
                dirty.workspace = true;
            } else {
                let mut overlays = ui.overlays.borrow_mut();
                match target {
                    OverlayDismissTarget::CommandPalette => {
                        overlays.palette_open = false;
                        overlays.palette_initial_query = None;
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
                    OverlayDismissTarget::HeaderMoreMenu => overlays.header_more_menu_open = false,
                    OverlayDismissTarget::WorkspaceQuickMenu => {
                        overlays.workspace_quick_menu_open = false
                    }
                    OverlayDismissTarget::NewThreadMenu => overlays.new_thread_menu_open = false,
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
                    OverlayDismissTarget::PeerManagerModal => overlays.peer_manager_open = false,
                    OverlayDismissTarget::AnnotationPopover => {
                        overlays.annotation_popover_open = false
                    }
                    OverlayDismissTarget::ResponsiveDrawer => unreachable!(),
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
            switch_to_session_tab_key(ui, tab_key);
            dirty.session_tabs = true;
        }
        UiIntent::CycleSessionTab { reverse } => {
            let next = ui.session_tabs.borrow_mut().cycle_tab(*reverse);
            if let Some(tab_key) = next {
                switch_to_session_tab_key(ui, &tab_key);
                dirty.session_tabs = true;
            }
        }
        UiIntent::JumpSessionTab { one_based } => {
            let next = ui.session_tabs.borrow_mut().jump_to_shortcut(*one_based);
            if let Some(tab_key) = next {
                switch_to_session_tab_key(ui, &tab_key);
                dirty.session_tabs = true;
            }
        }
        UiIntent::CloseSessionTab { tab_key } => {
            let next_active = ui.session_tabs.borrow_mut().close_tab(tab_key);
            let _ = close_session_tab_preference(tab_key);
            let _ = set_session_tab_active_preference(next_active.clone());
            let _ = ui.sync_preferences_from_authoritative();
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
            if let Some(restored) = ui.session_tabs.borrow_mut().reopen_last_closed() {
                let _ = open_session_tab_preference(restored.clone(), None);
                let _ = set_session_tab_active_preference(Some(restored.clone()));
                let _ = ui.sync_preferences_from_authoritative();
                dispatch_select_for_tab_key(ui, &restored);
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
            let cmd = build_approval_command(decision.clone());
            let _ = dispatch_core_command(ui, cmd);
        }
        UiIntent::SubmitQuestion(submission) => {
            let cmd = build_question_command(submission.clone());
            let _ = dispatch_core_command(ui, cmd);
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
            update_ui_preferences(|slot| {
                *slot = next_prefs.clone();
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
            ui.signals.settings_open.set(false);
            ui.signals.workbench_open.set(false);
            begin_graceful_quit(ui, true);
            return;
        }
        UiIntent::RetryExhaustedCommands => {
            let _ = retry_exhausted_commands(ui);
        }
        UiIntent::CancelBackpressuredCommand { index } => {
            let removed = {
                let mut list = ui.exhausted_backpressure.borrow_mut();
                if *index < list.len() {
                    Some(list.remove(*index))
                } else {
                    None
                }
            };
            if removed.is_some() {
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
        UiIntent::DispatchCore(cmd) => {
            let _ = dispatch_core_command(ui, (**cmd).clone());
        }
        UiIntent::Custom { .. } => unreachable!(),
    }
    ui.commit_dirty(&dirty);
}

fn handle_submit_draft(ui: &UiStore, payload: SendDraftPayload, dirty: &mut DirtyFlags) {
    // 1. F2: run frozen preflight annotation review (fail-closed if annotations present & unverified).
    let req = PreflightReviewRequest {
        request_id: ui.next_reveal_request_id(),
        draft_key: payload.draft_key.clone(),
        draft_version: payload.draft_version,
        host_id: payload.remote_host_id.clone(),
        thread_id: payload.thread_id.clone(),
        annotations: payload.annotations.clone(),
    };
    let reviewer: Rc<dyn crate::contracts::PreflightReviewPort> =
        Rc::clone(&*ui.preflight_review.borrow());
    let preflight = reviewer.review_before_submit(ui, &req);
    if !preflight.is_ready() {
        let reason = match preflight {
            PreflightReviewOutcome::Ready => unreachable!(),
            PreflightReviewOutcome::NeedPage { thread_id, .. } => {
                format!("批注目标消息页尚未加载（{thread_id}），请加载后再发送")
            }
            PreflightReviewOutcome::Loading { .. } => {
                "正在后台复核批注引用内容，请稍候再发送".to_owned()
            }
            PreflightReviewOutcome::StaleLocked { reason, .. }
            | PreflightReviewOutcome::Blocked { reason } => reason,
        };
        ui.transient.borrow_mut().last_submit_rejection = Some(reason.clone());
        let id = ui.toast.borrow_mut().show(ToastTone::Warning, reason);
        ui.signals.toast_action.set(None);
        ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
        dirty.composer = true;
        dirty.toast = true;
        dirty.transient = true;
        return;
    }

    // 2. Validate & build Core command (preserving files, remote creation validation, queued origin).
    match build_submit_command(payload) {
        Ok(cmd) => {
            ui.transient.borrow_mut().last_submit_rejection = None;
            let _ = dispatch_core_command(ui, cmd);
            dirty.composer = true;
        }
        Err(reason) => {
            ui.transient.borrow_mut().last_submit_rejection = Some(reason.clone());
            let id = ui.toast.borrow_mut().show(ToastTone::Error, reason);
            ui.signals.toast_action.set(None);
            ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
            dirty.composer = true;
            dirty.toast = true;
            dirty.transient = true;
        }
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

fn switch_to_session_tab_key(ui: &UiStore, tab_key: &str) {
    let _ = flush_all_dirty_drafts(ui);
    let _ = set_session_tab_active_preference(Some(tab_key.to_owned()));
    let _ = ui.sync_preferences_from_authoritative();
    ui.session_tabs.borrow_mut().set_active(tab_key);
    dispatch_select_for_tab_key(ui, tab_key);
}

fn dispatch_select_for_tab_key(ui: &UiStore, tab_key: &str) {
    if let Some(local_id) = tab_key.strip_prefix("local:") {
        let generation = ui.next_request_generation();
        *ui.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
            host_id: None,
            shared_workspace_id: None,
            thread_id: local_id.to_owned(),
            generation,
        });
        if let Some(hook) = ui.recovery_target_hook.borrow().clone() {
            hook(Some(local_id.to_owned()), None);
        }
        let _ = dispatch_core_command(
            ui,
            UiCommand::SelectThread {
                thread_id: local_id.to_owned(),
                tail_limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
            },
        );
    } else if let Some(rest) = tab_key.strip_prefix("remote:")
        && let Some((host_id, thread_id)) = rest.split_once(':')
    {
        let generation = ui.next_request_generation();
        *ui.latest_selection.borrow_mut() = Some(LatestSelectionTarget::Thread {
            host_id: Some(host_id.to_owned()),
            shared_workspace_id: None,
            thread_id: thread_id.to_owned(),
            generation,
        });
        if let Some(hook) = ui.recovery_target_hook.borrow().clone() {
            hook(None, Some((host_id.to_owned(), thread_id.to_owned(), None)));
        }
        let _ = dispatch_core_command(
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
