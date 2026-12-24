//! Non-blocking command dispatcher, bounded backpressure retry policy, graceful non-blocking
//! exit sequence, and unified `UiIntent` router (`WO-200 §6.3–§6.5`, `P1-5`, `P1-6`, `P1-7`, `P1-8`).

use std::time::{Duration, Instant};

use nsh_core::prelude::batch;
use workbench_core::command::{CommandSendError, SendDisposition, UiCommand};
use workbench_core::model::{DEFAULT_TRANSCRIPT_PAGE_SIZE, SubmitOrigin};
use workbench_core::peer::RemoteInteractionAction;
use workbench_core::process::LifecycleMode;

use crate::contracts::{
    ApprovalDecision, OverlayDismissTarget, QuestionSubmission, RevealAnnotationRequest,
    SendDraftPayload, ToastActionIntent, UiIntent,
};
use crate::platform_open::{open_workspace_folder, open_workspace_terminal};
use crate::runtime::{clear_cli_lifecycle_override, shutdown_core};
use crate::shell::shortcuts::{collect_visible_f6_regions, cycle_f6_region};
use crate::store::{BackpressuredCommand, DirtyFlags, UiStore};
use crate::theme::{
    TOAST_DEFAULT_DURATION, ToastTone, close_session_tab_preference, open_session_tab_preference,
    preferences::update_ui_preferences, set_session_tab_active_preference,
};
use crate::window::{SettingsOpenAction, sync_quit_mode_for_lifecycle, tray::sync_nsh_tray};

/// Maximum retry attempts for idempotent load commands under sustained backpressure (`P1-6`).
pub const MAX_IDEMPOTENT_BACKPRESSURE_RETRIES: u8 = 5;
/// Maximum retry attempts for confirmed-unaccepted mutating commands (`P1-6`).
pub const MAX_MUTATING_BACKPRESSURE_RETRIES: u8 = 8;
/// Upper bound waiting for pending draft persistence during graceful exit (`WO-200 §6.4`, `P1-5`).
pub const GRACEFUL_EXIT_DRAFT_WAIT_MS: u64 = 250;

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

/// Dispatches `cmd` to `CoreRuntime` without blocking the NSH engine thread.
///
/// - Rejects new non-save/non-shutdown commands once graceful shutdown has begun (`P1-5`).
/// - On [`CommandSendError::Backpressure`], preserves the unsent command with idempotency
///   metadata in `ui.pending_backpressure` for scheduled retry (`P1-6`) and shows a deduped Toast.
pub fn dispatch_core_command(
    ui: &UiStore,
    cmd: UiCommand,
) -> Result<SendDisposition, CommandSendError> {
    if *ui.shutdown_closing.borrow()
        && !matches!(cmd, UiCommand::SaveDraft { .. } | UiCommand::Shutdown)
    {
        return Err(CommandSendError::Disconnected);
    }
    let Some(core) = ui.core.as_ref() else {
        return Err(CommandSendError::Disconnected);
    };
    let idempotent = is_idempotent_command(&cmd);
    let result = core.try_send(cmd);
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
            let _ = ui.toast.borrow_mut().show_deduped(
                format!("cmd-backpressure:{kind}"),
                ToastTone::Warning,
                format!("核心命令队列繁忙（上限 {capacity}），已暂存 {kind} 等待自动重试"),
                TOAST_DEFAULT_DURATION,
                Instant::now(),
            );
            ui.signals
                .toast_action
                .set(Some(ToastActionIntent::RetryBackpressuredCommands));
            let next = ui.signals.toast_rev.get_untracked().saturating_add(1);
            ui.signals.toast_rev.set(next);
            if let Some(hook) = ui.backpressure_retry_hook.borrow().clone() {
                hook();
            }
        }
        Err(CommandSendError::Disconnected) => {
            let _ = ui.toast.borrow_mut().show_deduped(
                "core-disconnected",
                ToastTone::Error,
                "后台核心已断开，本地草稿已保留",
                TOAST_DEFAULT_DURATION,
                Instant::now(),
            );
            ui.signals.toast_action.set(None);
            let next = ui.signals.toast_rev.get_untracked().saturating_add(1);
            ui.signals.toast_rev.set(next);
        }
    }
    result
}

/// Retries previously backpressured commands in strict FIFO order (`P1-6`).
///
/// - Idempotent loads stop after [`MAX_IDEMPOTENT_BACKPRESSURE_RETRIES`] attempts so stale loads
///   never loop forever.
/// - Confirmed-unaccepted mutating commands retry in order up to
///   [`MAX_MUTATING_BACKPRESSURE_RETRIES`] attempts and report visible failure if exhausted.
pub fn retry_backpressured_commands(ui: &UiStore) -> usize {
    let Some(core) = ui.core.as_ref() else {
        return 0;
    };
    retry_backpressured_with(ui, |cmd| core.try_send(cmd))
}

/// Core FIFO backpressure retry implementation parameterized by sender for deterministic testing.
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
    let mut exhausted_mutating: Option<&'static str> = None;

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
                exhausted_mutating = Some(entry.command.kind_name());
            }
            continue;
        }
        entry.attempts = entry.attempts.saturating_add(1);
        match try_send(entry.command.clone()) {
            Ok(_) => sent += 1,
            Err(CommandSendError::Backpressure { command, .. }) => {
                entry.command = *command;
                remaining.push(entry);
                blocked = true;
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

    if let Some(kind) = exhausted_mutating {
        let _ = ui.toast.borrow_mut().show_deduped(
            format!("cmd-backpressure-exhausted:{kind}"),
            ToastTone::Error,
            format!("命令 {kind} 重试多次仍拥塞，请稍后手动重试"),
            TOAST_DEFAULT_DURATION,
            Instant::now(),
        );
        ui.signals.toast_action.set(None);
        let next = ui.signals.toast_rev.get_untracked().saturating_add(1);
        ui.signals.toast_rev.set(next);
    }

    // P2-2: if backpressured commands remain (e.g. triggered via Toast action), re-arm the
    // bounded retry timer so they do not wait idly for the next Core event.
    if !ui.pending_backpressure.borrow().is_empty()
        && !*ui.shutdown_closing.borrow()
        && let Some(hook) = ui.backpressure_retry_hook.borrow().clone()
    {
        hook();
    }

    sent
}

/// Executes the `WO-200 §6.4` graceful shutdown sequence without blocking the NSH engine thread
/// (`P1-5`):
/// 1. Seals new commands (`shutdown_closing = true`);
/// 2. Flushes any buffered local/remote stream deltas via `pump_flush_hook`;
/// 3. Flushes the active composer draft (`SaveDraft`) so Core persists it before teardown;
/// 4. Removes the OS system tray icon (`set_tray(None)`);
/// 5. Signals `core.request_shutdown()` and spawns a **non-engine** background thread that gives
///    draft persistence up to `250 ms` before calling idempotent `shutdown_core()`.
pub fn begin_graceful_quit(ui: &UiStore, call_nsh_quit: bool) {
    let already_closing = {
        let mut closing = ui.shutdown_closing.borrow_mut();
        let prev = *closing;
        *closing = true;
        prev
    };

    if !already_closing {
        // 1. Flush any pending stream deltas into UiStore immediately.
        if let Some(flush_hook) = ui.pump_flush_hook.borrow().clone() {
            flush_hook();
        }

        // 2. Persist active composer draft (SaveDraft is still permitted while closing).
        let active_draft = {
            let model = ui.model.borrow();
            let active_tid = model.active_thread_id.as_deref();
            let payload = model.draft_payload_for(active_tid);
            (payload.version > 0 || !payload.text.is_empty() || !payload.references.is_empty())
                .then_some(payload)
        };
        let mut flushed_draft = false;
        if let Some(payload) = active_draft
            && let Some(core) = ui.core.as_ref()
        {
            flushed_draft = core.try_send(UiCommand::SaveDraft { payload }).is_ok();
        }

        // 3. Remove tray icon cleanly before requesting core shutdown.
        if nsh_core::element::try_os().is_some() {
            nsh_core::element::desktop::set_tray(None);
        }

        // 4. Request async shutdown and run bounded 250ms draft-settle + `shutdown_sync` off the
        //    engine thread so `on_app_quit` / window callbacks never block the UI loop.
        let core_opt = ui.core.clone();
        let _ = std::thread::Builder::new()
            .name("sb-nsh-shutdown".into())
            .spawn(move || {
                if flushed_draft {
                    std::thread::sleep(Duration::from_millis(GRACEFUL_EXIT_DRAFT_WAIT_MS));
                }
                if let Some(core) = core_opt {
                    core.request_shutdown();
                }
                let _ = shutdown_core();
            });
    }

    if call_nsh_quit && nsh_core::element::try_os().is_some() {
        nsh_core::element::desktop::quit();
    }
}

/// Central intent handler owned by `205` — the sole write entry point for all 11 Stage 2 features.
pub fn handle_intent(ui: &UiStore, intent: UiIntent) {
    // Allow Stage 2 features registered via `FeatureCtx::register_intent_handler` to observe/handle
    // extensible intents cleanly before or alongside built-in handling (`P1-8`).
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
        UiIntent::SendDraft(payload) | UiIntent::SteerOrQueue(payload) => {
            let cmd = build_submit_command(payload.clone());
            let _ = dispatch_core_command(ui, cmd);
            dirty.composer = true;
        }
        UiIntent::AttachReference {
            target_thread_id,
            reference,
        } => {
            let saved = ui
                .model
                .borrow_mut()
                .attach_draft_reference(target_thread_id.as_deref(), reference.clone());
            if let Some(payload) = saved {
                let _ = dispatch_core_command(ui, UiCommand::SaveDraft { payload });
                dirty.composer = true;
            }
        }
        UiIntent::OpenRightRoute(route) => {
            {
                let mut layout = ui.layout.borrow_mut();
                layout.right_panel_user_open = Some(true);
                layout.right_panel_tab = route.tab();
            }
            batch(|| {
                ui.signals.right_panel_route.set(*route);
                ui.signals.right_panel_open.set(true);
            });
            dirty.workspace = true;
        }
        UiIntent::CloseRightPanel => {
            ui.layout.borrow_mut().right_panel_user_open = Some(false);
            ui.signals.right_panel_open.set(false);
            dirty.workspace = true;
        }
        UiIntent::ToggleSidebar => {
            let collapsed = !ui.signals.sidebar_collapsed.get_untracked();
            ui.layout.borrow_mut().sidebar_user_open = !collapsed;
            ui.signals.sidebar_collapsed.set(collapsed);
            dirty.sidebar = true;
        }
        UiIntent::OpenSettings(section) => {
            let action = ui
                .settings_coordinator
                .borrow_mut()
                .request_open(Some(*section));
            match action {
                SettingsOpenAction::FocusAndSwitch(target)
                | SettingsOpenAction::CoalescedInFlight(target)
                | SettingsOpenAction::SpawnWindow(target) => {
                    batch(|| {
                        ui.signals.settings_section.set(target);
                        ui.signals.settings_open.set(true);
                    });
                    let _ = ui.settings_coordinator.borrow_mut().finish_open(true, true);
                }
            }
            dirty.settings = true;
        }
        UiIntent::CloseSettings => {
            ui.signals.settings_open.set(false);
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
            let mut overlays = ui.overlays.borrow_mut();
            overlays.palette_open = false;
            overlays.palette_initial_query = None;
            dirty.overlay = true;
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
                // P2-8: never hold `ui.overlays.borrow_mut()` while firing reactive Signal setters.
                ui.layout.borrow_mut().right_panel_user_open = Some(false);
                ui.signals.right_panel_open.set(false);
                dirty.workspace = true;
            } else {
                let mut overlays = ui.overlays.borrow_mut();
                match target {
                    OverlayDismissTarget::CommandPalette => {
                        overlays.palette_open = false;
                        overlays.palette_initial_query = None;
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
            let _ =
                ui.toast
                    .borrow_mut()
                    .show_with_action(ToastTone::Info, "已关闭会话标签页", "撤销");
            ui.signals
                .toast_action
                .set(Some(ToastActionIntent::ReopenClosedTab));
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
            thread_id,
            item_id,
            annotation_id,
        } => {
            let request = RevealAnnotationRequest {
                request_id: ui.next_reveal_request_id(),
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
                .or_else(|| ui.model.borrow().active_thread_id.clone());
            let payload = {
                let mut model = ui.model.borrow_mut();
                let mut text = model.draft_payload_for(target_id.as_deref()).text;
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push_str("\n\n");
                }
                text.push_str(conclusion_markdown);
                model.set_draft_text(target_id.as_deref(), text)
            };
            let _ = dispatch_core_command(ui, UiCommand::SaveDraft { payload });
            dirty.composer = true;
        }
        UiIntent::UpdatePreferences(prefs) => {
            // P1-7: write through the single authoritative `theme/preferences.rs` state & disk
            // first, then mirror back into `ui.preferences` Signal.
            let next_prefs = (**prefs).clone();
            let watchdog_cfg = next_prefs.watchdog_config();
            update_ui_preferences(|slot| {
                *slot = next_prefs.clone();
            });
            let synced = ui.sync_preferences_from_authoritative();
            ui.session_tabs.borrow_mut().sync_from_preferences(&synced);
            let _ = dispatch_core_command(
                ui,
                UiCommand::SetWatchdogConfig {
                    config: watchdog_cfg,
                },
            );
            dirty.settings = true;
            dirty.session_tabs = true;
            dirty.composer = true;
        }
        UiIntent::ToggleBackgroundMode => {
            let next_enabled = !ui.signals.background_host_mode.get_untracked();
            clear_cli_lifecycle_override();
            *ui.lifecycle_mode_explicit.borrow_mut() = false;
            ui.model.borrow_mut().set_background_host_mode(next_enabled);
            ui.signals.background_host_mode.set(next_enabled);
            let mode = if next_enabled {
                LifecycleMode::BackgroundHost
            } else {
                LifecycleMode::DesktopCoupled
            };
            sync_quit_mode_for_lifecycle(mode);
            if let Some(tx) = ui.tray_tx.borrow().clone() {
                let hidden = ui.signals.main_window_hidden.get_untracked();
                sync_nsh_tray(mode, hidden, tx);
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
                        let _ = retry_backpressured_commands(ui);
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
                    let _ = ui.toast.borrow_mut().show(ToastTone::Error, err);
                    ui.signals.toast_action.set(None);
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

fn switch_to_session_tab_key(ui: &UiStore, tab_key: &str) {
    let _ = set_session_tab_active_preference(Some(tab_key.to_owned()));
    let _ = ui.sync_preferences_from_authoritative();
    ui.session_tabs.borrow_mut().set_active(tab_key);
    dispatch_select_for_tab_key(ui, tab_key);
}

fn dispatch_select_for_tab_key(ui: &UiStore, tab_key: &str) {
    if let Some(local_id) = tab_key.strip_prefix("local:") {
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

fn build_submit_command(payload: SendDraftPayload) -> UiCommand {
    if let Some(host_id) = payload.remote_host_id {
        let thread_id = payload.thread_id.unwrap_or_default();
        if !payload.images.is_empty() {
            return UiCommand::SendRemoteMediaPrompt {
                host_id,
                thread_id,
                shared_workspace_id: payload.remote_shared_workspace_id,
                content: payload.content,
                references: payload.references,
                annotations: payload.annotations,
                images: payload.images,
                draft_key: payload.draft_key,
                draft_version: payload.draft_version,
            };
        }
        if !payload.annotations.is_empty() {
            return UiCommand::SendRemoteAnnotatedPrompt {
                host_id,
                thread_id,
                shared_workspace_id: payload.remote_shared_workspace_id,
                content: payload.content,
                references: payload.references,
                annotations: payload.annotations,
                draft_key: payload.draft_key,
                draft_version: payload.draft_version,
            };
        }
        return UiCommand::SendRemoteThreadPrompt {
            host_id,
            thread_id,
            shared_workspace_id: payload.remote_shared_workspace_id,
            content: payload.content,
            references: payload.references,
            draft_key: payload.draft_key,
            draft_version: payload.draft_version,
        };
    }

    let origin = SubmitOrigin::User {
        draft_key: payload.draft_key,
        draft_version: payload.draft_version,
    };
    if !payload.images.is_empty() {
        return UiCommand::SubmitMediaPrompt {
            workspace_id: payload.workspace_id,
            thread_id: payload.thread_id,
            content: payload.content,
            harness: payload.harness,
            model_id: payload.model_id,
            thinking_level: payload.thinking_level,
            origin,
            references: payload.references,
            annotations: payload.annotations,
            images: payload.images,
        };
    }
    if !payload.annotations.is_empty() {
        return UiCommand::SubmitAnnotatedPrompt {
            workspace_id: payload.workspace_id,
            thread_id: payload.thread_id,
            content: payload.content,
            harness: payload.harness,
            model_id: payload.model_id,
            thinking_level: payload.thinking_level,
            origin,
            references: payload.references,
            annotations: payload.annotations,
        };
    }
    UiCommand::SubmitPrompt {
        request_next_prompts: payload.request_next_prompts,
        workspace_id: payload.workspace_id,
        thread_id: payload.thread_id,
        content: payload.content,
        harness: payload.harness,
        model_id: payload.model_id,
        thinking_level: payload.thinking_level,
        origin,
        references: payload.references,
    }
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
