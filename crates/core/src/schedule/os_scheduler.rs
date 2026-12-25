//! Cross-platform OS native task scheduler adapters & bidirectional reconciliation (`WO-159`).
//!
//! All artifact generators (`build_windows_task_xml`, `build_macos_launchd_plist`,
//! `build_linux_systemd_service`, `build_linux_systemd_timer`, `build_linux_crontab_line`,
//! `upsert_crontab_entry`) and command-argument builders are 100% pure functions so they can
//! be thoroughly unit-tested on any OS without mutating the host machine's real task scheduler.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::store::WorkbenchDb;

use super::{
    OsSchedulerKind, OsSyncState, ParsedCron, ScheduleSpec, ScheduleWeekday, ScheduledTaskRecord,
    ScheduledTaskSyncReport, compute_next_run_at_ms, epoch_ms_to_local_parts,
    local_tz_offset_minutes_at, sanitize_schedule_task_token,
};

/// Canonical prefix tagging every OS task managed by Pocket4D.
pub const OS_SCHEDULER_MANAGED_PREFIX: &str = "p4d-schedule-";
#[allow(dead_code)]
const LEGACY_OS_SCHEDULER_MANAGED_PREFIX: &str = "sb-schedule-";
const WINDOWS_TASK_FOLDER: &str = r"\Pocket4D\";
#[allow(dead_code)]
const LEGACY_WINDOWS_TASK_FOLDER: &str = r"\SchrodingerBox\";
const MACOS_LABEL_PREFIX: &str = "com.pocket4d.schedule.";
#[allow(dead_code)]
const LEGACY_MACOS_LABEL_PREFIX: &str = "com.schrodingerbox.schedule.";
const CRONTAB_TAG_PREFIX: &str = "# p4d-schedule:";
const LEGACY_CRONTAB_TAG_PREFIX: &str = "# sb-schedule:";

/// Resolved paths and timezone context passed into an [`OsSchedulerDriver`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsSchedulerContext {
    pub cli_path: PathBuf,
    pub db_path: PathBuf,
    pub state_dir: PathBuf,
    pub home_dir: Option<PathBuf>,
    pub now_ms: i64,
    pub tz_offset_minutes: i32,
}

impl OsSchedulerContext {
    pub fn for_db(cli_path: PathBuf, db_path: PathBuf, now_ms: i64) -> Self {
        let state_dir = db_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .join("schedules");
        Self {
            cli_path,
            db_path,
            state_dir,
            home_dir: std::env::home_dir(),
            now_ms,
            tz_offset_minutes: local_tz_offset_minutes_at(now_ms),
        }
    }
}

/// Pluggable OS scheduler backend so tests use [`NoopOsSchedulerDriver`] or mock drivers without
/// ever touching the developer's live Windows Task Scheduler / launchd / systemd / crontab.
pub trait OsSchedulerDriver: Send + Sync {
    fn kind(&self) -> OsSchedulerKind;

    /// Registers or updates `task` in the native OS scheduler, returning the OS task identifier.
    fn register_or_update(
        &self,
        task: &ScheduledTaskRecord,
        ctx: &OsSchedulerContext,
    ) -> Result<String, String>;

    /// Removes `task_id` from the native OS scheduler idempotently.
    fn remove(
        &self,
        task_id: &str,
        os_task_id: Option<&str>,
        ctx: &OsSchedulerContext,
    ) -> Result<(), String>;

    /// Lists managed sanitized task tokens currently registered in the native OS scheduler.
    fn list_registered_task_tokens(
        &self,
        ctx: &OsSchedulerContext,
    ) -> Result<BTreeSet<String>, String>;
}

/// Safe no-op driver used in unit tests and in-memory runtimes.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopOsSchedulerDriver;

impl OsSchedulerDriver for NoopOsSchedulerDriver {
    fn kind(&self) -> OsSchedulerKind {
        OsSchedulerKind::None
    }

    fn register_or_update(
        &self,
        task: &ScheduledTaskRecord,
        _ctx: &OsSchedulerContext,
    ) -> Result<String, String> {
        Ok(format!(
            "noop:{OS_SCHEDULER_MANAGED_PREFIX}{}",
            sanitize_schedule_task_token(&task.id)
        ))
    }

    fn remove(
        &self,
        _task_id: &str,
        _os_task_id: Option<&str>,
        _ctx: &OsSchedulerContext,
    ) -> Result<(), String> {
        Ok(())
    }

    fn list_registered_task_tokens(
        &self,
        _ctx: &OsSchedulerContext,
    ) -> Result<BTreeSet<String>, String> {
        Ok(BTreeSet::new())
    }
}

// ============================================================================
// Pure identifier & path builders (cross-platform, zero I/O)
// ============================================================================

/// Canonical Windows Task Scheduler task name: `\Pocket4D\p4d-schedule-<token>`.
pub fn windows_task_name(task_id: &str) -> String {
    format!(
        "{WINDOWS_TASK_FOLDER}{OS_SCHEDULER_MANAGED_PREFIX}{}",
        sanitize_schedule_task_token(task_id)
    )
}

/// Companion Task Scheduler XML file path stored under `<state_dir>/win-tasks/`.
pub fn windows_task_xml_path(state_dir: &Path, task_id: &str) -> PathBuf {
    state_dir
        .join("win-tasks")
        .join(format!(
            "{OS_SCHEDULER_MANAGED_PREFIX}{}.xml",
            sanitize_schedule_task_token(task_id)
        ))
}

/// Canonical macOS launchd label: `com.pocket4d.schedule.<token>`.
pub fn macos_launchd_label(task_id: &str) -> String {
    format!(
        "{MACOS_LABEL_PREFIX}{}",
        sanitize_schedule_task_token(task_id)
    )
}

/// Canonical macOS launchd plist path: `<home>/Library/LaunchAgents/com.pocket4d.schedule.<token>.plist`.
pub fn macos_launchd_plist_path(home_dir: &Path, task_id: &str) -> PathBuf {
    home_dir
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{}.plist", macos_launchd_label(task_id)))
}

/// Canonical Linux systemd user unit base name: `p4d-schedule-<token>`.
pub fn linux_systemd_unit_base(task_id: &str) -> String {
    format!(
        "{OS_SCHEDULER_MANAGED_PREFIX}{}",
        sanitize_schedule_task_token(task_id)
    )
}

/// Canonical Linux systemd user unit directory: `<home>/.config/systemd/user`.
pub fn linux_systemd_user_dir(home_dir: &Path) -> PathBuf {
    home_dir.join(".config").join("systemd").join("user")
}

// ============================================================================
// Pure XML / Plist / Systemd / Crontab & CLI arg generators
// ============================================================================

fn escape_xml(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn format_local_iso8601_boundary(epoch_ms: i64, tz_offset_minutes: i32) -> String {
    let (y, m, d, hh, mm, ss, _) = epoch_ms_to_local_parts(epoch_ms, tz_offset_minutes);
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}")
}

fn format_windows_cli_args(task_id: &str, db_path: &Path) -> String {
    let id_str = task_id.replace('"', "\\\"");
    let db_str = db_path.to_string_lossy().replace('"', "\\\"");
    format!("schedule trigger --task-id \"{id_str}\" --db-path \"{db_str}\" --format compact")
}

const fn windows_month_tag(month: u8) -> Option<&'static str> {
    match month {
        1 => Some("January"),
        2 => Some("February"),
        3 => Some("March"),
        4 => Some("April"),
        5 => Some("May"),
        6 => Some("June"),
        7 => Some("July"),
        8 => Some("August"),
        9 => Some("September"),
        10 => Some("October"),
        11 => Some("November"),
        12 => Some("December"),
        _ => None,
    }
}

/// Returns `true` when `spec` cannot be natively represented as a lossless self-repeating
/// trigger on `backend` and therefore MUST re-arm its next occurrence in the OS scheduler after
/// every trigger / settlement (`WO-159` P1-1 / P2-3).
pub fn schedule_spec_requires_os_rearm(spec: &ScheduleSpec, backend: OsSchedulerKind) -> bool {
    let Ok(clean) = spec.normalized() else {
        return false;
    };
    match backend {
        OsSchedulerKind::WindowsSchtasks => match clean {
            ScheduleSpec::Cron { expr } => {
                let Ok(cron) = ParsedCron::parse(&expr) else {
                    return false;
                };
                // Pure uniform minute step (`*/N * * * *`) -> native `<Repetition>`.
                if cron.hours.len() == 24
                    && cron.dom_wildcard
                    && cron.dow_wildcard
                    && cron.months.len() == 12
                    && detect_uniform_step(&cron.minutes, 60).is_some()
                {
                    return false;
                }
                let total_pairs = cron.hours.len().saturating_mul(cron.minutes.len());
                // Native daily / weekly calendar triggers (`<= 48` hour:minute pairs, all months, DOM wildcard).
                if cron.dom_wildcard && cron.months.len() == 12 && total_pairs <= 48 {
                    return false;
                }
                // Native monthly calendar triggers (`<ScheduleByMonth>`, DOW wildcard, `<= 16` pairs).
                if !cron.dom_wildcard && cron.dow_wildcard && total_pairs <= 16 {
                    return false;
                }
                // Dense (>48 pairs), hybrid DOM+DOW OR, or multi-month wildcard DOW specs use a
                // single exact next `<TimeTrigger>` and MUST re-arm on every trigger.
                true
            }
            _ => false,
        },
        OsSchedulerKind::LinuxCrontab => match clean {
            ScheduleSpec::Interval { every_minutes } => !is_exact_crontab_interval(every_minutes),
            _ => false,
        },
        // macOS launchd (`launchctl bootout` would kill the active launchd job process mid-flight)
        // and Linux systemd (`OnCalendar` natively handles all specs) never re-arm during trigger.
        OsSchedulerKind::MacosLaunchd | OsSchedulerKind::LinuxSystemd | OsSchedulerKind::None => {
            false
        }
    }
}

const fn is_exact_crontab_interval(every_minutes: u32) -> bool {
    if every_minutes < 60 {
        60 % every_minutes == 0
    } else if every_minutes < 24 * 60 {
        every_minutes % 60 == 0 && 24 % (every_minutes / 60) == 0
    } else {
        every_minutes == 24 * 60
    }
}

/// Builds a locale-independent Windows Task Scheduler 1.2 XML definition that invokes
/// `p4d-cli schedule trigger --task-id <id> --db-path "<db>" --format compact`.
pub fn build_windows_task_xml(
    task: &ScheduledTaskRecord,
    cli_path: &Path,
    db_path: &Path,
    now_ms: i64,
    tz_offset_minutes: i32,
) -> Result<String, String> {
    let spec = task.spec.normalized()?;
    let trigger_xml = match spec {
        ScheduleSpec::Interval { every_minutes } => {
            let start_ms = compute_next_run_at_ms(
                &ScheduleSpec::Interval { every_minutes },
                now_ms,
                task.last_run_at_ms,
                tz_offset_minutes,
            )
            .unwrap_or_else(|| now_ms + i64::from(every_minutes) * 60_000);
            let boundary = format_local_iso8601_boundary(start_ms, tz_offset_minutes);
            format!(
                "    <TimeTrigger>\n      <Repetition>\n        <Interval>PT{every_minutes}M</Interval>\n        <StopAtDurationEnd>false</StopAtDurationEnd>\n      </Repetition>\n      <StartBoundary>{boundary}</StartBoundary>\n      <Enabled>true</Enabled>\n    </TimeTrigger>"
            )
        }
        ScheduleSpec::Daily { hour, minute } => {
            let start_ms = compute_next_run_at_ms(
                &ScheduleSpec::Daily { hour, minute },
                now_ms,
                None,
                tz_offset_minutes,
            )
            .unwrap_or(now_ms);
            let boundary = format_local_iso8601_boundary(start_ms, tz_offset_minutes);
            format!(
                "    <CalendarTrigger>\n      <StartBoundary>{boundary}</StartBoundary>\n      <Enabled>true</Enabled>\n      <ScheduleByDay>\n        <DaysInterval>1</DaysInterval>\n      </ScheduleByDay>\n    </CalendarTrigger>"
            )
        }
        ScheduleSpec::Weekly {
            weekdays,
            hour,
            minute,
        } => {
            let start_ms = compute_next_run_at_ms(
                &ScheduleSpec::Weekly {
                    weekdays: weekdays.clone(),
                    hour,
                    minute,
                },
                now_ms,
                None,
                tz_offset_minutes,
            )
            .unwrap_or(now_ms);
            let boundary = format_local_iso8601_boundary(start_ms, tz_offset_minutes);
            let days_tags = weekdays
                .iter()
                .map(|wd| format!("          <{} />", wd.windows_xml_tag()))
                .collect::<Vec<_>>()
                .join("\n");
            format!(
                "    <CalendarTrigger>\n      <StartBoundary>{boundary}</StartBoundary>\n      <Enabled>true</Enabled>\n      <ScheduleByWeek>\n        <DaysOfWeek>\n{days_tags}\n        </DaysOfWeek>\n        <WeeksInterval>1</WeeksInterval>\n      </ScheduleByWeek>\n    </CalendarTrigger>"
            )
        }
        ScheduleSpec::Once { run_at_ms } => {
            let boundary = format_local_iso8601_boundary(run_at_ms, tz_offset_minutes);
            format!(
                "    <TimeTrigger>\n      <StartBoundary>{boundary}</StartBoundary>\n      <Enabled>true</Enabled>\n    </TimeTrigger>"
            )
        }
        ScheduleSpec::Cron { expr } => {
            let parsed = ParsedCron::parse(&expr)?;
            build_windows_cron_triggers_xml(&parsed, now_ms, tz_offset_minutes)?
        }
    };

    let enabled_xml = if task.enabled { "true" } else { "false" };
    let desc = escape_xml(&format!(
        "Pocket4D scheduled task: {} ({})",
        task.name, task.id
    ));
    let cmd = escape_xml(&cli_path.to_string_lossy());
    let args = escape_xml(&format_windows_cli_args(&task.id, db_path));

    Ok(format!(
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\n",
            "<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\n",
            "  <RegistrationInfo>\n",
            "    <Description>{desc}</Description>\n",
            "  </RegistrationInfo>\n",
            "  <Triggers>\n",
            "{triggers}\n",
            "  </Triggers>\n",
            "  <Principals>\n",
            "    <Principal id=\"Author\">\n",
            "      <LogonType>InteractiveToken</LogonType>\n",
            "      <RunLevel>LeastPrivilege</RunLevel>\n",
            "    </Principal>\n",
            "  </Principals>\n",
            "  <Settings>\n",
            "    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\n",
            "    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\n",
            "    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\n",
            "    <AllowHardTerminate>true</AllowHardTerminate>\n",
            "    <StartWhenAvailable>true</StartWhenAvailable>\n",
            "    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>\n",
            "    <Enabled>{enabled}</Enabled>\n",
            "    <Hidden>true</Hidden>\n",
            "    <WakeToRun>false</WakeToRun>\n",
            "    <ExecutionTimeLimit>PT2H</ExecutionTimeLimit>\n",
            "  </Settings>\n",
            "  <Actions Context=\"Author\">\n",
            "    <Exec>\n",
            "      <Command>{cmd}</Command>\n",
            "      <Arguments>{args}</Arguments>\n",
            "    </Exec>\n",
            "  </Actions>\n",
            "</Task>\n"
        ),
        desc = desc,
        triggers = trigger_xml,
        enabled = enabled_xml,
        cmd = cmd,
        args = args
    ))
}

fn build_windows_cron_triggers_xml(
    cron: &ParsedCron,
    now_ms: i64,
    tz_offset_minutes: i32,
) -> Result<String, String> {
    // Fast-path: pure minute interval (`*/N * * * *`)
    if cron.hours.len() == 24
        && cron.dom_wildcard
        && cron.dow_wildcard
        && cron.months.len() == 12
        && let Some(step) = detect_uniform_step(&cron.minutes, 60)
    {
        let boundary = format_local_iso8601_boundary(now_ms + 60_000, tz_offset_minutes);
        return Ok(format!(
            "    <TimeTrigger>\n      <Repetition>\n        <Interval>PT{step}M</Interval>\n        <StopAtDurationEnd>false</StopAtDurationEnd>\n      </Repetition>\n      <StartBoundary>{boundary}</StartBoundary>\n      <Enabled>true</Enabled>\n    </TimeTrigger>"
        ));
    }

    // Fast-path: single (hour, minute) daily or weekly schedule
    if cron.hours.len() == 1
        && cron.minutes.len() == 1
        && cron.months.len() == 12
        && cron.dom_wildcard
    {
        let hour = *cron.hours.iter().next().unwrap_or(&0);
        let minute = *cron.minutes.iter().next().unwrap_or(&0);
        let (y, m, d, _, _, _, _) = epoch_ms_to_local_parts(now_ms, tz_offset_minutes);
        let boundary = format!("{y:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:00");
        if cron.dow_wildcard || cron.days_of_week.len() == 7 {
            return Ok(format!(
                "    <CalendarTrigger>\n      <StartBoundary>{boundary}</StartBoundary>\n      <Enabled>true</Enabled>\n      <ScheduleByDay>\n        <DaysInterval>1</DaysInterval>\n      </ScheduleByDay>\n    </CalendarTrigger>"
            ));
        }
        let days_tags = cron
            .days_of_week
            .iter()
            .filter_map(|&dow| ScheduleWeekday::from_cron_dow(dow))
            .map(|wd| format!("          <{} />", wd.windows_xml_tag()))
            .collect::<Vec<_>>()
            .join("\n");
        return Ok(format!(
            "    <CalendarTrigger>\n      <StartBoundary>{boundary}</StartBoundary>\n      <Enabled>true</Enabled>\n      <ScheduleByWeek>\n        <DaysOfWeek>\n{days_tags}\n        </DaysOfWeek>\n        <WeeksInterval>1</WeeksInterval>\n      </ScheduleByWeek>\n    </CalendarTrigger>"
        ));
    }

    // Fast-path: monthly calendar trigger (`!dom_wildcard && dow_wildcard && total_pairs <= 16`)
    // natively represented via Windows Task Scheduler 1.2 `<ScheduleByMonth>`.
    let total_pairs = cron.hours.len().saturating_mul(cron.minutes.len());
    if !cron.dom_wildcard && cron.dow_wildcard && total_pairs <= 16 {
        let (y, m, d, _, _, _, _) = epoch_ms_to_local_parts(now_ms, tz_offset_minutes);
        let days_tags = cron
            .days_of_month
            .iter()
            .map(|day| format!("          <Day>{day}</Day>"))
            .collect::<Vec<_>>()
            .join("\n");
        let months_tags = cron
            .months
            .iter()
            .filter_map(|&mon| windows_month_tag(mon))
            .map(|tag| format!("          <{tag} />"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut blocks = Vec::with_capacity(total_pairs);
        for &hour in &cron.hours {
            for &minute in &cron.minutes {
                let boundary = format!("{y:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:00");
                blocks.push(format!(
                    "    <CalendarTrigger>\n      <StartBoundary>{boundary}</StartBoundary>\n      <Enabled>true</Enabled>\n      <ScheduleByMonth>\n        <DaysOfMonth>\n{days_tags}\n        </DaysOfMonth>\n        <Months>\n{months_tags}\n        </Months>\n      </ScheduleByMonth>\n    </CalendarTrigger>"
                ));
            }
        }
        return Ok(blocks.join("\n"));
    }

    // General cron fallback: emit a daily/weekly trigger for each (hour, minute) pair (capped at 48),
    // or a single exact next `<TimeTrigger>` (paired with automatic re-arm on trigger/settlement).
    if total_pairs > 48 || !cron.dom_wildcard || cron.months.len() < 12 {
        let next_ms = compute_next_run_at_ms(
            &ScheduleSpec::Cron {
                expr: format_parsed_cron_summary_expr(cron),
            },
            now_ms,
            None,
            tz_offset_minutes,
        )
        .unwrap_or(now_ms + 60_000);
        let boundary = format_local_iso8601_boundary(next_ms, tz_offset_minutes);
        return Ok(format!(
            "    <TimeTrigger>\n      <StartBoundary>{boundary}</StartBoundary>\n      <Enabled>true</Enabled>\n    </TimeTrigger>"
        ));
    }

    let (y, m, d, _, _, _, _) = epoch_ms_to_local_parts(now_ms, tz_offset_minutes);
    let mut blocks = Vec::with_capacity(total_pairs);
    for &hour in &cron.hours {
        for &minute in &cron.minutes {
            let boundary = format!("{y:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:00");
            if cron.dow_wildcard || cron.days_of_week.len() == 7 {
                blocks.push(format!(
                    "    <CalendarTrigger>\n      <StartBoundary>{boundary}</StartBoundary>\n      <Enabled>true</Enabled>\n      <ScheduleByDay>\n        <DaysInterval>1</DaysInterval>\n      </ScheduleByDay>\n    </CalendarTrigger>"
                ));
            } else {
                let days_tags = cron
                    .days_of_week
                    .iter()
                    .filter_map(|&dow| ScheduleWeekday::from_cron_dow(dow))
                    .map(|wd| format!("          <{} />", wd.windows_xml_tag()))
                    .collect::<Vec<_>>()
                    .join("\n");
                blocks.push(format!(
                    "    <CalendarTrigger>\n      <StartBoundary>{boundary}</StartBoundary>\n      <Enabled>true</Enabled>\n      <ScheduleByWeek>\n        <DaysOfWeek>\n{days_tags}\n        </DaysOfWeek>\n        <WeeksInterval>1</WeeksInterval>\n      </ScheduleByWeek>\n    </CalendarTrigger>"
                ));
            }
        }
    }
    Ok(blocks.join("\n"))
}

fn detect_uniform_step(values: &BTreeSet<u8>, modulus: u8) -> Option<u8> {
    if values.is_empty() {
        return None;
    }
    let first = *values.iter().next()?;
    if first != 0 {
        return None;
    }
    if values.len() == 1 {
        return Some(modulus);
    }
    let items: Vec<u8> = values.iter().copied().collect();
    let step = items[1].checked_sub(items[0])?;
    if step == 0 || modulus % step != 0 {
        return None;
    }
    let expected_len = usize::from(modulus / step);
    if items.len() != expected_len {
        return None;
    }
    for (idx, &v) in items.iter().enumerate() {
        if v != (idx as u8).saturating_mul(step) {
            return None;
        }
    }
    Some(step)
}

fn format_parsed_cron_summary_expr(cron: &ParsedCron) -> String {
    let join_set = |set: &BTreeSet<u8>, full: usize| -> String {
        if set.len() == full {
            "*".to_string()
        } else {
            set.iter()
                .map(u8::to_string)
                .collect::<Vec<_>>()
                .join(",")
        }
    };
    let min_s = join_set(&cron.minutes, 60);
    let hr_s = join_set(&cron.hours, 24);
    let dom_s = if cron.dom_wildcard {
        "*".to_string()
    } else {
        join_set(&cron.days_of_month, 31)
    };
    let mon_s = join_set(&cron.months, 12);
    let dow_s = if cron.dow_wildcard {
        "*".to_string()
    } else {
        join_set(&cron.days_of_week, 7)
    };
    format!("{min_s} {hr_s} {dom_s} {mon_s} {dow_s}")
}

/// Pure argument builder for `schtasks.exe /Create /TN <name> /XML <xml> /F`.
pub fn build_windows_schtasks_create_args(task_name: &str, xml_path: &Path) -> Vec<String> {
    vec![
        "/Create".to_string(),
        "/TN".to_string(),
        task_name.to_string(),
        "/XML".to_string(),
        xml_path.to_string_lossy().into_owned(),
        "/F".to_string(),
    ]
}

/// Pure argument builder for `schtasks.exe /Delete /TN <name> /F`.
pub fn build_windows_schtasks_delete_args(task_name: &str) -> Vec<String> {
    vec![
        "/Delete".to_string(),
        "/TN".to_string(),
        task_name.to_string(),
        "/F".to_string(),
    ]
}

/// Pure argument builder for `schtasks.exe /Query /TN <name> /FO LIST`.
pub fn build_windows_schtasks_query_args(task_name: &str) -> Vec<String> {
    vec![
        "/Query".to_string(),
        "/TN".to_string(),
        task_name.to_string(),
        "/FO".to_string(),
        "LIST".to_string(),
    ]
}

/// Builds a macOS `launchd` LaunchAgent XML plist (`~/Library/LaunchAgents/com.pocket4d.schedule.<id>.plist`).
pub fn build_macos_launchd_plist(
    task: &ScheduledTaskRecord,
    cli_path: &Path,
    db_path: &Path,
    log_dir: &Path,
    tz_offset_minutes: i32,
) -> Result<String, String> {
    let spec = task.spec.normalized()?;
    let label = macos_launchd_label(&task.id);
    let token = sanitize_schedule_task_token(&task.id);
    let stdout_log = log_dir.join(format!("{OS_SCHEDULER_MANAGED_PREFIX}{token}.stdout.log"));
    let stderr_log = log_dir.join(format!("{OS_SCHEDULER_MANAGED_PREFIX}{token}.stderr.log"));

    let schedule_block = match spec {
        ScheduleSpec::Interval { every_minutes } => {
            let secs = u64::from(every_minutes) * 60;
            format!("  <key>StartInterval</key>\n  <integer>{secs}</integer>")
        }
        ScheduleSpec::Daily { hour, minute } => format!(
            concat!(
                "  <key>StartCalendarInterval</key>\n",
                "  <dict>\n",
                "    <key>Hour</key>\n    <integer>{hour}</integer>\n",
                "    <key>Minute</key>\n    <integer>{minute}</integer>\n",
                "  </dict>"
            ),
            hour = hour,
            minute = minute
        ),
        ScheduleSpec::Weekly {
            weekdays,
            hour,
            minute,
        } => {
            let dicts = weekdays
                .iter()
                .map(|wd| {
                    format!(
                        concat!(
                            "    <dict>\n",
                            "      <key>Weekday</key>\n      <integer>{dow}</integer>\n",
                            "      <key>Hour</key>\n      <integer>{hour}</integer>\n",
                            "      <key>Minute</key>\n      <integer>{minute}</integer>\n",
                            "    </dict>"
                        ),
                        dow = wd.cron_dow(),
                        hour = hour,
                        minute = minute
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            format!(
                "  <key>StartCalendarInterval</key>\n  <array>\n{dicts}\n  </array>"
            )
        }
        ScheduleSpec::Once { run_at_ms } => {
            let (_, m, d, hh, mm, _, _) = epoch_ms_to_local_parts(run_at_ms, tz_offset_minutes);
            format!(
                concat!(
                    "  <key>StartCalendarInterval</key>\n",
                    "  <dict>\n",
                    "    <key>Month</key>\n    <integer>{m}</integer>\n",
                    "    <key>Day</key>\n    <integer>{d}</integer>\n",
                    "    <key>Hour</key>\n    <integer>{hh}</integer>\n",
                    "    <key>Minute</key>\n    <integer>{mm}</integer>\n",
                    "  </dict>"
                ),
                m = m,
                d = d,
                hh = hh,
                mm = mm
            )
        }
        ScheduleSpec::Cron { expr } => {
            let parsed = ParsedCron::parse(&expr)?;
            if parsed.hours.len() == 24
                && parsed.dom_wildcard
                && parsed.dow_wildcard
                && parsed.months.len() == 12
                && let Some(step) = detect_uniform_step(&parsed.minutes, 60)
            {
                let secs = u64::from(step) * 60;
                format!("  <key>StartInterval</key>\n  <integer>{secs}</integer>")
            } else {
                let mut dicts = Vec::new();
                let months: Vec<Option<u8>> = if parsed.months.len() == 12 {
                    vec![None]
                } else {
                    parsed.months.iter().copied().map(Some).collect()
                };
                let push_dict = |dicts: &mut Vec<String>,
                                 mon: Option<u8>,
                                 dom: Option<u8>,
                                 dow: Option<u8>,
                                 hr: u8,
                                 min: u8| {
                    let mut entry = String::from("    <dict>\n");
                    if let Some(v) = mon {
                        entry.push_str(&format!(
                            "      <key>Month</key>\n      <integer>{v}</integer>\n"
                        ));
                    }
                    if let Some(v) = dom {
                        entry.push_str(&format!(
                            "      <key>Day</key>\n      <integer>{v}</integer>\n"
                        ));
                    }
                    if let Some(v) = dow {
                        entry.push_str(&format!(
                            "      <key>Weekday</key>\n      <integer>{v}</integer>\n"
                        ));
                    }
                    entry.push_str(&format!(
                        "      <key>Hour</key>\n      <integer>{hr}</integer>\n"
                    ));
                    entry.push_str(&format!(
                        "      <key>Minute</key>\n      <integer>{min}</integer>\n"
                    ));
                    entry.push_str("    </dict>");
                    dicts.push(entry);
                };

                if !parsed.dom_wildcard && !parsed.dow_wildcard {
                    // Vixie cron OR semantics: match DOM OR match DOW -> emit union of
                    // DOM-only entries and DOW-only entries (never DOM-AND-DOW cartesian product).
                    'dom_or: for &mon in &months {
                        for &dom in &parsed.days_of_month {
                            for &hr in &parsed.hours {
                                for &min in &parsed.minutes {
                                    push_dict(&mut dicts, mon, Some(dom), None, hr, min);
                                    if dicts.len() >= 128 {
                                        break 'dom_or;
                                    }
                                }
                            }
                        }
                    }
                    'dow_or: for &mon in &months {
                        for &dow in &parsed.days_of_week {
                            for &hr in &parsed.hours {
                                for &min in &parsed.minutes {
                                    if dicts.len() >= 128 {
                                        break 'dow_or;
                                    }
                                    push_dict(&mut dicts, mon, None, Some(dow), hr, min);
                                }
                            }
                        }
                    }
                } else {
                    let dows: Vec<Option<u8>> = if parsed.dow_wildcard {
                        vec![None]
                    } else {
                        parsed.days_of_week.iter().copied().map(Some).collect()
                    };
                    let doms: Vec<Option<u8>> = if parsed.dom_wildcard {
                        vec![None]
                    } else {
                        parsed.days_of_month.iter().copied().map(Some).collect()
                    };
                    'outer: for &mon in &months {
                        for &dom in &doms {
                            for &dow in &dows {
                                for &hr in &parsed.hours {
                                    for &min in &parsed.minutes {
                                        push_dict(&mut dicts, mon, dom, dow, hr, min);
                                        if dicts.len() >= 128 {
                                            break 'outer;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                format!(
                    "  <key>StartCalendarInterval</key>\n  <array>\n{}\n  </array>",
                    dicts.join("\n")
                )
            }
        }
    };

    let program_args = [
        cli_path.to_string_lossy().into_owned(),
        "schedule".to_string(),
        "trigger".to_string(),
        "--task-id".to_string(),
        task.id.clone(),
        "--db-path".to_string(),
        db_path.to_string_lossy().into_owned(),
        "--format".to_string(),
        "compact".to_string(),
    ]
    .iter()
    .map(|arg| format!("    <string>{}</string>", escape_xml(arg)))
    .collect::<Vec<_>>()
    .join("\n");

    Ok(format!(
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
            "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
            "<plist version=\"1.0\">\n",
            "<dict>\n",
            "  <key>Label</key>\n",
            "  <string>{label}</string>\n",
            "  <key>ProgramArguments</key>\n",
            "  <array>\n",
            "{program_args}\n",
            "  </array>\n",
            "{schedule_block}\n",
            "  <key>RunAtLoad</key>\n",
            "  <false/>\n",
            "  <key>StandardOutPath</key>\n",
            "  <string>{stdout_log}</string>\n",
            "  <key>StandardErrorPath</key>\n",
            "  <string>{stderr_log}</string>\n",
            "</dict>\n",
            "</plist>\n"
        ),
        label = escape_xml(&label),
        program_args = program_args,
        schedule_block = schedule_block,
        stdout_log = escape_xml(&stdout_log.to_string_lossy()),
        stderr_log = escape_xml(&stderr_log.to_string_lossy()),
    ))
}

/// Pure argument builder for `launchctl bootstrap gui/<uid> <plist>`.
pub fn build_macos_launchctl_bootstrap_args(uid: u32, plist_path: &Path) -> Vec<String> {
    vec![
        "bootstrap".to_string(),
        format!("gui/{uid}"),
        plist_path.to_string_lossy().into_owned(),
    ]
}

/// Pure argument builder for `launchctl bootout gui/<uid>/<label>`.
pub fn build_macos_launchctl_bootout_args(uid: u32, label: &str) -> Vec<String> {
    vec!["bootout".to_string(), format!("gui/{uid}/{label}")]
}

fn systemd_quote(arg: &str) -> String {
    let escaped = arg
        .replace(['\r', '\n'], " ")
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    format!("\"{escaped}\"")
}

/// Builds the Linux `systemd --user` `.service` unit file invoking `p4d-cli schedule trigger`.
pub fn build_linux_systemd_service(
    task: &ScheduledTaskRecord,
    cli_path: &Path,
    db_path: &Path,
) -> Result<String, String> {
    let desc = task.name.replace(['\r', '\n'], " ");
    let exec_start = format!(
        "{} schedule trigger --task-id {} --db-path {} --format compact",
        systemd_quote(&cli_path.to_string_lossy()),
        systemd_quote(&task.id),
        systemd_quote(&db_path.to_string_lossy()),
    );
    Ok(format!(
        concat!(
            "[Unit]\n",
            "Description=Pocket4D Scheduled Task: {desc}\n\n",
            "[Service]\n",
            "Type=oneshot\n",
            "ExecStart={exec_start}\n"
        ),
        desc = desc,
        exec_start = exec_start
    ))
}

/// Builds the Linux `systemd --user` `.timer` unit file (`Persistent=true`).
pub fn build_linux_systemd_timer(
    task: &ScheduledTaskRecord,
    tz_offset_minutes: i32,
) -> Result<String, String> {
    let spec = task.spec.normalized()?;
    let unit_base = linux_systemd_unit_base(&task.id);
    let desc = task.name.replace(['\r', '\n'], " ");

    let trigger_lines = match spec {
        ScheduleSpec::Interval { every_minutes } => {
            format!("OnBootSec=1m\nOnUnitActiveSec={every_minutes}m")
        }
        ScheduleSpec::Daily { hour, minute } => {
            format!("OnCalendar=*-*-* {hour:02}:{minute:02}:00")
        }
        ScheduleSpec::Weekly {
            weekdays,
            hour,
            minute,
        } => {
            let days = weekdays
                .iter()
                .map(|wd| wd.systemd_code())
                .collect::<Vec<_>>()
                .join(",");
            format!("OnCalendar={days} *-*-* {hour:02}:{minute:02}:00")
        }
        ScheduleSpec::Once { run_at_ms } => {
            let (y, m, d, hh, mm, ss, _) = epoch_ms_to_local_parts(run_at_ms, tz_offset_minutes);
            format!("OnCalendar={y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02}")
        }
        ScheduleSpec::Cron { expr } => {
            let parsed = ParsedCron::parse(&expr)?;
            let on_cal = parsed_cron_to_systemd_calendar(&parsed);
            format!("OnCalendar={on_cal}")
        }
    };

    Ok(format!(
        concat!(
            "[Unit]\n",
            "Description=Timer for Pocket4D Scheduled Task: {desc}\n\n",
            "[Timer]\n",
            "{trigger_lines}\n",
            "Persistent=true\n",
            "Unit={unit_base}.service\n\n",
            "[Install]\n",
            "WantedBy=timers.target\n"
        ),
        desc = desc,
        trigger_lines = trigger_lines,
        unit_base = unit_base
    ))
}

fn parsed_cron_to_systemd_calendar(cron: &ParsedCron) -> String {
    let fmt_list = |set: &BTreeSet<u8>, full: usize, pad2: bool| -> String {
        if set.len() == full {
            "*".to_string()
        } else {
            set.iter()
                .map(|v| {
                    if pad2 {
                        format!("{v:02}")
                    } else {
                        v.to_string()
                    }
                })
                .collect::<Vec<_>>()
                .join(",")
        }
    };
    let dow_prefix = if cron.dow_wildcard || cron.days_of_week.len() == 7 {
        String::new()
    } else {
        let names = cron
            .days_of_week
            .iter()
            .filter_map(|&d| ScheduleWeekday::from_cron_dow(d))
            .map(ScheduleWeekday::systemd_code)
            .collect::<Vec<_>>()
            .join(",");
        format!("{names} ")
    };
    let mon = fmt_list(&cron.months, 12, true);
    let dom = if cron.dom_wildcard {
        "*".to_string()
    } else {
        fmt_list(&cron.days_of_month, 31, true)
    };
    let hr = fmt_list(&cron.hours, 24, true);
    let min = fmt_list(&cron.minutes, 60, true);
    format!("{dow_prefix}*-{mon}-{dom} {hr}:{min}:00")
}

/// Pure argument builder for `systemctl --user` enable/disable sequences.
pub fn build_linux_systemctl_args(unit_base: &str, enable: bool) -> Vec<Vec<String>> {
    let timer = format!("{unit_base}.timer");
    if enable {
        vec![
            vec!["--user".into(), "daemon-reload".into()],
            vec!["--user".into(), "enable".into(), "--now".into(), timer],
        ]
    } else {
        vec![
            vec!["--user".into(), "disable".into(), "--now".into(), timer],
            vec!["--user".into(), "daemon-reload".into()],
        ]
    }
}

fn posix_shell_quote(raw: &str) -> String {
    let escaped = raw.replace('\'', "'\\''");
    format!("'{escaped}'")
}

/// Builds a single tagged Linux `crontab` line invoking `p4d-cli schedule trigger`
/// (`<cron_expr> '<cli>' schedule trigger --task-id '<id>' --db-path '<db>' --format compact # p4d-schedule:<token>`).
pub fn build_linux_crontab_line(
    task: &ScheduledTaskRecord,
    cli_path: &Path,
    db_path: &Path,
    tz_offset_minutes: i32,
) -> Result<String, String> {
    let spec = task.spec.normalized()?;
    let cron_expr = match spec {
        ScheduleSpec::Interval { every_minutes } => {
            if every_minutes < 60 && 60 % every_minutes == 0 {
                format!("*/{every_minutes} * * * *")
            } else if every_minutes >= 60
                && every_minutes < 24 * 60
                && every_minutes % 60 == 0
                && 24 % (every_minutes / 60) == 0
            {
                format!("0 */{} * * *", every_minutes / 60)
            } else if every_minutes == 24 * 60 {
                "0 0 * * *".to_string()
            } else {
                // Non-dividing intervals (e.g. 45m / 90m / 36h) cannot be expressed as a static
                // crontab step; emit the exact next occurrence and re-arm on every trigger.
                let anchor = task.next_run_at_ms.unwrap_or_else(|| {
                    task.updated_at_ms
                        .saturating_add(i64::from(every_minutes) * 60_000)
                });
                let (_, m, d, hh, mm, _, _) = epoch_ms_to_local_parts(anchor, tz_offset_minutes);
                format!("{mm} {hh} {d} {m} *")
            }
        }
        ScheduleSpec::Daily { hour, minute } => format!("{minute} {hour} * * *"),
        ScheduleSpec::Weekly {
            weekdays,
            hour,
            minute,
        } => {
            let dows = weekdays
                .iter()
                .map(|wd| wd.cron_dow().to_string())
                .collect::<Vec<_>>()
                .join(",");
            format!("{minute} {hour} * * {dows}")
        }
        ScheduleSpec::Once { run_at_ms } => {
            let (_, m, d, hh, mm, _, _) = epoch_ms_to_local_parts(run_at_ms, tz_offset_minutes);
            format!("{mm} {hh} {d} {m} *")
        }
        ScheduleSpec::Cron { expr } => expr,
    };

    let token = sanitize_schedule_task_token(&task.id);
    Ok(format!(
        "{cron_expr} {} schedule trigger --task-id {} --db-path {} --format compact {CRONTAB_TAG_PREFIX}{token}",
        posix_shell_quote(&cli_path.to_string_lossy()),
        posix_shell_quote(&task.id),
        posix_shell_quote(&db_path.to_string_lossy()),
    ))
}

/// Pure function that inserts, updates, or removes ONLY the managed crontab line for `task_id`,
/// leaving all unrelated user crontab lines intact.
pub fn upsert_crontab_entry(
    existing_crontab: &str,
    task_id: &str,
    new_line: Option<&str>,
) -> String {
    let token = sanitize_schedule_task_token(task_id);
    let tag = format!("{CRONTAB_TAG_PREFIX}{token}");
    let legacy_tag = format!("{LEGACY_CRONTAB_TAG_PREFIX}{token}");
    let mut lines: Vec<String> = existing_crontab
        .lines()
        .filter(|line| {
            let trimmed = line.trim_end();
            !trimmed.ends_with(&tag) && !trimmed.ends_with(&legacy_tag)
        })
        .map(str::to_string)
        .collect();
    if let Some(line) = new_line.map(str::trim).filter(|l| !l.is_empty()) {
        lines.push(line.to_string());
    }
    if lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", lines.join("\n"))
    }
}

/// Extracts all Pocket4D-managed (and legacy SchrodingerBox-managed) task tokens
/// (`# p4d-schedule:<token>` / `# sb-schedule:<token>`) from a crontab file.
pub fn list_managed_crontab_task_ids(existing_crontab: &str) -> BTreeSet<String> {
    let mut tokens = BTreeSet::new();
    for line in existing_crontab.lines() {
        let tail = line
            .rsplit_once(CRONTAB_TAG_PREFIX)
            .or_else(|| line.rsplit_once(LEGACY_CRONTAB_TAG_PREFIX))
            .map(|(_, t)| t.trim());
        if let Some(tok) = tail
            && !tok.is_empty()
        {
            tokens.insert(tok.to_string());
        }
    }
    tokens
}

// ============================================================================
// Bidirectional SQLite <-> OS Scheduler Reconciliation
// ============================================================================

/// Reconciles every persisted task in SQLite with the native OS scheduler in both directions:
/// - Enabled tasks are ensured registered/up-to-date in the OS scheduler.
/// - Disabled tasks (or expired one-shot tasks that already ran) are removed from the OS scheduler.
/// - Orphaned OS entries carrying the `p4d-schedule-` (or legacy `sb-schedule-`) prefix without
///   a matching SQLite task are cleaned up automatically.
pub fn reconcile_os_scheduler_bidirectional(
    db: &mut WorkbenchDb,
    driver: &dyn OsSchedulerDriver,
    ctx: &OsSchedulerContext,
    now_ms: i64,
) -> ScheduledTaskSyncReport {
    let backend = driver.kind();
    let mut report = ScheduledTaskSyncReport {
        backend,
        ..Default::default()
    };

    let tasks = match db.list_scheduled_tasks() {
        Ok(list) => list,
        Err(err) => {
            report.errors.push(format!("读取 SQLite 定时任务失败：{err}"));
            return report;
        }
    };

    let registered_tokens = match driver.list_registered_task_tokens(ctx) {
        Ok(set) => set,
        Err(err) => {
            report
                .errors
                .push(format!("枚举系统调度器任务失败：{err}"));
            BTreeSet::new()
        }
    };

    let mut known_tokens = BTreeSet::new();
    for mut task in tasks {
        report.checked += 1;
        let token = sanitize_schedule_task_token(&task.id);
        known_tokens.insert(token.clone());

        let next_run = if task.enabled {
            compute_next_run_at_ms(
                &task.spec,
                now_ms,
                task.last_run_at_ms,
                ctx.tz_offset_minutes,
            )
        } else {
            None
        };
        let _ = db.update_scheduled_task_next_run(&task.id, next_run, now_ms);
        task.next_run_at_ms = next_run;

        let expired_one_shot = task.enabled && task.spec.is_one_shot() && next_run.is_none();
        if !task.enabled || expired_one_shot {
            if expired_one_shot {
                let _ = db.set_scheduled_task_enabled(&task.id, false, None, now_ms);
            }
            if registered_tokens.contains(&token) || task.os_scheduler_task_id.is_some() {
                match driver.remove(&task.id, task.os_scheduler_task_id.as_deref(), ctx) {
                    Ok(()) => {
                        report.removed += 1;
                        let _ = db.update_scheduled_task_os_sync(
                            &task.id,
                            backend,
                            None,
                            OsSyncState::Disabled,
                            None,
                            now_ms,
                        );
                    }
                    Err(err) => {
                        report.errors.push(format!("移除系统任务 {} 失败：{err}", task.id));
                        let _ = db.update_scheduled_task_os_sync(
                            &task.id,
                            backend,
                            task.os_scheduler_task_id.as_deref(),
                            OsSyncState::Error,
                            Some(&err),
                            now_ms,
                        );
                    }
                }
            } else {
                let _ = db.update_scheduled_task_os_sync(
                    &task.id,
                    backend,
                    None,
                    OsSyncState::Disabled,
                    None,
                    now_ms,
                );
            }
            continue;
        }

        // Enabled task: check drift & avoid unnecessary rewrites (prevents disturbing active
        // launchd jobs on macOS when already synced and not requiring next-occurrence re-arm).
        // Legacy SchrodingerBox OS task IDs always re-register once under Pocket4D (`WO-155`).
        let uses_legacy_os_id = task.os_scheduler_task_id.as_deref().is_some_and(|id| {
            id.contains(LEGACY_OS_SCHEDULER_MANAGED_PREFIX)
                || id.starts_with(LEGACY_WINDOWS_TASK_FOLDER)
                || id.starts_with(LEGACY_MACOS_LABEL_PREFIX)
        });
        let already_registered = registered_tokens.contains(&token);
        let requires_rearm = schedule_spec_requires_os_rearm(&task.spec, backend);
        if already_registered
            && !uses_legacy_os_id
            && task.os_sync_state == OsSyncState::Synced
            && task.os_scheduler_backend == backend
            && !requires_rearm
        {
            continue;
        }
        let detected_drift = !already_registered && task.os_sync_state == OsSyncState::Synced;
        if detected_drift {
            report.drifted += 1;
        }

        match driver.register_or_update(&task, ctx) {
            Ok(os_task_id) => {
                report.registered += 1;
                let _ = db.update_scheduled_task_os_sync(
                    &task.id,
                    backend,
                    Some(&os_task_id),
                    OsSyncState::Synced,
                    None,
                    now_ms,
                );
            }
            Err(err) => {
                report.errors.push(format!("注册系统任务 {} 失败：{err}", task.id));
                let next_state = if detected_drift {
                    OsSyncState::Drift
                } else {
                    OsSyncState::Error
                };
                let _ = db.update_scheduled_task_os_sync(
                    &task.id,
                    backend,
                    task.os_scheduler_task_id.as_deref(),
                    next_state,
                    Some(&err),
                    now_ms,
                );
            }
        }
    }

    // Remove orphaned OS tasks no longer present in SQLite.
    for orphan_token in registered_tokens {
        if !known_tokens.contains(&orphan_token) {
            match driver.remove(&orphan_token, None, ctx) {
                Ok(()) => {
                    report.orphans_removed += 1;
                }
                Err(err) => {
                    report
                        .errors
                        .push(format!("清理孤立系统任务 {orphan_token} 失败：{err}"));
                }
            }
        }
    }

    report
}

/// Re-arms (or disables) a single triggered task in the native OS scheduler when its schedule
/// representation requires per-occurrence re-registration (e.g. dense Windows Cron, non-dividing
/// Linux crontab interval, or completed one-shot cleanup, `WO-159` P1-1 / P2-3).
///
/// Returns `Ok(true)` when the OS scheduler entry was updated or removed, `Ok(false)` when no
/// OS update was needed.
pub fn rearm_triggered_task_with_driver(
    db: &mut WorkbenchDb,
    driver: &dyn OsSchedulerDriver,
    ctx: &OsSchedulerContext,
    task_id: &str,
    now_ms: i64,
) -> Result<bool, String> {
    let backend = driver.kind();
    if backend == OsSchedulerKind::MacosLaunchd {
        // macOS launchd re-registration / removal invokes `launchctl bootout`, which terminates
        // the currently running launchd job (`p4d-cli`) mid-flight if called during a trigger.
        // Launchd updates/cleanup therefore run strictly via desktop CRUD / startup reconcile
        // outside the launchd job process (`WO-159` P1-5).
        return Ok(false);
    }
    let Some(task) = db.get_scheduled_task(task_id).map_err(|e| e.to_string())? else {
        return Ok(false);
    };
    if !task.enabled {
        if task.os_scheduler_task_id.is_some() {
            driver.remove(&task.id, task.os_scheduler_task_id.as_deref(), ctx)?;
            let _ = db.update_scheduled_task_os_sync(
                &task.id,
                backend,
                None,
                OsSyncState::Disabled,
                None,
                now_ms,
            );
            return Ok(true);
        }
        return Ok(false);
    }
    if !schedule_spec_requires_os_rearm(&task.spec, backend) {
        return Ok(false);
    }
    match driver.register_or_update(&task, ctx) {
        Ok(os_task_id) => {
            let _ = db.update_scheduled_task_os_sync(
                &task.id,
                backend,
                Some(&os_task_id),
                OsSyncState::Synced,
                None,
                now_ms,
            );
            Ok(true)
        }
        Err(err) => {
            let _ = db.update_scheduled_task_os_sync(
                &task.id,
                backend,
                task.os_scheduler_task_id.as_deref(),
                OsSyncState::Error,
                Some(&err),
                now_ms,
            );
            Err(err)
        }
    }
}

// ============================================================================
// Production OS Scheduler Driver (Windows / macOS / Linux)
// ============================================================================

/// Production driver targeting the current host OS's native task scheduler.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemOsSchedulerDriver;

impl SystemOsSchedulerDriver {
    pub fn detect_kind() -> OsSchedulerKind {
        #[cfg(windows)]
        {
            OsSchedulerKind::WindowsSchtasks
        }
        #[cfg(target_os = "macos")]
        {
            OsSchedulerKind::MacosLaunchd
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            if is_linux_systemd_user_available() {
                OsSchedulerKind::LinuxSystemd
            } else {
                OsSchedulerKind::LinuxCrontab
            }
        }
        #[cfg(not(any(windows, unix)))]
        {
            OsSchedulerKind::None
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn is_linux_systemd_user_available() -> bool {
    std::process::Command::new("systemctl")
        .args(["--user", "is-system-running"])
        .output()
        .is_ok_and(|out| {
            let stdout = String::from_utf8_lossy(&out.stdout);
            matches!(
                stdout.trim(),
                "running" | "degraded" | "starting" | "maintenance"
            )
        })
}

#[cfg(windows)]
fn run_hidden_command(program: &str, args: &[String]) -> Result<std::process::Output, String> {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|err| format!("执行 {program} 失败：{err}"))
}

#[cfg(windows)]
fn encode_utf16le_with_bom(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(2 + text.len() * 2);
    bytes.push(0xFF);
    bytes.push(0xFE);
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

impl OsSchedulerDriver for SystemOsSchedulerDriver {
    fn kind(&self) -> OsSchedulerKind {
        Self::detect_kind()
    }

    fn register_or_update(
        &self,
        task: &ScheduledTaskRecord,
        ctx: &OsSchedulerContext,
    ) -> Result<String, String> {
        #[cfg(windows)]
        {
            let task_name = windows_task_name(&task.id);
            let xml_path = windows_task_xml_path(&ctx.state_dir, &task.id);
            if let Some(parent) = xml_path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|err| format!("创建 Windows 任务 XML 目录失败：{err}"))?;
            }
            let xml = build_windows_task_xml(
                task,
                &ctx.cli_path,
                &ctx.db_path,
                ctx.now_ms,
                ctx.tz_offset_minutes,
            )?;
            std::fs::write(&xml_path, encode_utf16le_with_bom(&xml))
                .map_err(|err| format!("写入 Windows 任务 XML 失败：{err}"))?;
            let args = build_windows_schtasks_create_args(&task_name, &xml_path);
            let output = run_hidden_command("schtasks.exe", &args)?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let stdout = String::from_utf8_lossy(&output.stdout);
                return Err(format!(
                    "schtasks /Create 失败（退出码 {:?}）：{} {}",
                    output.status.code(),
                    stderr.trim(),
                    stdout.trim()
                ));
            }
            // Best-effort cleanup of any legacy SchrodingerBox task for the same ID during upgrade.
            let legacy_name = format!(
                "{LEGACY_WINDOWS_TASK_FOLDER}{LEGACY_OS_SCHEDULER_MANAGED_PREFIX}{}",
                sanitize_schedule_task_token(&task.id)
            );
            let _ = run_hidden_command(
                "schtasks.exe",
                &build_windows_schtasks_delete_args(&legacy_name),
            );
            let legacy_xml = ctx.state_dir.join("win-tasks").join(format!(
                "{LEGACY_OS_SCHEDULER_MANAGED_PREFIX}{}.xml",
                sanitize_schedule_task_token(&task.id)
            ));
            let _ = std::fs::remove_file(legacy_xml);
            Ok(task_name)
        }
        #[cfg(target_os = "macos")]
        {
            let home = ctx
                .home_dir
                .as_deref()
                .ok_or_else(|| "无法解析用户 HOME 目录以写入 LaunchAgents".to_string())?;
            let label = macos_launchd_label(&task.id);
            let plist_path = macos_launchd_plist_path(home, &task.id);
            if let Some(parent) = plist_path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|err| format!("创建 LaunchAgents 目录失败：{err}"))?;
            }
            let log_dir = ctx.state_dir.join("logs");
            std::fs::create_dir_all(&log_dir)
                .map_err(|err| format!("创建定时任务日志目录失败：{err}"))?;
            let plist = build_macos_launchd_plist(
                task,
                &ctx.cli_path,
                &ctx.db_path,
                &log_dir,
                ctx.tz_offset_minutes,
            )?;
            std::fs::write(&plist_path, plist)
                .map_err(|err| format!("写入 launchd plist 失败：{err}"))?;
            // SAFETY: getuid takes no arguments and cannot fail.
            let uid = unsafe { libc::getuid() };
            let bootout_args = build_macos_launchctl_bootout_args(uid, &label);
            let _ = std::process::Command::new("launchctl")
                .args(&bootout_args)
                .output();
            let bootstrap_args = build_macos_launchctl_bootstrap_args(uid, &plist_path);
            let out = std::process::Command::new("launchctl")
                .args(&bootstrap_args)
                .output()
                .map_err(|err| format!("执行 launchctl bootstrap 失败：{err}"))?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                return Err(format!("launchctl bootstrap 失败：{}", stderr.trim()));
            }
            let legacy_label = format!(
                "{LEGACY_MACOS_LABEL_PREFIX}{}",
                sanitize_schedule_task_token(&task.id)
            );
            let _ = std::process::Command::new("launchctl")
                .args(build_macos_launchctl_bootout_args(uid, &legacy_label))
                .output();
            let _ = std::fs::remove_file(
                home.join("Library")
                    .join("LaunchAgents")
                    .join(format!("{legacy_label}.plist")),
            );
            Ok(label)
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            match self.kind() {
                OsSchedulerKind::LinuxSystemd => {
                    let home = ctx
                        .home_dir
                        .as_deref()
                        .ok_or_else(|| "无法解析 HOME 目录以写入 systemd 用户单元".to_string())?;
                    let unit_dir = linux_systemd_user_dir(home);
                    std::fs::create_dir_all(&unit_dir)
                        .map_err(|err| format!("创建 systemd 用户目录失败：{err}"))?;
                    let unit_base = linux_systemd_unit_base(&task.id);
                    let service_content =
                        build_linux_systemd_service(task, &ctx.cli_path, &ctx.db_path)?;
                    let timer_content = build_linux_systemd_timer(task, ctx.tz_offset_minutes)?;
                    std::fs::write(unit_dir.join(format!("{unit_base}.service")), service_content)
                        .map_err(|err| format!("写入 systemd service 失败：{err}"))?;
                    std::fs::write(unit_dir.join(format!("{unit_base}.timer")), timer_content)
                        .map_err(|err| format!("写入 systemd timer 失败：{err}"))?;
                    for args in build_linux_systemctl_args(&unit_base, true) {
                        let out = std::process::Command::new("systemctl")
                            .args(&args)
                            .output()
                            .map_err(|err| format!("执行 systemctl 失败：{err}"))?;
                        if !out.status.success() {
                            let stderr = String::from_utf8_lossy(&out.stderr);
                            return Err(format!("systemctl 失败：{}", stderr.trim()));
                        }
                    }
                    let legacy_base = format!(
                        "{LEGACY_OS_SCHEDULER_MANAGED_PREFIX}{}",
                        sanitize_schedule_task_token(&task.id)
                    );
                    for args in build_linux_systemctl_args(&legacy_base, false) {
                        let _ = std::process::Command::new("systemctl").args(&args).output();
                    }
                    let _ = std::fs::remove_file(unit_dir.join(format!("{legacy_base}.timer")));
                    let _ = std::fs::remove_file(unit_dir.join(format!("{legacy_base}.service")));
                    Ok(format!("{unit_base}.timer"))
                }
                _ => {
                    let line = build_linux_crontab_line(
                        task,
                        &ctx.cli_path,
                        &ctx.db_path,
                        ctx.tz_offset_minutes,
                    )?;
                    let existing = read_current_crontab()?;
                    let updated = upsert_crontab_entry(&existing, &task.id, Some(&line));
                    write_current_crontab(&updated)?;
                    Ok(format!(
                        "crontab:{OS_SCHEDULER_MANAGED_PREFIX}{}",
                        sanitize_schedule_task_token(&task.id)
                    ))
                }
            }
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = (task, ctx);
            Err("当前操作系统暂不支持系统级计划任务".into())
        }
    }

    fn remove(
        &self,
        task_id: &str,
        os_task_id: Option<&str>,
        ctx: &OsSchedulerContext,
    ) -> Result<(), String> {
        #[cfg(windows)]
        {
            let task_name = os_task_id
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| windows_task_name(task_id));
            let args = build_windows_schtasks_delete_args(&task_name);
            let _ = run_hidden_command("schtasks.exe", &args);
            let canonical_name = windows_task_name(task_id);
            if canonical_name != task_name {
                let _ = run_hidden_command(
                    "schtasks.exe",
                    &build_windows_schtasks_delete_args(&canonical_name),
                );
            }
            let legacy_name = format!(
                "{LEGACY_WINDOWS_TASK_FOLDER}{LEGACY_OS_SCHEDULER_MANAGED_PREFIX}{}",
                sanitize_schedule_task_token(task_id)
            );
            if legacy_name != task_name {
                let _ = run_hidden_command(
                    "schtasks.exe",
                    &build_windows_schtasks_delete_args(&legacy_name),
                );
            }
            let xml_path = windows_task_xml_path(&ctx.state_dir, task_id);
            let _ = std::fs::remove_file(xml_path);
            let legacy_xml = ctx.state_dir.join("win-tasks").join(format!(
                "{LEGACY_OS_SCHEDULER_MANAGED_PREFIX}{}.xml",
                sanitize_schedule_task_token(task_id)
            ));
            let _ = std::fs::remove_file(legacy_xml);
            Ok(())
        }
        #[cfg(target_os = "macos")]
        {
            let label = os_task_id
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| macos_launchd_label(task_id));
            // SAFETY: getuid takes no arguments and cannot fail.
            let uid = unsafe { libc::getuid() };
            let args = build_macos_launchctl_bootout_args(uid, &label);
            let _ = std::process::Command::new("launchctl").args(&args).output();
            let legacy_label = format!(
                "{LEGACY_MACOS_LABEL_PREFIX}{}",
                sanitize_schedule_task_token(task_id)
            );
            if legacy_label != label {
                let _ = std::process::Command::new("launchctl")
                    .args(build_macos_launchctl_bootout_args(uid, &legacy_label))
                    .output();
            }
            if let Some(home) = ctx.home_dir.as_deref() {
                let _ = std::fs::remove_file(macos_launchd_plist_path(home, task_id));
                let _ = std::fs::remove_file(
                    home.join("Library")
                        .join("LaunchAgents")
                        .join(format!("{legacy_label}.plist")),
                );
            }
            Ok(())
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let _ = os_task_id;
            match self.kind() {
                OsSchedulerKind::LinuxSystemd => {
                    let unit_base = linux_systemd_unit_base(task_id);
                    let legacy_base = format!(
                        "{LEGACY_OS_SCHEDULER_MANAGED_PREFIX}{}",
                        sanitize_schedule_task_token(task_id)
                    );
                    for base in [&unit_base, &legacy_base] {
                        for args in build_linux_systemctl_args(base, false) {
                            let _ = std::process::Command::new("systemctl").args(&args).output();
                        }
                    }
                    if let Some(home) = ctx.home_dir.as_deref() {
                        let unit_dir = linux_systemd_user_dir(home);
                        for base in [&unit_base, &legacy_base] {
                            let _ = std::fs::remove_file(unit_dir.join(format!("{base}.timer")));
                            let _ = std::fs::remove_file(unit_dir.join(format!("{base}.service")));
                        }
                    }
                    Ok(())
                }
                _ => {
                    let existing = read_current_crontab()?;
                    let updated = upsert_crontab_entry(&existing, task_id, None);
                    write_current_crontab(&updated)?;
                    Ok(())
                }
            }
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = (task_id, os_task_id, ctx);
            Ok(())
        }
    }

    fn list_registered_task_tokens(
        &self,
        ctx: &OsSchedulerContext,
    ) -> Result<BTreeSet<String>, String> {
        #[cfg(windows)]
        {
            let mut tokens = BTreeSet::new();
            let xml_dir = ctx.state_dir.join("win-tasks");
            if let Ok(entries) = std::fs::read_dir(&xml_dir) {
                for entry in entries.flatten() {
                    let fname = entry.file_name();
                    let s = fname.to_string_lossy();
                    if let Some(tok) = s
                        .strip_prefix(OS_SCHEDULER_MANAGED_PREFIX)
                        .and_then(|rest| rest.strip_suffix(".xml"))
                    {
                        let task_name = windows_task_name(tok);
                        let args = build_windows_schtasks_query_args(&task_name);
                        if run_hidden_command("schtasks.exe", &args)
                            .is_ok_and(|out| out.status.success())
                        {
                            tokens.insert(tok.to_string());
                        }
                    } else if let Some(tok) = s
                        .strip_prefix(LEGACY_OS_SCHEDULER_MANAGED_PREFIX)
                        .and_then(|rest| rest.strip_suffix(".xml"))
                    {
                        let legacy_name = format!(
                            "{LEGACY_WINDOWS_TASK_FOLDER}{LEGACY_OS_SCHEDULER_MANAGED_PREFIX}{tok}"
                        );
                        let args = build_windows_schtasks_query_args(&legacy_name);
                        if run_hidden_command("schtasks.exe", &args)
                            .is_ok_and(|out| out.status.success())
                        {
                            tokens.insert(tok.to_string());
                        }
                    }
                }
            }
            Ok(tokens)
        }
        #[cfg(target_os = "macos")]
        {
            let mut tokens = BTreeSet::new();
            if let Some(home) = ctx.home_dir.as_deref() {
                let dir = home.join("Library").join("LaunchAgents");
                if let Ok(entries) = std::fs::read_dir(dir) {
                    for entry in entries.flatten() {
                        let fname = entry.file_name();
                        let s = fname.to_string_lossy();
                        if let Some(tok) = s
                            .strip_prefix(MACOS_LABEL_PREFIX)
                            .or_else(|| s.strip_prefix(LEGACY_MACOS_LABEL_PREFIX))
                            .and_then(|rest| rest.strip_suffix(".plist"))
                        {
                            tokens.insert(tok.to_string());
                        }
                    }
                }
            }
            Ok(tokens)
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            match self.kind() {
                OsSchedulerKind::LinuxSystemd => {
                    let mut tokens = BTreeSet::new();
                    if let Some(home) = ctx.home_dir.as_deref() {
                        let dir = linux_systemd_user_dir(home);
                        if let Ok(entries) = std::fs::read_dir(dir) {
                            for entry in entries.flatten() {
                                let fname = entry.file_name();
                                let s = fname.to_string_lossy();
                                if let Some(tok) = s
                                    .strip_prefix(OS_SCHEDULER_MANAGED_PREFIX)
                                    .or_else(|| s.strip_prefix(LEGACY_OS_SCHEDULER_MANAGED_PREFIX))
                                    .and_then(|rest| rest.strip_suffix(".timer"))
                                {
                                    tokens.insert(tok.to_string());
                                }
                            }
                        }
                    }
                    Ok(tokens)
                }
                _ => {
                    let existing = read_current_crontab()?;
                    Ok(list_managed_crontab_task_ids(&existing))
                }
            }
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = ctx;
            Ok(BTreeSet::new())
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn read_current_crontab() -> Result<String, String> {
    let out = std::process::Command::new("crontab")
        .arg("-l")
        .output()
        .map_err(|err| format!("执行 crontab -l 失败：{err}"))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let stderr = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
    if stderr.contains("no crontab for") {
        Ok(String::new())
    } else {
        Err(format!("crontab -l 失败：{}", stderr.trim()))
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn write_current_crontab(content: &str) -> Result<(), String> {
    use std::io::Write as _;
    let mut child = std::process::Command::new("crontab")
        .arg("-")
        .stdin(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|err| format!("启动 crontab - 失败：{err}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(content.as_bytes())
            .map_err(|err| format!("写入 crontab 失败：{err}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|err| format!("等待 crontab 完成失败：{err}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("写入 crontab 失败：{}", stderr.trim()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::HarnessKind;
    use crate::schedule::local_civil_to_epoch_ms;

    const UTC8: i32 = 8 * 60;

    fn sample_task(id: &str, spec: ScheduleSpec) -> ScheduledTaskRecord {
        ScheduledTaskRecord {
            id: id.into(),
            workspace_id: "ws-1".into(),
            name: "每日代码巡检 & <报告>".into(),
            prompt: "检查仓库状态".into(),
            harness: HarnessKind::Codex,
            model_id: None,
            thinking_level: None,
            permission_mode: None,
            spec,
            enabled: true,
            next_run_at_ms: None,
            last_run_id: None,
            last_thread_id: None,
            last_run_status: None,
            last_run_at_ms: None,
            last_finished_at_ms: None,
            last_error: None,
            last_result_summary: None,
            consecutive_failures: 0,
            os_scheduler_backend: OsSchedulerKind::None,
            os_scheduler_task_id: None,
            os_sync_state: OsSyncState::Pending,
            os_sync_error: None,
            os_synced_at_ms: None,
            created_at_ms: 1_770_000_000_000,
            updated_at_ms: 1_770_000_000_000,
        }
    }

    #[test]
    fn windows_task_xml_and_schtasks_args_cover_daily_weekly_interval_and_once() {
        let now = local_civil_to_epoch_ms(2026, 12, 25, 8, 0, UTC8);
        let cli = Path::new(r"C:\Program Files\Pocket4D\p4d-cli.exe");
        let db = Path::new(r"C:\Users\alice\AppData\Local\p4d\workbench.db");

        // Daily
        let daily_task = sample_task("sched-daily-1", ScheduleSpec::Daily { hour: 9, minute: 15 });
        let xml = build_windows_task_xml(&daily_task, cli, db, now, UTC8).unwrap();
        assert!(xml.contains("<ScheduleByDay>"));
        assert!(xml.contains("<StartBoundary>2026-12-25T09:15:00</StartBoundary>"));
        assert!(xml.contains("&amp; &lt;报告&gt;"));
        assert!(xml.contains("schedule trigger --task-id &quot;sched-daily-1&quot;"));
        assert!(xml.contains("<StartWhenAvailable>true</StartWhenAvailable>"));
        assert!(xml.contains("<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>"));

        let task_name = windows_task_name(&daily_task.id);
        assert_eq!(task_name, r"\Pocket4D\p4d-schedule-sched-daily-1");
        let xml_path = windows_task_xml_path(Path::new(r"C:\state"), &daily_task.id);
        let create_args = build_windows_schtasks_create_args(&task_name, &xml_path);
        assert_eq!(create_args[0], "/Create");
        assert_eq!(create_args[1], "/TN");
        assert_eq!(create_args[2], task_name);
        assert_eq!(create_args[3], "/XML");
        assert_eq!(create_args[5], "/F");
        assert_eq!(
            build_windows_schtasks_delete_args(&task_name),
            vec!["/Delete", "/TN", &task_name, "/F"]
        );

        // Weekly
        let weekly_task = sample_task(
            "sched-weekly-2",
            ScheduleSpec::Weekly {
                weekdays: vec![ScheduleWeekday::Mon, ScheduleWeekday::Fri],
                hour: 10,
                minute: 30,
            },
        );
        let wxml = build_windows_task_xml(&weekly_task, cli, db, now, UTC8).unwrap();
        assert!(wxml.contains("<ScheduleByWeek>"));
        assert!(wxml.contains("<Monday />"));
        assert!(wxml.contains("<Friday />"));

        // Interval
        let int_task = sample_task(
            "sched-int-3",
            ScheduleSpec::Interval { every_minutes: 30 },
        );
        let ixml = build_windows_task_xml(&int_task, cli, db, now, UTC8).unwrap();
        assert!(ixml.contains("<TimeTrigger>"));
        assert!(ixml.contains("<Interval>PT30M</Interval>"));

        // Once
        let once_ms = local_civil_to_epoch_ms(2026, 12, 31, 23, 45, UTC8);
        let once_task = sample_task("sched-once-4", ScheduleSpec::Once { run_at_ms: once_ms });
        let oxml = build_windows_task_xml(&once_task, cli, db, now, UTC8).unwrap();
        assert!(oxml.contains("<StartBoundary>2026-12-31T23:45:00</StartBoundary>"));
    }

    #[test]
    fn macos_launchd_plist_and_launchctl_args_generation() {
        let cli = Path::new("/Applications/Pocket4D.app/Contents/MacOS/p4d-cli");
        let db = Path::new("/Users/alice/Library/Application Support/p4d/workbench.db");
        let logs = Path::new("/Users/alice/Library/Application Support/p4d/schedules/logs");

        let weekly = sample_task(
            "sched-mac-1",
            ScheduleSpec::Weekly {
                weekdays: vec![ScheduleWeekday::Mon, ScheduleWeekday::Wed],
                hour: 9,
                minute: 0,
            },
        );
        let plist = build_macos_launchd_plist(&weekly, cli, db, logs, UTC8).unwrap();
        assert!(plist.contains("<string>com.pocket4d.schedule.sched-mac-1</string>"));
        assert!(plist.contains("<string>schedule</string>"));
        assert!(plist.contains("<string>trigger</string>"));
        assert!(plist.contains("<string>sched-mac-1</string>"));
        assert!(plist.contains("<key>StartCalendarInterval</key>"));
        assert!(plist.contains("<key>Weekday</key>\n      <integer>1</integer>"));
        assert!(plist.contains("<key>Weekday</key>\n      <integer>3</integer>"));
        assert!(plist.contains("<key>RunAtLoad</key>\n  <false/>"));

        let interval = sample_task("sched-mac-2", ScheduleSpec::Interval { every_minutes: 15 });
        let iplist = build_macos_launchd_plist(&interval, cli, db, logs, UTC8).unwrap();
        assert!(iplist.contains("<key>StartInterval</key>\n  <integer>900</integer>"));

        let expected_posix_plist =
            "/Users/alice/Library/LaunchAgents/com.pocket4d.schedule.sched-mac-1.plist";
        let plist_path = macos_launchd_plist_path(Path::new("/Users/alice"), "sched-mac-1");
        assert_eq!(plist_path, PathBuf::from(expected_posix_plist));
        assert_eq!(
            build_macos_launchctl_bootstrap_args(501, Path::new(expected_posix_plist)),
            vec!["bootstrap", "gui/501", expected_posix_plist]
        );
        assert_eq!(
            build_macos_launchctl_bootout_args(501, &macos_launchd_label("sched-mac-1")),
            vec!["bootout", "gui/501/com.pocket4d.schedule.sched-mac-1"]
        );
    }

    #[test]
    fn linux_systemd_units_and_crontab_fallback_generation_and_isolation() {
        let cli = Path::new("/usr/local/bin/p4d-cli");
        let db = Path::new("/home/alice/.local/share/p4d/workbench.db");

        let task = sample_task(
            "sched-lin-1",
            ScheduleSpec::Weekly {
                weekdays: vec![ScheduleWeekday::Mon, ScheduleWeekday::Thu],
                hour: 8,
                minute: 30,
            },
        );
        let svc = build_linux_systemd_service(&task, cli, db).unwrap();
        assert!(svc.contains("Type=oneshot"));
        assert!(svc.contains("ExecStart=\"/usr/local/bin/p4d-cli\" schedule trigger --task-id \"sched-lin-1\""));

        let timer = build_linux_systemd_timer(&task, UTC8).unwrap();
        assert!(timer.contains("OnCalendar=Mon,Thu *-*-* 08:30:00"));
        assert!(timer.contains("Persistent=true"));
        assert!(timer.contains("Unit=p4d-schedule-sched-lin-1.service"));

        let enable_cmds = build_linux_systemctl_args("p4d-schedule-sched-lin-1", true);
        assert_eq!(enable_cmds.len(), 2);
        assert_eq!(enable_cmds[0], vec!["--user", "daemon-reload"]);
        assert_eq!(
            enable_cmds[1],
            vec!["--user", "enable", "--now", "p4d-schedule-sched-lin-1.timer"]
        );

        // Crontab fallback & non-destructive upsert/delete preserving unrelated entries
        // (and upgrading legacy `# sb-schedule:` entries cleanly).
        let cron_line = build_linux_crontab_line(&task, cli, db, UTC8).unwrap();
        assert!(cron_line.starts_with("30 8 * * 1,4 "));
        assert!(cron_line.ends_with("# p4d-schedule:sched-lin-1"));

        let existing = "0 3 * * * /usr/bin/backup.sh\n15 9 * * * '/old' # sb-schedule:sched-lin-1\n";
        let updated = upsert_crontab_entry(existing, "sched-lin-1", Some(&cron_line));
        assert!(updated.contains("0 3 * * * /usr/bin/backup.sh"));
        assert!(updated.contains(&cron_line));
        assert!(!updated.contains("/old"));
        assert_eq!(
            list_managed_crontab_task_ids(&updated),
            BTreeSet::from(["sched-lin-1".to_string()])
        );

        let removed = upsert_crontab_entry(&updated, "sched-lin-1", None);
        assert!(removed.contains("0 3 * * * /usr/bin/backup.sh"));
        assert!(list_managed_crontab_task_ids(&removed).is_empty());
    }

    #[test]
    fn wo_159_r1_windows_monthly_cron_native_xml_and_dense_cron_rearm() {
        let now = local_civil_to_epoch_ms(2026, 12, 25, 9, 0, UTC8);
        let cli = Path::new(r"C:\Program Files\Pocket4D\p4d-cli.exe");
        let db_path = Path::new(r"C:\Users\alice\workbench.db");

        // Monthly cron `0 9 1 * *` uses native `<ScheduleByMonth>` and does NOT need per-run re-arm.
        let monthly = sample_task(
            "sched-monthly",
            ScheduleSpec::Cron {
                expr: "0 9 1 * *".into(),
            },
        );
        assert!(!schedule_spec_requires_os_rearm(
            &monthly.spec,
            OsSchedulerKind::WindowsSchtasks
        ));
        let mxml = build_windows_task_xml(&monthly, cli, db_path, now, UTC8).unwrap();
        assert!(mxml.contains("<ScheduleByMonth>"));
        assert!(mxml.contains("<Day>1</Day>"));
        assert!(mxml.contains("<January />"));
        assert!(mxml.contains("<December />"));

        // Dense cron `*/15 9-17 * * *` (36 pairs -> native <=48); `*/5 9-17 * * *` (108 pairs >48)
        // requires per-trigger OS re-arm so it NEVER stops silently after the first trigger.
        let dense = sample_task(
            "sched-dense",
            ScheduleSpec::Cron {
                expr: "*/5 9-17 * * *".into(),
            },
        );
        assert!(schedule_spec_requires_os_rearm(
            &dense.spec,
            OsSchedulerKind::WindowsSchtasks
        ));
        let xml1 = build_windows_task_xml(&dense, cli, db_path, now, UTC8).unwrap();
        assert!(xml1.contains("<StartBoundary>2026-12-25T09:05:00</StartBoundary>"));
        let after_first_fire = local_civil_to_epoch_ms(2026, 12, 25, 9, 5, UTC8);
        let xml2 = build_windows_task_xml(&dense, cli, db_path, after_first_fire, UTC8).unwrap();
        assert!(xml2.contains("<StartBoundary>2026-12-25T09:10:00</StartBoundary>"));
    }

    #[test]
    fn wo_159_r1_macos_vixie_or_crontab_non_dividing_interval_and_escaping() {
        let now = local_civil_to_epoch_ms(2026, 12, 25, 8, 0, UTC8);
        let cli = Path::new("/usr/local/bin/p4d-cli");
        let db_path = Path::new("/home/alice/100%dir/workbench.db");
        let logs = Path::new("/tmp/logs");

        // macOS launchd Vixie Cron OR semantics (`0 9 1 * 1`: 1st of month OR Mondays)
        let or_cron = sample_task(
            "sched-mac-or",
            ScheduleSpec::Cron {
                expr: "0 9 1 * 1".into(),
            },
        );
        let plist = build_macos_launchd_plist(&or_cron, cli, db_path, logs, UTC8).unwrap();
        // Must have a Day-only dict AND a Weekday-only dict, NOT a combined Day+Weekday dict.
        assert!(plist.contains("<key>Day</key>\n      <integer>1</integer>\n      <key>Hour</key>"));
        assert!(
            plist.contains("<key>Weekday</key>\n      <integer>1</integer>\n      <key>Hour</key>")
        );
        assert!(!plist.contains("<key>Day</key>\n      <integer>1</integer>\n      <key>Weekday</key>"));

        // Linux crontab non-dividing interval (90m) must require re-arm & emit exact next time (09:30)
        // instead of silently collapsing into daily `0 0 */1 * *`.
        let mut int90 = sample_task("sched-lin-90", ScheduleSpec::Interval { every_minutes: 90 });
        int90.next_run_at_ms = Some(now + 90 * 60_000);
        assert!(schedule_spec_requires_os_rearm(
            &int90.spec,
            OsSchedulerKind::LinuxCrontab
        ));
        let line90 = build_linux_crontab_line(&int90, cli, db_path, UTC8).unwrap();
        assert!(line90.starts_with("30 9 25 12 * "));
        assert!(!line90.starts_with("0 0 */1"));

        // Exact divisor interval (30m) does NOT need re-arm.
        assert!(!schedule_spec_requires_os_rearm(
            &ScheduleSpec::Interval { every_minutes: 30 },
            OsSchedulerKind::LinuxCrontab
        ));

        // systemd `%` escaping & Draft ID validation
        let svc = build_linux_systemd_service(&int90, cli, db_path).unwrap();
        assert!(svc.contains("100%%dir/workbench.db"));
        assert!(crate::schedule::is_valid_schedule_task_id("sched-ok_123"));
        assert!(!crate::schedule::is_valid_schedule_task_id("bad id with space"));
        assert!(!crate::schedule::is_valid_schedule_task_id("bad%id"));
        assert!(!crate::schedule::is_valid_schedule_task_id("bad\"quote"));
    }

    #[test]
    fn wo_159_r2_macos_launchd_never_rearms_or_bootouts_during_trigger() {
        use crate::schedule::ScheduledTaskDraft;

        struct PanicOnMutateMacosDriver;
        impl OsSchedulerDriver for PanicOnMutateMacosDriver {
            fn kind(&self) -> OsSchedulerKind {
                OsSchedulerKind::MacosLaunchd
            }

            fn register_or_update(
                &self,
                _task: &ScheduledTaskRecord,
                _ctx: &OsSchedulerContext,
            ) -> Result<String, String> {
                panic!("macOS launchd must NEVER call bootout/bootstrap during a triggered run");
            }

            fn remove(
                &self,
                _task_id: &str,
                _os_task_id: Option<&str>,
                _ctx: &OsSchedulerContext,
            ) -> Result<(), String> {
                panic!("macOS launchd must NEVER call bootout/remove during a triggered run");
            }

            fn list_registered_task_tokens(
                &self,
                _ctx: &OsSchedulerContext,
            ) -> Result<BTreeSet<String>, String> {
                Ok(BTreeSet::new())
            }
        }

        // Dense macOS Cron specs (>128 entries) must NEVER request in-trigger re-arm.
        for expr in [
            "*/5 9-17 * * 1-5",
            "*/10 9-17 * * 1-5",
            "0,15,30,45 9-17 * * 1-5",
        ] {
            assert!(
                !schedule_spec_requires_os_rearm(
                    &ScheduleSpec::Cron { expr: expr.into() },
                    OsSchedulerKind::MacosLaunchd,
                ),
                "macOS launchd must not re-arm `{expr}` during trigger"
            );
        }

        let mut db = WorkbenchDb::open_in_memory().expect("open db");
        let t0 = local_civil_to_epoch_ms(2026, 12, 25, 9, 0, UTC8);
        let ws = db
            .open_or_create_project("/Users/alice/work/demo", t0)
            .unwrap();

        db.upsert_scheduled_task_with_tz(
            &ScheduledTaskDraft {
                id: Some("mac-dense-cron".into()),
                workspace_id: ws.id.clone(),
                name: "工作日高频巡检".into(),
                prompt: "检查状态".into(),
                harness: HarnessKind::Codex,
                model_id: None,
                thinking_level: None,
                permission_mode: None,
                spec: ScheduleSpec::Cron {
                    expr: "*/5 9-17 * * 1-5".into(),
                },
                enabled: true,
            },
            t0,
            UTC8,
        )
        .unwrap();
        db.upsert_scheduled_task_with_tz(
            &ScheduledTaskDraft {
                id: Some("mac-once-done".into()),
                workspace_id: ws.id,
                name: "已完成一次性任务".into(),
                prompt: "一次性执行".into(),
                harness: HarnessKind::Codex,
                model_id: None,
                thinking_level: None,
                permission_mode: None,
                spec: ScheduleSpec::Once {
                    run_at_ms: t0 + 60_000,
                },
                enabled: false,
            },
            t0,
            UTC8,
        )
        .unwrap();
        let _ = db.update_scheduled_task_os_sync(
            "mac-once-done",
            OsSchedulerKind::MacosLaunchd,
            Some("com.pocket4d.schedule.mac-once-done"),
            OsSyncState::Synced,
            None,
            t0,
        );

        let ctx = OsSchedulerContext {
            cli_path: PathBuf::from("/usr/local/bin/p4d-cli"),
            db_path: PathBuf::from("/Users/alice/workbench.db"),
            state_dir: PathBuf::from("/Users/alice/schedules"),
            home_dir: Some(PathBuf::from("/Users/alice")),
            now_ms: t0,
            tz_offset_minutes: UTC8,
        };

        // Neither enabled dense Cron nor disabled Once may trigger launchctl bootout in-process.
        assert!(
            !rearm_triggered_task_with_driver(
                &mut db,
                &PanicOnMutateMacosDriver,
                &ctx,
                "mac-dense-cron",
                t0,
            )
            .unwrap()
        );
        assert!(
            !rearm_triggered_task_with_driver(
                &mut db,
                &PanicOnMutateMacosDriver,
                &ctx,
                "mac-once-done",
                t0,
            )
            .unwrap()
        );
    }
}
