//! Non-blocking command dispatcher and unified `UiIntent` router (`WO-200 §6.3, §6.5`).
//!
//! Never drops commands silently on [`CommandSendError::Backpressure`]: retains the
//! returned payload in `UiStore::pending_backpressure` and displays a deduplicated warning Toast.

use std::time::Instant;

use workbench_core::command::{CommandSendError, SendDisposition, UiCommand};
use workbench_core::model::{DEFAULT_TRANSCRIPT_PAGE_SIZE, SubmitOrigin};
use workbench_core::peer::RemoteInteractionAction;
use workbench_core::process::LifecycleMode;

use crate::contracts::{ApprovalDecision, QuestionSubmission, SendDraftPayload, UiIntent};
use crate::platform_open::{open_workspace_folder, open_workspace_terminal};
use crate::runtime::{clear_cli_lifecycle_override, shutdown_core};
use crate::store::{DirtyFlags, UiStore};
use crate::theme::{
    TOAST_DEFAULT_DURATION, ToastTone, close_session_tab_preference, open_session_tab_preference,
    set_session_tab_active_preference,
};
use crate::window::{SettingsOpenAction, sync_quit_mode_for_lifecycle};

/// Dispatches `cmd` to `CoreRuntime` without blocking the NSH engine thread.
///
/// On [`CommandSendError::Backpressure`], preserves the unsent command in
/// `ui.pending_backpressure` and emits a deduplicated warning Toast.
pub fn dispatch_core_command(
    ui: &UiStore,
    cmd: UiCommand,
) -> Result<SendDisposition, CommandSendError> {
    let Some(core) = ui.core.as_ref() else {
        return Err(CommandSendError::Disconnected);
    };
    let result = core.try_send(cmd);
    match &result {
        Ok(SendDisposition::Queued | SendDisposition::Coalesced) => {}
        Err(CommandSendError::Backpressure { command, capacity }) => {
            let kind = command.kind_name();
            ui.pending_backpressure
                .borrow_mut()
                .push((**command).clone());
            let _ = ui.toast.borrow_mut().show_deduped(
                format!("cmd-backpressure:{kind}"),
                ToastTone::Warning,
                format!("核心命令队列繁忙（上限 {capacity}），已暂存 {kind} 待重试"),
                TOAST_DEFAULT_DURATION,
                Instant::now(),
            );
            let next = ui.signals.toast_rev.get_untracked().saturating_add(1);
            ui.signals.toast_rev.set(next);
        }
        Err(CommandSendError::Disconnected) => {
            let _ = ui.toast.borrow_mut().show_deduped(
                "core-disconnected",
                ToastTone::Error,
                "后台核心已断开，本地草稿已保留",
                TOAST_DEFAULT_DURATION,
                Instant::now(),
            );
            let next = ui.signals.toast_rev.get_untracked().saturating_add(1);
            ui.signals.toast_rev.set(next);
        }
    }
    result
}

/// Flushes any previously backpressured commands in FIFO order.
pub fn retry_backpressured_commands(ui: &UiStore) -> usize {
    let queued: Vec<UiCommand> = std::mem::take(&mut *ui.pending_backpressure.borrow_mut());
    if queued.is_empty() {
        return 0;
    }
    let mut sent = 0usize;
    let mut remaining = Vec::new();
    let mut blocked = false;
    for cmd in queued {
        if blocked {
            remaining.push(cmd);
            continue;
        }
        match ui.core.as_ref().map(|c| c.try_send(cmd.clone())) {
            Some(Ok(_)) => sent += 1,
            Some(Err(CommandSendError::Backpressure { command, .. })) => {
                remaining.push(*command);
                blocked = true;
            }
            _ => {
                remaining.push(cmd);
                blocked = true;
            }
        }
    }
    if !remaining.is_empty() {
        let mut slot = ui.pending_backpressure.borrow_mut();
        remaining.extend(slot.drain(..));
        *slot = remaining;
    }
    sent
}

/// Central intent handler owned by `205` — the sole write entry point for all 11 Stage 2 features.
pub fn handle_intent(ui: &UiStore, intent: UiIntent) {
    let mut dirty = DirtyFlags::default();
    match intent {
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
                        host_id,
                        thread_id,
                        shared_workspace_id,
                        tail_limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
                        stream_queue_capacity: None,
                    },
                );
            } else if let Some(seq) = target_seq {
                let _ = dispatch_core_command(
                    ui,
                    UiCommand::SelectThreadAtSeq {
                        thread_id,
                        target_seq: seq,
                        tail_limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
                    },
                );
            } else {
                let _ = dispatch_core_command(
                    ui,
                    UiCommand::SelectThread {
                        thread_id,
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
                    model.active_workspace_id = ws;
                }
                if let Some(h) = harness {
                    model.set_new_thread_harness(h);
                }
                model.active_thread_id = None;
                let _ = model.close_active_remote_thread();
            }
            dirty.active_thread_changed = true;
            dirty.composer = true;
            dirty.sidebar = true;
            dirty.session_tabs = true;
        }
        UiIntent::SendDraft(payload) | UiIntent::SteerOrQueue(payload) => {
            let cmd = build_submit_command(payload);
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
                .attach_draft_reference(target_thread_id.as_deref(), reference);
            if let Some(payload) = saved {
                let _ = dispatch_core_command(ui, UiCommand::SaveDraft { payload });
                dirty.composer = true;
            }
        }
        UiIntent::OpenRightRoute(route) => {
            ui.signals.right_panel_route.set(route);
            ui.signals.right_panel_open.set(true);
            {
                let mut layout = ui.layout.borrow_mut();
                layout.right_panel_user_open = Some(true);
                layout.right_panel_tab = route.tab();
            }
            dirty.workspace = true;
        }
        UiIntent::CloseRightPanel => {
            ui.signals.right_panel_open.set(false);
            ui.layout.borrow_mut().right_panel_user_open = Some(false);
            dirty.workspace = true;
        }
        UiIntent::ToggleSidebar => {
            let collapsed = !ui.signals.sidebar_collapsed.get_untracked();
            ui.signals.sidebar_collapsed.set(collapsed);
            ui.layout.borrow_mut().sidebar_user_open = !collapsed;
            dirty.sidebar = true;
        }
        UiIntent::OpenSettings(section) => {
            let action = ui
                .settings_coordinator
                .borrow_mut()
                .request_open(Some(section));
            match action {
                SettingsOpenAction::FocusAndSwitch(target)
                | SettingsOpenAction::CoalescedInFlight(target)
                | SettingsOpenAction::SpawnWindow(target) => {
                    ui.signals.settings_section.set(target);
                    ui.signals.settings_open.set(true);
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
            overlays.palette_initial_query = initial_query;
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
        UiIntent::SwitchSessionTab { tab_key } => {
            set_session_tab_active_preference(Some(tab_key.clone()));
            ui.session_tabs.borrow_mut().set_active(&tab_key);
            dirty.session_tabs = true;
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
        UiIntent::CloseSessionTab { tab_key } => {
            let next_active = ui.session_tabs.borrow_mut().close_tab(&tab_key);
            let _ = close_session_tab_preference(&tab_key);
            let _ = set_session_tab_active_preference(next_active);
            let _ =
                ui.toast
                    .borrow_mut()
                    .show_with_action(ToastTone::Info, "已关闭会话标签页", "撤销");
            dirty.session_tabs = true;
            dirty.toast = true;
        }
        UiIntent::ReopenClosedTab => {
            if let Some(restored) = ui.session_tabs.borrow_mut().reopen_last_closed() {
                let _ = open_session_tab_preference(restored.clone(), None);
                let _ = set_session_tab_active_preference(Some(restored));
                dirty.session_tabs = true;
            }
        }
        UiIntent::ResolveApproval(decision) => {
            let cmd = build_approval_command(decision);
            let _ = dispatch_core_command(ui, cmd);
        }
        UiIntent::SubmitQuestion(submission) => {
            let cmd = build_question_command(submission);
            let _ = dispatch_core_command(ui, cmd);
        }
        UiIntent::SubmitRollbackEdit(payload) => {
            let _ = dispatch_core_command(
                ui,
                UiCommand::EditAndRerunAgyMessage {
                    thread_id: payload.thread_id,
                    item_id: payload.item_id,
                    new_content: payload.new_content,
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
                    source_thread_id,
                    fork_from_item_seq,
                    fork_from_item_id,
                    remote_host_id,
                },
            );
        }
        UiIntent::RevealAnnotation { .. } => {
            dirty.workspace = true;
        }
        UiIntent::CiteBtwConclusion {
            thread_id,
            conclusion_markdown,
        } => {
            let target_id = thread_id.or_else(|| ui.model.borrow().active_thread_id.clone());
            let payload = {
                let mut model = ui.model.borrow_mut();
                let mut text = model.draft_payload_for(target_id.as_deref()).text;
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push_str("\n\n");
                }
                text.push_str(&conclusion_markdown);
                model.set_draft_text(target_id.as_deref(), text)
            };
            let _ = dispatch_core_command(ui, UiCommand::SaveDraft { payload });
            dirty.composer = true;
        }
        UiIntent::UpdatePreferences(prefs) => {
            let next_prefs = *prefs;
            let watchdog_cfg = next_prefs.watchdog_config();
            ui.preferences.set(next_prefs.clone());
            ui.session_tabs
                .borrow_mut()
                .sync_from_preferences(&next_prefs);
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
            ui.signals.background_host_mode.set(next_enabled);
            ui.model.borrow_mut().set_background_host_mode(next_enabled);
            let mode = if next_enabled {
                LifecycleMode::BackgroundHost
            } else {
                LifecycleMode::DesktopCoupled
            };
            sync_quit_mode_for_lifecycle(mode);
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
            if let Some(core) = ui.core.as_ref() {
                core.request_shutdown();
            }
            let _ = shutdown_core();
            if nsh_core::element::try_os().is_some() {
                nsh_core::element::desktop::set_tray(None);
                nsh_core::element::desktop::quit();
            }
        }
        UiIntent::DismissToast => {
            if ui.toast.borrow_mut().dismiss() {
                dirty.toast = true;
            }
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
                let res = if open_terminal {
                    open_workspace_terminal(&raw_path)
                } else {
                    open_workspace_folder(&raw_path)
                };
                if let Err(err) = res {
                    let _ = ui.toast.borrow_mut().show(ToastTone::Error, err);
                    dirty.toast = true;
                }
            }
        }
        UiIntent::DispatchCore(cmd) => {
            let _ = dispatch_core_command(ui, *cmd);
        }
    }
    ui.commit_dirty(&dirty);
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
