//! Settings `Usage` page (`SettingsSection::Usage`, `WO-215`).
//!
//! 1:1 parity with `crates/app/src/settings/pages/usage.rs`:
//! - Strictly reuses [`crate::features::composer::estimate_quota`] and
//!   `build_agy_quota_backcalc_specs` / `build_codex_quota_backcalc_specs` / local reset formatters
//!   (never duplicates quota back-calculation math).
//! - Strictly reuses [`crate::platform_open::{local_now_ymd_hms, unix_secs_to_local_ymd_hms}`]
//!   for host-local calendar bucketing and timestamps (never hard-codes UTC offsets).
//! - Background incremental log scan & SQLite ledger query run off the UI thread with atomic
//!   cancellation when leaving the Usage page or closing the Settings window.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::time::{Duration, Instant};

use nsh_core::prelude::*;
use workbench_core::command::UiCommand;
use workbench_core::harness::pricing::ModelPriceCatalog;
use workbench_core::model::{
    AgyQuotaSnapshot, CodexRateLimitsSnapshot, HarnessKind, QuotaBucket, QuotaPeriodKind,
};
use workbench_core::store::unix_epoch_ms;
use workbench_core::theme::ToolCategory;
use workbench_core::usage_analytics::{
    BucketPrecision::{self, Day, Hour, Month},
    Connection, UsageAgg, UsageBreakdownRow, UsageFilter, UsageQuery, UsageQueryResult,
    UsageScanProgress, ensure_usage_ledger_schema, export_usage_rows_csv, query_usage_analytics,
    scan_local_usage_sources,
};

use crate::config::AutomationConfig;
use crate::contracts::{FeatureCtx, UiIntent};
use crate::features::composer::{
    QuotaBackcalcEstimate, QuotaBackcalcWindowSpec, QuotaWindowUsageSample,
    build_agy_quota_backcalc_specs, build_codex_quota_backcalc_specs, estimate_quota,
    format_codex_reset_local_time, format_iso_reset_local_time,
};
use crate::platform_open::{LocalDateTime, local_now_ymd_hms, unix_secs_to_local_ymd_hms};
use crate::theme::{NshTheme, with_neutral_focus};

use super::SettingsExtraRuntime;

/// Milliseconds per calendar day.
pub const USAGE_DAY_MS: i64 = 86_400_000;

/// Date range presets offered on the Usage page.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum UsagePreset {
    Today,
    #[default]
    Week,
    Thirty,
    ThisMonth,
    All,
    Custom,
}

impl UsagePreset {
    pub const ALL: [Self; 6] = [
        Self::Today,
        Self::Week,
        Self::Thirty,
        Self::ThisMonth,
        Self::All,
        Self::Custom,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Today => "今天",
            Self::Week => "近 7 天",
            Self::Thirty => "近 30 天",
            Self::ThisMonth => "本月",
            Self::All => "全部",
            Self::Custom => "自定义",
        }
    }
}

/// Multi-dimensional breakdown tabs on the Usage page.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum UsageTab {
    #[default]
    Harness,
    Model,
    Project,
    Session,
}

impl UsageTab {
    pub const ALL: [Self; 4] = [Self::Harness, Self::Model, Self::Project, Self::Session];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Harness => "Harness",
            Self::Model => "模型",
            Self::Project => "项目",
            Self::Session => "会话",
        }
    }

    pub fn rows(self, data: &UsageQueryResult) -> &[UsageBreakdownRow] {
        match self {
            Self::Harness => &data.by_harness,
            Self::Model => &data.by_model,
            Self::Project => &data.by_project,
            Self::Session => &data.top_sessions,
        }
    }

    pub fn selected(self, filter: &UsageFilter) -> Option<&str> {
        match self {
            Self::Harness => filter.harness.as_deref(),
            Self::Model => filter.model.as_deref(),
            Self::Project => filter.project.as_deref(),
            Self::Session => None,
        }
    }
}

/// Sortable columns for the usage breakdown table.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum UsageSortColumn {
    #[default]
    Cost,
    Tokens,
    Requests,
    Hit,
}

impl UsageSortColumn {
    pub fn value(self, a: &UsageAgg) -> u64 {
        match self {
            Self::Cost => a.cost_micros,
            Self::Tokens => a.total_tokens(),
            Self::Requests => a.requests,
            Self::Hit => u64::from(a.cache_hit_permille()),
        }
    }
}

/// Active sort column and direction for the breakdown table.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct UsageSort {
    pub column: UsageSortColumn,
    pub ascending: bool,
}

impl UsageSort {
    pub fn toggle(&mut self, column: UsageSortColumn) {
        self.ascending = self.column == column && !self.ascending;
        self.column = column;
    }

    pub fn compare(self, a: &UsageAgg, b: &UsageAgg) -> Ordering {
        if self.column == UsageSortColumn::Cost {
            let missing =
                |agg: &UsageAgg| agg.requests > 0 && agg.requests == agg.unpriced_requests;
            let order = missing(a).cmp(&missing(b));
            if order != Ordering::Equal {
                return order;
            }
        }
        let cmp = self.column.value(a).cmp(&self.column.value(b));
        if self.ascending { cmp } else { cmp.reverse() }
    }
}

/// Active user query selection on the Usage page.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct UsageSelection {
    pub preset: UsagePreset,
    pub custom: Option<[i64; 2]>,
    pub manual: Option<BucketPrecision>,
    pub filter: UsageFilter,
}

/// Loaded usage report snapshot for rendering KPIs, stacked bar chart, and breakdown tables.
#[derive(Debug, Clone)]
pub struct UsageReport {
    pub data: UsageQueryResult,
    /// Parallel to `data.by_harness` and `data.buckets`. Single harness uses totals directly.
    pub series: Vec<Vec<UsageAgg>>,
    pub dates: [String; 2],
    pub days: [i64; 2],
    pub span: i64,
    pub precision: BucketPrecision,
    pub updated: String,
}

/// Converts a civil date `(year, month, day)` to days since `1970-01-01` (Howard Hinnant).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let m = i64::from(month);
    let d = i64::from(day);
    let y = year - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Converts days since `1970-01-01` into civil `(year, month, day)`.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32)
}

/// Converts a [`LocalDateTime`] into synthetic local wall-clock seconds since `1970-01-01T00:00:00`.
pub fn local_datetime_to_wall_secs(dt: LocalDateTime) -> i64 {
    let days = days_from_civil(i64::from(dt.year), dt.month, dt.day);
    days.saturating_mul(86_400).saturating_add(
        i64::from(dt.hour) * 3600 + i64::from(dt.minute) * 60 + i64::from(dt.second),
    )
}

/// Resolves the host's local timezone offset in seconds at `unix_secs` strictly via
/// `crate::platform_open::unix_secs_to_local_ymd_hms` (never hard-codes UTC offsets).
pub fn local_tz_offset_secs_at(unix_secs: i64) -> i32 {
    let Some(local_dt) = unix_secs_to_local_ymd_hms(unix_secs) else {
        return 0;
    };
    let wall_secs = local_datetime_to_wall_secs(local_dt);
    let diff = wall_secs.saturating_sub(unix_secs);
    i32::try_from(diff).unwrap_or(0)
}

/// Computes local-wall-clock start-of-month milliseconds from a [`LocalDateTime`].
pub fn local_month_start_wall_ms(dt: LocalDateTime) -> i64 {
    let first_of_month = LocalDateTime {
        year: dt.year,
        month: dt.month,
        day: 1,
        hour: 0,
        minute: 0,
        second: 0,
    };
    local_datetime_to_wall_secs(first_of_month).saturating_mul(1000)
}

/// Formats local-wall-clock milliseconds as `YYYY-MM-DD`.
pub fn format_local_ymd_from_wall_ms(wall_ms: i64) -> String {
    let days = wall_ms.div_euclid(USAGE_DAY_MS);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Formats a [`LocalDateTime`] as `HH:MM:SS`.
pub fn format_local_hms(dt: LocalDateTime) -> String {
    format!("{:02}:{:02}:{:02}", dt.hour, dt.minute, dt.second)
}

/// Computes `[start_wall_ms, end_wall_ms)` in local wall-clock milliseconds.
pub fn compute_usage_range(
    preset: UsagePreset,
    custom: Option<[i64; 2]>,
    now_wall_ms: i64,
    month_start_wall_ms: i64,
    first_wall_ms: i64,
) -> [i64; 2] {
    let today = now_wall_ms.div_euclid(USAGE_DAY_MS) * USAGE_DAY_MS;
    let start = match preset {
        UsagePreset::Today => today,
        UsagePreset::Week => today - 6 * USAGE_DAY_MS,
        UsagePreset::Thirty => today - 29 * USAGE_DAY_MS,
        UsagePreset::ThisMonth => month_start_wall_ms,
        UsagePreset::All => first_wall_ms.min(now_wall_ms).div_euclid(USAGE_DAY_MS) * USAGE_DAY_MS,
        UsagePreset::Custom => {
            let [a, b] = custom.unwrap_or([today - 6 * USAGE_DAY_MS, today]);
            let from = a.min(b).min(today);
            return [
                from,
                (a.max(b) + USAGE_DAY_MS).min(now_wall_ms).max(from + 1),
            ];
        }
    };
    [start, now_wall_ms.max(start + 1)]
}

/// Recommends bucket precision from a range span in milliseconds.
pub const fn recommend_precision(span: i64) -> BucketPrecision {
    if span <= 2 * USAGE_DAY_MS {
        Hour
    } else if span <= 91 * USAGE_DAY_MS {
        Day
    } else {
        Month
    }
}

/// Hourly bucketing is valid up to 31 days inclusive (matching Core `UsageQuery::validate`).
pub const fn hour_precision_allowed(span: i64) -> bool {
    span <= 31 * USAGE_DAY_MS
}

/// Resolves effective bucket precision, automatically falling back when manual `Hour` exceeds 31d.
pub fn resolve_precision(span: i64, manual: Option<BucketPrecision>) -> BucketPrecision {
    manual
        .filter(|p| *p != Hour || hour_precision_allowed(span))
        .unwrap_or_else(|| recommend_precision(span))
}

/// Toggles a drill-down filter for `tab`/`key` and returns the next tab to focus.
pub fn drill_usage_filter(filter: &mut UsageFilter, tab: UsageTab, key: &str) -> UsageTab {
    let remove = tab.selected(filter) == Some(key);
    let value = (!remove).then(|| key.to_owned());
    let next = match tab {
        UsageTab::Harness => {
            filter.harness = value;
            if !remove {
                filter.model = None;
            }
            UsageTab::Model
        }
        UsageTab::Model => {
            filter.model = value;
            UsageTab::Project
        }
        UsageTab::Project => {
            filter.project = value;
            UsageTab::Session
        }
        UsageTab::Session => UsageTab::Session,
    };
    if remove { tab } else { next }
}

/// Cache key matching [`build_agy_quota_backcalc_specs`] in `features::composer`.
pub fn agy_quota_backcalc_key(bucket: &QuotaBucket) -> String {
    format!("agy:{}:{}:{}", bucket.group_order, bucket.id, bucket.window)
}

/// Cache key matching [`build_codex_quota_backcalc_specs`] in `features::composer`.
pub fn codex_quota_backcalc_key(role: &str) -> String {
    format!("codex:{role}")
}

/// Classifies a Codex rate-limit window into `FiveHour` or `Weekly` based on its duration.
pub const fn classify_codex_window_period(
    window_duration_mins: Option<u64>,
    is_secondary: bool,
) -> QuotaPeriodKind {
    match window_duration_mins {
        Some(mins) if mins <= 360 => QuotaPeriodKind::FiveHour,
        Some(mins) if mins >= 1440 => QuotaPeriodKind::Weekly,
        Some(_) => QuotaPeriodKind::Unknown,
        None => {
            if is_secondary {
                QuotaPeriodKind::Weekly
            } else {
                QuotaPeriodKind::FiveHour
            }
        }
    }
}

/// One back-calculated 5h or weekly account quota row shown on the Settings Usage page.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageQuotaBackcalcRow {
    pub account_label: String,
    pub window_period: QuotaPeriodKind,
    pub window_label: String,
    pub reset_label: String,
    pub used_percent: u8,
    pub remaining_percent: u8,
    pub spent_usd: f64,
    pub tokens: u64,
    pub estimate: Option<QuotaBackcalcEstimate>,
}

/// Aggregated 5h & weekly quota back-calculation summary for the Settings Usage page.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UsageQuotaBackcalcSummary {
    pub five_hour_rows: Vec<UsageQuotaBackcalcRow>,
    pub weekly_rows: Vec<UsageQuotaBackcalcRow>,
    pub has_any_account_snapshot: bool,
}

/// Projects `AgyQuotaSnapshot` + `CodexRateLimitsSnapshot` + locally queried window spend samples
/// into 5h and weekly back-calculation rows strictly reusing `features::composer::estimate_quota`
/// and `format_codex_reset_local_time` / `format_iso_reset_local_time`.
pub fn compute_usage_quota_backcalc_summary(
    agy_quota: Option<&AgyQuotaSnapshot>,
    codex_rate_limits: Option<&CodexRateLimitsSnapshot>,
    samples: &BTreeMap<String, QuotaWindowUsageSample>,
    now_unix_secs: i64,
) -> UsageQuotaBackcalcSummary {
    let mut summary = UsageQuotaBackcalcSummary::default();

    if let Some(snap) = codex_rate_limits.filter(|s| !s.is_empty()) {
        summary.has_any_account_snapshot = true;
        let account_label = snap
            .plan_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|plan| format!("Codex · {plan}"))
            .unwrap_or_else(|| "Codex".to_owned());
        for (role, win_opt, is_secondary) in [
            ("primary", snap.primary.as_ref(), false),
            ("secondary", snap.secondary.as_ref(), true),
        ] {
            let Some(win) = win_opt else {
                continue;
            };
            let Some(used_raw) = win.used_percent else {
                continue;
            };
            let used_percent = used_raw.min(100);
            let remaining_percent = 100u8.saturating_sub(used_percent);
            let period = classify_codex_window_period(win.window_duration_mins, is_secondary);
            let window_label = match period {
                QuotaPeriodKind::FiveHour => "5h 窗口".to_owned(),
                QuotaPeriodKind::Weekly => "周窗口 (7d)".to_owned(),
                QuotaPeriodKind::Unknown => win
                    .window_duration_mins
                    .map(|m| format!("{m}m 窗口"))
                    .unwrap_or_else(|| "配额窗口".to_owned()),
            };
            let reset_label = format_codex_reset_local_time(win.resets_at, now_unix_secs);
            let sample = samples
                .get(&codex_quota_backcalc_key(role))
                .copied()
                .unwrap_or_default();
            let estimate = estimate_quota(
                f64::from(used_percent),
                f64::from(remaining_percent),
                sample.cost_usd(),
                sample.tokens,
            );
            let row = UsageQuotaBackcalcRow {
                account_label: account_label.clone(),
                window_period: period,
                window_label,
                reset_label,
                used_percent,
                remaining_percent,
                spent_usd: sample.cost_usd(),
                tokens: sample.tokens,
                estimate,
            };
            if period == QuotaPeriodKind::Weekly
                || (period == QuotaPeriodKind::Unknown && is_secondary)
            {
                summary.weekly_rows.push(row);
            } else {
                summary.five_hour_rows.push(row);
            }
        }
    }

    if let Some(snap) = agy_quota.filter(|s| !s.buckets.is_empty()) {
        summary.has_any_account_snapshot = true;
        for bucket in &snap.buckets {
            let group = bucket
                .localized_group_name()
                .unwrap_or_else(|| "默认分组".to_owned());
            let sample = samples
                .get(&agy_quota_backcalc_key(bucket))
                .copied()
                .unwrap_or_default();
            let estimate = estimate_quota(
                f64::from(bucket.used_percent),
                f64::from(bucket.remaining_percent),
                sample.cost_usd(),
                sample.tokens,
            );
            let reset_label =
                format_iso_reset_local_time(bucket.reset_time.as_deref(), now_unix_secs);
            let row = UsageQuotaBackcalcRow {
                account_label: format!("agy · {group}"),
                window_period: bucket.period,
                window_label: bucket.window_display_label(),
                reset_label,
                used_percent: bucket.used_percent,
                remaining_percent: bucket.remaining_percent,
                spent_usd: sample.cost_usd(),
                tokens: sample.tokens,
                estimate,
            };
            if bucket.period == QuotaPeriodKind::Weekly {
                summary.weekly_rows.push(row);
            } else {
                summary.five_hour_rows.push(row);
            }
        }
    }

    summary
}

/// Queries local usage spend inside every active quota window using `build_*_quota_backcalc_specs`.
pub fn query_quota_samples_in_conn(
    conn: &Connection,
    agy_quota: Option<&AgyQuotaSnapshot>,
    codex_rate_limits: Option<&CodexRateLimitsSnapshot>,
    now_ms: i64,
) -> BTreeMap<String, QuotaWindowUsageSample> {
    let mut specs: Vec<QuotaBackcalcWindowSpec> = Vec::new();
    if let Some(snap) = agy_quota {
        specs.extend(build_agy_quota_backcalc_specs(snap, now_ms));
    }
    if let Some(snap) = codex_rate_limits {
        specs.extend(build_codex_quota_backcalc_specs(snap, now_ms));
    }
    let mut out = BTreeMap::new();
    if specs.is_empty() {
        return out;
    }
    let mut report_cache: BTreeMap<(HarnessKind, i64, i64), UsageQueryResult> = BTreeMap::new();
    for spec in &specs {
        let range_key = (spec.harness, spec.start_ms, spec.end_ms);
        if !report_cache.contains_key(&range_key) {
            let query = UsageQuery {
                start_ms: spec.start_ms,
                end_ms: spec.end_ms,
                tz_offset_secs: 0,
                precision: Day,
                filter: UsageFilter {
                    machine: None,
                    harness: Some(spec.harness.code().to_owned()),
                    model: None,
                    project: None,
                },
            };
            let Ok(fetched) = query_usage_analytics(conn, &query, now_ms) else {
                continue;
            };
            report_cache.insert(range_key, fetched);
        }
        let Some(report) = report_cache.get(&range_key) else {
            continue;
        };
        let mut cost_micros: u64 = 0;
        let mut tokens: u64 = 0;
        for row in &report.by_model {
            if spec.model_family.matches_model(&row.key) {
                cost_micros = cost_micros.saturating_add(row.agg.cost_micros);
                tokens = tokens.saturating_add(row.agg.total_tokens());
            }
        }
        out.insert(
            spec.cache_key.clone(),
            QuotaWindowUsageSample {
                cost_micros,
                tokens,
            },
        );
    }
    out
}

/// Loads one consistent usage analytics snapshot from `conn` using `platform_open`'s local clock.
pub fn load_usage_report_from_conn(
    conn: &mut Connection,
    selection: UsageSelection,
    now_ms: i64,
) -> Result<UsageReport, String> {
    let now_secs = now_ms.div_euclid(1000);
    let local_now = unix_secs_to_local_ymd_hms(now_secs).unwrap_or_else(local_now_ymd_hms);
    let offset_secs = local_tz_offset_secs_at(now_secs);
    let offset_ms = i64::from(offset_secs).saturating_mul(1000);
    let month_wall_ms = local_month_start_wall_ms(local_now);
    let updated = format_local_hms(local_now);

    let tx = conn.transaction().map_err(|e| e.to_string())?;
    let first: Option<i64> = tx
        .query_row("SELECT min(ts_ms) FROM usage_events", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    let [start_wall, end_wall] = compute_usage_range(
        selection.preset,
        selection.custom,
        now_ms.saturating_add(offset_ms),
        month_wall_ms,
        first.unwrap_or(now_ms).saturating_add(offset_ms),
    );
    let span = end_wall.saturating_sub(start_wall).max(1);
    let precision = resolve_precision(span, selection.manual);
    let mut query = UsageQuery {
        start_ms: start_wall.saturating_sub(offset_ms),
        end_ms: end_wall.saturating_sub(offset_ms),
        tz_offset_secs: offset_secs,
        precision,
        filter: selection.filter,
    };
    let dates = [
        format_local_ymd_from_wall_ms(start_wall),
        format_local_ymd_from_wall_ms(end_wall.saturating_sub(1)),
    ];
    let mut data = query_usage_analytics(&tx, &query, now_ms)?;
    if selection.preset == UsagePreset::All {
        data.previous = None;
    } else if selection.preset == UsagePreset::Today {
        let mut yesterday = query.clone();
        yesterday.start_ms -= USAGE_DAY_MS;
        yesterday.end_ms -= USAGE_DAY_MS;
        data.previous = Some(query_usage_analytics(&tx, &yesterday, now_ms)?.totals);
    }
    let mut series = Vec::new();
    if data.by_harness.len() > 1 {
        for row in &data.by_harness {
            query.filter.harness = Some(row.key.clone());
            let buckets = query_usage_analytics(&tx, &query, now_ms)?.buckets;
            series.push(buckets.into_iter().map(|b| b.agg).collect());
        }
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(UsageReport {
        data,
        series,
        dates,
        days: [
            start_wall,
            end_wall.saturating_sub(1).div_euclid(USAGE_DAY_MS) * USAGE_DAY_MS,
        ],
        span,
        precision,
        updated,
    })
}

fn open_usage_ledger() -> Result<Connection, String> {
    let path = AutomationConfig::from_args()
        .resolved_db_path()
        .ok_or_else(|| "回放模式未启用本地用量数据库".to_owned())?;
    let conn = Connection::open(path).map_err(|e| e.to_string())?;
    conn.execute_batch("PRAGMA foreign_keys=ON;")
        .map_err(|e| e.to_string())?;
    ensure_usage_ledger_schema(&conn).map_err(|e| e.to_string())?;
    Ok(conn)
}

fn resolve_export_dir() -> Result<PathBuf, String> {
    let home = {
        #[cfg(windows)]
        {
            std::env::var_os("USERPROFILE").map(PathBuf::from)
        }
        #[cfg(not(windows))]
        {
            std::env::var_os("HOME").map(PathBuf::from)
        }
    }
    .unwrap_or_else(std::env::temp_dir);
    [home.join("Downloads"), home.join("Desktop"), home]
        .into_iter()
        .find(|dir| dir.is_dir())
        .ok_or_else(|| "未找到导出目录".to_owned())
}

/// Exports the active breakdown tab rows as a CSV file into Downloads/Desktop/Home.
pub fn export_usage_csv_to_disk(
    report: &UsageReport,
    tab: UsageTab,
    sort: UsageSort,
) -> Result<String, String> {
    let dir = resolve_export_dir()?;
    let path = dir.join(format!(
        "sb-usage-{}-{}_{}-{}.csv",
        tab.label(),
        report.dates[0],
        report.dates[1],
        unix_epoch_ms()
    ));
    let mut rows = tab.rows(&report.data).to_vec();
    rows.sort_by(|a, b| sort.compare(&a.agg, &b.agg));
    let csv = export_usage_rows_csv(&rows, tab.label());
    std::fs::File::create_new(&path)
        .and_then(|mut f| f.write_all(csv.as_bytes()))
        .map_err(|e| format!("导出失败 · {e}"))?;
    Ok(format!("已导出至 {}", path.display()))
}

/// Formats USD from micro-dollars with honest precision (`<$0.0001`, `$0.0042`, `$1.25`).
pub fn format_usage_usd(micros: u64) -> String {
    let dollars = micros as f64 / 1_000_000.0;
    if micros > 0 && micros < 100 {
        "<$0.0001".to_owned()
    } else if micros > 0 && micros < 10_000 {
        format!("${dollars:.4}")
    } else {
        format!("${dollars:.2}")
    }
}

/// Formats cost for an aggregate, distinguishing zero-request (`—`), all-unpriced (`未定价`),
/// and partially-unpriced (`$1.25*`).
pub fn format_usage_cost(a: &UsageAgg) -> String {
    if a.requests == 0 {
        "—".to_owned()
    } else if a.unpriced_requests == a.requests {
        "未定价".to_owned()
    } else if a.unpriced_requests > 0 {
        format!("{}*", format_usage_usd(a.cost_micros))
    } else {
        format_usage_usd(a.cost_micros)
    }
}

/// Formats large token counts compactly in Chinese units (`万`, `亿`).
pub fn format_usage_compact(n: u64) -> String {
    if n >= 100_000_000 {
        format!("{:.2} 亿", n as f64 / 1e8)
    } else if n >= 10_000 {
        format!("{:.2} 万", n as f64 / 1e4)
    } else {
        n.to_string()
    }
}

/// Formats permille (`0..=1000`) as one-decimal percentage (`94.9%`).
pub fn format_usage_percent(permille: u16) -> String {
    format!("{:.1}%", f32::from(permille) / 10.0)
}

/// Per-store reactive state for the Settings `Usage` page.
#[derive(Default)]
pub struct UsagePageState {
    pub selection: UsageSelection,
    pub report: Option<Arc<UsageReport>>,
    pub quota_samples: BTreeMap<String, QuotaWindowUsageSample>,
    pub tab: UsageTab,
    pub sort: UsageSort,
    pub expanded: bool,
    pub tokens: bool,
    pub stacked: bool,
    pub scanning: bool,
    pub querying: bool,
    pub query_gen: u64,
    pub cancel: Arc<AtomicBool>,
    pub progress: Option<UsageScanProgress>,
    pub new_events: usize,
    pub scan_error: Option<String>,
    pub query_error: Option<String>,
    pub notice: Option<String>,
    /// Tracks whether the Usage page is currently entered (reset on leave/close so re-entering refreshes).
    pub active_in_usage_section: bool,
    /// Set by `CoreEvent` observer on `AgyQuotaUpdated` / `CodexRateLimitsUpdated` / `InitialStateLoaded`.
    pub pending_quota_requery: bool,
    /// Monotonic counter incremented every time `requery_usage_page` runs (including quota-driven requeries).
    pub quota_requery_count: u64,
}

impl UsagePageState {
    /// Cancels any active scan or query when leaving the Usage page or closing Settings.
    pub fn cancel_background_work(&mut self) {
        self.cancel.store(true, AtomicOrdering::Relaxed);
        self.scanning = false;
        self.querying = false;
        self.query_gen = self.query_gen.saturating_add(1);
        self.progress = None;
        self.active_in_usage_section = false;
        self.pending_quota_requery = false;
    }

    pub fn select_row(&mut self, tab: UsageTab, key: &str) {
        self.tab = drill_usage_filter(&mut self.selection.filter, tab, key);
        self.expanded = false;
        self.notice = None;
    }
}

/// Triggers an incremental local usage scan + SQLite query off the UI thread.
pub fn refresh_usage_page(cx: &FeatureCtx, runtime: &Rc<SettingsExtraRuntime>) {
    let already_scanning = runtime.usage.borrow().scanning;
    if already_scanning {
        return;
    }
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut st = runtime.usage.borrow_mut();
        st.active_in_usage_section = true;
        st.pending_quota_requery = false;
        st.scan_error = None;
        st.progress = None;
        st.scanning = true;
        st.cancel = Arc::clone(&cancel);
    }
    runtime.bump_local();
    requery_usage_page(cx, runtime);

    if try_os().is_none() {
        runtime.usage.borrow_mut().scanning = false;
        runtime.bump_local();
        return;
    }

    let (tx_prog, rx_prog) = flume::bounded::<UsageScanProgress>(4);
    let (tx_done, rx_done) = flume::bounded::<Result<usize, String>>(1);
    let cancel_bg = Arc::clone(&cancel);

    std::thread::spawn(move || {
        let result = (|| -> Result<usize, String> {
            let mut conn = open_usage_ledger()?;
            let catalog = ModelPriceCatalog::load_default();
            let mut last = Instant::now();
            let summary = scan_local_usage_sources(&mut conn, &catalog, &cancel_bg, &mut |p| {
                if p.done == 1 || p.done == p.total || last.elapsed() >= Duration::from_millis(120)
                {
                    let _ = tx_prog.try_send(p);
                    last = Instant::now();
                }
            })?;
            Ok(summary.new_events)
        })();
        let _ = tx_done.send(result);
    });

    let cx_scan = cx.clone();
    let rt_scan = Rc::clone(runtime);
    let cancel_chk = cancel;
    spawn(async move {
        while let Ok(p) = rx_prog.recv_async().await {
            if cancel_chk.load(AtomicOrdering::Relaxed) {
                return;
            }
            rt_scan.usage.borrow_mut().progress = Some(p);
            rt_scan.bump_local();
        }
        let outcome = rx_done.recv_async().await;
        if cancel_chk.load(AtomicOrdering::Relaxed) {
            return;
        }
        {
            let mut st = rt_scan.usage.borrow_mut();
            st.scanning = false;
            st.progress = None;
            match outcome {
                Ok(Ok(added)) => st.new_events = added,
                Ok(Err(err)) => st.scan_error = Some(format!("扫描失败 · {err}")),
                Err(_) => st.scan_error = Some("扫描任务意外中断".to_owned()),
            }
        }
        rt_scan.bump_local();
        requery_usage_page(&cx_scan, &rt_scan);
    });
}

/// Runs a single background SQLite query for the current `UsageSelection` + active quota snapshots.
pub fn requery_usage_page(cx: &FeatureCtx, runtime: &Rc<SettingsExtraRuntime>) {
    let (selection, query_gen) = {
        let mut st = runtime.usage.borrow_mut();
        st.query_gen = st.query_gen.saturating_add(1);
        st.quota_requery_count = st.quota_requery_count.saturating_add(1);
        st.pending_quota_requery = false;
        st.query_error = None;
        st.querying = true;
        (st.selection.clone(), st.query_gen)
    };
    let agy_quota = cx.store.model.borrow().agy_quota.clone();
    let codex_rate_limits = cx.store.codex_rate_limits.borrow().clone();
    runtime.bump_local();

    if try_os().is_none() {
        runtime.usage.borrow_mut().querying = false;
        runtime.bump_local();
        return;
    }

    let (tx, rx) = flume::bounded::<
        Result<(UsageReport, BTreeMap<String, QuotaWindowUsageSample>), String>,
    >(1);
    std::thread::spawn(move || {
        let res = (|| {
            let mut conn = open_usage_ledger()?;
            let now = unix_epoch_ms();
            let quota_samples = query_quota_samples_in_conn(
                &conn,
                agy_quota.as_ref(),
                codex_rate_limits.as_ref(),
                now,
            );
            let report = load_usage_report_from_conn(&mut conn, selection, now)?;
            Ok::<_, String>((report, quota_samples))
        })();
        let _ = tx.send(res);
    });

    let rt_q = Rc::clone(runtime);
    spawn(async move {
        let Ok(result) = rx.recv_async().await else {
            return;
        };
        {
            let mut st = rt_q.usage.borrow_mut();
            if st.query_gen != query_gen {
                return;
            }
            st.querying = false;
            match result {
                Ok((report, quota_samples)) => {
                    if st.selection.manual == Some(Hour) && !hour_precision_allowed(report.span) {
                        st.selection.manual = None;
                        st.notice = Some("跨度超过 31 天，已恢复自动精度".to_owned());
                    }
                    if st.selection.preset == UsagePreset::Custom {
                        st.selection.custom = Some(report.days);
                    }
                    st.report = Some(Arc::new(report));
                    st.quota_samples = quota_samples;
                }
                Err(err) => {
                    st.report = None;
                    st.query_error = Some(format!("查询失败 · {err}"));
                }
            }
        }
        rt_q.bump_local();
    });
}

fn export_current_usage_csv(runtime: &Rc<SettingsExtraRuntime>) {
    let (report, tab, sort) = {
        let st = runtime.usage.borrow();
        let Some(ref rep) = st.report else {
            return;
        };
        (Arc::clone(rep), st.tab, st.sort)
    };
    if try_os().is_none() {
        let msg = export_usage_csv_to_disk(&report, tab, sort).unwrap_or_else(|e| e);
        runtime.usage.borrow_mut().notice = Some(msg);
        runtime.bump_local();
        return;
    }
    let (tx, rx) = flume::bounded::<Result<String, String>>(1);
    std::thread::spawn(move || {
        let _ = tx.send(export_usage_csv_to_disk(&report, tab, sort));
    });
    let rt_exp = Rc::clone(runtime);
    spawn(async move {
        if let Ok(res) = rx.recv_async().await {
            rt_exp.usage.borrow_mut().notice = Some(res.unwrap_or_else(|e| e));
            rt_exp.bump_local();
        }
    });
}

/// Renders the `SettingsSection::Usage` page (`>= 15px` UI typography throughout).
pub fn render_usage_page(
    cx: &FeatureCtx,
    runtime: &Rc<SettingsExtraRuntime>,
    theme: &NshTheme,
) -> AnyElement {
    let _ = cx.store.signals.usage_rev.get();
    let _ = cx.store.signals.settings_rev.get();

    let agy_quota = cx.store.model.borrow().agy_quota.clone();
    let codex_rate_limits = cx.store.codex_rate_limits.borrow().clone();
    let now_unix_secs = unix_epoch_ms().div_euclid(1000);

    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let title_font = px(theme.typo.ui_size.max(15.));

    let (report_opt, query_error, scan_error, notice, querying, quota_samples) = {
        let st = runtime.usage.borrow();
        (
            st.report.clone(),
            st.query_error.clone(),
            st.scan_error.clone(),
            st.notice.clone(),
            st.querying,
            st.quota_samples.clone(),
        )
    };

    let controls_el = render_usage_controls(cx, runtime, theme, ui_font);
    let quota_el = render_quota_backcalc_card(
        cx,
        theme,
        agy_quota.as_ref(),
        codex_rate_limits.as_ref(),
        &quota_samples,
        now_unix_secs,
        ui_font,
        title_font,
    );

    let mut content = view()
        .w_full()
        .p(px(20.))
        .flex()
        .flex_col()
        .gap(px(16.))
        .child(controls_el);

    if let Some(msg) = notice {
        content = content.child(
            view()
                .test_id("usage-notice")
                .px(px(12.))
                .py(px(8.))
                .rounded(theme.r_control)
                .bg(theme.accent_soft)
                .border_1()
                .border_color(theme.brand.opacity(0.35))
                .child(
                    text(SharedString::from(msg))
                        .text_size(ui_font)
                        .text_color(theme.brand),
                ),
        );
    }

    if let Some(err) = query_error.or(scan_error) {
        content = content.child(
            view()
                .test_id("usage-error")
                .px(px(12.))
                .py(px(8.))
                .rounded(theme.r_control)
                .bg(theme.bad.opacity(0.12))
                .border_1()
                .border_color(theme.bad.opacity(0.4))
                .child(
                    text(SharedString::from(err))
                        .text_size(ui_font)
                        .text_color(theme.bad_ink),
                ),
        );
    }

    if let Some(report) = report_opt {
        content = content
            .child(render_usage_kpis(theme, &report, ui_font, title_font))
            .child(quota_el)
            .child(render_usage_chart(
                runtime, theme, &report, ui_font, title_font,
            ))
            .child(render_usage_detail_card(
                cx, runtime, theme, &report, ui_font, title_font,
            ));
    } else if querying {
        content = content.child(quota_el).child(
            usage_card(theme).child(
                text("正在汇总本地用量…")
                    .text_size(ui_font)
                    .text_color(theme.text_muted),
            ),
        );
    } else {
        content = content.child(quota_el).child(
            usage_card(theme).child(
                text("尚未加载本地用量报表，点击上方「刷新」扫描本地日志。")
                    .text_size(ui_font)
                    .text_color(theme.text_muted),
            ),
        );
    }

    scroll()
        .test_id("settings-page-usage")
        .flex_1()
        .w_full()
        .child(content)
        .into_element()
}

fn usage_card(theme: &NshTheme) -> View {
    view()
        .w_full()
        .p(px(14.))
        .rounded(theme.r_dock)
        .bg(theme.panel)
        .border_1()
        .border_color(theme.line)
        .flex()
        .flex_col()
        .gap(px(10.))
}

fn usage_pill_button(
    theme: &NshTheme,
    test_id: &str,
    label: impl Into<String>,
    selected: bool,
    ui_font: Points,
    on_press: impl Fn() + 'static,
) -> AnyElement {
    let hover_bg = theme.hover;
    with_neutral_focus(
        view()
            .test_id(test_id)
            .h(px(32.))
            .px(px(10.))
            .rounded(theme.r_control)
            .cursor_pointer()
            .border_1()
            .border_color(if selected { theme.brand } else { theme.line })
            .bg(if selected {
                theme.accent_soft
            } else {
                theme.inset
            })
            .hover(move |s| s.bg(hover_bg))
            .flex()
            .items_center()
            .justify_center()
            .on_press(on_press)
            .child(
                text(SharedString::from(label.into()))
                    .text_size(ui_font)
                    .text_color(if selected {
                        theme.brand
                    } else {
                        theme.text_muted
                    }),
            ),
        theme,
    )
    .into_element()
}

fn render_usage_controls(
    cx: &FeatureCtx,
    runtime: &Rc<SettingsExtraRuntime>,
    theme: &NshTheme,
    ui_font: Points,
) -> AnyElement {
    let (selection, report, progress, scanning, querying) = {
        let st = runtime.usage.borrow();
        (
            st.selection.clone(),
            st.report.clone(),
            st.progress.clone(),
            st.scanning,
            st.querying,
        )
    };

    let mut presets = view()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(4.));
    for (idx, preset) in UsagePreset::ALL.into_iter().enumerate() {
        let cx_p = cx.clone();
        let rt_p = Rc::clone(runtime);
        presets = presets.child(usage_pill_button(
            theme,
            &format!("usage-range-{idx}"),
            preset.label(),
            selection.preset == preset,
            ui_font,
            move || {
                {
                    let mut st = rt_p.usage.borrow_mut();
                    if preset == UsagePreset::Custom && st.selection.custom.is_none() {
                        st.selection.custom = st.report.as_ref().map(|r| r.days);
                    }
                    st.selection.preset = preset;
                    st.expanded = false;
                    st.notice = None;
                }
                requery_usage_page(&cx_p, &rt_p);
            },
        ));
    }

    let mut precision_row = view()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.))
        .child(text("精度").text_size(ui_font).text_color(theme.text_faint));
    for (idx, (p, label)) in [(Hour, "时"), (Day, "天"), (Month, "月")]
        .into_iter()
        .enumerate()
    {
        let disabled = p == Hour
            && report
                .as_ref()
                .is_some_and(|r| !hour_precision_allowed(r.span));
        let selected = report.as_ref().is_some_and(|r| r.precision == p);
        if disabled {
            precision_row = precision_row.child(
                view()
                    .test_id(&format!("usage-precision-{idx}"))
                    .h(px(32.))
                    .px(px(10.))
                    .rounded(theme.r_control)
                    .bg(theme.inset)
                    .border_1()
                    .border_color(theme.line)
                    .opacity(0.55)
                    .flex()
                    .items_center()
                    .child(text(label).text_size(ui_font).text_color(theme.text_faint)),
            );
        } else {
            let cx_pr = cx.clone();
            let rt_pr = Rc::clone(runtime);
            precision_row = precision_row.child(usage_pill_button(
                theme,
                &format!("usage-precision-{idx}"),
                label,
                selected,
                ui_font,
                move || {
                    {
                        let mut st = rt_pr.usage.borrow_mut();
                        st.selection.manual = st
                            .report
                            .as_ref()
                            .and_then(|r| (recommend_precision(r.span) != p).then_some(p));
                        st.expanded = false;
                        st.notice = None;
                    }
                    requery_usage_page(&cx_pr, &rt_pr);
                },
            ));
        }
    }
    if selection.manual.is_some() {
        let cx_auto = cx.clone();
        let rt_auto = Rc::clone(runtime);
        precision_row = precision_row.child(usage_pill_button(
            theme,
            "usage-auto",
            "恢复自动",
            false,
            ui_font,
            move || {
                {
                    let mut st = rt_auto.usage.borrow_mut();
                    st.selection.manual = None;
                    st.expanded = false;
                    st.notice = None;
                }
                requery_usage_page(&cx_auto, &rt_auto);
            },
        ));
    }

    let status_text = if let Some(ref p) = progress {
        format!("扫描 {}/{}", p.done, p.total)
    } else if scanning {
        "正在读取本地会话".to_owned()
    } else if querying {
        "汇总中…".to_owned()
    } else {
        report
            .as_ref()
            .map_or_else(String::new, |r| format!("更新于 {}", r.updated))
    };

    let rt_csv = Rc::clone(runtime);
    let can_export = report.is_some() && !querying;
    let cx_ref = cx.clone();
    let rt_ref = Rc::clone(runtime);

    let actions = view()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.))
        .child(
            text(SharedString::from(status_text))
                .text_size(ui_font)
                .text_color(theme.text_faint),
        )
        .child(if can_export {
            usage_pill_button(
                theme,
                "usage-csv",
                "导出 CSV",
                false,
                ui_font,
                move || {
                    export_current_usage_csv(&rt_csv);
                },
            )
        } else {
            view()
                .test_id("usage-csv")
                .h(px(32.))
                .px(px(10.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .opacity(0.5)
                .flex()
                .items_center()
                .child(
                    text("导出 CSV")
                        .text_size(ui_font)
                        .text_color(theme.text_faint),
                )
                .into_element()
        })
        .child(usage_pill_button(
            theme,
            "usage-refresh",
            "刷新",
            false,
            ui_font,
            move || {
                refresh_usage_page(&cx_ref, &rt_ref);
            },
        ));

    // Active drill filters + date display / custom range steppers
    let mut filter_row = view()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.));
    for (idx, tab) in UsageTab::ALL.into_iter().enumerate() {
        if let Some(key) = tab.selected(&selection.filter) {
            let display_key = if key.is_empty() { "未知" } else { key };
            let chip_label = format!("{} · {display_key} ×", tab.label());
            let key_owned = key.to_owned();
            let cx_f = cx.clone();
            let rt_f = Rc::clone(runtime);
            filter_row = filter_row.child(usage_pill_button(
                theme,
                &format!("usage-filter-{idx}"),
                chip_label,
                true,
                ui_font,
                move || {
                    {
                        let mut st = rt_f.usage.borrow_mut();
                        let _ = drill_usage_filter(&mut st.selection.filter, tab, &key_owned);
                        st.expanded = false;
                        st.notice = None;
                    }
                    requery_usage_page(&cx_f, &rt_f);
                },
            ));
        }
    }
    if selection.filter != UsageFilter::default() {
        let cx_clr = cx.clone();
        let rt_clr = Rc::clone(runtime);
        filter_row = filter_row.child(usage_pill_button(
            theme,
            "usage-clear",
            "清除筛选",
            false,
            ui_font,
            move || {
                {
                    let mut st = rt_clr.usage.borrow_mut();
                    st.selection.filter = UsageFilter::default();
                    st.expanded = false;
                    st.notice = None;
                }
                requery_usage_page(&cx_clr, &rt_clr);
            },
        ));
    } else {
        filter_row = filter_row.child(
            text("点击明细行可下钻筛选")
                .text_size(ui_font)
                .text_color(theme.text_faint),
        );
    }

    let mut second_row = view()
        .w_full()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(filter_row);

    if let Some(ref rep) = report {
        if selection.preset == UsagePreset::Custom {
            let mut date_controls = view()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.));
            for i in 0..2 {
                let mut field = view().flex().flex_row().items_center().gap(px(4.)).child(
                    text(if i == 0 { "从" } else { "至" })
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                );
                for (j, (delta, label)) in [(-30_i64, "«"), (-1, "−"), (1, "+"), (30, "»")]
                    .into_iter()
                    .enumerate()
                {
                    if j == 2 {
                        field = field.child(
                            text(SharedString::from(rep.dates[i].clone()))
                                .text_size(ui_font)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text),
                        );
                    }
                    let cx_step = cx.clone();
                    let rt_step = Rc::clone(runtime);
                    field = field.child(usage_pill_button(
                        theme,
                        &format!("usage-step-{}", 4 * i + j),
                        label,
                        false,
                        ui_font,
                        move || {
                            {
                                let mut st = rt_step.usage.borrow_mut();
                                if let Some(ref mut days) = st.selection.custom {
                                    days[i] = days[i].saturating_add(delta * USAGE_DAY_MS);
                                    days.sort();
                                }
                                st.expanded = false;
                                st.notice = None;
                            }
                            requery_usage_page(&cx_step, &rt_step);
                        },
                    ));
                }
                date_controls = date_controls.child(field);
            }
            second_row = second_row.child(date_controls);
        } else {
            second_row = second_row.child(
                text(SharedString::from(format!(
                    "{}  –  {}",
                    rep.dates[0], rep.dates[1]
                )))
                .text_size(ui_font)
                .text_color(theme.text_muted),
            );
        }
    }

    usage_card(theme)
        .test_id("usage-controls-card")
        .child(
            view()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(presets)
                .child(precision_row)
                .child(actions),
        )
        .child(second_row)
        .into_element()
}

fn render_usage_kpis(
    theme: &NshTheme,
    report: &UsageReport,
    ui_font: Points,
    title_font: Points,
) -> AnyElement {
    let a = &report.data.totals;
    let priced = a.requests.saturating_sub(a.unpriced_requests);
    let avg = |n: u64, d: u64| {
        n.checked_div(d)
            .map(format_usage_usd)
            .unwrap_or_else(|| "—".to_owned())
    };
    let days = ((report.days[1] - report.days[0]).max(0) / USAGE_DAY_MS + 1) as u64;
    let comparison = match report.data.previous.as_ref() {
        None => "无对比周期".to_owned(),
        Some(prev) if prev.unpriced_requests > 0 || a.unpriced_requests > 0 => {
            "环比不可用".to_owned()
        }
        Some(prev) if prev.cost_micros > 0 => format!(
            "环比 {:+.1}%",
            (a.cost_micros as f64 / prev.cost_micros as f64 - 1.0) * 100.0
        ),
        _ => "上期无费用".to_owned(),
    };

    let daily = if priced > 0 {
        avg(a.cost_micros, days)
    } else {
        "—".to_owned()
    };
    let saved = if priced > 0 {
        format_usage_usd(a.cache_saved_micros)
    } else {
        "—".to_owned()
    };

    let fees_card = view()
        .flex_1()
        .min_w(px(240.))
        .p(px(14.))
        .rounded(theme.r_dock)
        .bg(theme.panel)
        .border_1()
        .border_color(theme.line)
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            view()
                .w_full()
                .flex()
                .flex_row()
                .justify_between()
                .child(
                    text("总费用")
                        .text_size(title_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text),
                )
                .child(
                    text(SharedString::from(comparison))
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                ),
        )
        .child(
            text(SharedString::from(format_usage_cost(a)))
                .text_size(px(28.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text),
        )
        .child(
            text(SharedString::from(if a.unpriced_requests > 0 {
                format!("含 {} 条未定价 · * 仅计已定价请求", a.unpriced_requests)
            } else {
                "按请求估算 · USD".to_owned()
            }))
            .text_size(ui_font)
            .text_color(if a.unpriced_requests > 0 {
                theme.caution_ink
            } else {
                theme.text_muted
            }),
        )
        .child(
            view()
                .w_full()
                .pt(px(8.))
                .border_t_1()
                .border_color(theme.line)
                .flex()
                .flex_row()
                .flex_wrap()
                .justify_between()
                .gap(px(6.))
                .child(
                    text(SharedString::from(format!("缓存节省 ≈ {saved}")))
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                )
                .child(
                    text(SharedString::from(format!("日均 {daily}")))
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                ),
        );

    let total_tokens = a.total_tokens();
    let mut token_bar = view()
        .w_full()
        .h(px(8.))
        .rounded_full()
        .overflow_hidden()
        .bg(theme.inset)
        .flex()
        .flex_row();
    let mut legend_row = view()
        .w_full()
        .pt(px(8.))
        .border_t_1()
        .border_color(theme.line)
        .flex()
        .flex_row()
        .flex_wrap()
        .justify_between()
        .gap(px(8.));

    for (label, count, color) in [
        (
            "未缓存输入",
            a.input_uncached,
            theme.category_color(ToolCategory::Read),
        ),
        (
            "缓存读写",
            a.cache_read + a.cache_write,
            theme.category_color(ToolCategory::Agent).opacity(0.65),
        ),
        ("输出", a.output, theme.brand),
    ] {
        let fraction = (count as f32 / total_tokens.max(1) as f32).clamp(0.0, 1.0);
        token_bar = token_bar.child(view().h_full().w(relative(fraction)).bg(color));
        legend_row = legend_row.child(
            view()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.))
                        .child(view().w(px(8.)).h(px(8.)).rounded_full().bg(color))
                        .child(text(label).text_size(ui_font).text_color(theme.text_muted)),
                )
                .child(
                    text(SharedString::from(format!(
                        "{} · {:.0}%",
                        format_usage_compact(count),
                        fraction * 100.0
                    )))
                    .text_size(ui_font)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text),
                ),
        );
    }

    let tokens_card = view()
        .flex_1()
        .min_w(px(240.))
        .p(px(14.))
        .rounded(theme.r_dock)
        .bg(theme.panel)
        .border_1()
        .border_color(theme.line)
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            text("总 Token")
                .text_size(title_font)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text),
        )
        .child(
            text(SharedString::from(format_usage_compact(total_tokens)))
                .text_size(px(28.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text),
        )
        .child(token_bar)
        .child(legend_row);

    let hit = a.cache_hit_permille();
    let hit_display = if a.input_uncached + a.cache_read == 0 {
        "—".to_owned()
    } else {
        format_usage_percent(hit)
    };
    let hit_card = view()
        .flex_1()
        .min_w(px(240.))
        .p(px(14.))
        .rounded(theme.r_dock)
        .bg(theme.panel)
        .border_1()
        .border_color(theme.line)
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            text("缓存命中率")
                .text_size(title_font)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text),
        )
        .child(
            text(SharedString::from(hit_display))
                .text_size(px(28.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text),
        )
        .child(render_meter_bar(theme, f32::from(hit) / 1000.0, theme.good))
        .child(
            view()
                .w_full()
                .pt(px(8.))
                .border_t_1()
                .border_color(theme.line)
                .flex()
                .flex_row()
                .flex_wrap()
                .justify_between()
                .gap(px(6.))
                .child(
                    text(SharedString::from(format!("{} 次请求", a.requests)))
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                )
                .child(
                    text(SharedString::from(format!(
                        "{} 个活跃会话",
                        a.session_count
                    )))
                    .text_size(ui_font)
                    .text_color(theme.text_muted),
                ),
        )
        .child(
            view()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .justify_between()
                .gap(px(6.))
                .child(
                    text(SharedString::from(format!(
                        "单轮 {} Token",
                        total_tokens
                            .checked_div(a.requests)
                            .map(format_usage_compact)
                            .unwrap_or_else(|| "—".to_owned())
                    )))
                    .text_size(ui_font)
                    .text_color(theme.text_faint),
                )
                .child(
                    text(SharedString::from(format!(
                        "{} {}",
                        if a.unpriced_requests > 0 {
                            "已定价单轮"
                        } else {
                            "单轮费用"
                        },
                        avg(a.cost_micros, priced)
                    )))
                    .text_size(ui_font)
                    .text_color(theme.text_faint),
                ),
        );

    view()
        .test_id("usage-kpis-row")
        .w_full()
        .flex()
        .flex_row()
        .flex_wrap()
        .gap(px(14.))
        .child(fees_card)
        .child(tokens_card)
        .child(hit_card)
        .into_element()
}

#[allow(clippy::too_many_arguments)]
fn render_quota_backcalc_card(
    cx: &FeatureCtx,
    theme: &NshTheme,
    agy_quota: Option<&AgyQuotaSnapshot>,
    codex_rate_limits: Option<&CodexRateLimitsSnapshot>,
    samples: &BTreeMap<String, QuotaWindowUsageSample>,
    now_unix_secs: i64,
    ui_font: Points,
    title_font: Points,
) -> AnyElement {
    let summary =
        compute_usage_quota_backcalc_summary(agy_quota, codex_rate_limits, samples, now_unix_secs);
    let cx_refresh = cx.clone();

    let header = view()
        .w_full()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            view()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    text("账号额度反推（5h 窗口 & 周窗口）")
                        .text_size(title_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text),
                )
                .child(
                    text("复用 WO-208 估算口径：按窗口内本地估算费用与已用百分比反推剩余美元与总美元估值（仅供参考）")
                        .text_size(ui_font)
                        .text_color(theme.text_faint),
                ),
        )
        .child(usage_pill_button(
            theme,
            "usage-refresh-agy-quota",
            "刷新 agy 额度",
            false,
            ui_font,
            move || {
                cx_refresh.dispatch(UiIntent::DispatchCore(Box::new(
                    UiCommand::RefreshAgyQuota { force: true },
                )));
            },
        ));

    let mut panel = usage_card(theme)
        .test_id("usage-quota-backcalc-card")
        .child(header);

    if !summary.has_any_account_snapshot {
        return panel
            .child(
                text("尚未获取到账号 5h / 周额度快照（反推待采样）。发起 Codex 会话或点击右侧「刷新 agy 额度」后将自动展示反推估值。")
                    .text_size(ui_font)
                    .text_color(theme.text_faint),
            )
            .into_element();
    }

    let mut cols = view().w_full().flex().flex_row().flex_wrap().gap(px(12.));

    if !summary.five_hour_rows.is_empty() {
        cols = cols.child(render_quota_bucket_group(
            theme,
            "5h 额度窗口反推",
            "无 5h 额度窗口",
            &summary.five_hour_rows,
            ui_font,
        ));
    }

    cols = cols.child(render_quota_bucket_group(
        theme,
        "周额度窗口反推（7d / weekly）",
        "当前账号无周窗口（7d）",
        &summary.weekly_rows,
        ui_font,
    ));

    panel = panel.child(cols);
    panel.into_element()
}

fn render_quota_bucket_group(
    theme: &NshTheme,
    group_title: &'static str,
    empty_note: &'static str,
    rows: &[UsageQuotaBackcalcRow],
    ui_font: Points,
) -> AnyElement {
    let mut col = view()
        .flex_1()
        .min_w(px(280.))
        .p(px(12.))
        .rounded(theme.r_control)
        .bg(theme.inset)
        .border_1()
        .border_color(theme.line)
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(
            view()
                .w_full()
                .pb(px(6.))
                .border_b_1()
                .border_color(theme.line)
                .child(
                    text(group_title)
                        .text_size(ui_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text),
                ),
        );

    if rows.is_empty() {
        return col
            .child(
                text(empty_note)
                    .text_size(ui_font)
                    .text_color(theme.text_faint),
            )
            .into_element();
    }

    let len = rows.len();
    for (idx, item) in rows.iter().enumerate() {
        let meter_color = if item.used_percent >= 85 {
            theme.bad
        } else if item.used_percent >= 65 {
            theme.caution
        } else {
            theme.brand
        };
        let est_text = item
            .estimate
            .as_ref()
            .map(|e| e.short_label.clone())
            .unwrap_or_else(|| "反推待采样".to_owned());
        let detail_hint = item
            .estimate
            .as_ref()
            .map(|e| e.tooltip_text.clone())
            .unwrap_or_else(|| "当前窗口已用不足 1% 或本地费用低于 $0.01，暂无法反推".to_owned());
        let spent_text = if item.spent_usd >= 0.01 {
            format!("本窗口本地已耗 ${:.2}", item.spent_usd)
        } else {
            "本窗口本地采样 <$0.01".to_owned()
        };

        col = col.child(
            view()
                .w_full()
                .pb(if idx + 1 == len { px(0.) } else { px(8.) })
                .when(idx + 1 < len, |r| r.border_b_1().border_color(theme.line))
                .flex()
                .flex_col()
                .gap(px(5.))
                .child(
                    view()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .justify_between()
                        .gap(px(6.))
                        .child(
                            text(SharedString::from(format!(
                                "{} · {}",
                                item.account_label, item.window_label
                            )))
                            .text_size(ui_font)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text),
                        )
                        .child(
                            text(SharedString::from(format!(
                                "已用 {}% · 剩余 {}%",
                                item.used_percent, item.remaining_percent
                            )))
                            .text_size(ui_font)
                            .text_color(theme.text_muted),
                        ),
                )
                .child(render_meter_bar(
                    theme,
                    f32::from(item.used_percent) / 100.0,
                    meter_color,
                ))
                .child(
                    view()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .justify_between()
                        .gap(px(6.))
                        .child(
                            text(SharedString::from(format!(
                                "{spent_text} · {}",
                                item.reset_label
                            )))
                            .text_size(ui_font)
                            .text_color(theme.text_faint),
                        )
                        .child(
                            text(SharedString::from(est_text))
                                .text_size(ui_font)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if item.estimate.is_some() {
                                    theme.brand
                                } else {
                                    theme.text_faint
                                }),
                        ),
                )
                .child(
                    text(SharedString::from(detail_hint))
                        .text_size(ui_font)
                        .text_color(theme.text_faint),
                ),
        );
    }

    col.into_element()
}

fn harness_bar_color(theme: &NshTheme, key: &str) -> Hsla {
    match key {
        "codex" => theme.category_color(ToolCategory::Exec),
        "agy" => theme.category_color(ToolCategory::Web),
        "pi" => theme.signal_idle,
        _ => theme.brand,
    }
}

fn render_usage_chart(
    runtime: &Rc<SettingsExtraRuntime>,
    theme: &NshTheme,
    report: &UsageReport,
    ui_font: Points,
    title_font: Points,
) -> AnyElement {
    let (show_tokens, stacked) = {
        let st = runtime.usage.borrow();
        (st.tokens, st.stacked)
    };
    let data = &report.data;
    let metric = if show_tokens {
        UsageSortColumn::Tokens
    } else {
        UsageSortColumn::Cost
    };

    let mut legend = view()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.))
        .child(
            text("用量趋势")
                .text_size(title_font)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text),
        );
    if stacked {
        for h in &data.by_harness {
            legend = legend.child(
                view()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        view()
                            .w(px(8.))
                            .h(px(8.))
                            .rounded_full()
                            .bg(harness_bar_color(theme, &h.key)),
                    )
                    .child(
                        text(SharedString::from(h.label.clone()))
                            .text_size(ui_font)
                            .text_color(theme.text_muted),
                    ),
            );
        }
    }
    if data.buckets.last().is_some_and(|b| b.partial) {
        legend = legend.child(
            text("浅色为进行中")
                .text_size(ui_font)
                .text_color(theme.text_faint),
        );
    }

    let mut toggles = view().flex().flex_row().flex_wrap().gap(px(4.));
    for (idx, (label, selected)) in [
        ("费用", !show_tokens),
        ("Token", show_tokens),
        ("总量", !stacked),
        ("按 Harness 堆叠", stacked),
    ]
    .into_iter()
    .enumerate()
    {
        let rt_t = Rc::clone(runtime);
        toggles = toggles.child(usage_pill_button(
            theme,
            &format!("usage-chart-switch-{idx}"),
            label,
            selected,
            ui_font,
            move || {
                {
                    let mut st = rt_t.usage.borrow_mut();
                    if idx < 2 {
                        st.tokens = idx == 1;
                    } else {
                        st.stacked = idx == 3;
                    }
                }
                rt_t.bump_local();
            },
        ));
    }

    let panel = usage_card(theme).test_id("usage-chart-card").child(
        view()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(legend)
            .child(toggles),
    );

    let peak = data
        .buckets
        .iter()
        .map(|b| metric.value(&b.agg))
        .max()
        .unwrap_or(0);
    if peak == 0 {
        let message = if data.totals.requests == 0 {
            "该时间段与筛选条件下没有用量记录"
        } else if !show_tokens && data.totals.unpriced_requests == data.totals.requests {
            "当前请求均未定价，请切换至 Token 查看趋势"
        } else {
            "该时段所选指标为零"
        };
        return panel
            .child(
                view()
                    .w_full()
                    .h(px(140.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        text(message)
                            .text_size(ui_font)
                            .text_color(theme.text_muted),
                    ),
            )
            .into_element();
    }

    let unit = 10_f64.powf(((peak as f64 / 4.0).max(1.0)).log10().floor());
    let step = [1.0_f64, 2.0, 2.5, 5.0, 10.0]
        .into_iter()
        .map(|n| (n * unit).ceil() as u64)
        .find(|&n| n >= peak.div_ceil(4))
        .unwrap_or(peak)
        .max(1);
    let ceiling = step.saturating_mul(4).max(1);

    let mut y_axis = view()
        .w(px(96.))
        .h(px(164.))
        .flex_shrink_0()
        .flex()
        .flex_col()
        .justify_between();
    for i in (0..=4).rev() {
        let tick = step.saturating_mul(i);
        let label = if show_tokens {
            format_usage_compact(tick)
        } else {
            format_usage_usd(tick)
        };
        y_axis = y_axis.child(
            text(SharedString::from(label))
                .text_size(ui_font)
                .text_color(theme.text_faint),
        );
    }

    let n = data.buckets.len();
    let stride = (n / 8).max(1);
    let mut bars_row = view().h(px(194.)).flex().flex_row().items_end().gap(px(4.));

    for (i, b) in data.buckets.iter().enumerate() {
        let amount = metric.value(&b.agg);
        let bar_h = ((amount as f32 / ceiling as f32).clamp(0.0, 1.0) * 156.0).max(if amount > 0 {
            3.0
        } else {
            0.0
        });
        let mut bar_stack = view()
            .w(px(18.))
            .h(px(bar_h))
            .rounded_t(px(3.))
            .overflow_hidden()
            .flex()
            .flex_col()
            .justify_end()
            .when(b.partial, |el| el.opacity(0.5));
        if stacked && amount > 0 && !data.by_harness.is_empty() {
            for (j, h) in data.by_harness.iter().enumerate() {
                let val = report
                    .series
                    .get(j)
                    .and_then(|s| s.get(i))
                    .map_or(amount, |agg| metric.value(agg));
                if val > 0 {
                    let frac = (val as f32 / amount as f32).clamp(0.0, 1.0);
                    bar_stack = bar_stack.child(
                        view()
                            .w_full()
                            .h(relative(frac))
                            .bg(harness_bar_color(theme, &h.key)),
                    );
                }
            }
        } else {
            bar_stack = bar_stack.bg(theme.brand);
        }

        let x_label = if i % stride == 0 {
            b.label.clone()
        } else {
            String::new()
        };

        bars_row = bars_row.child(
            view()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(4.))
                .child(
                    view()
                        .h(px(164.))
                        .flex()
                        .items_end()
                        .border_b_1()
                        .border_color(theme.line_strong)
                        .child(bar_stack),
                )
                .child(
                    text(SharedString::from(x_label))
                        .text_size(ui_font)
                        .text_color(theme.text_faint),
                ),
        );
    }

    panel
        .child(
            view()
                .w_full()
                .flex()
                .flex_row()
                .items_start()
                .gap(px(10.))
                .child(y_axis)
                .child(scroll().horizontal().flex_1().child(bars_row)),
        )
        .into_element()
}

fn render_usage_detail_card(
    cx: &FeatureCtx,
    runtime: &Rc<SettingsExtraRuntime>,
    theme: &NshTheme,
    report: &UsageReport,
    ui_font: Points,
    title_font: Points,
) -> AnyElement {
    let (tab, sort, expanded, show_tokens, filter, querying) = {
        let st = runtime.usage.borrow();
        (
            st.tab,
            st.sort,
            st.expanded,
            st.tokens,
            st.selection.filter.clone(),
            st.querying,
        )
    };
    let hover_bg = theme.hover;

    let mut tab_row = view().flex().flex_row().flex_wrap().gap(px(6.));
    for (idx, t) in UsageTab::ALL.into_iter().enumerate() {
        let count = t.rows(&report.data).len();
        let label = if t == UsageTab::Session {
            format!("会话 Top 20 · {count}")
        } else {
            format!("按 {} · {count}", t.label())
        };
        let rt_tab = Rc::clone(runtime);
        tab_row = tab_row.child(usage_pill_button(
            theme,
            &format!("usage-tab-{idx}"),
            label,
            t == tab,
            ui_font,
            move || {
                {
                    let mut st = rt_tab.usage.borrow_mut();
                    st.tab = t;
                    st.expanded = false;
                }
                rt_tab.bump_local();
            },
        ));
    }

    let mut header = view()
        .w_full()
        .h(px(38.))
        .px(px(10.))
        .bg(theme.inset)
        .rounded(theme.r_control)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .child(
            view().flex_1().min_w(px(180.)).child(
                text(tab.label())
                    .text_size(ui_font)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text),
            ),
        )
        .child(
            view().w(px(110.)).flex_shrink_0().child(
                text(if show_tokens {
                    "Token 占比"
                } else {
                    "费用占比"
                })
                .text_size(ui_font)
                .text_color(theme.text_muted),
            ),
        );

    for (col, label) in [
        (UsageSortColumn::Requests, "请求数"),
        (UsageSortColumn::Tokens, "Token"),
        (UsageSortColumn::Hit, "命中率"),
        (UsageSortColumn::Cost, "费用"),
    ] {
        let active = sort.column == col;
        let arrow = if !active {
            ""
        } else if sort.ascending {
            " ↑"
        } else {
            " ↓"
        };
        let rt_s = Rc::clone(runtime);
        header = header.child(
            view()
                .w(px(104.))
                .flex_shrink_0()
                .cursor_pointer()
                .on_press(move || {
                    rt_s.usage.borrow_mut().sort.toggle(col);
                    rt_s.bump_local();
                })
                .child(
                    text(SharedString::from(format!("{label}{arrow}")))
                        .text_size(ui_font)
                        .font_weight(if active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if active {
                            theme.brand
                        } else {
                            theme.text_muted
                        }),
                ),
        );
    }

    let mut rows: Vec<&UsageBreakdownRow> = tab.rows(&report.data).iter().collect();
    rows.sort_by(|a, b| sort.compare(&a.agg, &b.agg));
    let limit = if expanded || tab == UsageTab::Session {
        rows.len()
    } else {
        8
    };

    let mut table = view()
        .min_w(px(760.))
        .w_full()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(header);

    for (idx, r) in rows.iter().take(limit).enumerate() {
        let key = r.key.clone();
        let active = tab.selected(&filter) == Some(key.as_str());
        let share = if show_tokens {
            r.share_token_permille
        } else {
            r.share_cost_permille
        };
        let share_label = if !show_tokens && (r.all_unpriced || report.data.totals.cost_micros == 0)
        {
            "—".to_owned()
        } else {
            format_usage_percent(share)
        };
        let cx_row = cx.clone();
        let rt_row = Rc::clone(runtime);

        let row_view = view()
            .test_id(&format!("usage-detail-{idx}"))
            .w_full()
            .px(px(10.))
            .py(px(8.))
            .rounded(theme.r_control)
            .border_b_1()
            .border_color(theme.line)
            .when(active, |d| d.bg(theme.accent_soft))
            .when(tab != UsageTab::Session && !querying, |d| {
                d.cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_press(move || {
                        rt_row.usage.borrow_mut().select_row(tab, &key);
                        requery_usage_page(&cx_row, &rt_row);
                    })
            })
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .child(
                view()
                    .flex_1()
                    .min_w(px(180.))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .when_some(r.harness.as_deref(), |el, h| {
                        el.child(
                            view()
                                .w(px(8.))
                                .h(px(8.))
                                .rounded_full()
                                .bg(harness_bar_color(theme, h))
                                .flex_shrink_0(),
                        )
                    })
                    .child(
                        text(SharedString::from(r.label.clone()))
                            .text_size(ui_font)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .truncate(),
                    ),
            )
            .child(
                view().w(px(110.)).flex_shrink_0().child(
                    text(SharedString::from(share_label))
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                ),
            )
            .child(metric_cell(
                r.agg.requests.to_string(),
                ui_font,
                theme.text_muted,
            ))
            .child(metric_cell(
                format_usage_compact(r.agg.total_tokens()),
                ui_font,
                theme.text_muted,
            ))
            .child(metric_cell(
                format_usage_percent(r.agg.cache_hit_permille()),
                ui_font,
                theme.text_muted,
            ))
            .child(metric_cell(format_usage_cost(&r.agg), ui_font, theme.text));

        table = table.child(row_view);
    }

    if rows.is_empty() {
        table = table.child(
            view().p(px(14.)).child(
                text("暂无明细")
                    .text_size(ui_font)
                    .text_color(theme.text_faint),
            ),
        );
    } else {
        table = table.child(
            view()
                .w_full()
                .px(px(10.))
                .py(px(8.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(
                    view().flex_1().min_w(px(180.)).child(
                        text("全部合计")
                            .text_size(title_font)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text),
                    ),
                )
                .child(view().w(px(110.)).flex_shrink_0())
                .child(metric_cell(
                    report.data.totals.requests.to_string(),
                    ui_font,
                    theme.text,
                ))
                .child(metric_cell(
                    format_usage_compact(report.data.totals.total_tokens()),
                    ui_font,
                    theme.text,
                ))
                .child(metric_cell(
                    format_usage_percent(report.data.totals.cache_hit_permille()),
                    ui_font,
                    theme.text,
                ))
                .child(metric_cell(
                    format_usage_cost(&report.data.totals),
                    ui_font,
                    theme.text,
                )),
        );
    }

    let mut card = usage_card(theme)
        .test_id("usage-detail-card")
        .child(tab_row)
        .child(scroll().horizontal().w_full().child(table));

    if rows.len() > 8 && tab != UsageTab::Session {
        let rt_exp = Rc::clone(runtime);
        card = card.child(
            view()
                .w_full()
                .flex()
                .justify_center()
                .child(usage_pill_button(
                    theme,
                    "usage-expand",
                    if expanded {
                        "收起".to_owned()
                    } else {
                        format!("展开全部 {} 行", rows.len())
                    },
                    false,
                    ui_font,
                    move || {
                        {
                            let mut st = rt_exp.usage.borrow_mut();
                            st.expanded = !st.expanded;
                        }
                        rt_exp.bump_local();
                    },
                )),
        );
    }

    card.into_element()
}

fn metric_cell(value: String, ui_font: Points, color: Hsla) -> AnyElement {
    view()
        .w(px(104.))
        .flex_shrink_0()
        .child(
            text(SharedString::from(value))
                .text_size(ui_font)
                .text_color(color)
                .truncate(),
        )
        .into_element()
}

fn render_meter_bar(theme: &NshTheme, fraction: f32, color: Hsla) -> AnyElement {
    view()
        .w_full()
        .h(px(7.))
        .rounded_full()
        .overflow_hidden()
        .bg(theme.panel)
        .child(
            view()
                .h_full()
                .w(relative(fraction.clamp(0.0, 1.0)))
                .bg(color),
        )
        .into_element()
}
