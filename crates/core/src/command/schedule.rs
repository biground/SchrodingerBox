//! CoreWorker handlers for system-level scheduled tasks, OS scheduler bidirectional sync,
//! live trigger dispatch, and terminal run settlement (`WO-159`).

use crate::schedule::{
    NoopOsSchedulerDriver, OsSchedulerContext, OsSchedulerDriver, OsSchedulerKind, OsSyncState,
    SYSTEM_SCHEDULER_PRINCIPAL, ScheduledRunStatus, ScheduledTaskDraft, ScheduledTaskRunRecord,
    SystemOsSchedulerDriver, compute_next_run_at_ms, local_tz_offset_minutes_at,
    rearm_triggered_task_with_driver, reconcile_os_scheduler_bidirectional,
};
use crate::store::ThreadCreationMeta;

use super::*;

impl CoreWorker {
    fn os_scheduler_driver(&self) -> Box<dyn OsSchedulerDriver> {
        if self.enable_os_scheduler_sync {
            Box::new(SystemOsSchedulerDriver)
        } else {
            Box::new(NoopOsSchedulerDriver)
        }
    }

    fn build_os_scheduler_context(&self, now: i64) -> Option<OsSchedulerContext> {
        let db_path = self.db_file_path.clone()?;
        let cli_path = discover_workbench_cli_binary().unwrap_or_else(|| {
            if cfg!(windows) {
                PathBuf::from("p4d-cli.exe")
            } else {
                PathBuf::from("p4d-cli")
            }
        });
        Some(OsSchedulerContext::for_db(cli_path, db_path, now))
    }

    pub(super) fn emit_all_scheduled_tasks(&self) {
        if let Ok(tasks) = self.db.list_scheduled_tasks() {
            self.emit(CoreEvent::ScheduledTasksUpdated { tasks });
        }
    }

    fn emit_scheduled_task_runs(&self, task_id: &str, limit: usize) {
        if let Ok(runs) = self.db.list_scheduled_task_runs(task_id, limit) {
            self.emit(CoreEvent::ScheduledTaskRunsUpdated {
                task_id: task_id.to_string(),
                runs,
            });
        }
    }

    fn sync_single_task_with_os(&mut self, task_id: &str, now: i64) {
        let Ok(Some(task)) = self.db.get_scheduled_task(task_id) else {
            return;
        };
        let driver = self.os_scheduler_driver();
        let backend = driver.kind();
        let Some(ctx) = self.build_os_scheduler_context(now) else {
            let sync_state = if task.enabled {
                OsSyncState::Pending
            } else {
                OsSyncState::Disabled
            };
            let _ = self.db.update_scheduled_task_os_sync(
                &task.id,
                backend,
                None,
                sync_state,
                None,
                now,
            );
            return;
        };

        if !task.enabled {
            match driver.remove(&task.id, task.os_scheduler_task_id.as_deref(), &ctx) {
                Ok(()) => {
                    let _ = self.db.update_scheduled_task_os_sync(
                        &task.id,
                        backend,
                        None,
                        OsSyncState::Disabled,
                        None,
                        now,
                    );
                }
                Err(err) => {
                    let _ = self.db.update_scheduled_task_os_sync(
                        &task.id,
                        backend,
                        task.os_scheduler_task_id.as_deref(),
                        OsSyncState::Error,
                        Some(&err),
                        now,
                    );
                }
            }
            return;
        }

        match driver.register_or_update(&task, &ctx) {
            Ok(os_task_id) => {
                let _ = self.db.update_scheduled_task_os_sync(
                    &task.id,
                    backend,
                    Some(&os_task_id),
                    OsSyncState::Synced,
                    None,
                    now,
                );
            }
            Err(err) => {
                let _ = self.db.update_scheduled_task_os_sync(
                    &task.id,
                    backend,
                    task.os_scheduler_task_id.as_deref(),
                    OsSyncState::Error,
                    Some(&err),
                    now,
                );
            }
        }
    }

    fn rearm_task_in_os_if_needed(&mut self, task_id: &str, now: i64) {
        if !self.enable_os_scheduler_sync {
            return;
        }
        let Some(ctx) = self.build_os_scheduler_context(now) else {
            return;
        };
        let driver = self.os_scheduler_driver();
        let _ = rearm_triggered_task_with_driver(&mut self.db, driver.as_ref(), &ctx, task_id, now);
    }

    pub(super) fn sync_scheduled_tasks_with_os(&mut self, now: i64) {
        let driver = self.os_scheduler_driver();
        let report = if let Some(ctx) = self.build_os_scheduler_context(now) {
            reconcile_os_scheduler_bidirectional(&mut self.db, driver.as_ref(), &ctx, now)
        } else {
            crate::schedule::ScheduledTaskSyncReport {
                backend: OsSchedulerKind::None,
                ..Default::default()
            }
        };
        self.emit_all_scheduled_tasks();
        self.emit(CoreEvent::ScheduledTaskSyncCompleted { report });
    }

    pub(super) fn handle_upsert_scheduled_task(
        &mut self,
        draft: ScheduledTaskDraft,
        now: i64,
    ) -> Result<(), String> {
        let task = self
            .db
            .upsert_scheduled_task(&draft, now)
            .map_err(|err| err.to_string())?;
        self.sync_single_task_with_os(&task.id, now);
        self.emit_all_scheduled_tasks();
        self.emit_scheduled_task_runs(&task.id, 12);
        Ok(())
    }

    pub(super) fn handle_set_scheduled_task_enabled(
        &mut self,
        task_id: &str,
        enabled: bool,
        now: i64,
    ) -> Result<(), String> {
        let existing = self
            .db
            .get_scheduled_task(task_id)
            .map_err(|err| err.to_string())?
            .ok_or_else(|| format!("未找到定时任务 '{task_id}'"))?;
        let tz = local_tz_offset_minutes_at(now);
        let next_run = if enabled {
            compute_next_run_at_ms(&existing.spec, now, existing.last_run_at_ms, tz)
        } else {
            None
        };
        let _ = self
            .db
            .set_scheduled_task_enabled(task_id, enabled, next_run, now)
            .map_err(|err| err.to_string())?;
        self.sync_single_task_with_os(task_id, now);
        self.emit_all_scheduled_tasks();
        Ok(())
    }

    pub(super) fn handle_delete_scheduled_task(
        &mut self,
        task_id: &str,
        now: i64,
    ) -> Result<(), String> {
        let deleted = self
            .db
            .delete_scheduled_task(task_id)
            .map_err(|err| err.to_string())?;
        if let Some(prev) = deleted
            && let Some(ctx) = self.build_os_scheduler_context(now)
        {
            let driver = self.os_scheduler_driver();
            let _ = driver.remove(&prev.id, prev.os_scheduler_task_id.as_deref(), &ctx);
        }
        self.emit_all_scheduled_tasks();
        Ok(())
    }

    pub(super) fn handle_load_scheduled_task_runs(&self, task_id: &str, limit: usize) {
        self.emit_scheduled_task_runs(task_id, limit);
    }

    /// Triggers a scheduled task execution, creating a dedicated provenance-tagged thread
    /// (`ScheduledOnce` / `ScheduledRepeat`, `automation_id`, `automation_run_id`) and
    /// dispatching it without disturbing user focus or drafts.
    pub(super) fn trigger_scheduled_task(
        &mut self,
        task_id: &str,
        trigger_source: &str,
        requested_run_id: Option<&str>,
        force: bool,
        now: i64,
    ) -> Result<ScheduledTaskRunRecord, String> {
        let task = self
            .db
            .get_scheduled_task(task_id)
            .map_err(|err| err.to_string())?
            .ok_or_else(|| format!("未找到定时任务 '{task_id}'"))?;
        if !task.enabled && !force {
            return Err(format!("定时任务「{}」当前已暂停，已跳过触发", task.name));
        }

        let run_id = requested_run_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| self.next_notice_id("srun"));
        let tz = local_tz_offset_minutes_at(now);
        let next_run = if task.enabled && !task.spec.is_one_shot() {
            compute_next_run_at_ms(&task.spec, now, Some(now), tz)
        } else {
            None
        };

        let origin = SubmitOrigin::ScheduledTask {
            task_id: task.id.clone(),
            run_id: run_id.clone(),
        };
        let creation_meta = ThreadCreationMeta::automation(
            task.spec.creation_origin(),
            Some(task.id.clone()),
            Some(run_id.clone()),
        );
        let (mut thread, user_item, created_new_thread) = match self
            .db
            .submit_prompt_with_creation_meta(
                &task.workspace_id,
                None,
                &task.prompt,
                task.harness,
                task.model_id.as_deref(),
                task.thinking_level,
                &origin,
                Some(&creation_meta),
                &[],
                &[],
                &[],
                now,
            ) {
            Ok(res) => res,
            Err(err) => {
                let err_msg = format!("创建定时执行会话失败：{err}");
                let _ = self.db.record_scheduled_task_run_started(
                    &task.id,
                    &run_id,
                    None,
                    trigger_source,
                    next_run,
                    now,
                );
                let _ = self.db.finish_scheduled_task_run(
                    &run_id,
                    ScheduledRunStatus::Failed,
                    Some(&err_msg),
                    None,
                    next_run,
                    now,
                );
                self.emit_all_scheduled_tasks();
                self.emit_scheduled_task_runs(&task.id, 12);
                return Err(err_msg);
            }
        };

        let run_title = format!("{} · 定时执行", task.name);
        if self
            .db
            .update_thread_title(&thread.id, &run_title, now)
            .unwrap_or(false)
        {
            thread.title = run_title;
        }
        if let Some(ref perm) = task.permission_mode {
            let _ = self
                .db
                .update_thread_permission_mode(&thread.id, Some(perm), now);
            thread.permission_mode = Some(perm.clone());
        }

        let run_record = self
            .db
            .record_scheduled_task_run_started(
                &task.id,
                &run_id,
                Some(&thread.id),
                trigger_source,
                next_run,
                now,
            )
            .map_err(|err| err.to_string())?;

        // P1-1: Immediately re-arm OS scheduler for specs that use a single next-occurrence
        // trigger (e.g. dense Windows Cron or non-dividing Linux crontab intervals) so the next
        // firing is armed even if the current run takes a long time or fails.
        self.rearm_task_in_os_if_needed(&task.id, now);

        self.emit(CoreEvent::PromptSubmitted {
            thread: thread.clone(),
            user_item,
            created_new_thread,
            origin,
        });
        self.emit_all_scheduled_tasks();
        self.emit_scheduled_task_runs(&task.id, 12);

        if self.has_harness_factory(task.harness) {
            self.enqueue_and_dispatch_prompt(
                thread,
                task.prompt,
                task.model_id,
                task.thinking_level,
                now,
            );
        }

        Ok(run_record)
    }

    /// Settles an active scheduled task run when its execution thread reaches a terminal state
    /// (`Succeeded` / `Failed` / `Cancelled`).
    pub(super) fn settle_scheduled_task_run_for_thread(
        &mut self,
        thread_id: &str,
        outcome: WatchTerminalOutcome,
        reason: Option<&str>,
        now: i64,
    ) {
        let Ok(Some(running)) = self.db.find_running_scheduled_run_by_thread(thread_id) else {
            return;
        };
        let status = match outcome {
            WatchTerminalOutcome::Succeeded => ScheduledRunStatus::Succeeded,
            WatchTerminalOutcome::Failed
            | WatchTerminalOutcome::Interrupted
            | WatchTerminalOutcome::TimedOut => ScheduledRunStatus::Failed,
            WatchTerminalOutcome::Cancelled => ScheduledRunStatus::Cancelled,
        };
        let result_summary = if status == ScheduledRunStatus::Succeeded {
            self.db
                .read_thread_result(thread_id, 240)
                .ok()
                .and_then(|v| v.result)
                .map(|r| crate::model::compact_single_line(&r.content, 160))
                .filter(|s| !s.is_empty())
        } else {
            None
        };
        let error_summary = match status {
            ScheduledRunStatus::Failed => {
                let default_msg = match outcome {
                    WatchTerminalOutcome::TimedOut => "定时任务执行超时，请查看会话日志",
                    WatchTerminalOutcome::Interrupted => "定时任务执行意外中断，请查看会话日志",
                    _ => "定时任务执行失败，请查看会话日志",
                };
                Some(
                    reason
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(default_msg)
                        .to_string(),
                )
            }
            ScheduledRunStatus::Cancelled => Some(
                reason
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("定时任务执行已取消")
                    .to_string(),
            ),
            ScheduledRunStatus::Succeeded | ScheduledRunStatus::Running => None,
        };

        let tz = local_tz_offset_minutes_at(now);
        let task_opt = self.db.get_scheduled_task(&running.task_id).ok().flatten();
        let is_one_shot = task_opt.as_ref().is_some_and(|t| t.spec.is_one_shot());
        let next_run = task_opt.as_ref().and_then(|task| {
            if !task.enabled || task.spec.is_one_shot() {
                None
            } else {
                compute_next_run_at_ms(&task.spec, now, Some(running.started_at_ms), tz)
            }
        });

        let finished = self.db.finish_scheduled_task_run(
            &running.run_id,
            status,
            error_summary.as_deref(),
            result_summary.as_deref(),
            next_run,
            now,
        );
        if let Ok(Some((task, _))) = finished {
            if is_one_shot && task.enabled {
                let _ = self.db.set_scheduled_task_enabled(&task.id, false, None, now);
                if self.enable_os_scheduler_sync {
                    self.sync_single_task_with_os(&task.id, now);
                }
            } else {
                self.rearm_task_in_os_if_needed(&task.id, now);
            }
            self.emit_all_scheduled_tasks();
            self.emit_scheduled_task_runs(&task.id, 12);
        }
    }

    /// Handles local Named Pipe / Unix socket `schedule_*` control calls invoked by `p4d-cli`.
    ///
    /// Strictly requires [`SYSTEM_SCHEDULER_PRINCIPAL`] across ALL schedule commands (`trigger`,
    /// `list`, `status`) so ordinary session bearer tokens can never enumerate or trigger tasks
    /// across workspaces (`WO-159` P1-4).
    pub(super) fn handle_schedule_control_tool(
        &mut self,
        caller_principal: &str,
        command: SessionControlCommand,
        arguments: &serde_json::Value,
        now: i64,
    ) -> SessionToolReply {
        if caller_principal != SYSTEM_SCHEDULER_PRINCIPAL {
            return SessionToolReply::err(
                403,
                serde_json::json!({
                    "ok": false,
                    "status_code": 403,
                    "error": "forbidden",
                    "message": "schedule control commands require the system scheduler endpoint token",
                }),
            );
        }
        match command {
            SessionControlCommand::ScheduleTrigger => {
                let Some(task_id) = arguments
                    .get("task_id")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    return SessionToolReply::err(
                        400,
                        serde_json::json!({
                            "ok": false,
                            "status_code": 400,
                            "error": "invalid_arguments",
                            "message": "schedule_trigger requires non-empty 'task_id'",
                        }),
                    );
                };
                let run_id = arguments
                    .get("run_id")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let trigger_source = arguments
                    .get("trigger_source")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("os_scheduler");
                let force = arguments
                    .get("force")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                match self.trigger_scheduled_task(task_id, trigger_source, run_id, force, now) {
                    Ok(run) => SessionToolReply::ok(serde_json::json!({
                        "ok": true,
                        "mode": "live_desktop",
                        "run": run,
                    })),
                    Err(msg) => SessionToolReply::err(
                        400,
                        serde_json::json!({
                            "ok": false,
                            "status_code": 400,
                            "error": "schedule_trigger_failed",
                            "message": msg,
                        }),
                    ),
                }
            }
            SessionControlCommand::ScheduleList => match self.db.list_scheduled_tasks() {
                Ok(tasks) => SessionToolReply::ok(serde_json::json!({
                    "ok": true,
                    "tasks": tasks,
                })),
                Err(err) => SessionToolReply::err(
                    500,
                    serde_json::json!({
                        "ok": false,
                        "status_code": 500,
                        "error": "store_error",
                        "message": err.to_string(),
                    }),
                ),
            },
            SessionControlCommand::ScheduleStatus => {
                let Some(task_id) = arguments
                    .get("task_id")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    return SessionToolReply::err(
                        400,
                        serde_json::json!({
                            "ok": false,
                            "status_code": 400,
                            "error": "invalid_arguments",
                            "message": "schedule_status requires 'task_id'",
                        }),
                    );
                };
                match self.db.get_scheduled_task(task_id) {
                    Ok(Some(task)) => {
                        let runs = self
                            .db
                            .list_scheduled_task_runs(task_id, 12)
                            .unwrap_or_default();
                        SessionToolReply::ok(serde_json::json!({
                            "ok": true,
                            "task": task,
                            "runs": runs,
                        }))
                    }
                    Ok(None) => SessionToolReply::err(
                        404,
                        serde_json::json!({
                            "ok": false,
                            "status_code": 404,
                            "error": "not_found",
                            "message": format!("scheduled task '{task_id}' not found"),
                        }),
                    ),
                    Err(err) => SessionToolReply::err(
                        500,
                        serde_json::json!({
                            "ok": false,
                            "status_code": 500,
                            "error": "store_error",
                            "message": err.to_string(),
                        }),
                    ),
                }
            }
            _ => SessionToolReply::err(
                400,
                serde_json::json!({
                    "ok": false,
                    "status_code": 400,
                    "error": "unsupported_command",
                    "message": "command is not a schedule control command",
                }),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::{SYSTEM_SCHEDULER_THREAD_ID, ScheduleSpec};

    fn recv_until<F, T>(handle: &CoreHandle, label: &str, mut pred: F) -> T
    where
        F: FnMut(CoreEvent) -> Option<T>,
    {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Some(seq) = handle.recv_event_timeout(Duration::from_millis(100))
                && let Some(found) = pred(seq.event)
            {
                return found;
            }
        }
        panic!("timed out waiting for expected CoreEvent ({label})");
    }

    #[test]
    fn wo_159_core_runtime_scheduled_task_lifecycle_and_control_security() {
        // CoreRuntimeConfig::default() keeps enable_os_scheduler_sync == false (Noop driver),
        // strictly guaranteeing zero mutation to the host OS task scheduler.
        let cfg = CoreRuntimeConfig {
            enable_control_pipe: false,
            ..CoreRuntimeConfig::default()
        };
        assert!(!cfg.enable_os_scheduler_sync);
        assert!(!cfg.publish_schedule_endpoint);
        let handle = CoreRuntime::spawn_in_memory(cfg);

        handle
            .try_send(UiCommand::OpenUncategorizedWorkspace)
            .expect("open uncategorized workspace");
        let ws_id = recv_until(&handle, "WorkspaceOpened", |ev| match ev {
            CoreEvent::WorkspaceOpened { project, .. } => Some(project.id),
            _ => None,
        });

        // 1. Upsert scheduled task
        handle
            .try_send(UiCommand::UpsertScheduledTask {
                draft: ScheduledTaskDraft {
                    id: None,
                    workspace_id: ws_id.clone(),
                    name: "每日巡检".into(),
                    prompt: "请检查工作区状态".into(),
                    harness: HarnessKind::Codex,
                    model_id: None,
                    thinking_level: None,
                    permission_mode: None,
                    spec: ScheduleSpec::Daily { hour: 9, minute: 0 },
                    enabled: true,
                },
            })
            .expect("upsert scheduled task");
        let tasks = recv_until(&handle, "ScheduledTasksUpdated(upsert)", |ev| match ev {
            CoreEvent::ScheduledTasksUpdated { tasks } if !tasks.is_empty() => Some(tasks),
            _ => None,
        });
        assert_eq!(tasks.len(), 1);
        let task_id = tasks[0].id.clone();
        assert_eq!(tasks[0].name, "每日巡检");
        assert!(tasks[0].enabled);
        assert!(tasks[0].next_run_at_ms.is_some());

        // 2. Non-system principal MUST be rejected with 403 on ALL schedule control commands (P1-4)
        for (cmd, args) in [
            (
                SessionControlCommand::ScheduleTrigger,
                serde_json::json!({ "task_id": task_id }),
            ),
            (SessionControlCommand::ScheduleList, serde_json::json!({})),
            (
                SessionControlCommand::ScheduleStatus,
                serde_json::json!({ "task_id": task_id }),
            ),
        ] {
            let forbidden = handle
                .control()
                .call(
                    ControlRequest::ExecuteSessionTool {
                        caller_thread_id: "thr-untrusted".into(),
                        harness: HarnessKind::Codex,
                        caller_principal: "session:thr-untrusted".into(),
                        command: cmd,
                        arguments: args,
                    },
                    Duration::from_secs(3),
                )
                .expect("control call");
            match forbidden {
                ControlResponse::SessionToolResult(reply) => {
                    assert!(!reply.ok);
                    assert_eq!(reply.status_code, 403);
                }
                other => panic!("unexpected response: {other:?}"),
            }
        }

        // System principal CAN query ScheduleList & ScheduleStatus cleanly.
        let list_ok = handle
            .control()
            .call(
                ControlRequest::ExecuteSessionTool {
                    caller_thread_id: SYSTEM_SCHEDULER_THREAD_ID.into(),
                    harness: HarnessKind::Codex,
                    caller_principal: SYSTEM_SCHEDULER_PRINCIPAL.into(),
                    command: SessionControlCommand::ScheduleList,
                    arguments: serde_json::json!({}),
                },
                Duration::from_secs(3),
            )
            .expect("system list call");
        match list_ok {
            ControlResponse::SessionToolResult(reply) => {
                assert!(reply.ok);
                assert_eq!(reply.body["tasks"].as_array().map(Vec::len), Some(1));
            }
            other => panic!("unexpected response: {other:?}"),
        }
        let status_ok = handle
            .control()
            .call(
                ControlRequest::ExecuteSessionTool {
                    caller_thread_id: SYSTEM_SCHEDULER_THREAD_ID.into(),
                    harness: HarnessKind::Codex,
                    caller_principal: SYSTEM_SCHEDULER_PRINCIPAL.into(),
                    command: SessionControlCommand::ScheduleStatus,
                    arguments: serde_json::json!({ "task_id": task_id }),
                },
                Duration::from_secs(3),
            )
            .expect("system status call");
        match status_ok {
            ControlResponse::SessionToolResult(reply) => {
                assert!(reply.ok);
                assert_eq!(reply.body["task"]["id"].as_str(), Some(task_id.as_str()));
            }
            other => panic!("unexpected response: {other:?}"),
        }

        // 3. System scheduler principal can trigger the task and create a linked run thread
        let triggered = handle
            .control()
            .call(
                ControlRequest::ExecuteSessionTool {
                    caller_thread_id: SYSTEM_SCHEDULER_THREAD_ID.into(),
                    harness: HarnessKind::Codex,
                    caller_principal: SYSTEM_SCHEDULER_PRINCIPAL.into(),
                    command: SessionControlCommand::ScheduleTrigger,
                    arguments: serde_json::json!({
                        "task_id": task_id,
                        "trigger_source": "os_scheduler",
                    }),
                },
                Duration::from_secs(3),
            )
            .expect("system trigger call");
        let triggered_thread_id = match triggered {
            ControlResponse::SessionToolResult(reply) => {
                assert!(reply.ok, "unexpected trigger error: {:?}", reply.body);
                assert_eq!(reply.body["mode"].as_str(), Some("live_desktop"));
                reply.body["run"]["thread_id"]
                    .as_str()
                    .expect("triggered thread_id")
                    .to_string()
            }
            other => panic!("unexpected response: {other:?}"),
        };

        // Verify PromptSubmitted carries SubmitOrigin::ScheduledTask
        let submitted_origin = recv_until(&handle, "PromptSubmitted", |ev| match ev {
            CoreEvent::PromptSubmitted { origin, .. } => Some(origin),
            _ => None,
        });
        assert_eq!(
            submitted_origin.scheduled_task_ref().map(|(tid, _)| tid),
            Some(task_id.as_str())
        );

        // Verify LoadInitialState hydrates scheduled_tasks, runs, and thread links
        handle
            .try_send(UiCommand::LoadInitialState {
                thread_page_size: 50,
            })
            .expect("load initial state");
        let snap = recv_until(&handle, "InitialStateLoaded", |ev| match ev {
            CoreEvent::InitialStateLoaded(snap) => Some(snap),
            _ => None,
        });
        assert_eq!(snap.scheduled_tasks.len(), 1);
        assert_eq!(
            snap.scheduled_thread_links
                .get(&triggered_thread_id)
                .map(String::as_str),
            Some(task_id.as_str())
        );
        assert!(
            snap.scheduled_task_runs
                .get(&task_id)
                .is_some_and(|runs| !runs.is_empty())
        );

        // 4. Pause & Delete
        handle
            .try_send(UiCommand::SetScheduledTaskEnabled {
                task_id: task_id.clone(),
                enabled: false,
            })
            .expect("pause task");
        let paused = recv_until(&handle, "ScheduledTasksUpdated(paused)", |ev| match ev {
            CoreEvent::ScheduledTasksUpdated { tasks }
                if tasks.iter().any(|t| t.id == task_id && !t.enabled) =>
            {
                Some(tasks)
            }
            _ => None,
        });
        assert!(paused[0].next_run_at_ms.is_none());

        handle
            .try_send(UiCommand::DeleteScheduledTask {
                task_id: task_id.clone(),
            })
            .expect("delete task");
        let remaining = recv_until(&handle, "ScheduledTasksUpdated(deleted)", |ev| match ev {
            CoreEvent::ScheduledTasksUpdated { tasks } if tasks.is_empty() => Some(tasks),
            _ => None,
        });
        assert!(remaining.is_empty());

        handle.shutdown();
    }
}
