//! Shared UI & engine preferences persisted in `.conf` format (`ui-preferences.conf`)
//! alongside `theme-preference.txt`, 100% bidirectionally compatible with the GPUI shell.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use workbench_core::command::{WatchdogConfig, WatchdogJudgeConfig};
use workbench_core::layout::{
    normalize_main_content_desired_width, normalize_sidebar_desired_width,
};
use workbench_core::model::{
    AGY_MODE_ACCEPT_EDITS, AGY_MODE_DANGEROUSLY_SKIP_PERMISSIONS, AGY_MODE_DEFAULT, AGY_MODE_PLAN,
    AgyModeOption, CODEX_MODE_ASK, CODEX_MODE_AUTO, CODEX_MODE_FULL_ACCESS, HarnessDefaultConfig,
    HarnessKind, ThinkingLevel, ThreadReference,
};
use workbench_core::theme::{MIN_CODE_DIP, MIN_FONT_SIZE_DIP, ThemeMode, TypographyScale};

pub const THEME_PREFERENCE_FILE: &str = "theme-preference.txt";
pub const UI_PREFERENCES_FILE: &str = "ui-preferences.conf";

/// Valid numeric input bounds for custom prose and code font sizes (`WO-118`).
pub const PROSE_FONT_SIZE_MIN_PX: f32 = MIN_FONT_SIZE_DIP;
pub const PROSE_FONT_SIZE_MAX_PX: f32 = 24.0;
pub const CODE_FONT_SIZE_MIN_PX: f32 = MIN_CODE_DIP;
pub const CODE_FONT_SIZE_MAX_PX: f32 = 22.0;

/// Maximum number of persisted top session tabs (`WO-026`).
pub const MAX_SESSION_TABS: usize = 64;

/// Parses and validates a direct numeric font size input string within `[min_px, max_px]` (`WO-118`).
///
/// Accepts optional trailing `px`, snaps valid finite values to `0.5 px` increments, and rejects
/// empty, non-numeric, non-finite, or out-of-range inputs with a clear user-facing message.
pub fn parse_font_size_input(raw: &str, min_px: f32, max_px: f32) -> Result<f32, String> {
    let trimmed = raw
        .trim()
        .trim_end_matches("px")
        .trim_end_matches("PX")
        .trim();
    if trimmed.is_empty() {
        return Err(format!("请输入 {min_px:.0}–{max_px:.0} 之间的数字"));
    }
    let val = trimmed
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| format!("无效数字「{trimmed}」，请输入 {min_px:.0}–{max_px:.0}"))?;
    let snapped = (val * 2.0).round() / 2.0;
    if snapped < min_px || snapped > max_px {
        return Err(format!("合法区间为 {min_px:.0}–{max_px:.0} px"));
    }
    Ok(snapped)
}

/// Formats a font size in pixels without redundant `.0` for whole numbers (`16` / `17.5`).
pub fn format_font_size_px(px_val: f32) -> String {
    let rounded = (px_val * 2.0).round() / 2.0;
    if rounded.fract().abs() < 0.01 {
        format!("{rounded:.0}")
    } else {
        format!("{rounded:.1}")
    }
}

/// Default approval / execution mode for newly created sessions across engines (`WO-118`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DefaultApprovalMode {
    /// Ask on edits & commands (`codex-ask` / `agy: default`).
    #[default]
    OnRequest,
    /// Auto-approve safe workspace edits/actions (`codex-auto` / `agy: accept-edits`).
    AutoWorkspace,
    /// Plan / read-only first (`codex-ask` / `agy: plan`).
    PlanOnly,
    /// Dangerous full-auto: skips ALL permission & sandbox confirmations
    /// (`codex-full-access` / `agy: dangerously-skip-permissions`).
    FullAutoDangerous,
}

impl DefaultApprovalMode {
    pub const ALL: [Self; 4] = [
        Self::OnRequest,
        Self::AutoWorkspace,
        Self::PlanOnly,
        Self::FullAutoDangerous,
    ];

    pub const fn key(self) -> &'static str {
        match self {
            Self::OnRequest => "on_request",
            Self::AutoWorkspace => "auto_workspace",
            Self::PlanOnly => "plan_only",
            Self::FullAutoDangerous => "dangerously_skip_permissions",
        }
    }

    pub fn from_key(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "on_request" | "on-request" | "ask" | "default" => Some(Self::OnRequest),
            "auto_workspace" | "auto-workspace" | "accept-edits" | "codex-auto" => {
                Some(Self::AutoWorkspace)
            }
            "plan_only" | "plan-only" | "plan" | "read-only" => Some(Self::PlanOnly),
            "dangerously_skip_permissions"
            | "dangerously-skip-permissions"
            | "full_auto_dangerous"
            | "full-auto-dangerous"
            | "codex-full-access" => Some(Self::FullAutoDangerous),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::OnRequest => "按需审批（推荐）",
            Self::AutoWorkspace => "工作区自动",
            Self::PlanOnly => "计划优先",
            Self::FullAutoDangerous => "完全自动（危险）",
        }
    }

    pub const fn desc(self) -> &'static str {
        match self {
            Self::OnRequest => {
                "默认安全档位：编辑与命令按权限策略请求确认（Codex: Ask / agy: default）"
            }
            Self::AutoWorkspace => "工作区内安全修改自动放行（Codex: Auto / agy: accept-edits）",
            Self::PlanOnly => "先只读分析或制定计划后再执行（Codex: Ask / agy: plan）",
            Self::FullAutoDangerous => {
                "跳过所有权限与沙箱确认，直接执行命令与修改（agy: dangerously-skip-permissions / Codex: codex-full-access）"
            }
        }
    }

    pub const fn is_dangerous(self) -> bool {
        matches!(self, Self::FullAutoDangerous)
    }

    pub const fn codex_mode_id(self) -> &'static str {
        match self {
            Self::OnRequest | Self::PlanOnly => CODEX_MODE_ASK,
            Self::AutoWorkspace => CODEX_MODE_AUTO,
            Self::FullAutoDangerous => CODEX_MODE_FULL_ACCESS,
        }
    }

    pub const fn agy_mode_id(self) -> &'static str {
        match self {
            Self::OnRequest => AGY_MODE_DEFAULT,
            Self::AutoWorkspace => AGY_MODE_ACCEPT_EDITS,
            Self::PlanOnly => AGY_MODE_PLAN,
            Self::FullAutoDangerous => AGY_MODE_DANGEROUSLY_SKIP_PERMISSIONS,
        }
    }

    pub const fn mode_id_for_harness(self, harness: HarnessKind) -> Option<&'static str> {
        match harness {
            HarnessKind::Codex => Some(self.codex_mode_id()),
            HarnessKind::Agy => Some(self.agy_mode_id()),
            HarnessKind::Pi => None,
        }
    }
}

/// Preferred prose font size preset (`V4-27`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProseFontSize {
    Small,
    #[default]
    Standard,
    Large,
    ExtraLarge,
}

impl ProseFontSize {
    pub const ALL: [Self; 4] = [Self::Small, Self::Standard, Self::Large, Self::ExtraLarge];

    pub const fn key(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Standard => "standard",
            Self::Large => "large",
            Self::ExtraLarge => "xlarge",
        }
    }

    /// Parses persisted keys; numeric pixel strings are retained strictly for legacy config compatibility
    /// while named keys (`small` / `standard` / `large` / `xlarge`) remain authoritative.
    pub fn from_key(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "small" | "13.5" | "15" | "15.0" => Some(Self::Small),
            "standard" | "14.5" => Some(Self::Standard),
            "large" | "16" | "16.0" => Some(Self::Large),
            "xlarge" | "17.5" | "19" | "19.0" => Some(Self::ExtraLarge),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Small => "紧凑 15.0",
            Self::Standard => "标准 15.0",
            Self::Large => "舒适 17.5",
            Self::ExtraLarge => "大号 19.0",
        }
    }

    pub const fn px_size(self) -> f32 {
        match self {
            Self::Small | Self::Standard => 15.0,
            Self::Large => 17.5,
            Self::ExtraLarge => 19.0,
        }
    }
}

/// Preferred monospace code font size preset (`V4-27`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CodeFontSize {
    Small,
    #[default]
    Standard,
    Large,
    ExtraLarge,
}

impl CodeFontSize {
    pub const ALL: [Self; 4] = [Self::Small, Self::Standard, Self::Large, Self::ExtraLarge];

    pub const fn key(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Standard => "standard",
            Self::Large => "large",
            Self::ExtraLarge => "xlarge",
        }
    }

    /// Parses persisted keys; numeric pixel strings are retained strictly for legacy config compatibility
    /// while named keys (`small` / `standard` / `large` / `xlarge`) remain authoritative.
    pub fn from_key(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "small" | "11.5" => Some(Self::Small),
            "standard" | "12.5" | "15.5" => Some(Self::Standard),
            "large" | "13.5" | "16.5" => Some(Self::Large),
            "xlarge" | "15" | "15.0" | "18" | "18.0" => Some(Self::ExtraLarge),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Small => "紧凑 13.0 px",
            Self::Standard => "标准 13.0 px",
            Self::Large => "16.5 px",
            Self::ExtraLarge => "18.0 px",
        }
    }

    pub const fn px_size(self) -> f32 {
        match self {
            Self::Small | Self::Standard => 13.0,
            Self::Large => 16.5,
            Self::ExtraLarge => 18.0,
        }
    }

    pub const fn line_height(self) -> f32 {
        match self {
            Self::Small => 19.0,
            Self::Standard => 20.0,
            Self::Large => 25.0,
            Self::ExtraLarge => 27.0,
        }
    }
}

/// Interface spacing & chrome typography density preset (`V4-27`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UiDensity {
    Compact,
    #[default]
    Standard,
    Comfortable,
}

impl UiDensity {
    pub const ALL: [Self; 3] = [Self::Compact, Self::Standard, Self::Comfortable];

    pub const fn key(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Standard => "standard",
            Self::Comfortable => "comfortable",
        }
    }

    pub fn from_key(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "compact" => Some(Self::Compact),
            "standard" => Some(Self::Standard),
            "comfortable" => Some(Self::Comfortable),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Compact => "紧凑",
            Self::Standard => "标准",
            Self::Comfortable => "舒适",
        }
    }

    pub const fn desc(self) -> &'static str {
        match self {
            Self::Compact => "更密信息密度与较紧凑留白",
            Self::Standard => "默认均衡视觉节奏",
            Self::Comfortable => "更宽松行距与控件间距",
        }
    }

    pub const fn scale(self) -> f32 {
        match self {
            Self::Compact => 0.85,
            Self::Standard => 1.0,
            Self::Comfortable => 1.15,
        }
    }

    pub const fn card_pad(self) -> f32 {
        match self {
            Self::Compact => 11.0,
            Self::Standard => 14.0,
            Self::Comfortable => 18.0,
        }
    }

    pub const fn row_gap(self) -> f32 {
        match self {
            Self::Compact => 8.0,
            Self::Standard => 10.0,
            Self::Comfortable => 13.0,
        }
    }

    pub const fn control_height(self) -> f32 {
        match self {
            Self::Compact => 28.0,
            Self::Standard => 32.0,
            Self::Comfortable => 36.0,
        }
    }

    pub const fn typography_scale(
        self,
        prose: ProseFontSize,
        code: CodeFontSize,
    ) -> TypographyScale {
        let (
            caption_size,
            caption_line_height,
            ui_sm_size,
            ui_sm_line_height,
            ui_size,
            ui_line_height,
        ) = match self {
            Self::Compact => (13.0, 18.0, 14.0, 19.0, 15.0, 20.0),
            Self::Standard => (13.0, 20.0, 14.0, 20.0, 15.0, 22.0),
            Self::Comfortable => (15.5, 22.0, 16.0, 23.5, 16.5, 24.5),
        };
        TypographyScale {
            caption_size,
            caption_line_height,
            ui_sm_size,
            ui_sm_line_height,
            ui_size,
            ui_line_height,
            prose_size: prose.px_size(),
            prose_line_height_ratio: match prose {
                ProseFontSize::Small => 24.0 / 15.0,
                _ => TypographyScale::DEFAULT.prose_line_height_ratio,
            },
            code_size: code.px_size(),
            code_line_height: code.line_height(),
        }
        .clamped()
    }

    pub fn typography_scale_with_custom(
        self,
        prose: ProseFontSize,
        code: CodeFontSize,
        custom_prose_x10: Option<u16>,
        custom_code_x10: Option<u16>,
    ) -> TypographyScale {
        let mut scale = self.typography_scale(prose, code);
        if let Some(x10) = custom_prose_x10 {
            let px_val =
                (f32::from(x10) / 10.0).clamp(PROSE_FONT_SIZE_MIN_PX, PROSE_FONT_SIZE_MAX_PX);
            scale.prose_size = px_val;
            scale.prose_line_height_ratio = TypographyScale::DEFAULT.prose_line_height_ratio;
        }
        if let Some(x10) = custom_code_x10 {
            let px_val =
                (f32::from(x10) / 10.0).clamp(CODE_FONT_SIZE_MIN_PX, CODE_FONT_SIZE_MAX_PX);
            scale.code_size = px_val;
            scale.code_line_height = (px_val * 1.5).round().max(px_val + 4.0);
        }
        scale.clamped()
    }
}

/// Reduced-motion policy synchronized with NSH's OS `reduce_motion()` signal (`V4-27`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MotionPreference {
    #[default]
    System,
    Reduce,
    Allow,
}

impl MotionPreference {
    pub const ALL: [Self; 3] = [Self::System, Self::Reduce, Self::Allow];

    pub const fn key(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Reduce => "reduce",
            Self::Allow => "allow",
        }
    }

    pub fn from_key(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "system" => Some(Self::System),
            "reduce" | "reduced" => Some(Self::Reduce),
            "allow" | "full" => Some(Self::Allow),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::System => "跟随系统",
            Self::Reduce => "减弱动态",
            Self::Allow => "完整动态",
        }
    }

    /// Resolves effective `reduce_motion` boolean given the OS's `system_reduce_motion` flag.
    pub const fn resolve(self, system_reduce_motion: bool) -> bool {
        match self {
            Self::System => system_reduce_motion,
            Self::Reduce => true,
            Self::Allow => false,
        }
    }
}

/// New-session default model selection strategy (`WO-001`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NewSessionModelPolicy {
    #[default]
    FollowLast,
    Manual,
}

impl NewSessionModelPolicy {
    pub const ALL: [Self; 2] = [Self::FollowLast, Self::Manual];

    pub const fn key(self) -> &'static str {
        match self {
            Self::FollowLast => "follow_last",
            Self::Manual => "manual",
        }
    }

    pub fn from_key(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "follow_last" | "follow-last" | "last" => Some(Self::FollowLast),
            "manual" => Some(Self::Manual),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::FollowLast => "跟随上一次",
            Self::Manual => "手动指定",
        }
    }

    pub const fn desc(self) -> &'static str {
        match self {
            Self::FollowLast => "新建会话或切换引擎时，自动沿用该引擎上一次选用/发起会话的模型",
            Self::Manual => "新建会话或切换引擎时，优先选中为该引擎手动指定的默认模型",
        }
    }
}

/// Builds the stable `UiPreferences` key for a local thread (`WO-018`).
pub fn local_thread_pref_key(thread_id: &str) -> String {
    format!("local:{}", sanitize_single_line(thread_id))
}

/// Builds the stable `UiPreferences` key for a remote peer thread (`WO-018`).
pub fn remote_thread_pref_key(host_id: &str, thread_id: &str) -> String {
    format!(
        "remote:{}:{}",
        sanitize_single_line(host_id),
        sanitize_single_line(thread_id)
    )
}

/// Builds the stable `UiPreferences` key for a local or remote [`ThreadReference`] (`WO-018`).
pub fn thread_reference_pref_key(reference: &ThreadReference) -> String {
    if reference.is_remote()
        && let Some(host_id) = reference
            .host_id
            .as_deref()
            .map(str::trim)
            .filter(|h| !h.is_empty())
    {
        remote_thread_pref_key(host_id, &reference.thread_id)
    } else {
        local_thread_pref_key(&reference.thread_id)
    }
}

/// Where active top-level sessions are primarily presented (`WO-026`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SessionNavMode {
    #[default]
    Sidebar,
    Tabs,
}

impl SessionNavMode {
    pub const ALL: [Self; 2] = [Self::Sidebar, Self::Tabs];

    pub const fn key(self) -> &'static str {
        match self {
            Self::Sidebar => "sidebar",
            Self::Tabs => "tabs",
        }
    }

    pub fn from_key(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "sidebar" => Some(Self::Sidebar),
            "tabs" => Some(Self::Tabs),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Sidebar => "左侧栏",
            Self::Tabs => "顶部标签页",
        }
    }

    pub const fn desc(self) -> &'static str {
        match self {
            Self::Sidebar => "在左侧树状侧栏中管理所有工作区与活跃会话",
            Self::Tabs => "活跃会话固定在主区域顶部按活跃时间降序排列，侧栏自动收成快捷栏",
        }
    }
}

/// Outcome of the most recent completed/failed turn stored for sidebar/tab unread badges (`WO-029`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnOutcome {
    Done,
    Failed,
}

impl TurnOutcome {
    pub const fn key(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }

    pub fn from_key(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "failed" => Self::Failed,
            _ => Self::Done,
        }
    }
}

/// Safe, explicit retry target attached to a persistent contextual error banner (`005` / F3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextualRetryKind {
    RefreshModels(HarnessKind),
    RefreshRemoteHost(String),
    RefreshGit,
    RetryPersistPrefs,
}

/// Persistent in-place error banner that is NEVER overwritten by ordinary copy/success toasts (`005` / F3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextualError {
    pub scope: String,
    pub operation: String,
    pub message: String,
    pub preserved_note: Option<String>,
    pub retry_kind: Option<ContextualRetryKind>,
}

/// Shared UI & engine preferences persisted alongside `theme-preference.txt` (`V4-27`).
///
/// Exact 1:1 schema parity with `crates/app/src/theme/mod.rs` (35 fields / 45+ `.conf` keys).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiPreferences {
    pub prose_size: ProseFontSize,
    pub code_size: CodeFontSize,
    /// Optional custom numeric prose font size in tenths of a px (`150..=240`, `WO-118`).
    pub prose_size_px_x10: Option<u16>,
    /// Optional custom numeric code font size in tenths of a px (`130..=220`, `WO-118`).
    pub code_size_px_x10: Option<u16>,
    pub density: UiDensity,
    pub motion: MotionPreference,
    pub humorous_process_copy: bool,
    pub prompt_prediction_enabled: bool,
    pub auto_check_updates: bool,
    pub watchdog_timeout_secs: Option<u64>,
    pub watchdog_judge_harness: Option<String>,
    pub watchdog_judge_model: Option<String>,
    pub watchdog_auto_wake_parent: bool,
    pub default_harness: HarnessKind,
    /// Default approval / execution mode applied to newly created sessions (`WO-118`).
    pub default_approval_mode: DefaultApprovalMode,
    pub codex_path: Option<String>,
    pub pi_path: Option<String>,
    pub agy_path: Option<String>,
    pub new_session_model_policy: NewSessionModelPolicy,
    pub manual_default_models: BTreeMap<HarnessKind, String>,
    pub last_used_models: BTreeMap<HarnessKind, String>,
    pub default_thinking_levels: BTreeMap<HarnessKind, ThinkingLevel>,
    pub last_new_session_modes: BTreeMap<HarnessKind, String>,
    /// Optional user-preferred centered main conversation width in DIP (`None` = default `720`).
    pub main_content_width: Option<u32>,
    /// Optional user-preferred left sidebar width in DIP (`None` = responsive default).
    pub sidebar_width: Option<u32>,
    /// Stable keys (`local:<id>` / `remote:<host_id>:<id>`) of sidebar pinned sessions (`WO-018`).
    pub pinned_threads: BTreeSet<String>,
    /// Stable keys (`local:<id>` / `remote:<host_id>:<id>`) of child sessions detached from parent trees (`WO-018`).
    pub detached_threads: BTreeSet<String>,
    /// Local workspace IDs removed/hidden from the sidebar workspace list without deleting SQLite history (`WO-018`).
    pub hidden_workspaces: BTreeSet<String>,
    /// Stable keys (`local:<id>` / `remote:<host_id>:<id>`) of sessions with unread turn results (`WO-029`).
    pub unread_threads: BTreeMap<String, TurnOutcome>,
    /// Active session navigation mode (`Sidebar` vs `Tabs`, `WO-026`).
    pub session_nav_mode: SessionNavMode,
    /// Deduplicated top-level session keys kept in the top session tab strip (`WO-026`, cap 64).
    pub session_tabs: Vec<String>,
    /// Active top-level tab key restored across restarts (`WO-026`).
    pub session_tab_active: Option<String>,
    /// Whether remote access sharing is enabled on this host (`WO-136`, defaults to `true`).
    pub remote_access_enabled: bool,
    /// Preferred share connectivity channel key (`relay` | `lan` | `tailscale` | `custom`, `WO-136`).
    pub peer_share_channel: String,
    /// Optional validated custom public `host:port` endpoint (`WO-136`).
    pub custom_public_addr: Option<String>,
}

impl Default for UiPreferences {
    fn default() -> Self {
        Self {
            prose_size: ProseFontSize::Standard,
            code_size: CodeFontSize::Standard,
            prose_size_px_x10: None,
            code_size_px_x10: None,
            density: UiDensity::Standard,
            motion: MotionPreference::System,
            humorous_process_copy: true,
            prompt_prediction_enabled: false,
            auto_check_updates: true,
            watchdog_timeout_secs: Some(300),
            watchdog_judge_harness: None,
            watchdog_judge_model: None,
            watchdog_auto_wake_parent: true,
            default_harness: HarnessKind::Codex,
            default_approval_mode: DefaultApprovalMode::OnRequest,
            codex_path: None,
            pi_path: None,
            agy_path: None,
            new_session_model_policy: NewSessionModelPolicy::FollowLast,
            manual_default_models: BTreeMap::new(),
            last_used_models: BTreeMap::new(),
            default_thinking_levels: BTreeMap::new(),
            last_new_session_modes: BTreeMap::new(),
            main_content_width: None,
            sidebar_width: None,
            pinned_threads: BTreeSet::new(),
            detached_threads: BTreeSet::new(),
            hidden_workspaces: BTreeSet::new(),
            unread_threads: BTreeMap::new(),
            session_nav_mode: SessionNavMode::Sidebar,
            session_tabs: Vec::new(),
            session_tab_active: None,
            remote_access_enabled: true,
            peer_share_channel: "relay".to_string(),
            custom_public_addr: None,
        }
    }
}

impl UiPreferences {
    pub fn watchdog_config(&self) -> WatchdogConfig {
        WatchdogConfig {
            timeout_secs: self.watchdog_timeout_secs,
            judge: self
                .watchdog_judge_harness
                .as_deref()
                .and_then(HarnessKind::from_code)
                .map(|harness| WatchdogJudgeConfig {
                    harness,
                    model_id: self.watchdog_judge_model.clone(),
                }),
            auto_wake_parent: self.watchdog_auto_wake_parent,
            ..WatchdogConfig::default()
        }
    }

    pub fn custom_binary_path(&self, harness: HarnessKind) -> Option<&str> {
        match harness {
            HarnessKind::Codex => self.codex_path.as_deref(),
            HarnessKind::Pi => self.pi_path.as_deref(),
            HarnessKind::Agy => self.agy_path.as_deref(),
        }
    }

    pub fn set_custom_binary_path(&mut self, harness: HarnessKind, path: Option<String>) {
        let cleaned = path.map(|p| p.trim().to_string()).filter(|p| !p.is_empty());
        match harness {
            HarnessKind::Codex => self.codex_path = cleaned,
            HarnessKind::Pi => self.pi_path = cleaned,
            HarnessKind::Agy => self.agy_path = cleaned,
        }
    }

    pub fn manual_default_model(&self, harness: HarnessKind) -> Option<&str> {
        self.manual_default_models
            .get(&harness)
            .map(String::as_str)
            .filter(|s| !s.trim().is_empty())
    }

    pub fn set_manual_default_model(&mut self, harness: HarnessKind, model_id: Option<String>) {
        let cleaned = model_id
            .map(|m| sanitize_single_line(&m))
            .filter(|m| !m.is_empty());
        match cleaned {
            Some(id) => {
                self.manual_default_models.insert(harness, id);
            }
            None => {
                self.manual_default_models.remove(&harness);
            }
        }
    }

    pub fn last_used_model(&self, harness: HarnessKind) -> Option<&str> {
        self.last_used_models
            .get(&harness)
            .map(String::as_str)
            .filter(|s| !s.trim().is_empty())
    }

    pub fn set_last_used_model(&mut self, harness: HarnessKind, model_id: Option<String>) -> bool {
        let cleaned = model_id
            .map(|m| sanitize_single_line(&m))
            .filter(|m| !m.is_empty());
        match cleaned {
            Some(id) => {
                if self.last_used_models.get(&harness).map(String::as_str) == Some(id.as_str()) {
                    false
                } else {
                    self.last_used_models.insert(harness, id);
                    true
                }
            }
            None => self.last_used_models.remove(&harness).is_some(),
        }
    }

    /// Resolves the desired new-session default model ID for `harness` under the active policy.
    pub fn desired_new_session_model(&self, harness: HarnessKind) -> Option<&str> {
        match self.new_session_model_policy {
            NewSessionModelPolicy::FollowLast => self.last_used_model(harness),
            NewSessionModelPolicy::Manual => self.manual_default_model(harness),
        }
    }

    pub fn default_thinking_level(&self, harness: HarnessKind) -> Option<ThinkingLevel> {
        self.default_thinking_levels.get(&harness).copied()
    }

    pub fn set_default_thinking_level(
        &mut self,
        harness: HarnessKind,
        level: Option<ThinkingLevel>,
    ) -> bool {
        match level {
            Some(lvl) => {
                if self.default_thinking_levels.get(&harness).copied() == Some(lvl) {
                    false
                } else {
                    self.default_thinking_levels.insert(harness, lvl);
                    true
                }
            }
            None => self.default_thinking_levels.remove(&harness).is_some(),
        }
    }

    /// Resolves the desired default thinking level for `harness` (`WO-012`).
    pub fn desired_new_session_thinking(&self, harness: HarnessKind) -> Option<ThinkingLevel> {
        self.default_thinking_level(harness)
    }

    /// Returns the last persisted safe new-session permission/execution mode for `harness` (`WO-017`).
    ///
    /// Security invariant: for `Agy`, defensively blocks `auto` (and aliases) even if manually
    /// injected in memory or config files.
    pub fn last_new_session_mode(&self, harness: HarnessKind) -> Option<&str> {
        self.last_new_session_modes
            .get(&harness)
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .filter(|s| match harness {
                HarnessKind::Agy => AgyModeOption::is_safe_initial_mode_id(s),
                HarnessKind::Codex | HarnessKind::Pi => true,
            })
    }

    /// Records or clears the last new-session permission/execution mode for `harness` (`WO-017`).
    ///
    /// Rejects unsafe initial modes (such as `agy`'s `auto`) without modifying existing entries.
    pub fn set_last_new_session_mode(
        &mut self,
        harness: HarnessKind,
        mode_id: Option<String>,
    ) -> bool {
        let Some(raw) = mode_id else {
            return self.last_new_session_modes.remove(&harness).is_some();
        };
        let cleaned = sanitize_single_line(&raw);
        if cleaned.is_empty() {
            return self.last_new_session_modes.remove(&harness).is_some();
        }
        let Some(sanitized) = sanitize_new_session_mode(harness, &cleaned) else {
            return false;
        };
        if self
            .last_new_session_modes
            .get(&harness)
            .map(String::as_str)
            == Some(sanitized.as_str())
        {
            false
        } else {
            self.last_new_session_modes.insert(harness, sanitized);
            true
        }
    }

    /// Resolves the active prose font size in px (`custom` override if set, else preset) (`WO-118`).
    pub fn effective_prose_size_px(&self) -> f32 {
        self.prose_size_px_x10
            .map(|v| (f32::from(v) / 10.0).clamp(PROSE_FONT_SIZE_MIN_PX, PROSE_FONT_SIZE_MAX_PX))
            .unwrap_or_else(|| self.prose_size.px_size())
    }

    /// Resolves the active code font size in px (`custom` override if set, else preset) (`WO-118`).
    pub fn effective_code_size_px(&self) -> f32 {
        self.code_size_px_x10
            .map(|v| (f32::from(v) / 10.0).clamp(CODE_FONT_SIZE_MIN_PX, CODE_FONT_SIZE_MAX_PX))
            .unwrap_or_else(|| self.code_size.px_size())
    }

    /// Applies a validated custom numeric prose font size in px (`WO-118`).
    pub fn set_prose_size_px(&mut self, px_val: f32) -> bool {
        if !px_val.is_finite() {
            return false;
        }
        let snapped =
            ((px_val * 2.0).round() / 2.0).clamp(PROSE_FONT_SIZE_MIN_PX, PROSE_FONT_SIZE_MAX_PX);
        let x10 = (snapped * 10.0).round() as u16;
        if self.prose_size_px_x10 == Some(x10) {
            return false;
        }
        self.prose_size_px_x10 = Some(x10);
        true
    }

    /// Applies a validated custom numeric code font size in px (`WO-118`).
    pub fn set_code_size_px(&mut self, px_val: f32) -> bool {
        if !px_val.is_finite() {
            return false;
        }
        let snapped =
            ((px_val * 2.0).round() / 2.0).clamp(CODE_FONT_SIZE_MIN_PX, CODE_FONT_SIZE_MAX_PX);
        let x10 = (snapped * 10.0).round() as u16;
        if self.code_size_px_x10 == Some(x10) {
            return false;
        }
        self.code_size_px_x10 = Some(x10);
        true
    }

    /// Updates the default approval mode and synchronizes per-harness initial modes for Codex & agy (`WO-118`).
    pub fn set_default_approval_mode(&mut self, mode: DefaultApprovalMode) -> bool {
        let mut changed = self.default_approval_mode != mode;
        self.default_approval_mode = mode;
        if self
            .set_last_new_session_mode(HarnessKind::Codex, Some(mode.codex_mode_id().to_string()))
        {
            changed = true;
        }
        if self.set_last_new_session_mode(HarnessKind::Agy, Some(mode.agy_mode_id().to_string())) {
            changed = true;
        }
        changed
    }

    /// Resolves the desired initial permission/execution mode for a new session on `harness` (`WO-017`, `WO-118`).
    pub fn desired_new_session_mode(&self, harness: HarnessKind) -> Option<&str> {
        self.last_new_session_mode(harness).or_else(|| {
            if self.default_approval_mode != DefaultApprovalMode::OnRequest {
                self.default_approval_mode.mode_id_for_harness(harness)
            } else {
                None
            }
        })
    }

    /// Returns the normalized user-preferred centered conversation width in DIP (`None` = default).
    pub fn main_content_width_dip(&self) -> Option<f32> {
        self.main_content_width
            .and_then(|w| normalize_main_content_desired_width(Some(w as f32)))
    }

    /// Sets or clears (`None`) the user-preferred centered conversation width in DIP.
    pub fn set_main_content_width_dip(&mut self, width: Option<f32>) -> bool {
        let normalized = normalize_main_content_desired_width(width).map(|w| w.round() as u32);
        if self.main_content_width == normalized {
            false
        } else {
            self.main_content_width = normalized;
            true
        }
    }

    /// Returns the normalized user-preferred left sidebar width in DIP (`None` = default).
    pub fn sidebar_width_dip(&self) -> Option<f32> {
        self.sidebar_width
            .and_then(|w| normalize_sidebar_desired_width(Some(w as f32)))
    }

    /// Sets or clears (`None`) the user-preferred left sidebar width in DIP.
    pub fn set_sidebar_width_dip(&mut self, width: Option<f32>) -> bool {
        let normalized = normalize_sidebar_desired_width(width).map(|w| w.round() as u32);
        if self.sidebar_width == normalized {
            false
        } else {
            self.sidebar_width = normalized;
            true
        }
    }

    /// Returns all local thread IDs currently pinned in `pinned_threads` (stripping `local:` prefix, `WO-018`).
    pub fn pinned_local_thread_ids(&self) -> Vec<String> {
        self.pinned_threads
            .iter()
            .filter_map(|key| key.strip_prefix("local:"))
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .collect()
    }

    /// Returns all local thread IDs persisted in `session_tabs` (stripping `local:` prefix, `WO-026` / `R-031`).
    pub fn session_tab_local_thread_ids(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        for key in &self.session_tabs {
            if let Some(id) = key.strip_prefix("local:").map(str::trim)
                && !id.is_empty()
                && seen.insert(id.to_string())
            {
                out.push(id.to_string());
            }
        }
        out
    }

    /// Returns the deduplicated union of local thread IDs to hydrate via `HydratePinnedThreads`
    /// on startup / resync (`session_tabs` first so all `<= 64` tabs stay well within the SQLite
    /// hydration cap, followed by `pinned_threads`, `WO-018` / `WO-026` / `R-031`).
    pub fn startup_hydrate_local_thread_ids(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        for id in self
            .session_tab_local_thread_ids()
            .into_iter()
            .chain(self.pinned_local_thread_ids())
        {
            if seen.insert(id.clone()) {
                out.push(id);
            }
        }
        out
    }

    /// Returns all remote `(host_id, thread_id)` keys currently pinned in `pinned_threads` (`WO-018`).
    pub fn pinned_remote_thread_keys(&self) -> BTreeSet<(String, String)> {
        self.pinned_threads
            .iter()
            .filter_map(|key| {
                let rest = key.strip_prefix("remote:")?;
                let (host_id, thread_id) = rest.split_once(':')?;
                let host_id = host_id.trim();
                let thread_id = thread_id.trim();
                (!host_id.is_empty() && !thread_id.is_empty())
                    .then(|| (host_id.to_string(), thread_id.to_string()))
            })
            .collect()
    }

    /// Returns `true` if the session key (`local:<id>` / `remote:<host_id>:<id>`) is pinned (`WO-018`).
    pub fn is_thread_pinned(&self, key: &str) -> bool {
        self.pinned_threads.contains(key)
    }

    /// Sets pinned state for a session key, returning `true` when modified (`WO-018`).
    pub fn set_thread_pinned(&mut self, key: String, pinned: bool) -> bool {
        let cleaned = sanitize_single_line(&key);
        if cleaned.is_empty() {
            return false;
        }
        if pinned {
            self.pinned_threads.insert(cleaned)
        } else {
            self.pinned_threads.remove(&cleaned)
        }
    }

    /// Toggles pinned state for a session key, returning the new pinned state (`WO-018`).
    pub fn toggle_thread_pinned(&mut self, key: String) -> bool {
        let cleaned = sanitize_single_line(&key);
        if cleaned.is_empty() {
            return false;
        }
        if self.pinned_threads.remove(&cleaned) {
            false
        } else {
            self.pinned_threads.insert(cleaned);
            true
        }
    }

    /// Returns `true` if the child session key is detached from its parent tree (`WO-018`).
    pub fn is_thread_detached(&self, key: &str) -> bool {
        self.detached_threads.contains(key)
    }

    /// Sets detached state for a child session key, returning `true` when modified (`WO-018`).
    pub fn set_thread_detached(&mut self, key: String, detached: bool) -> bool {
        let cleaned = sanitize_single_line(&key);
        if cleaned.is_empty() {
            return false;
        }
        if detached {
            self.detached_threads.insert(cleaned)
        } else {
            self.detached_threads.remove(&cleaned)
        }
    }

    /// Toggles detached state for a child session key, returning the new detached state (`WO-018`).
    pub fn toggle_thread_detached(&mut self, key: String) -> bool {
        let cleaned = sanitize_single_line(&key);
        if cleaned.is_empty() {
            return false;
        }
        if self.detached_threads.remove(&cleaned) {
            false
        } else {
            self.detached_threads.insert(cleaned);
            true
        }
    }

    /// Returns `true` if a local workspace ID is hidden from the sidebar list (`WO-018`).
    pub fn is_workspace_hidden(&self, workspace_id: &str) -> bool {
        self.hidden_workspaces.contains(workspace_id)
    }

    /// Marks or clears a local workspace ID as hidden from the sidebar list (`WO-018`).
    pub fn set_workspace_hidden(&mut self, workspace_id: String, hidden: bool) -> bool {
        let cleaned = sanitize_single_line(&workspace_id);
        if cleaned.is_empty() {
            return false;
        }
        if hidden {
            self.hidden_workspaces.insert(cleaned)
        } else {
            self.hidden_workspaces.remove(&cleaned)
        }
    }

    /// Returns the persisted unread turn outcome for `key`, if any (`WO-029`).
    pub fn thread_unread(&self, key: &str) -> Option<TurnOutcome> {
        self.unread_threads.get(key).copied()
    }

    /// Marks `key` as having an unread turn result (`WO-029`), returning `true` when modified.
    pub fn set_thread_unread(&mut self, key: String, outcome: TurnOutcome) -> bool {
        let cleaned = sanitize_single_line(&key);
        if cleaned.is_empty() {
            return false;
        }
        if self.unread_threads.get(&cleaned).copied() == Some(outcome) {
            false
        } else {
            self.unread_threads.insert(cleaned, outcome);
            true
        }
    }

    /// Clears the unread mark for `key` (`WO-029`), returning `true` when modified.
    pub fn clear_thread_unread(&mut self, key: &str) -> bool {
        self.unread_threads.remove(key).is_some()
    }

    /// Clears unread marks for a batch of keys (`WO-029`), returning how many were removed.
    pub fn clear_threads_unread(&mut self, keys: &[String]) -> usize {
        let mut removed = 0;
        for key in keys {
            if self.unread_threads.remove(key).is_some() {
                removed += 1;
            }
        }
        removed
    }

    /// Clears all unread marks matching `prefix` (e.g. `remote:<host_id>:` on peer removal, `WO-029`).
    pub fn clear_unread_prefix(&mut self, prefix: &str) -> usize {
        let before = self.unread_threads.len();
        self.unread_threads.retain(|k, _| !k.starts_with(prefix));
        before.saturating_sub(self.unread_threads.len())
    }

    /// Updates the session navigation mode (`Sidebar` vs `Tabs`, `WO-026`), returning `true` when changed.
    pub fn set_session_nav_mode(&mut self, mode: SessionNavMode) -> bool {
        if self.session_nav_mode == mode {
            false
        } else {
            self.session_nav_mode = mode;
            true
        }
    }

    /// Adds a top-level session key to `session_tabs` if absent (`WO-026`), respecting `MAX_SESSION_TABS`.
    pub fn open_session_tab(&mut self, key: String, insert_after: Option<&str>) -> bool {
        let cleaned = sanitize_single_line(&key);
        if cleaned.is_empty() || self.session_tabs.iter().any(|k| k == &cleaned) {
            return false;
        }
        if self.session_tabs.len() >= MAX_SESSION_TABS {
            return false;
        }
        if let Some(after) = insert_after
            && let Some(pos) = self.session_tabs.iter().position(|k| k == after)
        {
            self.session_tabs.insert(pos + 1, cleaned);
        } else {
            self.session_tabs.push(cleaned);
        }
        true
    }

    /// Removes `key` from `session_tabs` and returns its prior index (`WO-026`).
    pub fn close_session_tab(&mut self, key: &str) -> Option<usize> {
        let pos = self.session_tabs.iter().position(|k| k == key)?;
        self.session_tabs.remove(pos);
        if self.session_tab_active.as_deref() == Some(key) {
            self.session_tab_active = None;
        }
        Some(pos)
    }

    /// Batch-removes `keys` from `session_tabs` (`WO-026`), returning `(key, prior_index)` entries removed.
    pub fn close_session_tabs(&mut self, keys: &[String]) -> Vec<(String, usize)> {
        let mut removed = Vec::new();
        for key in keys {
            if let Some(pos) = self.close_session_tab(key) {
                removed.push((key.clone(), pos));
            }
        }
        removed
    }

    /// Sets or clears the active top session tab key (only accepting keys present in `session_tabs`, `WO-026`).
    pub fn set_session_tab_active(&mut self, key: Option<String>) -> bool {
        let normalized = key
            .map(|k| sanitize_single_line(&k))
            .filter(|k| !k.is_empty() && self.session_tabs.iter().any(|existing| existing == k));
        if self.session_tab_active == normalized {
            false
        } else {
            self.session_tab_active = normalized;
            true
        }
    }

    /// Replaces `from` with `to` in `session_tabs`, deduplicating if `to` already exists (`WO-026`).
    pub fn replace_session_tab(&mut self, from: &str, to: String) -> bool {
        let clean_to = sanitize_single_line(&to);
        if clean_to.is_empty() || from == clean_to {
            return false;
        }
        let Some(from_idx) = self.session_tabs.iter().position(|k| k == from) else {
            return false;
        };
        if self.session_tabs.iter().any(|k| k == &clean_to) {
            self.session_tabs.remove(from_idx);
        } else {
            self.session_tabs[from_idx] = clean_to.clone();
        }
        if self.session_tab_active.as_deref() == Some(from) {
            self.session_tab_active = Some(clean_to);
        }
        true
    }

    /// Retains only tab keys matching `keep`, returning how many tabs were removed (`WO-026`).
    pub fn retain_session_tabs(&mut self, keep: impl Fn(&str) -> bool) -> usize {
        let before = self.session_tabs.len();
        self.session_tabs.retain(|k| keep(k));
        if let Some(ref active) = self.session_tab_active
            && !self.session_tabs.iter().any(|k| k == active)
        {
            self.session_tab_active = None;
        }
        before.saturating_sub(self.session_tabs.len())
    }

    /// Projects per-harness effective default model & thinking level for SQLite `app_preferences` sync (`WO-012`).
    pub fn to_core_harness_defaults(&self) -> BTreeMap<HarnessKind, HarnessDefaultConfig> {
        let mut out = BTreeMap::new();
        for harness in [HarnessKind::Codex, HarnessKind::Pi, HarnessKind::Agy] {
            let cfg = HarnessDefaultConfig {
                model_id: self.desired_new_session_model(harness).map(str::to_string),
                thinking_level: self.default_thinking_level(harness),
            }
            .normalized();
            if !cfg.is_empty() {
                out.insert(harness, cfg);
            }
        }
        out
    }

    /// Serializes all preferences to the exact `ui-preferences.conf` format shared with GPUI.
    pub fn to_conf_string(&self) -> String {
        let mut out = format!(
            concat!(
                "prose_size={}\n",
                "code_size={}\n",
                "density={}\n",
                "reduce_motion={}\n",
                "humorous_process_copy={}\n",
                "prompt_prediction_enabled={}\n",
                "auto_check_updates={}\n",
                "watchdog_timeout_secs={}\n",
                "watchdog_judge_harness={}\n",
                "watchdog_judge_model={}\n",
                "watchdog_auto_wake_parent={}\n",
                "default_harness={}\n",
                "codex_path={}\n",
                "pi_path={}\n",
                "agy_path={}\n",
                "new_session_model_policy={}\n",
                "manual_model_codex={}\n",
                "manual_model_pi={}\n",
                "manual_model_agy={}\n",
                "last_model_codex={}\n",
                "last_model_pi={}\n",
                "last_model_agy={}\n",
                "default_thinking_codex={}\n",
                "default_thinking_pi={}\n",
                "default_thinking_agy={}\n",
                "last_new_session_mode_codex={}\n",
                "last_new_session_mode_pi={}\n",
                "last_new_session_mode_agy={}\n",
                "main_content_width={}\n",
                "sidebar_width={}\n"
            ),
            self.prose_size.key(),
            self.code_size.key(),
            self.density.key(),
            self.motion.key(),
            self.humorous_process_copy,
            self.prompt_prediction_enabled,
            self.auto_check_updates,
            self.watchdog_timeout_secs
                .map_or_else(|| "off".to_string(), |secs| secs.to_string()),
            sanitize_single_line(self.watchdog_judge_harness.as_deref().unwrap_or("")),
            sanitize_single_line(self.watchdog_judge_model.as_deref().unwrap_or("")),
            self.watchdog_auto_wake_parent,
            self.default_harness.code(),
            sanitize_single_line(self.codex_path.as_deref().unwrap_or("")),
            sanitize_single_line(self.pi_path.as_deref().unwrap_or("")),
            sanitize_single_line(self.agy_path.as_deref().unwrap_or("")),
            self.new_session_model_policy.key(),
            sanitize_single_line(self.manual_default_model(HarnessKind::Codex).unwrap_or("")),
            sanitize_single_line(self.manual_default_model(HarnessKind::Pi).unwrap_or("")),
            sanitize_single_line(self.manual_default_model(HarnessKind::Agy).unwrap_or("")),
            sanitize_single_line(self.last_used_model(HarnessKind::Codex).unwrap_or("")),
            sanitize_single_line(self.last_used_model(HarnessKind::Pi).unwrap_or("")),
            sanitize_single_line(self.last_used_model(HarnessKind::Agy).unwrap_or("")),
            self.default_thinking_level(HarnessKind::Codex)
                .map(ThinkingLevel::code)
                .unwrap_or(""),
            self.default_thinking_level(HarnessKind::Pi)
                .map(ThinkingLevel::code)
                .unwrap_or(""),
            self.default_thinking_level(HarnessKind::Agy)
                .map(ThinkingLevel::code)
                .unwrap_or(""),
            sanitize_single_line(self.last_new_session_mode(HarnessKind::Codex).unwrap_or("")),
            sanitize_single_line(self.last_new_session_mode(HarnessKind::Pi).unwrap_or("")),
            sanitize_single_line(self.last_new_session_mode(HarnessKind::Agy).unwrap_or("")),
            self.main_content_width
                .map(|w| w.to_string())
                .unwrap_or_default(),
            self.sidebar_width
                .map(|w| w.to_string())
                .unwrap_or_default(),
        );
        for key in &self.pinned_threads {
            let clean = sanitize_single_line(key);
            if !clean.is_empty() {
                out.push_str("pinned_thread=");
                out.push_str(&clean);
                out.push('\n');
            }
        }
        for key in &self.detached_threads {
            let clean = sanitize_single_line(key);
            if !clean.is_empty() {
                out.push_str("detached_thread=");
                out.push_str(&clean);
                out.push('\n');
            }
        }
        for ws_id in &self.hidden_workspaces {
            let clean = sanitize_single_line(ws_id);
            if !clean.is_empty() {
                out.push_str("hidden_workspace=");
                out.push_str(&clean);
                out.push('\n');
            }
        }
        for (key, outcome) in &self.unread_threads {
            let clean = sanitize_single_line(key);
            if !clean.is_empty() {
                out.push_str("unread_thread=");
                out.push_str(&clean);
                out.push('|');
                out.push_str(outcome.key());
                out.push('\n');
            }
        }
        out.push_str("session_nav_mode=");
        out.push_str(self.session_nav_mode.key());
        out.push('\n');
        for key in &self.session_tabs {
            let clean = sanitize_single_line(key);
            if !clean.is_empty() {
                out.push_str("session_tab=");
                out.push_str(&clean);
                out.push('\n');
            }
        }
        if let Some(active) = self.session_tab_active.as_deref() {
            let clean = sanitize_single_line(active);
            if !clean.is_empty() && self.session_tabs.iter().any(|k| k == &clean) {
                out.push_str("session_tab_active=");
                out.push_str(&clean);
                out.push('\n');
            }
        }
        if let Some(x10) = self.prose_size_px_x10 {
            out.push_str(&format!(
                "prose_size_px={}\n",
                format_font_size_px(f32::from(x10) / 10.0)
            ));
        }
        if let Some(x10) = self.code_size_px_x10 {
            out.push_str(&format!(
                "code_size_px={}\n",
                format_font_size_px(f32::from(x10) / 10.0)
            ));
        }
        if self.default_approval_mode != DefaultApprovalMode::OnRequest {
            out.push_str("default_approval_mode=");
            out.push_str(self.default_approval_mode.key());
            out.push('\n');
        }
        out.push_str(&format!(
            "remote_access_enabled={}\n",
            self.remote_access_enabled
        ));
        let clean_ch = sanitize_single_line(&self.peer_share_channel);
        if !clean_ch.is_empty() {
            out.push_str("peer_share_channel=");
            out.push_str(&clean_ch);
            out.push('\n');
        }
        if let Some(addr) = self.custom_public_addr.as_deref() {
            let clean_addr = sanitize_single_line(addr);
            if !clean_addr.is_empty() {
                out.push_str("custom_public_addr=");
                out.push_str(&clean_addr);
                out.push('\n');
            }
        }
        out
    }

    /// Parses `ui-preferences.conf` with full legacy compatibility and range clamping.
    pub fn from_conf_str(raw: &str) -> Self {
        let mut prefs = Self::default();
        let mut parsed_session_tab_active: Option<String> = None;
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((key, val)) = trimmed.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let val = val.trim();
            match key {
                "prose_size" => {
                    if let Some(v) = ProseFontSize::from_key(val) {
                        prefs.prose_size = v;
                    }
                }
                "code_size" => {
                    if let Some(v) = CodeFontSize::from_key(val) {
                        prefs.code_size = v;
                    }
                }
                "prose_size_px" => {
                    if let Ok(px_val) =
                        parse_font_size_input(val, PROSE_FONT_SIZE_MIN_PX, PROSE_FONT_SIZE_MAX_PX)
                    {
                        prefs.set_prose_size_px(px_val);
                    }
                }
                "code_size_px" => {
                    if let Ok(px_val) =
                        parse_font_size_input(val, CODE_FONT_SIZE_MIN_PX, CODE_FONT_SIZE_MAX_PX)
                    {
                        prefs.set_code_size_px(px_val);
                    }
                }
                "default_approval_mode" => {
                    if let Some(mode) = DefaultApprovalMode::from_key(val) {
                        prefs.default_approval_mode = mode;
                    }
                }
                "density" => {
                    if let Some(v) = UiDensity::from_key(val) {
                        prefs.density = v;
                    }
                }
                "reduce_motion" => {
                    if let Some(v) = MotionPreference::from_key(val) {
                        prefs.motion = v;
                    }
                }
                "humorous_process_copy" => {
                    if let Some(enabled) = parse_conf_bool(val) {
                        prefs.humorous_process_copy = enabled;
                    }
                }
                "prompt_prediction_enabled" => {
                    if let Some(enabled) = parse_conf_bool(val) {
                        prefs.prompt_prediction_enabled = enabled;
                    }
                }
                "auto_check_updates" => {
                    if let Some(enabled) = parse_conf_bool(val) {
                        prefs.auto_check_updates = enabled;
                    }
                }
                "watchdog_timeout_secs" => {
                    if val.eq_ignore_ascii_case("off") {
                        prefs.watchdog_timeout_secs = None;
                    } else if let Ok(secs) = val.parse::<u64>()
                        && secs > 0
                    {
                        prefs.watchdog_timeout_secs = Some(secs);
                    }
                }
                "watchdog_judge_harness" => {
                    prefs.watchdog_judge_harness = (!val.is_empty()).then(|| val.to_string());
                }
                "watchdog_judge_model" => {
                    prefs.watchdog_judge_model = (!val.is_empty()).then(|| val.to_string());
                }
                "watchdog_auto_wake_parent" => {
                    if let Some(enabled) = parse_conf_bool(val) {
                        prefs.watchdog_auto_wake_parent = enabled;
                    }
                }
                "default_harness" => {
                    if let Some(h) = HarnessKind::from_code(val) {
                        prefs.default_harness = h;
                    }
                }
                "codex_path" => {
                    prefs.codex_path = (!val.is_empty()).then(|| val.to_string());
                }
                "pi_path" => {
                    prefs.pi_path = (!val.is_empty()).then(|| val.to_string());
                }
                "agy_path" => {
                    prefs.agy_path = (!val.is_empty()).then(|| val.to_string());
                }
                "new_session_model_policy" => {
                    if let Some(policy) = NewSessionModelPolicy::from_key(val) {
                        prefs.new_session_model_policy = policy;
                    }
                }
                "manual_model_codex" => {
                    prefs.set_manual_default_model(HarnessKind::Codex, Some(val.to_string()));
                }
                "manual_model_pi" => {
                    prefs.set_manual_default_model(HarnessKind::Pi, Some(val.to_string()));
                }
                "manual_model_agy" => {
                    prefs.set_manual_default_model(HarnessKind::Agy, Some(val.to_string()));
                }
                "last_model_codex" => {
                    prefs.set_last_used_model(HarnessKind::Codex, Some(val.to_string()));
                }
                "last_model_pi" => {
                    prefs.set_last_used_model(HarnessKind::Pi, Some(val.to_string()));
                }
                "last_model_agy" => {
                    prefs.set_last_used_model(HarnessKind::Agy, Some(val.to_string()));
                }
                "default_thinking_codex" => {
                    prefs.set_default_thinking_level(
                        HarnessKind::Codex,
                        ThinkingLevel::from_code(val),
                    );
                }
                "default_thinking_pi" => {
                    prefs
                        .set_default_thinking_level(HarnessKind::Pi, ThinkingLevel::from_code(val));
                }
                "default_thinking_agy" => {
                    prefs.set_default_thinking_level(
                        HarnessKind::Agy,
                        ThinkingLevel::from_code(val),
                    );
                }
                "last_new_session_mode_codex" => {
                    prefs.set_last_new_session_mode(HarnessKind::Codex, Some(val.to_string()));
                }
                "last_new_session_mode_pi" => {
                    prefs.set_last_new_session_mode(HarnessKind::Pi, Some(val.to_string()));
                }
                "last_new_session_mode_agy" => {
                    prefs.set_last_new_session_mode(HarnessKind::Agy, Some(val.to_string()));
                }
                "main_content_width" => {
                    if val.is_empty() {
                        prefs.main_content_width = None;
                    } else if let Ok(parsed) = val.parse::<f32>() {
                        prefs.set_main_content_width_dip(Some(parsed));
                    }
                }
                "sidebar_width" => {
                    if val.is_empty() {
                        prefs.sidebar_width = None;
                    } else if let Ok(parsed) = val.parse::<f32>() {
                        prefs.set_sidebar_width_dip(Some(parsed));
                    }
                }
                "pinned_thread" => {
                    prefs.set_thread_pinned(val.to_string(), true);
                }
                "detached_thread" => {
                    prefs.set_thread_detached(val.to_string(), true);
                }
                "hidden_workspace" => {
                    prefs.set_workspace_hidden(val.to_string(), true);
                }
                "unread_thread" => {
                    let (thread_key, outcome) = match val.rsplit_once('|') {
                        Some((k, out)) => (k, TurnOutcome::from_key(out)),
                        None => (val, TurnOutcome::Done),
                    };
                    prefs.set_thread_unread(thread_key.to_string(), outcome);
                }
                "session_nav_mode" => {
                    if let Some(mode) = SessionNavMode::from_key(val) {
                        prefs.session_nav_mode = mode;
                    }
                }
                "session_tab" => {
                    let _ = prefs.open_session_tab(val.to_string(), None);
                }
                "session_tab_active" => {
                    let clean = sanitize_single_line(val);
                    if !clean.is_empty() {
                        parsed_session_tab_active = Some(clean);
                    }
                }
                "remote_access_enabled" => {
                    if let Some(v) = parse_conf_bool(val) {
                        prefs.remote_access_enabled = v;
                    }
                }
                "peer_share_channel" => {
                    let clean = sanitize_single_line(val);
                    if matches!(clean.as_str(), "relay" | "lan" | "tailscale" | "custom") {
                        prefs.peer_share_channel = clean;
                    }
                }
                "custom_public_addr" => {
                    let clean = sanitize_single_line(val);
                    prefs.custom_public_addr = (!clean.is_empty()).then_some(clean);
                }
                _ => {}
            }
        }
        if let Some(active) = parsed_session_tab_active {
            prefs.set_session_tab_active(Some(active));
        }
        prefs
    }
}

fn parse_conf_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

pub(crate) fn sanitize_single_line(raw: &str) -> String {
    raw.replace(['\r', '\n'], "").trim().to_string()
}

pub(crate) fn sanitize_new_session_mode(harness: HarnessKind, raw: &str) -> Option<String> {
    let cleaned = sanitize_single_line(raw);
    if cleaned.is_empty() {
        return None;
    }
    match harness {
        HarnessKind::Agy => {
            let normalized = AgyModeOption::normalize_mode_id(&cleaned);
            if !AgyModeOption::is_safe_initial_mode_id(&normalized) {
                return None;
            }
            if normalized.eq_ignore_ascii_case(AGY_MODE_DEFAULT) {
                Some(AGY_MODE_DEFAULT.to_string())
            } else if normalized.eq_ignore_ascii_case(AGY_MODE_ACCEPT_EDITS) {
                Some(AGY_MODE_ACCEPT_EDITS.to_string())
            } else if normalized.eq_ignore_ascii_case(AGY_MODE_PLAN) {
                Some(AGY_MODE_PLAN.to_string())
            } else {
                Some(normalized)
            }
        }
        HarnessKind::Codex | HarnessKind::Pi => Some(cleaned),
    }
}

/// Shared global theme preference state.
#[derive(Debug, Clone)]
pub struct ThemePreferenceState {
    pub mode: ThemeMode,
    pub persistence_path: Option<PathBuf>,
    pub(crate) last_persisted: Option<ThemeMode>,
    pub last_persist_error: Option<String>,
}

impl Default for ThemePreferenceState {
    fn default() -> Self {
        Self {
            mode: ThemeMode::Dark,
            persistence_path: None,
            last_persisted: None,
            last_persist_error: None,
        }
    }
}

/// Shared global UI & engine preferences state synchronized across windows.
#[derive(Debug, Clone)]
pub struct UiPreferencesState {
    pub prefs: UiPreferences,
    pub persistence_path: Option<PathBuf>,
    pub(crate) startup_codex_env: Option<OsString>,
    pub(crate) startup_pi_env: Option<OsString>,
    pub(crate) startup_agy_env: Option<OsString>,
    pub last_persist_error: Option<String>,
}

impl Default for UiPreferencesState {
    fn default() -> Self {
        Self {
            prefs: UiPreferences::default(),
            persistence_path: None,
            startup_codex_env: None,
            startup_pi_env: None,
            startup_agy_env: None,
            last_persist_error: None,
        }
    }
}

impl UiPreferencesState {
    pub(crate) fn startup_env_for(&self, harness: HarnessKind) -> Option<&OsString> {
        match harness {
            HarnessKind::Codex => self.startup_codex_env.as_ref(),
            HarnessKind::Pi => self.startup_pi_env.as_ref(),
            HarnessKind::Agy => self.startup_agy_env.as_ref(),
        }
    }
}

pub(crate) static THEME_PREF_STATE: Mutex<Option<ThemePreferenceState>> = Mutex::new(None);
pub(crate) static UI_PREFS_STATE: Mutex<Option<UiPreferencesState>> = Mutex::new(None);

/// Resolves the theme preference file path adjacent to the active SQLite database path.
pub fn theme_preference_path_for_db(db_path: &Path) -> PathBuf {
    match db_path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.join(THEME_PREFERENCE_FILE),
        _ => PathBuf::from(THEME_PREFERENCE_FILE),
    }
}

/// Resolves the UI preferences file path adjacent to `theme-preference.txt`.
pub fn ui_preferences_path_for_theme_path(theme_path: &Path) -> PathBuf {
    match theme_path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.join(UI_PREFERENCES_FILE),
        _ => PathBuf::from(UI_PREFERENCES_FILE),
    }
}

/// Reads the persisted [`ThemeMode`] from disk, returning `None` when missing or unreadable.
pub fn load_persisted_theme_mode(path: Option<&Path>) -> Option<ThemeMode> {
    let path = path?;
    let raw = std::fs::read_to_string(path).ok()?;
    ThemeMode::from_cli_str(&raw)
}

/// Reads persisted [`UiPreferences`] from disk, returning `None` when missing or unreadable.
pub fn load_persisted_ui_preferences(path: Option<&Path>) -> Option<UiPreferences> {
    let path = path?;
    let raw = std::fs::read_to_string(path).ok()?;
    Some(UiPreferences::from_conf_str(&raw))
}

fn write_atomic_text_file(path: &Path, payload: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let tmp_path = path.with_extension("tmp");
    if std::fs::write(&tmp_path, payload).is_ok() && std::fs::rename(&tmp_path, path).is_ok() {
        return Ok(());
    }
    let _ = std::fs::remove_file(&tmp_path);
    std::fs::write(path, payload)
}

/// Persists `mode` synchronously to `path` via write-and-rename (creating parent dirs if needed).
pub fn persist_theme_mode_to_path(path: &Path, mode: ThemeMode) -> std::io::Result<()> {
    let payload = match mode {
        ThemeMode::Dark => "dark\n",
        ThemeMode::Light => "light\n",
    };
    write_atomic_text_file(path, payload)
}

/// Persists `prefs` synchronously to `path` via write-and-rename.
pub fn persist_ui_preferences_to_path(path: &Path, prefs: &UiPreferences) -> std::io::Result<()> {
    let payload = prefs.to_conf_string();
    write_atomic_text_file(path, &payload)
}

const fn harness_env_var_name(harness: HarnessKind) -> &'static str {
    match harness {
        HarnessKind::Codex => "WORKBENCH_CODEX_PATH",
        HarnessKind::Pi => "WORKBENCH_PI_PATH",
        HarnessKind::Agy => "WORKBENCH_AGY_PATH",
    }
}

pub(crate) fn sync_harness_env_override(
    harness: HarnessKind,
    custom_path: Option<&str>,
    startup_env: Option<&OsString>,
) {
    let key = harness_env_var_name(harness);
    match custom_path.map(str::trim).filter(|p| !p.is_empty()) {
        Some(path) => {
            // SAFETY: called only on startup before spawning CoreRuntime or on the UI thread when
            // the user explicitly saves/resets a custom harness path for subsequent task spawns.
            unsafe {
                std::env::set_var(key, path);
            }
        }
        None => {
            // SAFETY: restores the original process startup env var (or clears our prior override).
            unsafe {
                match startup_env {
                    Some(orig) if !orig.is_empty() => std::env::set_var(key, orig),
                    _ => std::env::remove_var(key),
                }
            }
        }
    }
}

#[cfg(test)]
static GLOBAL_PREFS_TEST_LOCK: Mutex<()> = Mutex::new(());

/// Process-wide test synchronization guard serializing all unit tests that mutate global
/// `UI_PREFS_STATE` / `THEME_PREF_STATE` (including `init_theme_preference` in `theme/tokens.rs`
/// and `PrefsTestGuard` in `bridge/mod.rs`).
#[cfg(test)]
pub(crate) fn test_preferences_lock() -> std::sync::MutexGuard<'static, ()> {
    GLOBAL_PREFS_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Resets in-memory `UI_PREFS_STATE` for isolated unit tests without writing to a deleted
/// temporary persistence file left behind by another test.
#[cfg(test)]
pub(crate) fn reset_test_ui_preferences(prefs: UiPreferences) {
    let mut guard = UI_PREFS_STATE.lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some(UiPreferencesState {
        prefs,
        persistence_path: None,
        startup_codex_env: None,
        startup_pi_env: None,
        startup_agy_env: None,
        last_persist_error: None,
    });
}

/// Initializes process-wide [`ThemePreferenceState`] and [`UiPreferencesState`] at startup
/// without rewriting unchanged files.
pub fn init_theme_preference(initial_mode: ThemeMode, persistence_path: Option<PathBuf>) {
    #[cfg(test)]
    let _test_prefs_guard = test_preferences_lock();

    let loaded = load_persisted_theme_mode(persistence_path.as_deref());
    let ui_pref_path = persistence_path
        .as_deref()
        .map(ui_preferences_path_for_theme_path);
    let ui_prefs = load_persisted_ui_preferences(ui_pref_path.as_deref()).unwrap_or_default();

    let startup_codex_env = std::env::var_os("WORKBENCH_CODEX_PATH").filter(|v| !v.is_empty());
    let startup_pi_env = std::env::var_os("WORKBENCH_PI_PATH").filter(|v| !v.is_empty());
    let startup_agy_env = std::env::var_os("WORKBENCH_AGY_PATH").filter(|v| !v.is_empty());

    // Apply persisted custom binary overrides only when the parent environment did not already pin one.
    if startup_codex_env.is_none()
        && let Some(ref p) = ui_prefs.codex_path
    {
        sync_harness_env_override(HarnessKind::Codex, Some(p), None);
    }
    if startup_pi_env.is_none()
        && let Some(ref p) = ui_prefs.pi_path
    {
        sync_harness_env_override(HarnessKind::Pi, Some(p), None);
    }
    if startup_agy_env.is_none()
        && let Some(ref p) = ui_prefs.agy_path
    {
        sync_harness_env_override(HarnessKind::Agy, Some(p), None);
    }

    *THEME_PREF_STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(ThemePreferenceState {
        mode: initial_mode,
        persistence_path,
        last_persisted: loaded.or(Some(initial_mode)),
        last_persist_error: None,
    });
    *UI_PREFS_STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(UiPreferencesState {
        prefs: ui_prefs,
        persistence_path: ui_pref_path,
        startup_codex_env,
        startup_pi_env,
        startup_agy_env,
        last_persist_error: None,
    });

    super::tokens::notify_theme_revision();
}

/// Returns `(has_persistence_path, last_persist_error)` for truthful Settings status (`005` / E6).
pub fn ui_preferences_persist_status() -> (bool, Option<String>) {
    UI_PREFS_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|s| (s.persistence_path.is_some(), s.last_persist_error.clone()))
        .unwrap_or((false, None))
}

/// Returns combined `(has_any_persistence_path, combined_error)` covering both theme mode
/// persistence (`theme-preference.txt`) and UI preferences (`ui-preferences.conf`) (`005` / E6).
pub fn combined_preferences_persist_status() -> (bool, Option<String>) {
    let (has_ui, ui_err) = ui_preferences_persist_status();
    let (has_theme, theme_err) = THEME_PREF_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|s| (s.persistence_path.is_some(), s.last_persist_error.clone()))
        .unwrap_or((false, None));
    let combined_err = match (theme_err, ui_err) {
        (Some(t), Some(u)) => Some(format!("{t}；{u}")),
        (Some(t), None) => Some(t),
        (None, Some(u)) => Some(u),
        (None, None) => None,
    };
    (has_ui || has_theme, combined_err)
}

/// Retries persisting current theme mode to disk and updates `last_persist_error` (`005` / E6).
pub fn retry_persist_theme_preference() -> Result<(), String> {
    let target = THEME_PREF_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|s| s.persistence_path.clone().map(|p| (p, s.mode)));
    let Some((path, mode)) = target else {
        return Ok(());
    };
    match persist_theme_mode_to_path(&path, mode) {
        Ok(()) => {
            if let Some(st) = THEME_PREF_STATE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_mut()
            {
                st.last_persisted = Some(mode);
                st.last_persist_error = None;
            }
            super::tokens::notify_theme_revision();
            Ok(())
        }
        Err(err) => {
            let msg = format!("写入主题偏好失败：{err}");
            if let Some(st) = THEME_PREF_STATE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_mut()
            {
                st.last_persist_error = Some(msg.clone());
            }
            super::tokens::notify_theme_revision();
            Err(msg)
        }
    }
}

/// Retries persisting current UI preferences to disk and updates `last_persist_error` (`005` / E6).
pub fn retry_persist_ui_preferences() -> Result<(), String> {
    let target = UI_PREFS_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|s| s.persistence_path.clone().map(|p| (p, s.prefs.clone())));
    let Some((path, prefs)) = target else {
        return Ok(());
    };
    match persist_ui_preferences_to_path(&path, &prefs) {
        Ok(()) => {
            if let Some(st) = UI_PREFS_STATE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_mut()
            {
                st.last_persist_error = None;
            }
            super::tokens::notify_theme_revision();
            Ok(())
        }
        Err(err) => {
            let msg = format!("写入偏好文件失败：{err}");
            if let Some(st) = UI_PREFS_STATE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_mut()
            {
                st.last_persist_error = Some(msg.clone());
            }
            super::tokens::notify_theme_revision();
            Err(msg)
        }
    }
}

/// Retries persisting both failed theme mode and UI preferences to disk (`005` / E6).
pub fn retry_all_preferences_persistence() -> Result<(), String> {
    let theme_res = retry_persist_theme_preference();
    let ui_res = retry_persist_ui_preferences();
    match (theme_res, ui_res) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(t), Err(u)) => Err(format!("{t}；{u}")),
        (Err(t), Ok(())) => Err(t),
        (Ok(()), Err(u)) => Err(u),
    }
}

/// Returns a snapshot of the authoritative shared [`UiPreferences`].
pub fn current_ui_preferences() -> UiPreferences {
    UI_PREFS_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|s| s.prefs.clone())
        .unwrap_or_default()
}

pub(crate) fn update_ui_preferences(mutate: impl FnOnce(&mut UiPreferences)) {
    let (prefs, persist_path) = {
        let mut guard = UI_PREFS_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let state = guard.get_or_insert_with(|| UiPreferencesState {
            prefs: UiPreferences::default(),
            persistence_path: None,
            startup_codex_env: std::env::var_os("WORKBENCH_CODEX_PATH").filter(|v| !v.is_empty()),
            startup_pi_env: std::env::var_os("WORKBENCH_PI_PATH").filter(|v| !v.is_empty()),
            startup_agy_env: std::env::var_os("WORKBENCH_AGY_PATH").filter(|v| !v.is_empty()),
            last_persist_error: None,
        });
        mutate(&mut state.prefs);
        (state.prefs.clone(), state.persistence_path.clone())
    };
    if let Some(path) = persist_path {
        let write_err = persist_ui_preferences_to_path(&path, &prefs)
            .err()
            .map(|e| format!("已应用到当前会话，但写入磁盘失败：{e}"));
        if let Some(st) = UI_PREFS_STATE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            st.last_persist_error = write_err;
        }
    }
    super::tokens::notify_theme_revision();
}

pub(crate) fn update_ui_preferences_if_changed(
    mutate: impl FnOnce(&mut UiPreferences) -> bool,
) -> bool {
    let (changed, prefs, persist_path) = {
        let mut guard = UI_PREFS_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let state = guard.get_or_insert_with(|| UiPreferencesState {
            prefs: UiPreferences::default(),
            persistence_path: None,
            startup_codex_env: std::env::var_os("WORKBENCH_CODEX_PATH").filter(|v| !v.is_empty()),
            startup_pi_env: std::env::var_os("WORKBENCH_PI_PATH").filter(|v| !v.is_empty()),
            startup_agy_env: std::env::var_os("WORKBENCH_AGY_PATH").filter(|v| !v.is_empty()),
            last_persist_error: None,
        });
        let changed = mutate(&mut state.prefs);
        (changed, state.prefs.clone(), state.persistence_path.clone())
    };
    if !changed {
        return false;
    }
    if let Some(path) = persist_path {
        let write_err = persist_ui_preferences_to_path(&path, &prefs)
            .err()
            .map(|e| format!("已应用到当前会话，但写入磁盘失败：{e}"));
        if let Some(st) = UI_PREFS_STATE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            st.last_persist_error = write_err;
        }
    }
    super::tokens::notify_theme_revision();
    true
}

pub fn set_prose_font_size(size: ProseFontSize) {
    update_ui_preferences(|prefs| {
        prefs.prose_size = size;
        prefs.prose_size_px_x10 = None;
    });
}

pub fn set_code_font_size(size: CodeFontSize) {
    update_ui_preferences(|prefs| {
        prefs.code_size = size;
        prefs.code_size_px_x10 = None;
    });
}

pub fn set_prose_font_size_px(px_val: f32) {
    update_ui_preferences(|prefs| {
        prefs.set_prose_size_px(px_val);
    });
}

pub fn set_code_font_size_px(px_val: f32) {
    update_ui_preferences(|prefs| {
        prefs.set_code_size_px(px_val);
    });
}

pub fn set_default_approval_mode_preference(mode: DefaultApprovalMode) -> bool {
    update_ui_preferences_if_changed(|prefs| prefs.set_default_approval_mode(mode))
}

pub fn set_remote_access_enabled_preference(enabled: bool) {
    update_ui_preferences(|prefs| prefs.remote_access_enabled = enabled);
}

pub fn set_peer_share_channel_preference(channel: &str) {
    let key = channel.trim().to_string();
    update_ui_preferences(|prefs| prefs.peer_share_channel = key);
}

pub fn set_custom_public_addr_preference(addr: Option<String>) {
    update_ui_preferences(|prefs| prefs.custom_public_addr = addr);
}

pub fn set_ui_density(density: UiDensity) {
    update_ui_preferences(|prefs| prefs.density = density);
}

pub fn prompt_prediction_enabled() -> bool {
    current_ui_preferences().prompt_prediction_enabled
}

pub fn set_prompt_prediction_enabled(enabled: bool) {
    update_ui_preferences(|prefs| prefs.prompt_prediction_enabled = enabled);
}

pub fn set_humorous_process_copy(enabled: bool) {
    update_ui_preferences(|prefs| prefs.humorous_process_copy = enabled);
}

pub fn set_watchdog_prefs(config: &WatchdogConfig) -> bool {
    update_ui_preferences_if_changed(|prefs| {
        if prefs.watchdog_config() == *config {
            return false;
        }
        prefs.watchdog_timeout_secs = config.timeout_secs;
        prefs.watchdog_auto_wake_parent = config.auto_wake_parent;
        prefs.watchdog_judge_harness = config.judge.as_ref().map(|j| j.harness.code().to_owned());
        prefs.watchdog_judge_model = config.judge.as_ref().and_then(|j| j.model_id.clone());
        true
    })
}

pub fn set_auto_check_updates(enabled: bool) {
    update_ui_preferences(|prefs| prefs.auto_check_updates = enabled);
}

pub fn set_motion_preference(motion: MotionPreference) {
    update_ui_preferences(|prefs| {
        prefs.motion = motion;
    });
}

pub fn set_default_harness_preference(harness: HarnessKind) {
    update_ui_preferences(|prefs| {
        prefs.default_harness = harness;
    });
}

pub fn set_new_session_model_policy(policy: NewSessionModelPolicy) {
    update_ui_preferences_if_changed(|prefs| {
        if prefs.new_session_model_policy == policy {
            false
        } else {
            prefs.new_session_model_policy = policy;
            true
        }
    });
}

pub fn set_manual_default_model_preference(
    harness: HarnessKind,
    model_id: Option<String>,
) -> Option<String> {
    let cleaned = model_id
        .map(|m| sanitize_single_line(&m))
        .filter(|m| !m.is_empty());
    let result = cleaned.clone();
    update_ui_preferences_if_changed(|prefs| {
        if prefs.manual_default_model(harness) == cleaned.as_deref() {
            false
        } else {
            prefs.set_manual_default_model(harness, cleaned);
            true
        }
    });
    result
}

pub fn record_last_used_model_preference(harness: HarnessKind, model_id: String) -> bool {
    let cleaned = sanitize_single_line(&model_id);
    if cleaned.is_empty() {
        return false;
    }
    update_ui_preferences_if_changed(|prefs| prefs.set_last_used_model(harness, Some(cleaned)))
}

pub fn set_default_thinking_level_preference(
    harness: HarnessKind,
    level: Option<ThinkingLevel>,
) -> Option<ThinkingLevel> {
    update_ui_preferences_if_changed(|prefs| prefs.set_default_thinking_level(harness, level));
    level
}

pub fn record_last_new_session_mode_preference(harness: HarnessKind, mode_id: String) -> bool {
    let Some(cleaned) = sanitize_new_session_mode(harness, &mode_id) else {
        return false;
    };
    update_ui_preferences_if_changed(|prefs| {
        prefs.set_last_new_session_mode(harness, Some(cleaned))
    })
}

pub fn set_main_content_width_preference(width: Option<f32>) -> bool {
    update_ui_preferences_if_changed(|prefs| prefs.set_main_content_width_dip(width))
}

pub fn set_sidebar_width_preference(width: Option<f32>) -> bool {
    update_ui_preferences_if_changed(|prefs| prefs.set_sidebar_width_dip(width))
}

pub fn toggle_pinned_thread_preference(key: String) -> bool {
    let mut now_pinned = false;
    update_ui_preferences_if_changed(|prefs| {
        let cleaned = sanitize_single_line(&key);
        if cleaned.is_empty() {
            return false;
        }
        now_pinned = prefs.toggle_thread_pinned(cleaned);
        true
    });
    now_pinned
}

pub fn set_pinned_thread_preference(key: String, pinned: bool) -> bool {
    update_ui_preferences_if_changed(|prefs| prefs.set_thread_pinned(key, pinned))
}

pub fn toggle_detached_thread_preference(key: String) -> bool {
    let mut now_detached = false;
    update_ui_preferences_if_changed(|prefs| {
        let cleaned = sanitize_single_line(&key);
        if cleaned.is_empty() {
            return false;
        }
        now_detached = prefs.toggle_thread_detached(cleaned);
        true
    });
    now_detached
}

pub fn set_detached_thread_preference(key: String, detached: bool) -> bool {
    update_ui_preferences_if_changed(|prefs| prefs.set_thread_detached(key, detached))
}

pub fn set_hidden_workspace_preference(workspace_id: String, hidden: bool) -> bool {
    update_ui_preferences_if_changed(|prefs| prefs.set_workspace_hidden(workspace_id, hidden))
}

pub fn set_thread_unread_preference(key: String, outcome: TurnOutcome) -> bool {
    update_ui_preferences_if_changed(|prefs| prefs.set_thread_unread(key, outcome))
}

pub fn clear_thread_unread_preference(key: &str) -> bool {
    update_ui_preferences_if_changed(|prefs| prefs.clear_thread_unread(key))
}

pub fn clear_threads_unread_preference(keys: &[String]) -> usize {
    let mut removed = 0;
    update_ui_preferences_if_changed(|prefs| {
        removed = prefs.clear_threads_unread(keys);
        removed > 0
    });
    removed
}

pub fn clear_unread_prefix_preference(prefix: &str) -> usize {
    let mut removed = 0;
    update_ui_preferences_if_changed(|prefs| {
        removed = prefs.clear_unread_prefix(prefix);
        removed > 0
    });
    removed
}

pub fn set_session_nav_mode_preference(mode: SessionNavMode) -> bool {
    update_ui_preferences_if_changed(|prefs| prefs.set_session_nav_mode(mode))
}

pub fn open_session_tab_preference(key: String, insert_after: Option<&str>) -> bool {
    update_ui_preferences_if_changed(|prefs| prefs.open_session_tab(key, insert_after))
}

pub fn close_session_tab_preference(key: &str) -> Option<usize> {
    let mut pos = None;
    update_ui_preferences_if_changed(|prefs| {
        pos = prefs.close_session_tab(key);
        pos.is_some()
    });
    pos
}

pub fn close_session_tabs_preference(keys: &[String]) -> Vec<(String, usize)> {
    let mut removed = Vec::new();
    update_ui_preferences_if_changed(|prefs| {
        removed = prefs.close_session_tabs(keys);
        !removed.is_empty()
    });
    removed
}

pub fn set_session_tab_active_preference(key: Option<String>) -> bool {
    update_ui_preferences_if_changed(|prefs| prefs.set_session_tab_active(key))
}

pub fn replace_session_tab_preference(from: &str, to: String) -> bool {
    update_ui_preferences_if_changed(|prefs| prefs.replace_session_tab(from, to))
}

pub fn retain_session_tabs_preference(keep: impl Fn(&str) -> bool) -> usize {
    let mut removed = 0;
    update_ui_preferences_if_changed(|prefs| {
        removed = prefs.retain_session_tabs(&keep);
        removed > 0
    });
    removed
}

pub fn reconcile_session_tabs_preference(
    reconcile: impl FnOnce(&mut UiPreferences) -> bool,
) -> bool {
    update_ui_preferences_if_changed(reconcile)
}

pub fn seed_session_tabs_preference(keys: Vec<String>, active: Option<String>) -> bool {
    update_ui_preferences_if_changed(|prefs| {
        let mut changed = false;
        for key in keys {
            if prefs.open_session_tab(key, None) {
                changed = true;
            }
        }
        if prefs.set_session_tab_active(active) {
            changed = true;
        }
        changed
    })
}

/// Hydrates per-harness defaults from Core SQLite `app_preferences` only when local UI
/// preferences have no model/thinking defaults configured yet (`WO-012`).
pub fn hydrate_harness_defaults_if_unset(
    defaults: &BTreeMap<HarnessKind, HarnessDefaultConfig>,
) -> bool {
    if defaults.is_empty() {
        return false;
    }
    update_ui_preferences_if_changed(|prefs| {
        if !prefs.manual_default_models.is_empty()
            || !prefs.last_used_models.is_empty()
            || !prefs.default_thinking_levels.is_empty()
        {
            return false;
        }
        let mut changed = false;
        let mut has_any_model = false;
        for (&harness, cfg) in defaults {
            let clean = cfg.clone().normalized();
            if let Some(model_id) = clean.model_id {
                prefs.set_manual_default_model(harness, Some(model_id));
                has_any_model = true;
                changed = true;
            }
            if let Some(level) = clean.thinking_level
                && prefs.set_default_thinking_level(harness, Some(level))
            {
                changed = true;
            }
        }
        if has_any_model {
            prefs.new_session_model_policy = NewSessionModelPolicy::Manual;
        }
        changed
    })
}

/// Validates, applies, and persists an optional custom binary path for `harness`.
///
/// Passing `None` or whitespace clears the override and restores automatic discovery.
pub fn set_harness_binary_override(
    harness: HarnessKind,
    raw_path: Option<String>,
) -> Result<Option<String>, String> {
    let cleaned = raw_path
        .map(|s| s.trim().trim_matches('"').trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(ref p) = cleaned {
        let candidate = Path::new(p);
        if !workbench_core::process::discovery::executable_file(candidate) {
            return Err(format!(
                "{} 自定义路径不存在或不是可执行文件：{p}",
                harness.label()
            ));
        }
    }
    let startup_env = UI_PREFS_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|s| s.startup_env_for(harness).cloned());
    sync_harness_env_override(harness, cleaned.as_deref(), startup_env.as_ref());
    let result = cleaned.clone();
    update_ui_preferences(|prefs| {
        prefs.set_custom_binary_path(harness, cleaned);
    });
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_preferences_full_45_plus_key_conf_roundtrip_preserves_every_field() {
        let custom = UiPreferences {
            prose_size: ProseFontSize::ExtraLarge,
            code_size: CodeFontSize::Large,
            prose_size_px_x10: Some(185),
            code_size_px_x10: Some(165),
            density: UiDensity::Compact,
            motion: MotionPreference::Reduce,
            humorous_process_copy: false,
            prompt_prediction_enabled: true,
            auto_check_updates: false,
            watchdog_timeout_secs: Some(600),
            watchdog_judge_harness: Some("codex".into()),
            watchdog_judge_model: Some("gpt-5.4-mini".into()),
            watchdog_auto_wake_parent: false,
            default_harness: HarnessKind::Agy,
            default_approval_mode: DefaultApprovalMode::AutoWorkspace,
            codex_path: Some(r"D:\Tools\codex.exe".to_string()),
            pi_path: Some(r"D:\Tools\pi.cmd".to_string()),
            agy_path: Some(r"D:\Tools\agy.exe".to_string()),
            new_session_model_policy: NewSessionModelPolicy::Manual,
            manual_default_models: BTreeMap::from([
                (HarnessKind::Codex, "gpt-5.3-codex".to_string()),
                (HarnessKind::Pi, "claude-sonnet-4".to_string()),
                (HarnessKind::Agy, "gemini-4-neon".to_string()),
            ]),
            last_used_models: BTreeMap::from([
                (HarnessKind::Codex, "o3-pro".to_string()),
                (HarnessKind::Pi, "claude-opus-4".to_string()),
                (HarnessKind::Agy, "gemini-4-carbon".to_string()),
            ]),
            default_thinking_levels: BTreeMap::from([
                (HarnessKind::Codex, ThinkingLevel::Medium),
                (HarnessKind::Pi, ThinkingLevel::Low),
                (HarnessKind::Agy, ThinkingLevel::Max),
            ]),
            last_new_session_modes: BTreeMap::from([
                (HarnessKind::Codex, "codex-auto".to_string()),
                (HarnessKind::Pi, "default".to_string()),
                (HarnessKind::Agy, "accept-edits".to_string()),
            ]),
            main_content_width: Some(920),
            sidebar_width: Some(312),
            pinned_threads: BTreeSet::from([
                local_thread_pref_key("thr-pin-1"),
                remote_thread_pref_key("host-chaos", "r-pin-2"),
            ]),
            detached_threads: BTreeSet::from([
                local_thread_pref_key("thr-child-1"),
                remote_thread_pref_key("host-eva", "r-child-2"),
            ]),
            hidden_workspaces: BTreeSet::from(["ws-hidden-1".to_string()]),
            unread_threads: BTreeMap::from([
                (local_thread_pref_key("thr-unread-1"), TurnOutcome::Done),
                (
                    remote_thread_pref_key("host-eva", "r-unread-2"),
                    TurnOutcome::Failed,
                ),
            ]),
            session_nav_mode: SessionNavMode::Tabs,
            session_tabs: vec![
                local_thread_pref_key("thr-tab-1"),
                remote_thread_pref_key("host-eva", "r-tab-2"),
            ],
            session_tab_active: Some(local_thread_pref_key("thr-tab-1")),
            remote_access_enabled: false,
            peer_share_channel: "tailscale".to_string(),
            custom_public_addr: Some("box.example.com:9443".to_string()),
        };

        let conf = custom.to_conf_string();
        let line_count = conf.lines().filter(|l| !l.trim().is_empty()).count();
        assert!(
            line_count >= 45,
            "full UiPreferences serialization should emit 45+ keys, got {line_count}"
        );
        let reloaded = UiPreferences::from_conf_str(&conf);
        assert_eq!(reloaded, custom);
    }

    #[test]
    fn ui_preferences_legacy_compat_clamping_and_security_guards() {
        // Legacy numeric font presets, comments, unknown keys, out-of-range font sizes, and unsafe agy `auto`.
        let legacy = concat!(
            "# legacy gpui conf\n",
            "prose_size=16\n",
            "code_size=15.5\n",
            "prose_size_px=11\n",   // below 15px floor -> rejected
            "code_size_px=20.24\n", // snapped to 20.0 -> 200
            "density=comfortable\n",
            "reduce_motion=reduced\n",
            "watchdog_timeout_secs=off\n",
            "last_new_session_mode_agy=auto\n", // blocked by security invariant
            "main_content_width=100\n",         // clamped by core normalizer
            "sidebar_width=9999\n",             // clamped by core normalizer
            "session_tab_active=local:orphan\n", // not in session_tabs -> ignored
            "peer_share_channel=invalid\n",     // ignored -> keeps default "relay"
            "unknown_future_key=hello\n",
        );

        let parsed = UiPreferences::from_conf_str(legacy);
        assert_eq!(parsed.prose_size, ProseFontSize::Large);
        assert_eq!(parsed.code_size, CodeFontSize::Standard);
        assert_eq!(parsed.prose_size_px_x10, None);
        assert_eq!(parsed.effective_prose_size_px(), 17.5);
        assert_eq!(parsed.code_size_px_x10, Some(200));
        assert_eq!(parsed.effective_code_size_px(), 20.0);
        assert_eq!(parsed.density, UiDensity::Comfortable);
        assert_eq!(parsed.motion, MotionPreference::Reduce);
        assert_eq!(parsed.watchdog_timeout_secs, None);
        assert_eq!(parsed.last_new_session_mode(HarnessKind::Agy), None);
        assert_eq!(parsed.session_tab_active, None);
        assert_eq!(parsed.peer_share_channel, "relay");
        assert!(parsed.humorous_process_copy);
        assert!(parsed.auto_check_updates);
        assert!(parsed.remote_access_enabled);
        assert!(parsed.main_content_width.is_some());
        assert!(parsed.sidebar_width.is_some());

        // Font size parser rejects invalid / out-of-range values cleanly.
        assert!(parse_font_size_input("", 15.0, 24.0).is_err());
        assert!(parse_font_size_input("14.5", 15.0, 24.0).is_err());
        assert!(parse_font_size_input("25px", 15.0, 24.0).is_err());
        assert_eq!(parse_font_size_input("17.4px", 15.0, 24.0), Ok(17.5));
        assert_eq!(format_font_size_px(16.0), "16");
        assert_eq!(format_font_size_px(17.5), "17.5");
    }

    #[test]
    fn session_tabs_cap_dedup_and_disk_persistence_roundtrip() {
        let mut prefs = UiPreferences::default();
        for idx in 0..70 {
            let opened = prefs.open_session_tab(local_thread_pref_key(&format!("t-{idx}")), None);
            assert_eq!(opened, idx < MAX_SESSION_TABS);
        }
        assert_eq!(prefs.session_tabs.len(), MAX_SESSION_TABS);
        assert!(!prefs.open_session_tab(local_thread_pref_key("t-0"), None));

        assert!(prefs.set_session_tab_active(Some(local_thread_pref_key("t-1"))));
        assert_eq!(
            prefs.close_session_tab(&local_thread_pref_key("t-1")),
            Some(1)
        );
        assert_eq!(prefs.session_tab_active, None);

        let unique = format!(
            "sb-nsh-ui-pref-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        let temp_dir = std::env::temp_dir().join(unique);
        let db_path = temp_dir.join("workbench.db");
        let theme_path = theme_preference_path_for_db(&db_path);
        let pref_path = ui_preferences_path_for_theme_path(&theme_path);
        assert!(theme_path.ends_with(THEME_PREFERENCE_FILE));
        assert!(pref_path.ends_with(UI_PREFERENCES_FILE));

        persist_theme_mode_to_path(&theme_path, ThemeMode::Light).expect("persist theme");
        assert_eq!(
            load_persisted_theme_mode(Some(&theme_path)),
            Some(ThemeMode::Light)
        );
        persist_ui_preferences_to_path(&pref_path, &prefs).expect("persist prefs");
        let reloaded = load_persisted_ui_preferences(Some(&pref_path)).expect("reload prefs");
        assert_eq!(reloaded, prefs);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
