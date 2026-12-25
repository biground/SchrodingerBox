//! Control & system-scheduled-task trigger CLI (`p4d-cli`).
//!
//! - For interactive Harness sub-agent control (`delegate` / `thread`), exchanges newline-delimited
//!   JSON over the local Named Pipe or Unix domain socket using the session bearer token.
//! - For OS-triggered scheduled tasks (`schedule trigger|list|status|sync`), connects to a running
//!   desktop `p4d` instance via `schedule-endpoint.json` when available, and automatically falls
//!   back to headless standalone `CoreRuntime` execution when the desktop app is closed (`WO-159`).

use std::fmt;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

const ENV_CONTROL_PIPE: &str = "P4D_CONTROL_PIPE";
const ENV_SESSION_TOKEN: &str = "P4D_SESSION_TOKEN";
const ENV_PARENT_PID: &str = "P4D_PARENT_PID";

const LEGACY_SB_ENV_CONTROL_PIPE: &str = "SB_CONTROL_PIPE";
const LEGACY_SB_ENV_SESSION_TOKEN: &str = "SB_SESSION_TOKEN";
const LEGACY_SB_ENV_PARENT_PID: &str = "SB_PARENT_PID";

const LEGACY_ENV_CONTROL_PIPE: &str = "WORKBENCH_CONTROL_PIPE";
const LEGACY_ENV_SESSION_TOKEN: &str = "WORKBENCH_SESSION_TOKEN";
const LEGACY_ENV_PARENT_PID: &str = "WORKBENCH_PARENT_PID";

const DEFAULT_CONNECT_TIMEOUT_MS: u64 = 5_000;
const EXIT_OK: u8 = 0;
const EXIT_ERROR: u8 = 1;
const EXIT_USAGE: u8 = 2;
const EXIT_AUTH: u8 = 3;
const EXIT_NOT_FOUND_OR_CONFLICT: u8 = 4;

const WATCH_TIMEOUT_DEPRECATION_WARNING: &str = "watch timeout flag (--watch-timeout-ms / --ttl-ms) is deprecated and ignored; watches are now lifecycle-bound until the target reaches a terminal state.";

static AUTO_REQ_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputFormat {
    Json,
    Compact,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ScheduleCliAction {
    Trigger {
        task_id: String,
        db_path: Option<PathBuf>,
        run_id: Option<String>,
        force: bool,
        headless_only: bool,
        wait_timeout_secs: u64,
    },
    List {
        db_path: Option<PathBuf>,
    },
    Status {
        task_id: String,
        db_path: Option<PathBuf>,
    },
    Sync {
        db_path: Option<PathBuf>,
        dry_run: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CliAction {
    Help,
    Version,
    Command {
        command_name: &'static str,
        request_id: Option<String>,
        args: Map<String, Value>,
    },
    Schedule(ScheduleCliAction),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedInvocation {
    pipe: Option<String>,
    token: Option<String>,
    format: OutputFormat,
    watch_parent_pid: Option<u32>,
    timeout_ms: u64,
    warnings: Vec<&'static str>,
    action: CliAction,
}

#[derive(Debug, Clone, Serialize)]
struct PipeRequestFrame {
    token: String,
    command: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_id: Option<String>,
    args: Value,
}

#[derive(Debug, Clone, Deserialize)]
struct PipeResponseFrame {
    ok: bool,
    status_code: u16,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    data: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CliError {
    exit_code: u8,
    message: String,
}

impl CliError {
    fn usage(message: impl Into<String>) -> Self {
        Self {
            exit_code: EXIT_USAGE,
            message: message.into(),
        }
    }

    fn runtime(exit_code: u8, message: impl Into<String>) -> Self {
        Self {
            exit_code,
            message: message.into(),
        }
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

fn main() -> ExitCode {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    match run(&raw_args) {
        Ok(code) => ExitCode::from(code),
        Err(err) => {
            eprintln!("p4d-cli error: {err}");
            ExitCode::from(err.exit_code)
        }
    }
}

fn run(raw_args: &[String]) -> Result<u8, CliError> {
    let parsed = parse_args(raw_args)?;
    for warning in &parsed.warnings {
        eprintln!("p4d-cli warning: {warning}");
    }

    match parsed.action {
        CliAction::Help => {
            print_usage();
            Ok(EXIT_OK)
        }
        CliAction::Version => {
            println!("p4d-cli {}", env!("CARGO_PKG_VERSION"));
            Ok(EXIT_OK)
        }
        CliAction::Schedule(schedule_action) => run_schedule_action(
            schedule_action,
            parsed.pipe,
            parsed.token,
            parsed.format,
            parsed.timeout_ms,
        ),
        CliAction::Command {
            command_name,
            request_id,
            args,
        } => {
            // M4-05: Arm parent exit watchdog before blocking control I/O.
            let watch_pid = parsed.watch_parent_pid.or_else(env_parent_pid);
            if let Some(pid) = watch_pid
                && pid != 0
                && pid != std::process::id()
            {
                arm_parent_exit_watchdog(pid)?;
            }

            let pipe_name = parsed
                .pipe
                .or_else(|| {
                    non_empty_env_with_fallbacks(
                        ENV_CONTROL_PIPE,
                        LEGACY_SB_ENV_CONTROL_PIPE,
                        LEGACY_ENV_CONTROL_PIPE,
                    )
                })
                .ok_or_else(|| {
                    CliError::usage(format!(
                        "missing control pipe name (pass --pipe or set {ENV_CONTROL_PIPE})"
                    ))
                })?;
            let token = parsed
                .token
                .or_else(|| {
                    non_empty_env_with_fallbacks(
                        ENV_SESSION_TOKEN,
                        LEGACY_SB_ENV_SESSION_TOKEN,
                        LEGACY_ENV_SESSION_TOKEN,
                    )
                })
                .unwrap_or_default();

            let req = PipeRequestFrame {
                token,
                command: command_name,
                request_id,
                args: Value::Object(args),
            };
            let encoded = serde_json::to_string(&req)
                .map_err(|err| CliError::runtime(EXIT_ERROR, format!("serialize request: {err}")))?;
            let raw_reply = send_pipe_line(
                &pipe_name,
                &encoded,
                Duration::from_millis(parsed.timeout_ms),
            )?;
            let resp: PipeResponseFrame = serde_json::from_str(raw_reply.trim()).map_err(|err| {
                CliError::runtime(
                    EXIT_ERROR,
                    format!("invalid JSON response from control pipe: {err}"),
                )
            })?;

            emit_response(&resp, parsed.format)?;
            if resp.ok {
                Ok(EXIT_OK)
            } else {
                if let Some(msg) = resp.message.as_deref() {
                    eprintln!("status {}: {msg}", resp.status_code);
                } else if let Some(err) = resp.error.as_deref() {
                    eprintln!("status {}: {err}", resp.status_code);
                }
                Ok(exit_code_for_status(resp.status_code))
            }
        }
    }
}

fn exit_code_for_status(status_code: u16) -> u8 {
    match status_code {
        401 | 403 => EXIT_AUTH,
        404 | 409 => EXIT_NOT_FOUND_OR_CONFLICT,
        400 => EXIT_USAGE,
        _ => EXIT_ERROR,
    }
}

fn emit_json_value(payload: &Value, format: OutputFormat) -> Result<(), CliError> {
    let rendered = match format {
        OutputFormat::Json => serde_json::to_string_pretty(payload),
        OutputFormat::Compact => serde_json::to_string(payload),
    }
    .map_err(|err| CliError::runtime(EXIT_ERROR, format!("format JSON output: {err}")))?;
    println!("{rendered}");
    Ok(())
}

fn run_schedule_action(
    action: ScheduleCliAction,
    pipe_override: Option<String>,
    token_override: Option<String>,
    format: OutputFormat,
    connect_timeout_ms: u64,
) -> Result<u8, CliError> {
    use workbench_core::command::{CoreEvent, CoreRuntime, CoreRuntimeConfig};
    use workbench_core::control::{
        ControlRequest, ControlResponse, DEFAULT_CONTROL_CALL_TIMEOUT, SessionControlCommand,
        discover_workbench_cli_binary,
    };
    use workbench_core::model::HarnessKind;
    use workbench_core::schedule::{
        NoopOsSchedulerDriver, OsSchedulerContext, OsSchedulerDriver,
        SYSTEM_SCHEDULER_PRINCIPAL, SYSTEM_SCHEDULER_THREAD_ID, ScheduledRunStatus,
        SystemOsSchedulerDriver, compute_next_run_at_ms, local_tz_offset_minutes_at,
        read_live_schedule_endpoint_file, rearm_triggered_task_with_driver,
        reconcile_os_scheduler_bidirectional, schedule_endpoint_path_for_db,
    };
    use workbench_core::store::{WorkbenchDb, default_workbench_db_path, unix_epoch_ms};

    match action {
        ScheduleCliAction::List { db_path } => {
            let db_path = db_path.unwrap_or_else(default_workbench_db_path);
            let db = WorkbenchDb::open(&db_path).map_err(|err| {
                CliError::runtime(EXIT_ERROR, format!("open db '{}': {err}", db_path.display()))
            })?;
            let tasks = db
                .list_scheduled_tasks()
                .map_err(|err| CliError::runtime(EXIT_ERROR, format!("list scheduled tasks: {err}")))?;
            emit_json_value(&json!({ "ok": true, "db_path": db_path, "tasks": tasks }), format)?;
            Ok(EXIT_OK)
        }
        ScheduleCliAction::Status { task_id, db_path } => {
            let db_path = db_path.unwrap_or_else(default_workbench_db_path);
            let db = WorkbenchDb::open(&db_path).map_err(|err| {
                CliError::runtime(EXIT_ERROR, format!("open db '{}': {err}", db_path.display()))
            })?;
            let Some(task) = db
                .get_scheduled_task(&task_id)
                .map_err(|err| CliError::runtime(EXIT_ERROR, format!("get scheduled task: {err}")))?
            else {
                emit_json_value(
                    &json!({
                        "ok": false,
                        "status_code": 404,
                        "error": "not_found",
                        "message": format!("scheduled task '{task_id}' not found"),
                    }),
                    format,
                )?;
                return Ok(EXIT_NOT_FOUND_OR_CONFLICT);
            };
            let runs = db
                .list_scheduled_task_runs(&task_id, 20)
                .unwrap_or_default();
            emit_json_value(
                &json!({ "ok": true, "task": task, "runs": runs }),
                format,
            )?;
            Ok(EXIT_OK)
        }
        ScheduleCliAction::Sync { db_path, dry_run } => {
            let db_path = db_path.unwrap_or_else(default_workbench_db_path);
            let mut db = WorkbenchDb::open(&db_path).map_err(|err| {
                CliError::runtime(EXIT_ERROR, format!("open db '{}': {err}", db_path.display()))
            })?;
            let now = unix_epoch_ms();
            let cli_path = std::env::current_exe()
                .ok()
                .or_else(discover_workbench_cli_binary)
                .unwrap_or_else(|| PathBuf::from("p4d-cli"));
            let ctx = OsSchedulerContext::for_db(cli_path, db_path.clone(), now);
            let driver: Box<dyn OsSchedulerDriver> = if dry_run {
                Box::new(NoopOsSchedulerDriver)
            } else {
                Box::new(SystemOsSchedulerDriver)
            };
            let report = reconcile_os_scheduler_bidirectional(&mut db, driver.as_ref(), &ctx, now);
            let ok = report.errors.is_empty();
            emit_json_value(
                &json!({ "ok": ok, "dry_run": dry_run, "report": report }),
                format,
            )?;
            Ok(if ok { EXIT_OK } else { EXIT_ERROR })
        }
        ScheduleCliAction::Trigger {
            task_id,
            db_path,
            run_id,
            force,
            headless_only,
            wait_timeout_secs,
        } => {
            let db_path = db_path.unwrap_or_else(default_workbench_db_path);
            let trigger_args = json!({
                "task_id": task_id,
                "run_id": run_id,
                "trigger_source": "os_scheduler",
                "force": force,
            });

            // Tier 1: If the desktop `p4d` instance is running, dispatch live over its control pipe.
            if !headless_only {
                let endpoint_pair = if let (Some(p), Some(t)) =
                    (pipe_override.clone(), token_override.clone())
                {
                    Some((p, t))
                } else {
                    let ep_path = schedule_endpoint_path_for_db(&db_path);
                    read_live_schedule_endpoint_file(&ep_path).map(|ep| (ep.pipe_name, ep.token))
                };

                if let Some((pipe_name, token)) = endpoint_pair {
                    let req = PipeRequestFrame {
                        token,
                        command: "schedule_trigger",
                        request_id: None,
                        args: trigger_args.clone(),
                    };
                    if let Ok(encoded) = serde_json::to_string(&req)
                        && let Ok(raw_reply) = send_pipe_line(
                            &pipe_name,
                            &encoded,
                            Duration::from_millis(connect_timeout_ms.min(2_000)),
                        )
                        && let Ok(resp) = serde_json::from_str::<PipeResponseFrame>(raw_reply.trim())
                    {
                        emit_response(&resp, format)?;
                        return Ok(if resp.ok {
                            EXIT_OK
                        } else {
                            exit_code_for_status(resp.status_code)
                        });
                    }
                }
            }

            // Tier 2: Desktop app is closed or unreachable — run standalone headless CoreRuntime
            // directly against SQLite so OS-scheduled tasks NEVER depend on the GUI staying open.
            {
                let db = WorkbenchDb::open(&db_path).map_err(|err| {
                    CliError::runtime(
                        EXIT_ERROR,
                        format!("open db '{}' for headless schedule trigger: {err}", db_path.display()),
                    )
                })?;
                let Some(task) = db.get_scheduled_task(&task_id).map_err(|err| {
                    CliError::runtime(EXIT_ERROR, format!("read scheduled task: {err}"))
                })? else {
                    emit_json_value(
                        &json!({
                            "ok": false,
                            "mode": "headless",
                            "error": "not_found",
                            "message": format!("scheduled task '{task_id}' not found"),
                        }),
                        format,
                    )?;
                    return Ok(EXIT_NOT_FOUND_OR_CONFLICT);
                };
                if !task.enabled && !force {
                    emit_json_value(
                        &json!({
                            "ok": true,
                            "mode": "headless",
                            "skipped": true,
                            "message": format!("scheduled task '{}' is disabled", task.name),
                        }),
                        format,
                    )?;
                    return Ok(EXIT_OK);
                }
            }

            let runtime_cfg = CoreRuntimeConfig::default()
                .with_codex_auto(None)
                .with_pi_auto(None)
                .with_agy_auto(None)
                .with_control_pipe(true)
                .with_os_scheduler_sync(false)
                .with_publish_schedule_endpoint(false);
            let runtime = CoreRuntime::spawn_file(db_path.clone(), runtime_cfg);
            let reply = runtime
                .control()
                .call(
                    ControlRequest::ExecuteSessionTool {
                        caller_thread_id: SYSTEM_SCHEDULER_THREAD_ID.to_string(),
                        harness: HarnessKind::Codex,
                        caller_principal: SYSTEM_SCHEDULER_PRINCIPAL.to_string(),
                        command: SessionControlCommand::ScheduleTrigger,
                        arguments: trigger_args,
                    },
                    DEFAULT_CONTROL_CALL_TIMEOUT,
                )
                .map_err(|err| {
                    runtime.shutdown_sync();
                    CliError::runtime(EXIT_ERROR, format!("headless trigger failed: {err}"))
                })?;

            let ControlResponse::SessionToolResult(tool_reply) = reply else {
                runtime.shutdown_sync();
                return Err(CliError::runtime(
                    EXIT_ERROR,
                    "unexpected control response from headless CoreRuntime",
                ));
            };
            if !tool_reply.ok {
                runtime.shutdown_sync();
                emit_json_value(&tool_reply.body, format)?;
                return Ok(exit_code_for_status(tool_reply.status_code));
            }

            let rearm_os_if_applicable = |db_path: &PathBuf, task_id: &str| {
                if headless_only {
                    return;
                }
                if let Ok(mut db) = WorkbenchDb::open(db_path) {
                    let now = unix_epoch_ms();
                    let cli_path = std::env::current_exe()
                        .ok()
                        .or_else(discover_workbench_cli_binary)
                        .unwrap_or_else(|| PathBuf::from("p4d-cli"));
                    let ctx = OsSchedulerContext::for_db(cli_path, db_path.clone(), now);
                    let _ = rearm_triggered_task_with_driver(
                        &mut db,
                        &SystemOsSchedulerDriver,
                        &ctx,
                        task_id,
                        now,
                    );
                }
            };

            // P1-1: Immediately re-arm next occurrence for specs using single-shot OS triggers
            // (e.g. dense Windows Cron or non-dividing Linux crontab intervals) before waiting.
            rearm_os_if_applicable(&db_path, &task_id);

            let launched_run_id = tool_reply
                .body
                .get("run")
                .and_then(|r| r.get("run_id"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let deadline = Instant::now() + Duration::from_secs(wait_timeout_secs.clamp(5, 7_200));
            let mut final_run: Option<workbench_core::schedule::ScheduledTaskRunRecord> = None;

            while Instant::now() < deadline {
                let remaining = deadline.saturating_duration_since(Instant::now());
                let wait = remaining.min(Duration::from_millis(250));
                if let Some(seq_ev) = runtime.receiver().recv_timeout(wait) {
                    if let CoreEvent::ScheduledTaskRunsUpdated {
                        task_id: ev_tid,
                        runs,
                    } = seq_ev.event
                        && ev_tid == task_id
                        && let Some(matched) = runs
                            .into_iter()
                            .find(|r| r.run_id == launched_run_id && r.status.is_terminal())
                    {
                        final_run = Some(matched);
                        break;
                    }
                } else if !runtime.is_running() {
                    break;
                }
            }

            runtime.shutdown_sync();

            match final_run {
                Some(run) => {
                    // Re-sync OS scheduler on completion (e.g. remove disabled one-shot tasks or
                    // refresh next boundary for re-armable specs).
                    rearm_os_if_applicable(&db_path, &task_id);
                    let ok = run.status == ScheduledRunStatus::Succeeded;
                    emit_json_value(
                        &json!({
                            "ok": ok,
                            "mode": "headless",
                            "run": run,
                        }),
                        format,
                    )?;
                    Ok(if ok { EXIT_OK } else { EXIT_ERROR })
                }
                None => {
                    // P2-4: Explicitly settle timed-out run as Failed in SQLite so it never stays
                    // orphaned in `running` and immediately surfaces in the UI failure banner.
                    let timeout_msg = format!(
                        "定时任务后台执行超时（已超过 {} 秒等待上限），已中止",
                        wait_timeout_secs
                    );
                    if !launched_run_id.is_empty()
                        && let Ok(mut db) = WorkbenchDb::open(&db_path)
                    {
                        let now = unix_epoch_ms();
                        let tz = local_tz_offset_minutes_at(now);
                        let next_run = db
                            .get_scheduled_task(&task_id)
                            .ok()
                            .flatten()
                            .and_then(|task| {
                                (task.enabled && !task.spec.is_one_shot())
                                    .then(|| {
                                        compute_next_run_at_ms(
                                            &task.spec,
                                            now,
                                            task.last_run_at_ms,
                                            tz,
                                        )
                                    })
                                    .flatten()
                            });
                        let _ = db.finish_scheduled_task_run(
                            &launched_run_id,
                            ScheduledRunStatus::Failed,
                            Some(&timeout_msg),
                            None,
                            next_run,
                            now,
                        );
                    }
                    rearm_os_if_applicable(&db_path, &task_id);
                    emit_json_value(
                        &json!({
                            "ok": false,
                            "mode": "headless",
                            "error": "timeout",
                            "run_id": launched_run_id,
                            "message": format!("headless scheduled run exceeded {}s wait limit", wait_timeout_secs),
                        }),
                        format,
                    )?;
                    Ok(EXIT_ERROR)
                }
            }
        }
    }
}

fn emit_response(resp: &PipeResponseFrame, format: OutputFormat) -> Result<(), CliError> {
    let payload = if resp.ok {
        resp.data.clone().unwrap_or_else(|| json!({ "ok": true }))
    } else {
        json!({
            "ok": false,
            "status_code": resp.status_code,
            "error": resp.error,
            "message": resp.message,
            "data": resp.data,
        })
    };
    let rendered = match format {
        OutputFormat::Json => serde_json::to_string_pretty(&payload),
        OutputFormat::Compact => serde_json::to_string(&payload),
    }
    .map_err(|err| CliError::runtime(EXIT_ERROR, format!("format JSON output: {err}")))?;
    println!("{rendered}");
    Ok(())
}

fn resolve_env_value(
    primary: Option<&str>,
    legacy_sb: Option<&str>,
    legacy_wb: Option<&str>,
) -> Option<String> {
    let clean = |v: Option<&str>| {
        v.map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    clean(primary)
        .or_else(|| clean(legacy_sb))
        .or_else(|| clean(legacy_wb))
}

fn non_empty_env_with_fallbacks(primary: &str, legacy_sb: &str, legacy_wb: &str) -> Option<String> {
    let primary_val = std::env::var(primary).ok();
    let sb_val = std::env::var(legacy_sb).ok();
    let wb_val = std::env::var(legacy_wb).ok();
    resolve_env_value(
        primary_val.as_deref(),
        sb_val.as_deref(),
        wb_val.as_deref(),
    )
}

fn env_parent_pid() -> Option<u32> {
    non_empty_env_with_fallbacks(
        ENV_PARENT_PID,
        LEGACY_SB_ENV_PARENT_PID,
        LEGACY_ENV_PARENT_PID,
    )
    .and_then(|s| s.parse::<u32>().ok())
}

fn generate_default_request_id() -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let seq = AUTO_REQ_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("cli-{}-{ms:x}-{seq}", std::process::id())
}

fn parse_args(raw_args: &[String]) -> Result<ParsedInvocation, CliError> {
    let mut pipe: Option<String> = None;
    let mut token: Option<String> = None;
    let mut format = OutputFormat::Json;
    let mut watch_parent_pid: Option<u32> = None;
    let mut timeout_ms = DEFAULT_CONNECT_TIMEOUT_MS;
    let mut positional: Vec<String> = Vec::new();
    let mut flags: Vec<(String, Option<String>)> = Vec::new();
    let mut warnings: Vec<&'static str> = Vec::new();

    if raw_args.is_empty() {
        return Ok(ParsedInvocation {
            pipe,
            token,
            format,
            watch_parent_pid,
            timeout_ms,
            warnings,
            action: CliAction::Help,
        });
    }

    let mut i = 0usize;
    while i < raw_args.len() {
        let arg = raw_args[i].as_str();
        match arg {
            "-h" | "--help" => {
                return Ok(ParsedInvocation {
                    pipe,
                    token,
                    format,
                    watch_parent_pid,
                    timeout_ms,
                    warnings,
                    action: CliAction::Help,
                });
            }
            "-V" | "--version" => {
                return Ok(ParsedInvocation {
                    pipe,
                    token,
                    format,
                    watch_parent_pid,
                    timeout_ms,
                    warnings,
                    action: CliAction::Version,
                });
            }
            "--pipe" => {
                let val = next_flag_value(raw_args, &mut i, "--pipe")?;
                pipe = Some(val);
            }
            "--token" => {
                let val = next_flag_value(raw_args, &mut i, "--token")?;
                token = Some(val);
            }
            "--format" => {
                let val = next_flag_value(raw_args, &mut i, "--format")?;
                format = match val.trim().to_ascii_lowercase().as_str() {
                    "json" => OutputFormat::Json,
                    "compact" => OutputFormat::Compact,
                    other => {
                        return Err(CliError::usage(format!(
                            "unsupported --format '{other}' (expected 'json' or 'compact')"
                        )));
                    }
                };
            }
            "--watch-parent-pid" => {
                let val = next_flag_value(raw_args, &mut i, "--watch-parent-pid")?;
                let pid = val.trim().parse::<u32>().map_err(|err| {
                    CliError::usage(format!("invalid --watch-parent-pid '{val}': {err}"))
                })?;
                watch_parent_pid = Some(pid);
            }
            "--timeout-ms" => {
                let val = next_flag_value(raw_args, &mut i, "--timeout-ms")?;
                let ms = val.trim().parse::<u64>().map_err(|err| {
                    CliError::usage(format!("invalid --timeout-ms '{val}': {err}"))
                })?;
                timeout_ms = ms.clamp(100, 120_000);
            }
            "--watch" | "--include-terminal" | "--force" | "--headless-only" | "--dry-run" => {
                if let Some(next) = raw_args.get(i + 1)
                    && (next.eq_ignore_ascii_case("true") || next.eq_ignore_ascii_case("false"))
                {
                    i += 1;
                    flags.push((arg.to_string(), Some(next.clone())));
                } else {
                    flags.push((arg.to_string(), Some("true".to_string())));
                }
            }
            other if other.starts_with("--") => {
                if let Some((k, v)) = other.split_once('=') {
                    flags.push((k.to_string(), Some(v.to_string())));
                } else {
                    let val = next_flag_value(raw_args, &mut i, other)?;
                    flags.push((other.to_string(), Some(val)));
                }
            }
            _ => positional.push(arg.to_string()),
        }
        i += 1;
    }

    if positional.len() < 2 {
        return Err(CliError::usage(
            "expected subcommand: delegate start | thread read | thread send | thread status | thread cancel | thread watch | thread watches | schedule trigger | schedule list | schedule status | schedule sync",
        ));
    }

    let group = positional[0].as_str();
    let verb = positional[1].as_str();
    let mut args_map = Map::new();
    let mut top_request_id: Option<String> = None;

    match (group, verb) {
        ("delegate", "start") => {
            let mut saw_deprecated_watch_timeout = false;
            for (k, v) in flags {
                let val = v.unwrap_or_default();
                match k.as_str() {
                    "--prompt" => {
                        args_map.insert("prompt".into(), Value::String(val));
                    }
                    "--request-id" => {
                        top_request_id = Some(val.clone());
                        args_map.insert("request_id".into(), Value::String(val));
                    }
                    "--harness" => {
                        args_map.insert("harness".into(), Value::String(val));
                    }
                    "--model" | "--model-id" => {
                        let trimmed = val.trim();
                        if trimmed.is_empty() {
                            return Err(CliError::usage(format!(
                                "flag '{k}' requires a non-empty model ID"
                            )));
                        }
                        args_map.insert("model_id".into(), Value::String(trimmed.to_string()));
                    }
                    "--thinking" | "--thinking-level" => {
                        let normalized = normalize_thinking_level_flag(&val, &k)?;
                        args_map.insert(
                            "thinking_level".into(),
                            Value::String(normalized.to_string()),
                        );
                    }
                    "--workspace-id" | "--workspace" | "--shared-workspace-id" => {
                        args_map.insert("workspace_id".into(), Value::String(val));
                    }
                    "--target-host-id" | "--host" | "--host-id" => {
                        args_map.insert("target_host_id".into(), Value::String(val));
                    }
                    "--watch" => {
                        let flag = parse_bool_flag(&val, "--watch")?;
                        args_map.insert("watch".into(), Value::Bool(flag));
                    }
                    "--watch-timeout-ms" | "--ttl-ms" => {
                        let _ = val.trim().parse::<i64>().map_err(|err| {
                            CliError::usage(format!("invalid {k} '{val}': {err}"))
                        })?;
                        saw_deprecated_watch_timeout = true;
                    }
                    "--worktree" | "--worktree-branch" => {
                        let valid = validate_cli_git_ref_flag(&val, &k)?;
                        args_map.insert("worktree".into(), Value::String(valid));
                    }
                    "--base" | "--base-ref" | "--worktree-base" | "--worktree-base-ref" => {
                        let valid = validate_cli_git_ref_flag(&val, &k)?;
                        args_map.insert("worktree_base_ref".into(), Value::String(valid));
                    }
                    other => {
                        return Err(CliError::usage(format!(
                            "unknown flag '{other}' for 'delegate start'"
                        )));
                    }
                }
            }
            if saw_deprecated_watch_timeout {
                warnings.push(WATCH_TIMEOUT_DEPRECATION_WARNING);
                // Legacy compat: passing only --watch-timeout-ms implicitly enables a
                // lifecycle-bound watch, while an explicit `--watch false` takes precedence.
                args_map
                    .entry("watch".to_string())
                    .or_insert(Value::Bool(true));
            }
            if args_map.contains_key("worktree_base_ref") && !args_map.contains_key("worktree") {
                return Err(CliError::usage(
                    "'--base' / '--base-ref' requires '--worktree <branch>'",
                ));
            }
            if !args_map.contains_key("prompt") {
                return Err(CliError::usage(
                    "'delegate start' requires --prompt <text>",
                ));
            }
            if !args_map.contains_key("request_id") {
                let generated = generate_default_request_id();
                top_request_id = Some(generated.clone());
                args_map.insert("request_id".into(), Value::String(generated));
            }
            Ok(ParsedInvocation {
                pipe,
                token,
                format,
                watch_parent_pid,
                timeout_ms,
                warnings,
                action: CliAction::Command {
                    command_name: "delegate_start",
                    request_id: top_request_id,
                    args: args_map,
                },
            })
        }
        ("thread", "read") => {
            for (k, v) in flags {
                let val = v.unwrap_or_default();
                match k.as_str() {
                    "--thread-id" | "--uri" => {
                        args_map.insert("thread_id".into(), Value::String(val));
                    }
                    "--host" | "--host-id" | "--target-host-id" => {
                        args_map.insert("host_id".into(), Value::String(val));
                    }
                    "--workspace" | "--workspace-id" | "--shared-workspace-id" => {
                        args_map.insert("shared_workspace_id".into(), Value::String(val));
                    }
                    "--view" => {
                        args_map.insert("view".into(), Value::String(val));
                    }
                    "--at-seq" | "--cursor-seq" => {
                        let n = val.trim().parse::<i64>().map_err(|err| {
                            CliError::usage(format!("invalid {k} '{val}': {err}"))
                        })?;
                        if let Some(existing) = args_map.get("at_seq").and_then(Value::as_i64)
                            && existing != n
                        {
                            return Err(CliError::usage(format!(
                                "conflicting --at-seq ({existing}) and --cursor-seq ({n})"
                            )));
                        }
                        args_map.insert("at_seq".into(), Value::Number(n.into()));
                    }
                    "--expected-sha256" => {
                        let trimmed = val.trim();
                        if trimmed.is_empty() {
                            return Err(CliError::usage(
                                "flag '--expected-sha256' requires a non-empty SHA-256 hex digest",
                            ));
                        }
                        args_map.insert(
                            "expected_sha256".into(),
                            Value::String(trimmed.to_string()),
                        );
                    }
                    "--before-seq" => {
                        let n = val.trim().parse::<i64>().map_err(|err| {
                            CliError::usage(format!("invalid --before-seq '{val}': {err}"))
                        })?;
                        args_map.insert("before_seq".into(), Value::Number(n.into()));
                    }
                    "--after-seq" => {
                        let n = val.trim().parse::<i64>().map_err(|err| {
                            CliError::usage(format!("invalid --after-seq '{val}': {err}"))
                        })?;
                        args_map.insert("after_seq".into(), Value::Number(n.into()));
                    }
                    "--limit" => {
                        let n = val.trim().parse::<u64>().map_err(|err| {
                            CliError::usage(format!("invalid --limit '{val}': {err}"))
                        })?;
                        args_map.insert("limit".into(), Value::Number(n.into()));
                    }
                    "--max-bytes" => {
                        let n = val.trim().parse::<u64>().map_err(|err| {
                            CliError::usage(format!("invalid --max-bytes '{val}': {err}"))
                        })?;
                        args_map.insert("max_bytes".into(), Value::Number(n.into()));
                    }
                    other => {
                        return Err(CliError::usage(format!(
                            "unknown flag '{other}' for 'thread read'"
                        )));
                    }
                }
            }
            if !args_map.contains_key("thread_id") {
                return Err(CliError::usage(
                    "'thread read' requires --thread-id <id|thread://uri>",
                ));
            }
            Ok(ParsedInvocation {
                pipe,
                token,
                format,
                watch_parent_pid,
                timeout_ms,
                warnings,
                action: CliAction::Command {
                    command_name: "thread_read",
                    request_id: None,
                    args: args_map,
                },
            })
        }
        ("thread", "send") => {
            for (k, v) in flags {
                let val = v.unwrap_or_default();
                match k.as_str() {
                    "--thread-id" | "--uri" => {
                        args_map.insert("thread_id".into(), Value::String(val));
                    }
                    "--host" | "--host-id" | "--target-host-id" => {
                        args_map.insert("host_id".into(), Value::String(val));
                    }
                    "--workspace" | "--workspace-id" | "--shared-workspace-id" => {
                        args_map.insert("shared_workspace_id".into(), Value::String(val));
                    }
                    "--message" | "--prompt" => {
                        args_map.insert("message".into(), Value::String(val));
                    }
                    other => {
                        return Err(CliError::usage(format!(
                            "unknown flag '{other}' for 'thread send'"
                        )));
                    }
                }
            }
            if !args_map.contains_key("thread_id") || !args_map.contains_key("message") {
                return Err(CliError::usage(
                    "'thread send' requires --thread-id <id> and --message <text>",
                ));
            }
            Ok(ParsedInvocation {
                pipe,
                token,
                format,
                watch_parent_pid,
                timeout_ms,
                warnings,
                action: CliAction::Command {
                    command_name: "thread_send",
                    request_id: None,
                    args: args_map,
                },
            })
        }
        ("thread", "status") => {
            for (k, v) in flags {
                let val = v.unwrap_or_default();
                match k.as_str() {
                    "--delegation-id" => {
                        args_map.insert("delegation_id".into(), Value::String(val));
                    }
                    "--request-id" => {
                        top_request_id = Some(val.clone());
                        args_map.insert("request_id".into(), Value::String(val));
                    }
                    "--thread-id" => {
                        args_map.insert("thread_id".into(), Value::String(val));
                    }
                    "--limit" => {
                        let n = val.trim().parse::<u64>().map_err(|err| {
                            CliError::usage(format!("invalid --limit '{val}': {err}"))
                        })?;
                        args_map.insert("limit".into(), Value::Number(n.into()));
                    }
                    other => {
                        return Err(CliError::usage(format!(
                            "unknown flag '{other}' for 'thread status'"
                        )));
                    }
                }
            }
            Ok(ParsedInvocation {
                pipe,
                token,
                format,
                watch_parent_pid,
                timeout_ms,
                warnings,
                action: CliAction::Command {
                    command_name: "thread_status",
                    request_id: top_request_id,
                    args: args_map,
                },
            })
        }
        ("thread", "cancel") => {
            for (k, v) in flags {
                let val = v.unwrap_or_default();
                match k.as_str() {
                    "--delegation-id" => {
                        args_map.insert("delegation_id".into(), Value::String(val));
                    }
                    "--request-id" => {
                        top_request_id = Some(val.clone());
                        args_map.insert("request_id".into(), Value::String(val));
                    }
                    "--thread-id" | "--uri" => {
                        args_map.insert("thread_id".into(), Value::String(val));
                    }
                    "--host" | "--host-id" | "--target-host-id" => {
                        args_map.insert("host_id".into(), Value::String(val));
                    }
                    "--workspace" | "--workspace-id" | "--shared-workspace-id" => {
                        args_map.insert("shared_workspace_id".into(), Value::String(val));
                    }
                    "--reason" => {
                        args_map.insert("reason".into(), Value::String(val));
                    }
                    other => {
                        return Err(CliError::usage(format!(
                            "unknown flag '{other}' for 'thread cancel'"
                        )));
                    }
                }
            }
            if !args_map.contains_key("delegation_id")
                && !args_map.contains_key("request_id")
                && !args_map.contains_key("thread_id")
            {
                return Err(CliError::usage(
                    "'thread cancel' requires --delegation-id <id>, --request-id <id>, or --thread-id <id>",
                ));
            }
            Ok(ParsedInvocation {
                pipe,
                token,
                format,
                watch_parent_pid,
                timeout_ms,
                warnings,
                action: CliAction::Command {
                    command_name: "thread_cancel",
                    request_id: top_request_id,
                    args: args_map,
                },
            })
        }
        ("thread", "watch") => {
            let mut saw_deprecated_watch_timeout = false;
            for (k, v) in flags {
                let val = v.unwrap_or_default();
                match k.as_str() {
                    "--thread-id" | "--target-thread-id" | "--uri" => {
                        args_map.insert("target_thread_id".into(), Value::String(val));
                    }
                    "--host" | "--host-id" | "--target-host-id" => {
                        args_map.insert("host_id".into(), Value::String(val));
                    }
                    "--workspace" | "--workspace-id" | "--shared-workspace-id" => {
                        args_map.insert("shared_workspace_id".into(), Value::String(val));
                    }
                    "--notify-thread-id" | "--notify" => {
                        args_map.insert("notify_thread_id".into(), Value::String(val));
                    }
                    "--watch-timeout-ms" | "--ttl-ms" => {
                        let _ = val.trim().parse::<i64>().map_err(|err| {
                            CliError::usage(format!("invalid {k} '{val}': {err}"))
                        })?;
                        saw_deprecated_watch_timeout = true;
                    }
                    "--delegation-id" | "--delegation-request-id" => {
                        args_map.insert("delegation_request_id".into(), Value::String(val));
                    }
                    other => {
                        return Err(CliError::usage(format!(
                            "unknown flag '{other}' for 'thread watch'"
                        )));
                    }
                }
            }
            if saw_deprecated_watch_timeout {
                warnings.push(WATCH_TIMEOUT_DEPRECATION_WARNING);
            }
            if !args_map.contains_key("target_thread_id") {
                return Err(CliError::usage(
                    "'thread watch' requires --thread-id <id|thread://uri>",
                ));
            }
            Ok(ParsedInvocation {
                pipe,
                token,
                format,
                watch_parent_pid,
                timeout_ms,
                warnings,
                action: CliAction::Command {
                    command_name: "thread_watch",
                    request_id: None,
                    args: args_map,
                },
            })
        }
        ("thread", "watches") => {
            for (k, v) in flags {
                let val = v.unwrap_or_default();
                match k.as_str() {
                    "--thread-id" | "--target-thread-id" => {
                        args_map.insert("target_thread_id".into(), Value::String(val));
                    }
                    "--notify-thread-id" | "--notify" => {
                        args_map.insert("notify_thread_id".into(), Value::String(val));
                    }
                    "--state" => {
                        args_map.insert("state".into(), Value::String(val));
                    }
                    "--include-terminal" => {
                        let flag = parse_bool_flag(&val, "--include-terminal")?;
                        args_map.insert("include_terminal".into(), Value::Bool(flag));
                    }
                    "--limit" => {
                        let n = val.trim().parse::<u64>().map_err(|err| {
                            CliError::usage(format!("invalid --limit '{val}': {err}"))
                        })?;
                        args_map.insert("limit".into(), Value::Number(n.into()));
                    }
                    other => {
                        return Err(CliError::usage(format!(
                            "unknown flag '{other}' for 'thread watches'"
                        )));
                    }
                }
            }
            Ok(ParsedInvocation {
                pipe,
                token,
                format,
                watch_parent_pid,
                timeout_ms,
                warnings,
                action: CliAction::Command {
                    command_name: "thread_watches",
                    request_id: None,
                    args: args_map,
                },
            })
        }
        ("schedule", "trigger") => {
            let mut task_id: Option<String> = None;
            let mut db_path: Option<PathBuf> = None;
            let mut run_id: Option<String> = None;
            let mut force = false;
            let mut headless_only = false;
            let mut wait_timeout_secs: u64 = 1_800;
            for (k, v) in flags {
                let val = v.unwrap_or_default();
                match k.as_str() {
                    "--task-id" | "--id" => {
                        let trimmed = val.trim();
                        if trimmed.is_empty() {
                            return Err(CliError::usage("flag '--task-id' requires a non-empty value"));
                        }
                        task_id = Some(trimmed.to_string());
                    }
                    "--db-path" => {
                        let trimmed = val.trim();
                        if trimmed.is_empty() {
                            return Err(CliError::usage("flag '--db-path' requires a non-empty path"));
                        }
                        db_path = Some(PathBuf::from(trimmed));
                    }
                    "--run-id" => {
                        let trimmed = val.trim();
                        if !trimmed.is_empty() {
                            run_id = Some(trimmed.to_string());
                        }
                    }
                    "--force" => {
                        force = parse_bool_flag(&val, "--force")?;
                    }
                    "--headless-only" => {
                        headless_only = parse_bool_flag(&val, "--headless-only")?;
                    }
                    "--wait-timeout-secs" => {
                        wait_timeout_secs = val.trim().parse::<u64>().map_err(|err| {
                            CliError::usage(format!("invalid --wait-timeout-secs '{val}': {err}"))
                        })?;
                    }
                    other => {
                        return Err(CliError::usage(format!(
                            "unknown flag '{other}' for 'schedule trigger'"
                        )));
                    }
                }
            }
            let task_id = task_id.ok_or_else(|| {
                CliError::usage("'schedule trigger' requires --task-id <id>")
            })?;
            Ok(ParsedInvocation {
                pipe,
                token,
                format,
                watch_parent_pid,
                timeout_ms,
                warnings,
                action: CliAction::Schedule(ScheduleCliAction::Trigger {
                    task_id,
                    db_path,
                    run_id,
                    force,
                    headless_only,
                    wait_timeout_secs,
                }),
            })
        }
        ("schedule", "list") => {
            let mut db_path: Option<PathBuf> = None;
            for (k, v) in flags {
                let val = v.unwrap_or_default();
                match k.as_str() {
                    "--db-path" => {
                        let trimmed = val.trim();
                        if trimmed.is_empty() {
                            return Err(CliError::usage("flag '--db-path' requires a non-empty path"));
                        }
                        db_path = Some(PathBuf::from(trimmed));
                    }
                    other => {
                        return Err(CliError::usage(format!(
                            "unknown flag '{other}' for 'schedule list'"
                        )));
                    }
                }
            }
            Ok(ParsedInvocation {
                pipe,
                token,
                format,
                watch_parent_pid,
                timeout_ms,
                warnings,
                action: CliAction::Schedule(ScheduleCliAction::List { db_path }),
            })
        }
        ("schedule", "status") => {
            let mut task_id: Option<String> = None;
            let mut db_path: Option<PathBuf> = None;
            for (k, v) in flags {
                let val = v.unwrap_or_default();
                match k.as_str() {
                    "--task-id" | "--id" => {
                        let trimmed = val.trim();
                        if trimmed.is_empty() {
                            return Err(CliError::usage("flag '--task-id' requires a non-empty value"));
                        }
                        task_id = Some(trimmed.to_string());
                    }
                    "--db-path" => {
                        let trimmed = val.trim();
                        if trimmed.is_empty() {
                            return Err(CliError::usage("flag '--db-path' requires a non-empty path"));
                        }
                        db_path = Some(PathBuf::from(trimmed));
                    }
                    other => {
                        return Err(CliError::usage(format!(
                            "unknown flag '{other}' for 'schedule status'"
                        )));
                    }
                }
            }
            let task_id = task_id.ok_or_else(|| {
                CliError::usage("'schedule status' requires --task-id <id>")
            })?;
            Ok(ParsedInvocation {
                pipe,
                token,
                format,
                watch_parent_pid,
                timeout_ms,
                warnings,
                action: CliAction::Schedule(ScheduleCliAction::Status { task_id, db_path }),
            })
        }
        ("schedule", "sync") => {
            let mut db_path: Option<PathBuf> = None;
            let mut dry_run = false;
            for (k, v) in flags {
                let val = v.unwrap_or_default();
                match k.as_str() {
                    "--db-path" => {
                        let trimmed = val.trim();
                        if trimmed.is_empty() {
                            return Err(CliError::usage("flag '--db-path' requires a non-empty path"));
                        }
                        db_path = Some(PathBuf::from(trimmed));
                    }
                    "--dry-run" => {
                        dry_run = parse_bool_flag(&val, "--dry-run")?;
                    }
                    other => {
                        return Err(CliError::usage(format!(
                            "unknown flag '{other}' for 'schedule sync'"
                        )));
                    }
                }
            }
            Ok(ParsedInvocation {
                pipe,
                token,
                format,
                watch_parent_pid,
                timeout_ms,
                warnings,
                action: CliAction::Schedule(ScheduleCliAction::Sync { db_path, dry_run }),
            })
        }
        (g, v) => Err(CliError::usage(format!(
            "unknown subcommand '{g} {v}' (expected delegate start | thread read | thread send | thread status | thread cancel | thread watch | thread watches | schedule trigger | schedule list | schedule status | schedule sync)"
        ))),
    }
}

fn parse_bool_flag(raw: &str, flag: &str) -> Result<bool, CliError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        other => Err(CliError::usage(format!(
            "invalid boolean value '{other}' for '{flag}' (expected true or false)"
        ))),
    }
}

fn normalize_thinking_level_flag(raw: &str, flag: &str) -> Result<&'static str, CliError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "off" => Ok("off"),
        "low" => Ok("low"),
        "medium" => Ok("medium"),
        "high" => Ok("high"),
        "xhigh" | "extra_high" | "extra-high" => Ok("xhigh"),
        "max" => Ok("max"),
        "ultra" => Ok("ultra"),
        other => Err(CliError::usage(format!(
            "invalid thinking level '{other}' for '{flag}' (expected off, low, medium, high, xhigh, max, or ultra)"
        ))),
    }
}

fn validate_cli_git_ref_flag(raw: &str, flag: &str) -> Result<String, CliError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err(CliError::usage(format!(
            "invalid value for '{flag}': must be between 1 and 128 characters"
        )));
    }
    if trimmed.starts_with('-')
        || trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || trimmed.starts_with('.')
        || trimmed.starts_with('~')
        || trimmed.ends_with('/')
        || trimmed.ends_with('.')
        || trimmed.ends_with(".lock")
        || trimmed == "@"
        || trimmed.contains("..")
        || trimmed.contains('\\')
        || trimmed.contains(':')
        || trimmed.contains("//")
        || trimmed.contains("/.")
        || trimmed.contains("@{")
        || trimmed.contains('\0')
        || trimmed.bytes().any(|b| {
            b.is_ascii_control()
                || b.is_ascii_whitespace()
                || matches!(b, b'~' | b'^' | b'?' | b'*' | b'[' | b']')
        })
        || trimmed.split('/').any(|seg| {
            seg.is_empty()
                || seg == "."
                || seg == ".."
                || seg.starts_with('.')
                || seg.starts_with('-')
                || seg.ends_with(".lock")
        })
    {
        return Err(CliError::usage(format!(
            "unsafe or invalid git ref '{trimmed}' for '{flag}'"
        )));
    }
    Ok(trimmed.to_string())
}

fn next_flag_value(raw_args: &[String], idx: &mut usize, flag: &str) -> Result<String, CliError> {
    let Some(val) = raw_args.get(*idx + 1) else {
        return Err(CliError::usage(format!("flag '{flag}' requires a value")));
    };
    *idx += 1;
    Ok(val.clone())
}

fn usage_text() -> &'static str {
    concat!(
        "p4d-cli — local control CLI for 哆啦A梦的四次元口袋 (Pocket4D / p4d)\n\n",
        "USAGE:\n",
        "  p4d-cli [GLOBAL OPTIONS] <SUBCOMMAND> [OPTIONS]\n\n",
        "GLOBAL OPTIONS:\n",
        "  --pipe <name>            Named Pipe or Unix socket path (default: $P4D_CONTROL_PIPE)\n",
        "  --token <hex>            Session bearer token (default: $P4D_SESSION_TOKEN)\n",
        "  --format <json|compact>  Output format (default: json)\n",
        "  --watch-parent-pid <pid> Exit immediately if parent PID terminates (default: $P4D_PARENT_PID)\n",
        "  --timeout-ms <ms>        Pipe connect timeout in ms (default: 5000)\n",
        "  -h, --help               Show this help\n",
        "  -V, --version            Show version\n\n",
        "SUBCOMMANDS:\n",
        "  delegate start --prompt <text> [--request-id <id>] [--harness codex|pi|agy] [--model <id>] [--thinking off|low|medium|high|xhigh|max|ultra] [--workspace <id>] [--host <id>] [--worktree <branch> [--base <ref>]] [--watch [true|false]]\n",
        "  thread read    --thread-id <id|uri> [--host <id>] [--workspace <id>] [--view result|messages] [--at-seq <seq>|--cursor-seq <seq>] [--expected-sha256 <hex>] [--before-seq <seq>] [--after-seq <seq>] [--limit <n>] [--max-bytes <n>]\n",
        "  thread send    --thread-id <id|uri> [--host <id>] [--workspace <id>] --message <text>\n",
        "  thread status  [--delegation-id <id>] [--request-id <id>] [--thread-id <id>] [--limit <n>]\n",
        "  thread cancel  [--delegation-id <id>] [--request-id <id>] [--thread-id <id|uri>] [--host <id>] [--reason <text>]\n",
        "  thread watch   --thread-id <id|uri> [--host <id>] [--notify-thread-id <id>] [--delegation-id <id>]\n",
        "  thread watches [--thread-id <id>] [--notify-thread-id <id>] [--state <state>] [--include-terminal] [--limit <n>]\n",
        "  schedule trigger --task-id <id> [--db-path <path>] [--run-id <id>] [--force] [--headless-only] [--wait-timeout-secs <n>]\n",
        "  schedule list    [--db-path <path>]\n",
        "  schedule status  --task-id <id> [--db-path <path>]\n",
        "  schedule sync    [--db-path <path>] [--dry-run]\n\n",
        "NOTES:\n",
        "  Watch is asynchronous, durable, and lifecycle-bound (stays armed until the target reaches a terminal state\n",
        "  or is explicitly cancelled). Registration returns immediately; no timeout or periodic re-registration is required.\n"
    )
}

fn print_usage() {
    println!("{}", usage_text());
}

fn arm_parent_exit_watchdog(parent_pid: u32) -> Result<(), CliError> {
    #[cfg(windows)]
    {
        windows_native::spawn_parent_exit_watchdog(parent_pid)
    }
    #[cfg(unix)]
    {
        let pid =
            libc::pid_t::try_from(parent_pid).map_err(|_| CliError::usage("invalid parent PID"))?;
        let alive = move || {
            // SAFETY: a positive PID and signal zero only probe process existence.
            (unsafe { libc::kill(pid, 0) == 0 })
                || std::io::Error::last_os_error().kind() == std::io::ErrorKind::PermissionDenied
        };
        if !alive() {
            std::process::exit(1);
        }
        std::thread::Builder::new()
            .name("cli-parent-watchdog".into())
            .spawn(move || {
                while alive() {
                    std::thread::sleep(Duration::from_millis(250));
                }
                std::process::exit(1);
            })
            .map_err(|err| {
                CliError::runtime(EXIT_ERROR, format!("spawn parent watchdog: {err}"))
            })?;
        Ok(())
    }
}

fn send_pipe_line(pipe_name: &str, line: &str, timeout: Duration) -> Result<String, CliError> {
    #[cfg(windows)]
    {
        windows_native::roundtrip_pipe_line(pipe_name, line, timeout)
    }
    #[cfg(unix)]
    {
        use std::io::{BufRead, BufReader, Write};
        let roundtrip = || -> std::io::Result<String> {
            let mut stream = std::os::unix::net::UnixStream::connect(pipe_name)?;
            stream.set_write_timeout(Some(timeout))?;
            // Leave room for the server's 10-second control call.
            stream.set_read_timeout(Some(timeout + Duration::from_secs(10)))?;
            writeln!(stream, "{line}")?;
            let mut reply = String::new();
            BufReader::new(stream).read_line(&mut reply)?;
            Ok(reply)
        };
        roundtrip().map_err(|err| {
            CliError::runtime(EXIT_ERROR, format!("control socket '{pipe_name}': {err}"))
        })
    }
}

#[cfg(windows)]
mod windows_native {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use std::time::{Duration, Instant};

    use super::{CliError, EXIT_ERROR};

    const SYNCHRONIZE: u32 = 0x0010_0000;
    const INFINITE: u32 = 0xFFFF_FFFF;
    const WAIT_OBJECT_0: u32 = 0x0000_0000;

    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const OPEN_EXISTING: u32 = 3;
    const SECURITY_SQOS_PRESENT: u32 = 0x0010_0000;
    const SECURITY_ANONYMOUS: u32 = 0;

    const ERROR_PIPE_BUSY: u32 = 231;
    const ERROR_BROKEN_PIPE: u32 = 109;
    const ERROR_FILE_NOT_FOUND: u32 = 2;

    const INVALID_HANDLE_VALUE: *mut c_void = (-1isize) as *mut c_void;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(
            dw_desired_access: u32,
            b_inherit_handle: i32,
            dw_process_id: u32,
        ) -> *mut c_void;
        fn WaitForSingleObject(h_handle: *mut c_void, dw_milliseconds: u32) -> u32;
        fn CreateFileW(
            lp_file_name: *const u16,
            dw_desired_access: u32,
            dw_share_mode: u32,
            lp_security_attributes: *const c_void,
            dw_creation_disposition: u32,
            dw_flags_and_attributes: u32,
            h_template_file: *mut c_void,
        ) -> *mut c_void;
        fn WaitNamedPipeW(lp_named_pipe_name: *const u16, n_time_out: u32) -> i32;
        fn ReadFile(
            h_file: *mut c_void,
            lp_buffer: *mut c_void,
            n_number_of_bytes_to_read: u32,
            lp_number_of_bytes_read: *mut u32,
            lp_overlapped: *mut c_void,
        ) -> i32;
        fn WriteFile(
            h_file: *mut c_void,
            lp_buffer: *const c_void,
            n_number_of_bytes_to_write: u32,
            lp_number_of_bytes_written: *mut u32,
            lp_overlapped: *mut c_void,
        ) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
        fn GetLastError() -> u32;
    }

    struct OwnedHandle(*mut c_void);
    unsafe impl Send for OwnedHandle {}

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
                self.0 = null_mut();
            }
        }
    }

    pub(super) fn spawn_parent_exit_watchdog(parent_pid: u32) -> Result<(), CliError> {
        let raw = unsafe { OpenProcess(SYNCHRONIZE, 0, parent_pid) };
        if raw.is_null() {
            // Parent already exited before CLI started — exit immediately with zero orphan residue.
            std::process::exit(1);
        }
        let handle = OwnedHandle(raw);
        let initial = unsafe { WaitForSingleObject(handle.0, 0) };
        if initial == WAIT_OBJECT_0 {
            std::process::exit(1);
        }
        std::thread::Builder::new()
            .name("cli-parent-watchdog".to_string())
            .spawn(move || {
                let _keep = handle;
                let _ = unsafe { WaitForSingleObject(_keep.0, INFINITE) };
                std::process::exit(1);
            })
            .map_err(|err| {
                CliError::runtime(EXIT_ERROR, format!("spawn parent exit watchdog: {err}"))
            })?;
        Ok(())
    }

    pub(super) fn roundtrip_pipe_line(
        pipe_name: &str,
        line: &str,
        connect_timeout: Duration,
    ) -> Result<String, CliError> {
        let wide: Vec<u16> = pipe_name.encode_utf16().chain(std::iter::once(0)).collect();
        let deadline = Instant::now() + connect_timeout;

        let handle = loop {
            let raw = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    null(),
                    OPEN_EXISTING,
                    SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS,
                    null_mut(),
                )
            };
            if !raw.is_null() && raw != INVALID_HANDLE_VALUE {
                break OwnedHandle(raw);
            }
            let err = unsafe { GetLastError() };
            let now = Instant::now();
            if now >= deadline {
                return Err(CliError::runtime(
                    EXIT_ERROR,
                    format!("failed to connect to control pipe '{pipe_name}' (Win32 error {err})"),
                ));
            }
            if err == ERROR_PIPE_BUSY {
                let wait_ms =
                    u32::try_from((deadline - now).as_millis()).unwrap_or(1000).clamp(1, 500);
                unsafe {
                    let _ = WaitNamedPipeW(wide.as_ptr(), wait_ms);
                }
            } else if err == ERROR_FILE_NOT_FOUND {
                std::thread::sleep(Duration::from_millis(15));
            } else {
                return Err(CliError::runtime(
                    EXIT_ERROR,
                    format!("CreateFileW('{pipe_name}') failed with Win32 error {err}"),
                ));
            }
        };

        let mut payload = line.as_bytes().to_vec();
        if !payload.ends_with(b"\n") {
            payload.push(b'\n');
        }
        let mut remaining: &[u8] = &payload;
        while !remaining.is_empty() {
            let mut written: u32 = 0;
            let len = u32::try_from(remaining.len()).unwrap_or(u32::MAX);
            let ok = unsafe {
                WriteFile(
                    handle.0,
                    remaining.as_ptr().cast(),
                    len,
                    &mut written,
                    null_mut(),
                )
            };
            if ok == 0 || written == 0 {
                let err = unsafe { GetLastError() };
                return Err(CliError::runtime(
                    EXIT_ERROR,
                    format!("WriteFile(control pipe) failed with Win32 error {err}"),
                ));
            }
            remaining = &remaining[written as usize..];
        }

        let mut response = Vec::with_capacity(512);
        let mut buf = [0u8; 4096];
        loop {
            let mut read_n: u32 = 0;
            let ok = unsafe {
                ReadFile(
                    handle.0,
                    buf.as_mut_ptr().cast(),
                    buf.len() as u32,
                    &mut read_n,
                    null_mut(),
                )
            };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                if err == ERROR_BROKEN_PIPE {
                    break;
                }
                return Err(CliError::runtime(
                    EXIT_ERROR,
                    format!("ReadFile(control pipe) failed with Win32 error {err}"),
                ));
            }
            if read_n == 0 {
                break;
            }
            let slice = &buf[..read_n as usize];
            if let Some(pos) = slice.iter().position(|&b| b == b'\n') {
                response.extend_from_slice(&slice[..pos]);
                break;
            }
            response.extend_from_slice(slice);
        }

        String::from_utf8(response)
            .map_err(|err| CliError::runtime(EXIT_ERROR, format!("invalid UTF-8 reply: {err}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_args(slice: &[&str]) -> Vec<String> {
        slice.iter().map(|s| (*s).to_string()).collect()
    }

    #[cfg(unix)]
    #[test]
    fn unix_cli_roundtrip_rejects_invalid_bearer() {
        use workbench_core::command::{CoreRuntime, CoreRuntimeConfig};

        let runtime = CoreRuntime::spawn_in_memory(CoreRuntimeConfig::default());
        let path = runtime.control_pipe_name().unwrap();
        let line = r#"{"command":"thread_status","args":{},"token":"invalid"}"#;
        let reply = send_pipe_line(path, line, Duration::from_secs(3)).unwrap();
        let frame: PipeResponseFrame = serde_json::from_str(&reply).unwrap();
        assert_eq!(exit_code_for_status(frame.status_code), EXIT_AUTH);
        assert_eq!(frame.error.as_deref(), Some("invalid_token"));
        runtime.shutdown_sync();
    }

    #[test]
    fn cli_parses_all_five_subcommands_and_global_flags() {
        let parsed = parse_args(&to_args(&[
            "--format",
            "compact",
            "--watch-parent-pid",
            "1234",
            "delegate",
            "start",
            "--request-id",
            "req-1",
            "--prompt",
            "run tests",
            "--harness",
            "pi",
        ]))
        .expect("parse delegate start");
        assert_eq!(parsed.format, OutputFormat::Compact);
        assert_eq!(parsed.watch_parent_pid, Some(1234));
        match parsed.action {
            CliAction::Command {
                command_name,
                request_id,
                args,
            } => {
                assert_eq!(command_name, "delegate_start");
                assert_eq!(request_id.as_deref(), Some("req-1"));
                assert_eq!(args["prompt"], json!("run tests"));
                assert_eq!(args["harness"], json!("pi"));
            }
            other => panic!("unexpected action: {other:?}"),
        }

        let read = parse_args(&to_args(&[
            "thread",
            "read",
            "--thread-id",
            "thread://thr-1",
            "--view",
            "messages",
            "--before-seq",
            "42",
            "--limit",
            "15",
            "--max-bytes",
            "8192",
        ]))
        .expect("parse thread read");
        match read.action {
            CliAction::Command {
                command_name, args, ..
            } => {
                assert_eq!(command_name, "thread_read");
                assert_eq!(args["thread_id"], json!("thread://thr-1"));
                assert_eq!(args["view"], json!("messages"));
                assert_eq!(args["before_seq"], json!(42));
                assert_eq!(args["limit"], json!(15));
                assert_eq!(args["max_bytes"], json!(8192));
            }
            other => panic!("unexpected thread read action: {other:?}"),
        }

        let read_after = parse_args(&to_args(&[
            "thread",
            "read",
            "--uri",
            "thread://thr-1",
            "--view",
            "messages",
            "--after-seq",
            "10",
        ]))
        .expect("parse thread read with --uri and --after-seq");
        match read_after.action {
            CliAction::Command { args, .. } => {
                assert_eq!(args["thread_id"], json!("thread://thr-1"));
                assert_eq!(args["after_seq"], json!(10));
            }
            other => panic!("unexpected thread read after action: {other:?}"),
        }

        let send = parse_args(&to_args(&[
            "thread",
            "send",
            "--thread-id",
            "thr-2",
            "--message",
            "follow up",
        ]))
        .expect("parse thread send");
        assert!(matches!(
            send.action,
            CliAction::Command {
                command_name: "thread_send",
                ..
            }
        ));

        let status = parse_args(&to_args(&[
            "thread",
            "status",
            "--delegation-id",
            "del-1",
        ]))
        .expect("parse thread status");
        assert!(matches!(
            status.action,
            CliAction::Command {
                command_name: "thread_status",
                ..
            }
        ));

        let cancel = parse_args(&to_args(&[
            "thread",
            "cancel",
            "--delegation-id",
            "del-1",
            "--reason",
            "operator cancelled",
        ]))
        .expect("parse thread cancel");
        assert!(matches!(
            cancel.action,
            CliAction::Command {
                command_name: "thread_cancel",
                ..
            }
        ));
    }

    #[test]
    fn cli_rejects_missing_required_arguments_with_usage_exit_code() {
        let err = parse_args(&to_args(&["delegate", "start"])).unwrap_err();
        assert_eq!(err.exit_code, EXIT_USAGE);
        let err = parse_args(&to_args(&["thread", "cancel"])).unwrap_err();
        assert_eq!(err.exit_code, EXIT_USAGE);
        let err = parse_args(&to_args(&["--format", "yaml", "thread", "status"])).unwrap_err();
        assert_eq!(err.exit_code, EXIT_USAGE);
        let err = parse_args(&to_args(&["thread", "watch"])).unwrap_err();
        assert_eq!(err.exit_code, EXIT_USAGE);
    }

    #[test]
    fn cli_parses_delegate_watch_and_thread_watch_subcommands() {
        assert!(!usage_text().contains("--watch-timeout-ms"));
        assert!(!usage_text().contains("--ttl-ms"));

        let del = parse_args(&to_args(&[
            "delegate",
            "start",
            "--request-id",
            "req-w1",
            "--prompt",
            "audit",
            "--watch",
            "--watch-timeout-ms",
            "30000",
        ]))
        .expect("parse delegate start --watch with deprecated timeout");
        assert_eq!(del.warnings, vec![WATCH_TIMEOUT_DEPRECATION_WARNING]);
        match del.action {
            CliAction::Command {
                command_name, args, ..
            } => {
                assert_eq!(command_name, "delegate_start");
                assert_eq!(args["watch"], json!(true));
                assert!(args.get("watch_timeout_ms").is_none());
            }
            other => panic!("unexpected action: {other:?}"),
        }

        // Legacy caller passing only `--watch-timeout-ms` implicitly enables lifecycle-bound watch.
        let del_legacy = parse_args(&to_args(&[
            "delegate",
            "start",
            "--request-id",
            "req-w1-legacy",
            "--prompt",
            "audit",
            "--watch-timeout-ms",
            "30000",
        ]))
        .expect("parse legacy timeout-only delegate start");
        assert_eq!(del_legacy.warnings, vec![WATCH_TIMEOUT_DEPRECATION_WARNING]);
        match del_legacy.action {
            CliAction::Command { args, .. } => {
                assert_eq!(args["watch"], json!(true));
                assert!(args.get("watch_timeout_ms").is_none());
            }
            other => panic!("unexpected action: {other:?}"),
        }

        // Explicit `--watch false` wins even when legacy `--watch-timeout-ms` is also provided.
        let del_false = parse_args(&to_args(&[
            "delegate",
            "start",
            "--request-id",
            "req-w1-false",
            "--prompt",
            "audit",
            "--watch",
            "false",
            "--watch-timeout-ms",
            "30000",
        ]))
        .expect("parse --watch false with deprecated timeout");
        assert_eq!(del_false.warnings, vec![WATCH_TIMEOUT_DEPRECATION_WARNING]);
        match del_false.action {
            CliAction::Command { args, .. } => {
                assert_eq!(args["watch"], json!(false));
                assert!(args.get("watch_timeout_ms").is_none());
            }
            other => panic!("unexpected action: {other:?}"),
        }

        let watch = parse_args(&to_args(&[
            "thread",
            "watch",
            "--thread-id",
            "thread://child-1",
            "--notify-thread-id",
            "parent-1",
            "--watch-timeout-ms",
            "15000",
        ]))
        .expect("parse thread watch");
        assert_eq!(watch.warnings, vec![WATCH_TIMEOUT_DEPRECATION_WARNING]);
        match watch.action {
            CliAction::Command {
                command_name, args, ..
            } => {
                assert_eq!(command_name, "thread_watch");
                assert_eq!(args["target_thread_id"], json!("thread://child-1"));
                assert_eq!(args["notify_thread_id"], json!("parent-1"));
                assert!(args.get("timeout_ms").is_none());
            }
            other => panic!("unexpected action: {other:?}"),
        }

        let watch_clean = parse_args(&to_args(&[
            "thread",
            "watch",
            "--thread-id",
            "thread://child-1",
            "--notify-thread-id",
            "parent-1",
        ]))
        .expect("parse clean lifecycle-bound thread watch");
        assert!(watch_clean.warnings.is_empty());

        let watches = parse_args(&to_args(&[
            "thread",
            "watches",
            "--thread-id",
            "child-1",
            "--include-terminal",
            "--limit",
            "10",
        ]))
        .expect("parse thread watches");
        match watches.action {
            CliAction::Command {
                command_name, args, ..
            } => {
                assert_eq!(command_name, "thread_watches");
                assert_eq!(args["target_thread_id"], json!("child-1"));
                assert_eq!(args["include_terminal"], json!(true));
                assert_eq!(args["limit"], json!(10));
            }
            other => panic!("unexpected action: {other:?}"),
        }

        let remote_delegate = parse_args(&to_args(&[
            "delegate",
            "start",
            "--host",
            "wb-remote-b",
            "--workspace",
            "sws-b-main",
            "--prompt",
            "Run remote build",
            "--request-id",
            "req-remote-1",
            "--watch",
        ]))
        .expect("parse remote delegate start");
        match remote_delegate.action {
            CliAction::Command {
                command_name, args, ..
            } => {
                assert_eq!(command_name, "delegate_start");
                assert_eq!(args["target_host_id"], json!("wb-remote-b"));
                assert_eq!(args["workspace_id"], json!("sws-b-main"));
                assert_eq!(args["request_id"], json!("req-remote-1"));
                assert_eq!(args["watch"], json!(true));
            }
            other => panic!("unexpected action: {other:?}"),
        }

        let remote_read = parse_args(&to_args(&[
            "thread",
            "read",
            "--host",
            "wb-remote-b",
            "--workspace",
            "sws-b-main",
            "--thread-id",
            "thr-remote-9",
            "--view",
            "messages",
            "--limit",
            "5",
        ]))
        .expect("parse remote thread read");
        match remote_read.action {
            CliAction::Command {
                command_name, args, ..
            } => {
                assert_eq!(command_name, "thread_read");
                assert_eq!(args["host_id"], json!("wb-remote-b"));
                assert_eq!(args["shared_workspace_id"], json!("sws-b-main"));
                assert_eq!(args["thread_id"], json!("thr-remote-9"));
                assert_eq!(args["view"], json!("messages"));
                assert_eq!(args["limit"], json!(5));
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }

    #[test]
    fn wo_031_workbench_cli_system_instructions_match_real_cli_parser_and_exclude_codexhost() {
        let instructions = workbench_core::harness::workbench_cli_system_instructions();
        assert!(
            !instructions.to_ascii_lowercase().contains("codexhost"),
            "p4d-cli instructions must never reference CodexHost"
        );
        assert!(
            !instructions.contains("GPUI Harness Workbench"),
            "p4d-cli instructions must use Pocket4D branding"
        );
        assert!(
            !instructions.contains("SchrodingerBox"),
            "p4d-cli instructions must use Pocket4D branding"
        );
        assert!(
            !instructions.contains("workbench-cli") && !instructions.contains("sb-cli"),
            "p4d-cli instructions must reference p4d-cli rather than legacy CLI names"
        );
        assert!(instructions.contains("Pocket4D"));
        assert!(instructions.contains("$P4D_CLI_PATH"));
        assert!(instructions.contains("$env:P4D_CLI_PATH"));
        assert!(instructions.contains("p4d://local/threads/"));
        assert!(instructions.contains("Real p4d-cli subcommands:"));
        assert!(
            !instructions.contains("--watch-timeout-ms") && !instructions.contains("--ttl-ms"),
            "WO-151: p4d-cli instructions must omit deprecated watch timeout flags"
        );

        // Verify every documented subcommand and flag in the instructions parses cleanly
        // against the real `p4d-cli` parser.
        let cases: &[(&[&str], &str)] = &[
            (
                &[
                    "--format",
                    "compact",
                    "delegate",
                    "start",
                    "--prompt",
                    "Solve physics problem",
                    "--harness",
                    "pi",
                    "--request-id",
                    "req-031",
                    "--workspace",
                    "ws-1",
                    "--host",
                    "host-b",
                    "--watch",
                    "true",
                    "--watch-timeout-ms",
                    "60000",
                ],
                "delegate_start",
            ),
            (
                &[
                    "thread",
                    "status",
                    "--delegation-id",
                    "del-1",
                    "--request-id",
                    "req-031",
                    "--thread-id",
                    "thr-1",
                    "--limit",
                    "10",
                ],
                "thread_status",
            ),
            (
                &[
                    "thread",
                    "read",
                    "--thread-id",
                    "p4d://local/threads/thr-1",
                    "--view",
                    "result",
                    "--host",
                    "host-b",
                    "--workspace",
                    "ws-1",
                    "--before-seq",
                    "20",
                    "--after-seq",
                    "1",
                    "--limit",
                    "10",
                    "--max-bytes",
                    "4096",
                ],
                "thread_read",
            ),
            (
                &[
                    "thread",
                    "read",
                    "--thread-id",
                    "workbench://local/threads/thr-1",
                    "--view",
                    "result",
                ],
                "thread_read",
            ),
            (
                &[
                    "thread",
                    "send",
                    "--thread-id",
                    "thread://thr-1",
                    "--message",
                    "Continue",
                    "--host",
                    "host-b",
                    "--workspace",
                    "ws-1",
                ],
                "thread_send",
            ),
            (
                &[
                    "thread",
                    "watch",
                    "--thread-id",
                    "thread://thr-1",
                    "--notify-thread-id",
                    "parent-1",
                    "--watch-timeout-ms",
                    "30000",
                    "--delegation-id",
                    "del-1",
                ],
                "thread_watch",
            ),
            (
                &[
                    "thread",
                    "watches",
                    "--thread-id",
                    "thr-1",
                    "--notify-thread-id",
                    "parent-1",
                    "--state",
                    "armed",
                    "--include-terminal",
                    "--limit",
                    "5",
                ],
                "thread_watches",
            ),
            (
                &[
                    "thread",
                    "cancel",
                    "--delegation-id",
                    "del-1",
                    "--request-id",
                    "req-031",
                    "--thread-id",
                    "thread://thr-1",
                    "--host",
                    "host-b",
                    "--reason",
                    "done",
                ],
                "thread_cancel",
            ),
        ];

        for (argv, expected_cmd) in cases {
            let parsed = parse_args(&to_args(argv))
                .unwrap_or_else(|err| panic!("failed to parse documented CLI args {argv:?}: {err}"));
            match parsed.action {
                CliAction::Command { command_name, .. } => {
                    assert_eq!(command_name, *expected_cmd);
                }
                other => panic!("expected command '{expected_cmd}', got {other:?}"),
            }
        }

        // Also assert every subcommand phrase actually appears in the injected instructions.
        for phrase in [
            "delegate start --prompt",
            "--thinking off/low/medium/high/xhigh/max/ultra",
            "thread status",
            "thread read --thread-id",
            "thread send --thread-id",
            "thread watch --thread-id",
            "thread watches",
            "thread cancel",
            "--format compact",
            "--help",
        ] {
            assert!(
                instructions.contains(phrase),
                "instructions missing CLI phrase: {phrase}"
            );
        }
    }

    #[test]
    fn wo_058_cli_parses_xhigh_max_and_ultra_thinking_flags() {
        for (input, expected) in [
            ("xhigh", "xhigh"),
            ("XHIGH", "xhigh"),
            ("extra_high", "xhigh"),
            ("extra-high", "xhigh"),
            ("max", "max"),
            ("ultra", "ultra"),
            ("ULTRA", "ultra"),
        ] {
            let parsed = parse_args(&to_args(&[
                "delegate",
                "start",
                "--prompt",
                "deep reasoning audit",
                "--harness",
                "codex",
                "--model",
                "gpt-6.3-astra",
                "--thinking",
                input,
                "--request-id",
                "req-wo058",
            ]))
            .unwrap_or_else(|err| panic!("failed to parse --thinking {input}: {err}"));
            match parsed.action {
                CliAction::Command {
                    command_name, args, ..
                } => {
                    assert_eq!(command_name, "delegate_start");
                    assert_eq!(args["thinking_level"], expected);
                }
                other => panic!("unexpected action for --thinking {input}: {other:?}"),
            }
        }
    }

    #[test]
    fn v3_04_and_v3_05_cli_parses_model_thinking_and_pinned_thread_read_flags() {
        let del = parse_args(&to_args(&[
            "delegate",
            "start",
            "--prompt",
            "audit",
            "--harness",
            "codex",
            "--model",
            "gpt-5.3-codex",
            "--thinking",
            "MAX",
            "--request-id",
            "req-cli-m1",
        ]))
        .expect("delegate start with --model and --thinking");
        match del.action {
            CliAction::Command {
                command_name, args, ..
            } => {
                assert_eq!(command_name, "delegate_start");
                assert_eq!(args["model_id"], "gpt-5.3-codex");
                assert_eq!(args["thinking_level"], "max");
            }
            other => panic!("unexpected action: {other:?}"),
        }

        let bad_thinking = parse_args(&to_args(&[
            "delegate",
            "start",
            "--prompt",
            "audit",
            "--thinking",
            "turbo",
        ]))
        .expect_err("invalid --thinking must fail");
        assert_eq!(bad_thinking.exit_code, EXIT_USAGE);

        let empty_model = parse_args(&to_args(&[
            "delegate",
            "start",
            "--prompt",
            "audit",
            "--model",
            "   ",
        ]))
        .expect_err("empty --model must fail");
        assert_eq!(empty_model.exit_code, EXIT_USAGE);

        let digest = "a".repeat(64);
        let read_pinned = parse_args(&to_args(&[
            "thread",
            "read",
            "--thread-id",
            "thread://thr-42",
            "--cursor-seq",
            "7",
            "--expected-sha256",
            &digest,
        ]))
        .expect("thread read with --cursor-seq and --expected-sha256");
        match read_pinned.action {
            CliAction::Command {
                command_name, args, ..
            } => {
                assert_eq!(command_name, "thread_read");
                assert_eq!(args["at_seq"], 7);
                assert_eq!(args["expected_sha256"], digest);
            }
            other => panic!("unexpected action: {other:?}"),
        }

        let conflicting_seq = parse_args(&to_args(&[
            "thread",
            "read",
            "--thread-id",
            "thr-42",
            "--at-seq",
            "7",
            "--cursor-seq",
            "8",
        ]))
        .expect_err("conflicting --at-seq and --cursor-seq must fail");
        assert_eq!(conflicting_seq.exit_code, EXIT_USAGE);
    }

    #[test]
    fn v3_07_cli_parses_worktree_and_base_flags_and_rejects_unsafe_refs() {
        let ok = parse_args(&to_args(&[
            "delegate",
            "start",
            "--prompt",
            "work in isolated branch",
            "--worktree",
            "feat/branch-a",
            "--base",
            "main",
            "--request-id",
            "req-wt-cli-1",
        ]))
        .expect("delegate start with --worktree and --base");
        match ok.action {
            CliAction::Command {
                command_name, args, ..
            } => {
                assert_eq!(command_name, "delegate_start");
                assert_eq!(args["worktree"], "feat/branch-a");
                assert_eq!(args["worktree_base_ref"], "main");
            }
            other => panic!("unexpected action: {other:?}"),
        }

        // `--base` without `--worktree` must fail.
        let base_without_wt = parse_args(&to_args(&[
            "delegate",
            "start",
            "--prompt",
            "orphan base",
            "--base",
            "main",
        ]))
        .expect_err("--base without --worktree must fail");
        assert_eq!(base_without_wt.exit_code, EXIT_USAGE);

        // Git option injection (`-*`), path traversal (`..`), and absolute paths must be hard-rejected.
        for bad_ref in [
            "--upload-pack=evil",
            "-b",
            "../escape",
            r"C:\Windows\System32",
            "/etc/passwd",
            "feat/a..b",
            "feat/bad\\name",
            "branch with spaces",
            "   ",
        ] {
            let err = parse_args(&to_args(&[
                "delegate",
                "start",
                "--prompt",
                "inject",
                &format!("--worktree={bad_ref}"),
            ]))
            .expect_err(&format!("unsafe --worktree={bad_ref} must fail"));
            assert_eq!(err.exit_code, EXIT_USAGE);

            let base_err = parse_args(&to_args(&[
                "delegate",
                "start",
                "--prompt",
                "inject",
                "--worktree",
                "safe-branch",
                &format!("--base={bad_ref}"),
            ]))
            .expect_err(&format!("unsafe --base={bad_ref} must fail"));
            assert_eq!(base_err.exit_code, EXIT_USAGE);
        }
    }

    #[test]
    fn wo_155_p4d_env_primary_and_legacy_sb_workbench_fallbacks() {
        assert_eq!(
            resolve_env_value(Some("p4d-pipe"), Some("sb-pipe"), Some("legacy-pipe")).as_deref(),
            Some("p4d-pipe")
        );
        assert_eq!(
            resolve_env_value(Some("  "), Some("sb-pipe"), Some("legacy-pipe")).as_deref(),
            Some("sb-pipe")
        );
        assert_eq!(
            resolve_env_value(None, Some("  "), Some("legacy-pipe")).as_deref(),
            Some("legacy-pipe")
        );
        assert_eq!(
            resolve_env_value(None, None, Some(" legacy-tok ")).as_deref(),
            Some("legacy-tok")
        );
        assert_eq!(resolve_env_value(None, None, Some("   ")), None);
        assert_eq!(resolve_env_value(None, None, None), None);
    }

    #[test]
    fn wo_159_cli_parses_schedule_subcommands_and_flags() {
        let trig = parse_args(&to_args(&[
            "schedule",
            "trigger",
            "--task-id",
            "sched-daily-1",
            "--db-path",
            r"C:\data\workbench.db",
            "--force",
            "--headless-only",
            "--wait-timeout-secs",
            "300",
            "--format",
            "compact",
        ]))
        .expect("parse schedule trigger");
        assert_eq!(trig.format, OutputFormat::Compact);
        assert_eq!(
            trig.action,
            CliAction::Schedule(ScheduleCliAction::Trigger {
                task_id: "sched-daily-1".into(),
                db_path: Some(PathBuf::from(r"C:\data\workbench.db")),
                run_id: None,
                force: true,
                headless_only: true,
                wait_timeout_secs: 300,
            })
        );

        let missing_id = parse_args(&to_args(&["schedule", "trigger"]))
            .expect_err("schedule trigger without --task-id must fail");
        assert_eq!(missing_id.exit_code, EXIT_USAGE);

        let list = parse_args(&to_args(&["schedule", "list"])).expect("parse schedule list");
        assert_eq!(
            list.action,
            CliAction::Schedule(ScheduleCliAction::List { db_path: None })
        );

        let status = parse_args(&to_args(&[
            "schedule",
            "status",
            "--task-id",
            "sched-1",
        ]))
        .expect("parse schedule status");
        assert_eq!(
            status.action,
            CliAction::Schedule(ScheduleCliAction::Status {
                task_id: "sched-1".into(),
                db_path: None,
            })
        );

        let sync = parse_args(&to_args(&["schedule", "sync", "--dry-run"]))
            .expect("parse schedule sync");
        assert_eq!(
            sync.action,
            CliAction::Schedule(ScheduleCliAction::Sync {
                db_path: None,
                dry_run: true,
            })
        );
    }
}
