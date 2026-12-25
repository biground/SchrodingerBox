//! SQLite persistence for system-level scheduled tasks and execution history (`Schema v20`, `WO-159`).

use std::collections::BTreeMap;

use rusqlite::{OptionalExtension, params};

use crate::model::{HarnessKind, ThinkingLevel};
use crate::schedule::{
    OsSchedulerKind, OsSyncState, ScheduleSpec, ScheduledRunStatus, ScheduledTaskDraft,
    ScheduledTaskRecord, ScheduledTaskRunRecord, compute_next_run_at_ms,
    local_tz_offset_minutes_at,
};

use super::{StoreError, WorkbenchDb, next_unique_id};

const DEFAULT_RECENT_RUNS_PER_TASK: usize = 12;

fn parse_scheduled_task_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ScheduledTaskRecord> {
    let harness_code: String = row.get(4)?;
    let thinking_code: Option<String> = row.get(6)?;
    let spec_json: String = row.get(9)?;
    let spec: ScheduleSpec = serde_json::from_str(&spec_json).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(9, rusqlite::types::Type::Text, Box::new(err))
    })?;
    let last_status_raw: Option<String> = row.get(14)?;
    let backend_raw: String = row.get(20)?;
    let sync_state_raw: String = row.get(22)?;

    Ok(ScheduledTaskRecord {
        id: row.get(0)?,
        workspace_id: row.get(1)?,
        name: row.get(2)?,
        prompt: row.get(3)?,
        harness: HarnessKind::from_code(&harness_code).unwrap_or_default(),
        model_id: row.get(5)?,
        thinking_level: thinking_code.as_deref().and_then(ThinkingLevel::from_code),
        permission_mode: row.get(7)?,
        spec,
        enabled: row.get::<_, i64>(10)? != 0,
        next_run_at_ms: row.get(11)?,
        last_run_id: row.get(12)?,
        last_thread_id: row.get(13)?,
        last_run_status: last_status_raw
            .as_deref()
            .and_then(ScheduledRunStatus::from_code),
        last_run_at_ms: row.get(15)?,
        last_finished_at_ms: row.get(16)?,
        last_error: row.get(17)?,
        last_result_summary: row.get(18)?,
        consecutive_failures: row.get::<_, i64>(19)?.max(0) as u32,
        os_scheduler_backend: OsSchedulerKind::from_code(&backend_raw),
        os_scheduler_task_id: row.get(21)?,
        os_sync_state: OsSyncState::from_code(&sync_state_raw),
        os_sync_error: row.get(23)?,
        os_synced_at_ms: row.get(24)?,
        created_at_ms: row.get(25)?,
        updated_at_ms: row.get(26)?,
    })
}

fn parse_scheduled_task_run_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<ScheduledTaskRunRecord> {
    let status_raw: String = row.get(4)?;
    let owner_pid_raw: Option<i64> = row.get(9)?;
    Ok(ScheduledTaskRunRecord {
        run_id: row.get(0)?,
        task_id: row.get(1)?,
        thread_id: row.get(2)?,
        trigger_source: row.get(3)?,
        status: ScheduledRunStatus::from_code(&status_raw).unwrap_or(ScheduledRunStatus::Failed),
        started_at_ms: row.get(5)?,
        finished_at_ms: row.get(6)?,
        error_summary: row.get(7)?,
        result_summary: row.get(8)?,
        owner_pid: owner_pid_raw.and_then(|p| u32::try_from(p).ok()),
    })
}

const SELECT_SCHEDULED_TASK_COLUMNS: &str = "
    id, workspace_id, name, prompt, harness, model_id, thinking_level, permission_mode,
    schedule_kind, schedule_spec_json, enabled, next_run_at_ms,
    last_run_id, last_thread_id, last_run_status, last_run_at_ms, last_finished_at_ms,
    last_error, last_result_summary, consecutive_failures,
    os_scheduler_backend, os_scheduler_task_id, os_sync_state, os_sync_error, os_synced_at_ms,
    created_at_ms, updated_at_ms
";

impl WorkbenchDb {
    /// Creates or updates a scheduled task in SQLite, computing its initial `next_run_at_ms`.
    pub fn upsert_scheduled_task(
        &mut self,
        draft: &ScheduledTaskDraft,
        now_ms: i64,
    ) -> Result<ScheduledTaskRecord, StoreError> {
        let tz = local_tz_offset_minutes_at(now_ms);
        self.upsert_scheduled_task_with_tz(draft, now_ms, tz)
    }

    /// Deterministic timezone variant of [`Self::upsert_scheduled_task`] for unit tests.
    pub fn upsert_scheduled_task_with_tz(
        &mut self,
        draft: &ScheduledTaskDraft,
        now_ms: i64,
        tz_offset_minutes: i32,
    ) -> Result<ScheduledTaskRecord, StoreError> {
        let clean = draft.normalized().map_err(StoreError::InvalidInput)?;
        let ws_exists: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?1)",
            params![clean.workspace_id],
            |r| r.get(0),
        )?;
        if !ws_exists {
            return Err(StoreError::NotFound(format!(
                "workspace '{}' not found",
                clean.workspace_id
            )));
        }

        let spec_json = serde_json::to_string(&clean.spec)?;
        let schedule_kind = clean.spec.kind_code();
        let enabled_int = if clean.enabled { 1_i64 } else { 0_i64 };
        let initial_sync_state = if clean.enabled {
            OsSyncState::Pending
        } else {
            OsSyncState::Disabled
        };

        if let Some(ref existing_id) = clean.id
            && let Some(existing) = self.get_scheduled_task(existing_id)?
        {
            let next_run_at_ms = if clean.enabled {
                compute_next_run_at_ms(
                    &clean.spec,
                    now_ms,
                    existing.last_run_at_ms,
                    tz_offset_minutes,
                )
            } else {
                None
            };
            self.conn.execute(
                "UPDATE scheduled_tasks
                 SET workspace_id = ?1,
                     name = ?2,
                     prompt = ?3,
                     harness = ?4,
                     model_id = ?5,
                     thinking_level = ?6,
                     permission_mode = ?7,
                     schedule_kind = ?8,
                     schedule_spec_json = ?9,
                     enabled = ?10,
                     next_run_at_ms = ?11,
                     os_sync_state = ?12,
                     updated_at_ms = ?13
                 WHERE id = ?14",
                params![
                    clean.workspace_id,
                    clean.name,
                    clean.prompt,
                    clean.harness.code(),
                    clean.model_id,
                    clean.thinking_level.map(ThinkingLevel::code),
                    clean.permission_mode,
                    schedule_kind,
                    spec_json,
                    enabled_int,
                    next_run_at_ms,
                    initial_sync_state.code(),
                    now_ms,
                    existing_id,
                ],
            )?;
            return self
                .get_scheduled_task(existing_id)?
                .ok_or_else(|| StoreError::NotFound(format!("scheduled task '{existing_id}'")));
        }

        let task_id = clean
            .id
            .unwrap_or_else(|| next_unique_id("sched", now_ms));
        let next_run_at_ms = if clean.enabled {
            compute_next_run_at_ms(&clean.spec, now_ms, None, tz_offset_minutes)
        } else {
            None
        };
        self.conn.execute(
            "INSERT INTO scheduled_tasks (
                id, workspace_id, name, prompt, harness, model_id, thinking_level, permission_mode,
                schedule_kind, schedule_spec_json, enabled, next_run_at_ms,
                os_scheduler_backend, os_sync_state, created_at_ms, updated_at_ms
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                ?9, ?10, ?11, ?12,
                'none', ?13, ?14, ?14
             )",
            params![
                task_id,
                clean.workspace_id,
                clean.name,
                clean.prompt,
                clean.harness.code(),
                clean.model_id,
                clean.thinking_level.map(ThinkingLevel::code),
                clean.permission_mode,
                schedule_kind,
                spec_json,
                enabled_int,
                next_run_at_ms,
                initial_sync_state.code(),
                now_ms,
            ],
        )?;
        self.get_scheduled_task(&task_id)?
            .ok_or_else(|| StoreError::NotFound(format!("scheduled task '{task_id}'")))
    }

    /// Fetches a single persisted scheduled task by ID.
    pub fn get_scheduled_task(
        &self,
        task_id: &str,
    ) -> Result<Option<ScheduledTaskRecord>, StoreError> {
        let sql = format!(
            "SELECT {SELECT_SCHEDULED_TASK_COLUMNS} FROM scheduled_tasks WHERE id = ?1"
        );
        self.conn
            .query_row(&sql, params![task_id], parse_scheduled_task_row)
            .optional()
            .map_err(StoreError::from)
    }

    /// Lists all persisted scheduled tasks ordered with failed tasks first, then enabled soonest
    /// next run, then disabled tasks.
    pub fn list_scheduled_tasks(&self) -> Result<Vec<ScheduledTaskRecord>, StoreError> {
        let sql = format!(
            "SELECT {SELECT_SCHEDULED_TASK_COLUMNS}
             FROM scheduled_tasks
             ORDER BY
                CASE WHEN last_run_status = 'failed' THEN 0 ELSE 1 END ASC,
                enabled DESC,
                COALESCE(next_run_at_ms, 9223372036854775807) ASC,
                updated_at_ms DESC,
                id ASC"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([], parse_scheduled_task_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Enables or disables a scheduled task and updates `next_run_at_ms`.
    pub fn set_scheduled_task_enabled(
        &mut self,
        task_id: &str,
        enabled: bool,
        next_run_at_ms: Option<i64>,
        now_ms: i64,
    ) -> Result<ScheduledTaskRecord, StoreError> {
        let sync_state = if enabled {
            OsSyncState::Pending
        } else {
            OsSyncState::Disabled
        };
        let changed = self.conn.execute(
            "UPDATE scheduled_tasks
             SET enabled = ?1,
                 next_run_at_ms = ?2,
                 os_sync_state = ?3,
                 updated_at_ms = ?4
             WHERE id = ?5",
            params![
                if enabled { 1_i64 } else { 0_i64 },
                next_run_at_ms,
                sync_state.code(),
                now_ms,
                task_id,
            ],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound(format!(
                "scheduled task '{task_id}' not found"
            )));
        }
        self.get_scheduled_task(task_id)?
            .ok_or_else(|| StoreError::NotFound(format!("scheduled task '{task_id}' not found")))
    }

    /// Updates only `next_run_at_ms` without perturbing sync or failure columns.
    pub fn update_scheduled_task_next_run(
        &mut self,
        task_id: &str,
        next_run_at_ms: Option<i64>,
        now_ms: i64,
    ) -> Result<bool, StoreError> {
        let changed = self.conn.execute(
            "UPDATE scheduled_tasks SET next_run_at_ms = ?1, updated_at_ms = ?2 WHERE id = ?3",
            params![next_run_at_ms, now_ms, task_id],
        )?;
        Ok(changed > 0)
    }

    /// Records OS scheduler synchronization metadata for `task_id`.
    pub fn update_scheduled_task_os_sync(
        &mut self,
        task_id: &str,
        backend: OsSchedulerKind,
        os_task_id: Option<&str>,
        sync_state: OsSyncState,
        sync_error: Option<&str>,
        synced_at_ms: i64,
    ) -> Result<bool, StoreError> {
        let changed = self.conn.execute(
            "UPDATE scheduled_tasks
             SET os_scheduler_backend = ?1,
                 os_scheduler_task_id = ?2,
                 os_sync_state = ?3,
                 os_sync_error = ?4,
                 os_synced_at_ms = ?5
             WHERE id = ?6",
            params![
                backend.code(),
                os_task_id,
                sync_state.code(),
                sync_error,
                synced_at_ms,
                task_id,
            ],
        )?;
        Ok(changed > 0)
    }

    /// Permanently deletes a scheduled task definition and its run history (threads remain intact
    /// with `last_thread_id` unlinked via `ON DELETE SET NULL`).
    pub fn delete_scheduled_task(
        &mut self,
        task_id: &str,
    ) -> Result<Option<ScheduledTaskRecord>, StoreError> {
        let existing = self.get_scheduled_task(task_id)?;
        if existing.is_some() {
            self.conn
                .execute("DELETE FROM scheduled_tasks WHERE id = ?1", params![task_id])?;
        }
        Ok(existing)
    }

    /// Records the start of a new scheduled task execution run owned by the current OS PID.
    #[allow(clippy::too_many_arguments)]
    pub fn record_scheduled_task_run_started(
        &mut self,
        task_id: &str,
        run_id: &str,
        thread_id: Option<&str>,
        trigger_source: &str,
        next_run_at_ms: Option<i64>,
        now_ms: i64,
    ) -> Result<ScheduledTaskRunRecord, StoreError> {
        self.record_scheduled_task_run_started_with_owner_pid(
            task_id,
            run_id,
            thread_id,
            trigger_source,
            next_run_at_ms,
            Some(std::process::id()),
            now_ms,
        )
    }

    /// Records the start of a new scheduled task execution run with an explicit `owner_pid`
    /// (enables deterministic unit tests for cross-process startup recovery, `WO-159` P1-2).
    #[allow(clippy::too_many_arguments)]
    pub fn record_scheduled_task_run_started_with_owner_pid(
        &mut self,
        task_id: &str,
        run_id: &str,
        thread_id: Option<&str>,
        trigger_source: &str,
        next_run_at_ms: Option<i64>,
        owner_pid: Option<u32>,
        now_ms: i64,
    ) -> Result<ScheduledTaskRunRecord, StoreError> {
        let owner_pid_sql = owner_pid.map(i64::from);
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO scheduled_task_runs (
                run_id, task_id, thread_id, trigger_source, status, started_at_ms, owner_pid
             ) VALUES (?1, ?2, ?3, ?4, 'running', ?5, ?6)",
            params![run_id, task_id, thread_id, trigger_source, now_ms, owner_pid_sql],
        )?;
        tx.execute(
            "UPDATE scheduled_tasks
             SET last_run_id = ?1,
                 last_thread_id = COALESCE(?2, last_thread_id),
                 last_run_status = 'running',
                 last_run_at_ms = ?3,
                 next_run_at_ms = ?4,
                 updated_at_ms = ?3
             WHERE id = ?5",
            params![run_id, thread_id, now_ms, next_run_at_ms, task_id],
        )?;
        tx.commit()?;
        Ok(ScheduledTaskRunRecord {
            run_id: run_id.to_string(),
            task_id: task_id.to_string(),
            thread_id: thread_id.map(str::to_string),
            trigger_source: trigger_source.to_string(),
            status: ScheduledRunStatus::Running,
            started_at_ms: now_ms,
            finished_at_ms: None,
            error_summary: None,
            result_summary: None,
            owner_pid,
        })
    }

    /// Marks an active scheduled task run as terminal (`Succeeded` / `Failed` / `Cancelled`) and
    /// updates its parent `scheduled_tasks` summary atomically.
    #[allow(clippy::too_many_arguments)]
    pub fn finish_scheduled_task_run(
        &mut self,
        run_id: &str,
        status: ScheduledRunStatus,
        error_summary: Option<&str>,
        result_summary: Option<&str>,
        next_run_at_ms: Option<i64>,
        now_ms: i64,
    ) -> Result<Option<(ScheduledTaskRecord, ScheduledTaskRunRecord)>, StoreError> {
        let existing: Option<ScheduledTaskRunRecord> = self
            .conn
            .query_row(
                "SELECT run_id, task_id, thread_id, trigger_source, status, started_at_ms,
                        finished_at_ms, error_summary, result_summary, owner_pid
                 FROM scheduled_task_runs
                 WHERE run_id = ?1",
                params![run_id],
                parse_scheduled_task_run_row,
            )
            .optional()?;
        let Some(mut run) = existing else {
            return Ok(None);
        };
        if run.status.is_terminal() {
            let task = self.get_scheduled_task(&run.task_id)?;
            return Ok(task.map(|t| (t, run)));
        }

        let clean_err = error_summary
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let clean_res = result_summary
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE scheduled_task_runs
             SET status = ?1,
                 finished_at_ms = ?2,
                 error_summary = ?3,
                 result_summary = ?4
             WHERE run_id = ?5",
            params![status.code(), now_ms, clean_err, clean_res, run_id],
        )?;

        match status {
            ScheduledRunStatus::Succeeded => {
                tx.execute(
                    "UPDATE scheduled_tasks
                     SET last_run_status = 'succeeded',
                         last_finished_at_ms = ?1,
                         last_error = NULL,
                         last_result_summary = ?2,
                         consecutive_failures = 0,
                         next_run_at_ms = ?3,
                         updated_at_ms = ?1
                     WHERE id = ?4",
                    params![now_ms, clean_res, next_run_at_ms, run.task_id],
                )?;
            }
            ScheduledRunStatus::Failed => {
                tx.execute(
                    "UPDATE scheduled_tasks
                     SET last_run_status = 'failed',
                         last_finished_at_ms = ?1,
                         last_error = ?2,
                         consecutive_failures = consecutive_failures + 1,
                         next_run_at_ms = ?3,
                         updated_at_ms = ?1
                     WHERE id = ?4",
                    params![now_ms, clean_err, next_run_at_ms, run.task_id],
                )?;
            }
            ScheduledRunStatus::Cancelled => {
                tx.execute(
                    "UPDATE scheduled_tasks
                     SET last_run_status = 'cancelled',
                         last_finished_at_ms = ?1,
                         last_error = ?2,
                         next_run_at_ms = ?3,
                         updated_at_ms = ?1
                     WHERE id = ?4",
                    params![now_ms, clean_err, next_run_at_ms, run.task_id],
                )?;
            }
            ScheduledRunStatus::Running => {}
        }
        tx.commit()?;

        run.status = status;
        run.finished_at_ms = Some(now_ms);
        run.error_summary = clean_err;
        run.result_summary = clean_res;

        let task = self.get_scheduled_task(&run.task_id)?;
        Ok(task.map(|t| (t, run)))
    }

    /// Finds the active (`status = 'running'`) scheduled task run linked to `thread_id`, if any.
    pub fn find_running_scheduled_run_by_thread(
        &self,
        thread_id: &str,
    ) -> Result<Option<ScheduledTaskRunRecord>, StoreError> {
        self.conn
            .query_row(
                "SELECT run_id, task_id, thread_id, trigger_source, status, started_at_ms,
                        finished_at_ms, error_summary, result_summary, owner_pid
                 FROM scheduled_task_runs
                 WHERE thread_id = ?1 AND status = 'running'
                 ORDER BY started_at_ms DESC
                 LIMIT 1",
                params![thread_id],
                parse_scheduled_task_run_row,
            )
            .optional()
            .map_err(StoreError::from)
    }

    /// Lists recent execution runs for `task_id` ordered newest-first.
    pub fn list_scheduled_task_runs(
        &self,
        task_id: &str,
        limit: usize,
    ) -> Result<Vec<ScheduledTaskRunRecord>, StoreError> {
        let cap = limit.clamp(1, 200) as i64;
        let mut stmt = self.conn.prepare(
            "SELECT run_id, task_id, thread_id, trigger_source, status, started_at_ms,
                    finished_at_ms, error_summary, result_summary, owner_pid
             FROM scheduled_task_runs
             WHERE task_id = ?1
             ORDER BY started_at_ms DESC, run_id DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![task_id, cap], parse_scheduled_task_run_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Loads recent runs for every persisted scheduled task (used for cold-start snapshot).
    pub fn load_recent_runs_for_all_scheduled_tasks(
        &self,
        per_task_limit: usize,
    ) -> Result<BTreeMap<String, Vec<ScheduledTaskRunRecord>>, StoreError> {
        let limit = if per_task_limit == 0 {
            DEFAULT_RECENT_RUNS_PER_TASK
        } else {
            per_task_limit
        };
        let tasks = self.list_scheduled_tasks()?;
        let mut map = BTreeMap::new();
        for task in tasks {
            let runs = self.list_scheduled_task_runs(&task.id, limit)?;
            map.insert(task.id, runs);
        }
        Ok(map)
    }

    /// Returns a map of `thread_id -> task_id` for threads linked to **currently existing**
    /// scheduled tasks (`WO-159` P2-5: once a scheduled task is deleted, its historical execution
    /// threads cleanly return to normal workspace lists instead of disappearing).
    pub fn list_scheduled_thread_links(&self) -> Result<BTreeMap<String, String>, StoreError> {
        let mut links = BTreeMap::new();
        {
            let mut stmt = self.conn.prepare(
                "SELECT t.id, st.id
                 FROM threads t
                 INNER JOIN scheduled_tasks st ON st.id = t.automation_id
                 WHERE t.creation_origin IN ('scheduled_once', 'scheduled_repeat')
                   AND t.archived_at_ms IS NULL",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (tid, task_id) = row?;
                links.insert(tid, task_id);
            }
        }
        {
            let mut stmt = self.conn.prepare(
                "SELECT r.thread_id, r.task_id
                 FROM scheduled_task_runs r
                 INNER JOIN scheduled_tasks st ON st.id = r.task_id
                 WHERE r.thread_id IS NOT NULL AND TRIM(r.thread_id) != ''",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (tid, task_id) = row?;
                links.insert(tid, task_id);
            }
        }
        {
            let mut stmt = self.conn.prepare(
                "SELECT last_thread_id, id
                 FROM scheduled_tasks
                 WHERE last_thread_id IS NOT NULL AND TRIM(last_thread_id) != ''",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (tid, task_id) = row?;
                links.insert(tid, task_id);
            }
        }
        Ok(links)
    }

    /// Startup crash recovery: marks `scheduled_task_runs` left in `running` whose owning process
    /// is no longer alive as `failed`, while strictly preserving active runs owned by other live
    /// processes (e.g. a concurrent headless `sb-cli` run when desktop `sb` opens, `WO-159` P1-2).
    pub fn reconcile_stale_running_scheduled_runs_on_startup(
        &mut self,
        now_ms: i64,
    ) -> Result<usize, StoreError> {
        self.reconcile_stale_running_scheduled_runs_on_startup_with(
            now_ms,
            std::process::id(),
            crate::process::is_process_alive,
        )
    }

    /// Deterministic process-liveness variant of [`Self::reconcile_stale_running_scheduled_runs_on_startup`].
    pub fn reconcile_stale_running_scheduled_runs_on_startup_with<F>(
        &mut self,
        now_ms: i64,
        current_pid: u32,
        is_pid_alive: F,
    ) -> Result<usize, StoreError>
    where
        F: Fn(u32) -> bool,
    {
        let running_rows: Vec<(String, String, Option<u32>)> = {
            let mut stmt = self.conn.prepare(
                "SELECT run_id, task_id, owner_pid
                 FROM scheduled_task_runs
                 WHERE status = 'running'",
            )?;
            let rows = stmt.query_map([], |row| {
                let pid_raw: Option<i64> = row.get(2)?;
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    pid_raw.and_then(|p| u32::try_from(p).ok()),
                ))
            })?;
            let mut list = Vec::new();
            for r in rows {
                list.push(r?);
            }
            list
        };
        if running_rows.is_empty() {
            return Ok(0);
        }
        let tz = local_tz_offset_minutes_at(now_ms);
        let mut updated = 0usize;
        for (run_id, task_id, owner_pid) in running_rows {
            // Preserve runs owned by another currently alive process (e.g. headless sb-cli).
            if let Some(pid) = owner_pid
                && pid != 0
                && pid != current_pid
                && is_pid_alive(pid)
            {
                continue;
            }
            let next_run = self
                .get_scheduled_task(&task_id)?
                .and_then(|task| {
                    task.enabled
                        .then(|| compute_next_run_at_ms(&task.spec, now_ms, task.last_run_at_ms, tz))
                        .flatten()
                });
            if self
                .finish_scheduled_task_run(
                    &run_id,
                    ScheduledRunStatus::Failed,
                    Some("进程异常中断，定时任务未能完成"),
                    None,
                    next_run,
                    now_ms,
                )?
                .is_some()
            {
                updated += 1;
            }
        }
        Ok(updated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{HarnessKind, ThinkingLevel};
    use crate::schedule::{
        OsSchedulerContext, OsSchedulerDriver, ScheduleSpec, ScheduleWeekday,
        local_civil_to_epoch_ms, reconcile_os_scheduler_bidirectional,
        sanitize_schedule_task_token,
    };
    use std::collections::BTreeSet;
    use std::path::PathBuf;
    use std::sync::Mutex;

    const UTC8: i32 = 8 * 60;

    #[derive(Default)]
    struct MockOsDriver {
        registered: Mutex<BTreeSet<String>>,
        removed_log: Mutex<Vec<String>>,
        fail_for_id: Option<String>,
    }

    impl OsSchedulerDriver for MockOsDriver {
        fn kind(&self) -> OsSchedulerKind {
            OsSchedulerKind::WindowsSchtasks
        }

        fn register_or_update(
            &self,
            task: &ScheduledTaskRecord,
            _ctx: &OsSchedulerContext,
        ) -> Result<String, String> {
            if self.fail_for_id.as_deref() == Some(task.id.as_str()) {
                return Err("mock schtasks access denied".into());
            }
            let tok = sanitize_schedule_task_token(&task.id);
            self.registered.lock().unwrap().insert(tok.clone());
            Ok(format!(r"\SchrodingerBox\sb-schedule-{tok}"))
        }

        fn remove(
            &self,
            task_id: &str,
            _os_task_id: Option<&str>,
            _ctx: &OsSchedulerContext,
        ) -> Result<(), String> {
            let tok = sanitize_schedule_task_token(task_id);
            self.registered.lock().unwrap().remove(&tok);
            self.removed_log.lock().unwrap().push(tok);
            Ok(())
        }

        fn list_registered_task_tokens(
            &self,
            _ctx: &OsSchedulerContext,
        ) -> Result<BTreeSet<String>, String> {
            Ok(self.registered.lock().unwrap().clone())
        }
    }

    #[test]
    fn scheduled_tasks_sqlite_crud_runs_failure_and_recovery() {
        let mut db = WorkbenchDb::open_in_memory().expect("open in-memory db");
        let t0 = local_civil_to_epoch_ms(2026, 12, 25, 8, 0, UTC8);
        let ws = db
            .open_or_create_project(r"D:\workspace\sched-demo", t0)
            .expect("create ws");

        let draft = ScheduledTaskDraft {
            id: Some("sched-nightly".into()),
            workspace_id: ws.id.clone(),
            name: "每日巡检".into(),
            prompt: "运行健康检查并汇总日志".into(),
            harness: HarnessKind::Codex,
            model_id: Some("gpt-5.3-codex".into()),
            thinking_level: Some(ThinkingLevel::Medium),
            permission_mode: Some("codex-full-access".into()),
            spec: ScheduleSpec::Daily { hour: 9, minute: 0 },
            enabled: true,
        };
        let created = db
            .upsert_scheduled_task_with_tz(&draft, t0, UTC8)
            .expect("insert task");
        assert_eq!(created.id, "sched-nightly");
        assert_eq!(
            created.next_run_at_ms,
            Some(local_civil_to_epoch_ms(2026, 12, 25, 9, 0, UTC8))
        );
        assert!(created.enabled);
        assert_eq!(created.consecutive_failures, 0);

        // Start run #1 and fail it
        let run1_start = t0 + 3_600_000;
        let run1 = db
            .record_scheduled_task_run_started(
                &created.id,
                "run-1",
                None,
                "os_scheduler",
                Some(local_civil_to_epoch_ms(2026, 12, 26, 9, 0, UTC8)),
                run1_start,
            )
            .expect("start run 1");
        assert_eq!(run1.status, ScheduledRunStatus::Running);

        let (after_fail, fin_run1) = db
            .finish_scheduled_task_run(
                "run-1",
                ScheduledRunStatus::Failed,
                Some("鉴权已过期：401 Unauthorized"),
                None,
                Some(local_civil_to_epoch_ms(2026, 12, 26, 9, 0, UTC8)),
                run1_start + 5_000,
            )
            .expect("finish run 1")
            .expect("run 1 existed");
        assert_eq!(fin_run1.status, ScheduledRunStatus::Failed);
        assert!(after_fail.is_last_run_failed());
        assert_eq!(after_fail.consecutive_failures, 1);
        assert_eq!(
            after_fail.failure_reason_summary(),
            Some("鉴权已过期：401 Unauthorized")
        );

        // Start run #2 and succeed it -> consecutive_failures resets to 0, last_error cleared
        let run2_start = run1_start + 60_000;
        db.record_scheduled_task_run_started(
            &created.id,
            "run-2",
            None,
            "manual",
            Some(local_civil_to_epoch_ms(2026, 12, 26, 9, 0, UTC8)),
            run2_start,
        )
        .expect("start run 2");
        let (after_ok, fin_run2) = db
            .finish_scheduled_task_run(
                "run-2",
                ScheduledRunStatus::Succeeded,
                None,
                Some("全部 12 项检查通过"),
                Some(local_civil_to_epoch_ms(2026, 12, 26, 9, 0, UTC8)),
                run2_start + 4_000,
            )
            .expect("finish run 2")
            .expect("run 2 existed");
        assert_eq!(fin_run2.status, ScheduledRunStatus::Succeeded);
        assert!(!after_ok.is_last_run_failed());
        assert_eq!(after_ok.consecutive_failures, 0);
        assert_eq!(after_ok.last_error, None);
        assert_eq!(
            after_ok.last_result_summary.as_deref(),
            Some("全部 12 项检查通过")
        );

        let runs = db.list_scheduled_task_runs(&created.id, 10).unwrap();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].run_id, "run-2");
        assert_eq!(runs[1].run_id, "run-1");

        // Startup crash reconciliation marks stranded running run as failed
        db.record_scheduled_task_run_started(
            &created.id,
            "run-crash",
            None,
            "os_scheduler",
            None,
            run2_start + 120_000,
        )
        .unwrap();
        let recovered = db
            .reconcile_stale_running_scheduled_runs_on_startup(run2_start + 180_000)
            .unwrap();
        assert_eq!(recovered, 1);
        let crashed_task = db.get_scheduled_task(&created.id).unwrap().unwrap();
        assert!(crashed_task.is_last_run_failed());

        // Delete removes task & runs cleanly
        assert!(db.delete_scheduled_task(&created.id).unwrap().is_some());
        assert!(db.get_scheduled_task(&created.id).unwrap().is_none());
        assert!(db.list_scheduled_task_runs(&created.id, 10).unwrap().is_empty());
    }

    #[test]
    fn bidirectional_os_scheduler_reconcile_registers_disables_and_cleans_orphans() {
        let mut db = WorkbenchDb::open_in_memory().expect("open db");
        let t0 = local_civil_to_epoch_ms(2026, 12, 25, 8, 0, UTC8);
        let ws = db
            .open_or_create_project(r"D:\workspace\sched-sync", t0)
            .unwrap();

        db.upsert_scheduled_task_with_tz(
            &ScheduledTaskDraft {
                id: Some("task-enabled".into()),
                workspace_id: ws.id.clone(),
                name: "启用任务".into(),
                prompt: "巡检".into(),
                harness: HarnessKind::Codex,
                model_id: None,
                thinking_level: None,
                permission_mode: None,
                spec: ScheduleSpec::Weekly {
                    weekdays: vec![ScheduleWeekday::Mon],
                    hour: 9,
                    minute: 0,
                },
                enabled: true,
            },
            t0,
            UTC8,
        )
        .unwrap();

        db.upsert_scheduled_task_with_tz(
            &ScheduledTaskDraft {
                id: Some("task-paused".into()),
                workspace_id: ws.id,
                name: "暂停任务".into(),
                prompt: "清理".into(),
                harness: HarnessKind::Pi,
                model_id: None,
                thinking_level: None,
                permission_mode: None,
                spec: ScheduleSpec::Interval { every_minutes: 60 },
                enabled: false,
            },
            t0,
            UTC8,
        )
        .unwrap();

        let driver = MockOsDriver::default();
        {
            let mut reg = driver.registered.lock().unwrap();
            // Simulate drifted OS state: paused task still registered + deleted orphan task exists
            reg.insert("task-paused".into());
            reg.insert("orphan-deleted".into());
        }
        let ctx = OsSchedulerContext {
            cli_path: PathBuf::from(r"C:\bin\sb-cli.exe"),
            db_path: PathBuf::from(r"C:\data\workbench.db"),
            state_dir: PathBuf::from(r"C:\data\schedules"),
            home_dir: None,
            now_ms: t0,
            tz_offset_minutes: UTC8,
        };

        let report = reconcile_os_scheduler_bidirectional(&mut db, &driver, &ctx, t0);
        assert_eq!(report.backend, OsSchedulerKind::WindowsSchtasks);
        assert_eq!(report.checked, 2);
        assert_eq!(report.registered, 1);
        assert_eq!(report.removed, 1);
        assert_eq!(report.orphans_removed, 1);
        assert!(report.errors.is_empty());

        let reg_after = driver.registered.lock().unwrap().clone();
        assert_eq!(reg_after, BTreeSet::from(["task-enabled".to_string()]));

        let t_en = db.get_scheduled_task("task-enabled").unwrap().unwrap();
        assert_eq!(t_en.os_sync_state, OsSyncState::Synced);
        assert_eq!(t_en.os_scheduler_backend, OsSchedulerKind::WindowsSchtasks);
        let t_pa = db.get_scheduled_task("task-paused").unwrap().unwrap();
        assert_eq!(t_pa.os_sync_state, OsSyncState::Disabled);
        assert_eq!(t_pa.os_scheduler_task_id, None);

        // Second reconcile when already synced and present in OS scheduler skips redundant rewrite (P2-7).
        let report_noop = reconcile_os_scheduler_bidirectional(&mut db, &driver, &ctx, t0 + 1000);
        assert_eq!(report_noop.registered, 0);
        assert_eq!(report_noop.drifted, 0);

        // Simulate external OS scheduler drift (task removed outside app) -> detected & self-healed.
        driver.registered.lock().unwrap().clear();
        let report_drift = reconcile_os_scheduler_bidirectional(&mut db, &driver, &ctx, t0 + 2000);
        assert_eq!(report_drift.drifted, 1);
        assert_eq!(report_drift.registered, 1);
    }

    #[test]
    fn wo_159_r1_startup_recovery_preserves_live_external_pid_and_rearms_complex_cron() {
        use crate::schedule::rearm_triggered_task_with_driver;

        let mut db = WorkbenchDb::open_in_memory().expect("open db");
        let t0 = local_civil_to_epoch_ms(2026, 12, 25, 9, 0, UTC8);
        let ws = db
            .open_or_create_project(r"D:\workspace\sched-r1", t0)
            .unwrap();

        db.upsert_scheduled_task_with_tz(
            &ScheduledTaskDraft {
                id: Some("task-live".into()),
                workspace_id: ws.id.clone(),
                name: "活进程运行中任务".into(),
                prompt: "检查".into(),
                harness: HarnessKind::Codex,
                model_id: None,
                thinking_level: None,
                permission_mode: None,
                spec: ScheduleSpec::Cron {
                    expr: "*/5 9-17 * * *".into(),
                },
                enabled: true,
            },
            t0,
            UTC8,
        )
        .unwrap();
        db.upsert_scheduled_task_with_tz(
            &ScheduledTaskDraft {
                id: Some("task-dead".into()),
                workspace_id: ws.id,
                name: "已崩溃任务".into(),
                prompt: "检查".into(),
                harness: HarnessKind::Codex,
                model_id: None,
                thinking_level: None,
                permission_mode: None,
                spec: ScheduleSpec::Daily { hour: 9, minute: 0 },
                enabled: true,
            },
            t0,
            UTC8,
        )
        .unwrap();

        // Start one run owned by live PID 77777 and one owned by dead PID 88888.
        db.record_scheduled_task_run_started_with_owner_pid(
            "task-live",
            "run-live",
            None,
            "os_scheduler",
            Some(t0 + 5 * 60_000),
            Some(77777),
            t0,
        )
        .unwrap();
        db.record_scheduled_task_run_started_with_owner_pid(
            "task-dead",
            "run-dead",
            None,
            "os_scheduler",
            Some(t0 + 86_400_000),
            Some(88888),
            t0,
        )
        .unwrap();

        let recovered = db
            .reconcile_stale_running_scheduled_runs_on_startup_with(
                t0 + 10_000,
                12345,
                |pid| pid == 77777,
            )
            .unwrap();
        assert_eq!(recovered, 1);

        // Live PID run remains Running and can still settle to Succeeded cleanly!
        let live_task = db.get_scheduled_task("task-live").unwrap().unwrap();
        assert_eq!(live_task.last_run_status, Some(ScheduledRunStatus::Running));
        let (after_ok, fin_live) = db
            .finish_scheduled_task_run(
                "run-live",
                ScheduledRunStatus::Succeeded,
                None,
                Some("后台完成"),
                Some(t0 + 5 * 60_000),
                t0 + 20_000,
            )
            .unwrap()
            .unwrap();
        assert_eq!(fin_live.status, ScheduledRunStatus::Succeeded);
        assert!(!after_ok.is_last_run_failed());

        // Dead PID run was marked Failed.
        let dead_task = db.get_scheduled_task("task-dead").unwrap().unwrap();
        assert!(dead_task.is_last_run_failed());

        // Dense Windows Cron re-arms itself via rearm_triggered_task_with_driver.
        let driver = MockOsDriver::default();
        let ctx = OsSchedulerContext {
            cli_path: PathBuf::from(r"C:\bin\sb-cli.exe"),
            db_path: PathBuf::from(r"C:\data\workbench.db"),
            state_dir: PathBuf::from(r"C:\data\schedules"),
            home_dir: None,
            now_ms: t0 + 20_000,
            tz_offset_minutes: UTC8,
        };
        assert!(
            rearm_triggered_task_with_driver(&mut db, &driver, &ctx, "task-live", t0 + 20_000)
                .unwrap()
        );
        assert!(driver.registered.lock().unwrap().contains("task-live"));
        assert!(
            !rearm_triggered_task_with_driver(&mut db, &driver, &ctx, "task-dead", t0 + 20_000)
                .unwrap()
        );
    }
}
