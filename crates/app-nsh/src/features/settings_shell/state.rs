//! Local reactive state, form dirty tracking, engine binary discovery, per-workspace default
//! harness sidecar persistence, and `Esc` / `mod+w` close interceptor logic for the independent
//! Settings window (`WO-214`).
//!
//! Strictly avoids mutating `UiStore::model` directly and never subscribes to streaming token
//! signals.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use nsh_core::element::try_os;
use nsh_core::prelude::*;
use workbench_core::model::{
    ArchivedThreadRecord, HarnessKind, SlashPromptTemplate, ThinkingLevel, WorkspaceProject,
};
use workbench_core::process::{
    discover_agy_binary_detailed, discover_codex_binary_detailed, discover_pi_binary_detailed,
};

use crate::runtime::bootstrap_snapshot;
use crate::store::UiStore;
use crate::theme::{
    INLINE_CHECK_DURATION, InlineCheckState, TOAST_DEFAULT_DURATION, ToastController, ToastTone,
    UiPreferences, format_font_size_px,
};
use crate::window::{SettingsGroup, SettingsSection};

use super::updater::AppUpdaterState;

pub const SETTINGS_NAV_WIDTH: f32 = 224.0;
pub const SETTINGS_NAV_GROUP_HEADER_HEIGHT: f32 = 28.0;
pub const SETTINGS_NAV_GROUP_INNER_GAP: f32 = 4.0;
pub const SETTINGS_NAV_ITEM_HEIGHT: f32 = 34.0;
pub const SETTINGS_NAV_GROUP_OUTER_GAP: f32 = 14.0;
pub const WORKSPACE_HARNESS_PREFS_FILE: &str = "workspace-harness-preferences.txt";

/// Cached local discovery state for one Harness binary shown in `SettingsSection::Engines`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineBinaryProbe {
    pub harness: HarnessKind,
    pub found_path: Option<String>,
    pub source_label: Option<String>,
    pub custom_override: Option<String>,
}

/// Active secondary confirmation modal / sub-overlay inside the Settings window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsConfirmModal {
    /// Confirm deleting a local `/` prompt template by name.
    DeleteSlashTemplate { name: String },
    /// Confirm removing a local workspace and migrating its history to `ws-uncategorized`.
    RemoveWorkspace { project_id: String, name: String },
    /// Confirm permanently purging all archived local threads.
    PurgeAllArchived { count: usize },
    /// Confirm discarding unsaved form edits when closing via `mod+w`.
    DiscardUnsavedAndClose,
}

/// Workspace sorting mode in `SettingsSection::Workspaces`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorkspaceSortMode {
    #[default]
    DefaultOrder,
    NameAsc,
    NameDesc,
}

impl WorkspaceSortMode {
    pub const ALL: [Self; 3] = [Self::DefaultOrder, Self::NameAsc, Self::NameDesc];

    pub const fn label(self) -> &'static str {
        match self {
            Self::DefaultOrder => "默认顺序",
            Self::NameAsc => "名称 A–Z",
            Self::NameDesc => "名称 Z–A",
        }
    }
}

/// Ordered `Esc` / `mod+w` decision resolved by [`decide_settings_close_action`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsCloseAction {
    /// Active IME composition is in progress — intercept and let the IME handle `Esc`.
    PassThroughIme,
    /// Dismiss an active sub-popover or secondary confirmation dialog first.
    DismissSubOverlay,
    /// Revert dirty unsaved form edits (triggered by `Esc`).
    RevertUnsavedEdits,
    /// Prompt user to confirm discarding dirty edits (triggered by `mod+w`).
    PromptUnsavedConfirm,
    /// Dismiss the Settings-scoped floating Toast pill.
    DismissToast,
    /// Allow the Settings window to close cleanly.
    AllowClose,
}

/// Pure priority stack governing `Esc` (`is_escape == true`) and `mod+w` (`is_escape == false`)
/// inside the independent Settings window.
pub const fn decide_settings_close_action(
    is_composing: bool,
    has_sub_overlay: bool,
    has_unsaved_edits: bool,
    toast_visible: bool,
    is_escape: bool,
) -> SettingsCloseAction {
    if is_composing {
        SettingsCloseAction::PassThroughIme
    } else if has_sub_overlay {
        SettingsCloseAction::DismissSubOverlay
    } else if has_unsaved_edits {
        if is_escape {
            SettingsCloseAction::RevertUnsavedEdits
        } else {
            SettingsCloseAction::PromptUnsavedConfirm
        }
    } else if toast_visible {
        SettingsCloseAction::DismissToast
    } else {
        SettingsCloseAction::AllowClose
    }
}

/// Maps a [`SettingsSection`] to its parent [`SettingsGroup`].
pub const fn section_group(section: SettingsSection) -> SettingsGroup {
    match section {
        SettingsSection::Appearance | SettingsSection::Engines | SettingsSection::Background => {
            SettingsGroup::Preferences
        }
        SettingsSection::Workspaces | SettingsSection::Archived | SettingsSection::Peers => {
            SettingsGroup::Management
        }
        SettingsSection::Usage | SettingsSection::Monitor => SettingsGroup::Diagnostics,
    }
}

/// Section subtitle shown beneath the page title.
pub const fn section_subtitle(section: SettingsSection) -> &'static str {
    match section {
        SettingsSection::Appearance => "主题模式、字体排版、材质透明度与低干扰动效偏好",
        SettingsSection::Engines => "Codex / Pi / agy 默认引擎、模型/思考档位、路径与 `/` 模板",
        SettingsSection::Background => "关闭主窗策略、系统托盘驻留、看门狗与超长会话保养",
        SettingsSection::Workspaces => "本地项目目录、默认引擎、显示隐藏与 Git Worktree 策略",
        SettingsSection::Archived => "搜索、查看、恢复或彻底清理已归档的本地会话及其子会话",
        SettingsSection::Peers => "将本机安全共享给手机或其他设备，并管理互联的远程主机",
        SettingsSection::Usage => "Token 消耗、费用趋势与多维明细",
        SettingsSection::Monitor => "进程内存遥测、Job Object 子进程与空闲回收状态",
    }
}

/// Truthful scope description displayed in the Settings page scope bar.
pub const fn section_scope_note(section: SettingsSection) -> &'static str {
    match section {
        SettingsSection::Appearance => "生效范围：立即应用到主窗与设置窗，并按字段写入本机偏好文件",
        SettingsSection::Engines => {
            "生效范围：默认引擎/模型/思考仅作用于后续新建会话，不影响历史会话"
        }
        SettingsSection::Background => {
            if cfg!(windows) {
                "生效范围：Windows 支持托盘驻留；关闭主窗策略即时生效"
            } else {
                "生效范围：当前平台关闭主窗将直接退出应用（无系统托盘常驻）"
            }
        }
        SettingsSection::Workspaces => {
            "生效范围：工作区目录、默认引擎与 Worktree 策略即时生效于后续新建与隔离会话"
        }
        SettingsSection::Archived => "生效范围：恢复操作立即将归档会话还原至本地列表",
        SettingsSection::Peers => "生效范围：配对与共享配置立即生效；中继地址修改后需重新连接生效",
        SettingsSection::Usage => "统计本机原生会话日志，费用按模型价目表估算，仅供参考",
        SettingsSection::Monitor => "生效范围：仅在查看本页时采样实时内存与子进程遥测",
    }
}

/// Compact glyph icon for each Settings section.
pub const fn section_icon_glyph(section: SettingsSection) -> &'static str {
    match section {
        SettingsSection::Appearance => "◐",
        SettingsSection::Engines => "⚙",
        SettingsSection::Background => "⧉",
        SettingsSection::Workspaces => "▣",
        SettingsSection::Archived => "⌸",
        SettingsSection::Peers => "⇄",
        SettingsSection::Usage => "◔",
        SettingsSection::Monitor => "∿",
    }
}

/// Exact Y offset (DIP) of each section item inside the 3-group navigation rail.
pub const fn settings_nav_indicator_y(section: SettingsSection) -> f32 {
    let header = SETTINGS_NAV_GROUP_HEADER_HEIGHT;
    let inner = SETTINGS_NAV_GROUP_INNER_GAP;
    let item = SETTINGS_NAV_ITEM_HEIGHT;
    let outer = SETTINGS_NAV_GROUP_OUTER_GAP;
    let g0 = header + inner;
    let g1 = header + inner * 3.0 + item * 3.0 + outer + header + inner;
    let g2 = g1 + inner * 2.0 + item * 3.0 + outer + header + inner;
    match section {
        SettingsSection::Appearance => g0,
        SettingsSection::Engines => g0 + item + inner,
        SettingsSection::Background => g0 + (item + inner) * 2.0,
        SettingsSection::Workspaces => g1,
        SettingsSection::Archived => g1 + item + inner,
        SettingsSection::Peers => g1 + (item + inner) * 2.0,
        SettingsSection::Usage => g2,
        SettingsSection::Monitor => g2 + item + inner,
    }
}

/// Resolves the sidecar preference file storing per-workspace default Harness overrides alongside `db_path`.
pub fn workspace_harness_prefs_path_for_db(db_path: &Path) -> PathBuf {
    let dir = db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    dir.join(WORKSPACE_HARNESS_PREFS_FILE)
}

/// Loads persisted per-workspace default Harness preferences (`project_id -> HarnessKind`).
pub fn load_project_default_harnesses(path: Option<&Path>) -> BTreeMap<String, HarnessKind> {
    let Some(path) = path else {
        return BTreeMap::new();
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((project_id, code)) = trimmed.split_once('=')
            && !project_id.trim().is_empty()
            && let Some(kind) = HarnessKind::from_code(code)
        {
            out.insert(project_id.trim().to_string(), kind);
        }
    }
    out
}

/// Persists per-workspace default Harness preferences atomically to disk.
pub fn persist_project_default_harnesses(
    path: &Path,
    prefs: &BTreeMap<String, HarnessKind>,
) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let mut body = String::new();
    for (project_id, kind) in prefs {
        let clean_id = project_id.replace(['\r', '\n', '='], "_");
        body.push_str(&clean_id);
        body.push('=');
        body.push_str(kind.code());
        body.push('\n');
    }
    std::fs::write(path, body)
}

/// Probes one Harness executable binary using `workbench_core::process::discover_*_detailed`.
pub fn probe_engine_binary(
    harness: HarnessKind,
    custom_override: Option<&str>,
) -> EngineBinaryProbe {
    let override_path = custom_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(Path::new);
    let (found_path, source_label) = match harness {
        HarnessKind::Codex => match discover_codex_binary_detailed(override_path) {
            Some(d) => (
                Some(d.path.to_string_lossy().to_string()),
                Some(d.source.as_str().to_string()),
            ),
            None => (None, None),
        },
        HarnessKind::Pi => match discover_pi_binary_detailed(override_path) {
            Some(d) => (
                Some(d.path.to_string_lossy().to_string()),
                Some(d.source.as_str().to_string()),
            ),
            None => (None, None),
        },
        HarnessKind::Agy => match discover_agy_binary_detailed(override_path) {
            Some(d) => (
                Some(d.path.to_string_lossy().to_string()),
                Some(d.source.as_str().to_string()),
            ),
            None => (None, None),
        },
    };
    EngineBinaryProbe {
        harness,
        found_path,
        source_label,
        custom_override: custom_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    }
}

/// Probes all three supported Harness binaries (`Codex`, `Pi`, `Agy`).
pub fn collect_engine_probes(prefs: &UiPreferences) -> BTreeMap<HarnessKind, EngineBinaryProbe> {
    let mut out = BTreeMap::new();
    for harness in [HarnessKind::Codex, HarnessKind::Pi, HarnessKind::Agy] {
        out.insert(
            harness,
            probe_engine_binary(harness, prefs.custom_binary_path(harness)),
        );
    }
    out
}

/// Filters archived threads by keyword against title, workspace name, harness label, or parent title.
pub fn filter_archived_threads<'a>(
    threads: &'a [ArchivedThreadRecord],
    query: &str,
) -> Vec<&'a ArchivedThreadRecord> {
    let needle = query.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return threads.iter().collect();
    }
    threads
        .iter()
        .filter(|rec| {
            rec.thread.title.to_ascii_lowercase().contains(&needle)
                || rec.workspace_name.to_ascii_lowercase().contains(&needle)
                || rec
                    .thread
                    .harness
                    .label()
                    .to_ascii_lowercase()
                    .contains(&needle)
                || rec
                    .parent_title
                    .as_deref()
                    .is_some_and(|p| p.to_ascii_lowercase().contains(&needle))
        })
        .collect()
}

/// Filters and sorts local workspaces according to search keyword, hidden toggle, and sort mode.
pub fn filter_and_sort_workspaces(
    workspaces: &[WorkspaceProject],
    prefs: &UiPreferences,
    query: &str,
    show_hidden: bool,
    sort_mode: WorkspaceSortMode,
) -> Vec<WorkspaceProject> {
    let needle = query.trim().to_ascii_lowercase();
    let mut list: Vec<WorkspaceProject> = workspaces
        .iter()
        .filter(|ws| {
            let hidden = prefs.is_workspace_hidden(&ws.id);
            if hidden && !show_hidden {
                return false;
            }
            if needle.is_empty() {
                return true;
            }
            ws.name.to_ascii_lowercase().contains(&needle)
                || ws.path.to_ascii_lowercase().contains(&needle)
        })
        .cloned()
        .collect();

    match sort_mode {
        WorkspaceSortMode::DefaultOrder => {}
        WorkspaceSortMode::NameAsc => {
            list.sort_by(|a, b| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            });
        }
        WorkspaceSortMode::NameDesc => {
            list.sort_by(|a, b| {
                b.name
                    .to_ascii_lowercase()
                    .cmp(&a.name.to_ascii_lowercase())
            });
        }
    }
    list
}

/// Editable form state for the Settings window (stored per `UiStore` instance).
#[derive(Debug, Clone)]
pub struct SettingsFormDrafts {
    pub prose_font_input: String,
    pub prose_font_error: Option<String>,
    pub code_font_input: String,
    pub code_font_error: Option<String>,

    pub codex_path_input: String,
    pub pi_path_input: String,
    pub agy_path_input: String,
    pub default_model_harness: HarnessKind,
    pub manual_model_input: String,

    pub tpl_editing_original_name: Option<String>,
    pub tpl_baseline: Option<SlashPromptTemplate>,
    pub tpl_name_input: String,
    pub tpl_desc_input: String,
    pub tpl_model_input: String,
    pub tpl_body_input: String,
    pub tpl_harness: Option<HarnessKind>,
    pub tpl_thinking: Option<ThinkingLevel>,

    pub workspace_path_input: String,
    pub workspace_search_query: String,
    pub workspace_show_hidden: bool,
    pub workspace_sort_mode: WorkspaceSortMode,
    pub marked_workspace_id: Option<String>,

    pub archived_search_query: String,
}

impl SettingsFormDrafts {
    pub fn from_preferences(prefs: &UiPreferences) -> Self {
        let default_model_harness = prefs.default_harness;
        Self {
            prose_font_input: format_font_size_px(prefs.effective_prose_size_px()),
            prose_font_error: None,
            code_font_input: format_font_size_px(prefs.effective_code_size_px()),
            code_font_error: None,
            codex_path_input: prefs.codex_path.clone().unwrap_or_default(),
            pi_path_input: prefs.pi_path.clone().unwrap_or_default(),
            agy_path_input: prefs.agy_path.clone().unwrap_or_default(),
            default_model_harness,
            manual_model_input: prefs
                .manual_default_model(default_model_harness)
                .unwrap_or("")
                .to_string(),
            tpl_editing_original_name: None,
            tpl_baseline: None,
            tpl_name_input: String::new(),
            tpl_desc_input: String::new(),
            tpl_model_input: String::new(),
            tpl_body_input: String::new(),
            tpl_harness: None,
            tpl_thinking: None,
            workspace_path_input: String::new(),
            workspace_search_query: String::new(),
            workspace_show_hidden: true,
            workspace_sort_mode: WorkspaceSortMode::DefaultOrder,
            marked_workspace_id: None,
            archived_search_query: String::new(),
        }
    }

    pub fn harness_path(&self, harness: HarnessKind) -> &str {
        match harness {
            HarnessKind::Codex => &self.codex_path_input,
            HarnessKind::Pi => &self.pi_path_input,
            HarnessKind::Agy => &self.agy_path_input,
        }
    }

    pub fn set_harness_path(&mut self, harness: HarnessKind, value: String) {
        match harness {
            HarnessKind::Codex => self.codex_path_input = value,
            HarnessKind::Pi => self.pi_path_input = value,
            HarnessKind::Agy => self.agy_path_input = value,
        }
    }

    pub fn clear_template_form(&mut self) {
        self.tpl_editing_original_name = None;
        self.tpl_baseline = None;
        self.tpl_name_input.clear();
        self.tpl_desc_input.clear();
        self.tpl_model_input.clear();
        self.tpl_body_input.clear();
        self.tpl_harness = None;
        self.tpl_thinking = None;
    }

    pub fn load_template_form(&mut self, tpl: &SlashPromptTemplate) {
        self.tpl_editing_original_name = Some(tpl.name.clone());
        self.tpl_baseline = Some(tpl.clone());
        self.tpl_name_input = tpl.name.clone();
        self.tpl_desc_input = tpl.description.clone();
        self.tpl_model_input = tpl.model.clone().unwrap_or_default();
        self.tpl_body_input = tpl.body.clone();
        self.tpl_harness = tpl.harness;
        self.tpl_thinking = tpl.thinking;
    }

    fn slash_template_baseline(
        &self,
        templates: &[SlashPromptTemplate],
    ) -> (
        String,
        String,
        Option<HarnessKind>,
        String,
        Option<ThinkingLevel>,
        String,
    ) {
        if let Some(tpl) = self.tpl_baseline.as_ref() {
            return (
                tpl.name.clone(),
                tpl.description.clone(),
                tpl.harness,
                tpl.model.clone().unwrap_or_default(),
                tpl.thinking,
                tpl.body.clone(),
            );
        }
        if let Some(orig) = self.tpl_editing_original_name.as_deref()
            && let Some(tpl) = templates.iter().find(|t| t.name.eq_ignore_ascii_case(orig))
        {
            return (
                tpl.name.clone(),
                tpl.description.clone(),
                tpl.harness,
                tpl.model.clone().unwrap_or_default(),
                tpl.thinking,
                tpl.body.clone(),
            );
        }
        (
            String::new(),
            String::new(),
            None,
            String::new(),
            None,
            String::new(),
        )
    }

    /// Returns `true` when any slash template editor field differs from its loaded baseline.
    pub fn has_slash_template_unsaved_edits(&self, templates: &[SlashPromptTemplate]) -> bool {
        let (base_name, base_desc, base_harness, base_model, base_thinking, base_body) =
            self.slash_template_baseline(templates);
        self.tpl_name_input != base_name
            || self.tpl_desc_input != base_desc
            || self.tpl_harness != base_harness
            || self.tpl_model_input != base_model
            || self.tpl_thinking != base_thinking
            || self.tpl_body_input != base_body
    }

    /// Returns `true` when any editable Settings form field differs from its persisted baseline.
    pub fn has_unsaved_edits(
        &self,
        prefs: &UiPreferences,
        templates: &[SlashPromptTemplate],
    ) -> bool {
        for harness in [HarnessKind::Codex, HarnessKind::Pi, HarnessKind::Agy] {
            let saved = prefs.custom_binary_path(harness).unwrap_or("");
            if self.harness_path(harness).trim() != saved.trim() {
                return true;
            }
        }
        let saved_manual_model = prefs
            .manual_default_model(self.default_model_harness)
            .unwrap_or("");
        if self.manual_model_input.trim() != saved_manual_model.trim() {
            return true;
        }
        if self.has_slash_template_unsaved_edits(templates) {
            return true;
        }
        if !self.workspace_path_input.trim().is_empty() {
            return true;
        }
        false
    }

    /// Reverts all dirty editable fields back to their saved authoritative baselines.
    pub fn revert_unsaved_edits(
        &mut self,
        prefs: &UiPreferences,
        templates: &[SlashPromptTemplate],
    ) {
        self.prose_font_input = format_font_size_px(prefs.effective_prose_size_px());
        self.prose_font_error = None;
        self.code_font_input = format_font_size_px(prefs.effective_code_size_px());
        self.code_font_error = None;
        for harness in [HarnessKind::Codex, HarnessKind::Pi, HarnessKind::Agy] {
            let saved = prefs.custom_binary_path(harness).unwrap_or("").to_string();
            self.set_harness_path(harness, saved);
        }
        self.manual_model_input = prefs
            .manual_default_model(self.default_model_harness)
            .unwrap_or("")
            .to_string();
        let (base_name, base_desc, base_harness, base_model, base_thinking, base_body) =
            self.slash_template_baseline(templates);
        self.tpl_name_input = base_name;
        self.tpl_desc_input = base_desc;
        self.tpl_harness = base_harness;
        self.tpl_model_input = base_model;
        self.tpl_thinking = base_thinking;
        self.tpl_body_input = base_body;
        self.workspace_path_input.clear();
    }
}

/// Complete Settings-window-local reactive state isolated from the main workbench window.
pub struct SettingsShellState {
    /// Local revision bumped on any Settings-local state mutation (drafts, modals, probes, toast).
    pub rev: Signal<u64>,
    pub drafts: RefCell<SettingsFormDrafts>,
    pub confirm_modal: RefCell<Option<SettingsConfirmModal>>,
    pub engine_probes: RefCell<BTreeMap<HarnessKind, EngineBinaryProbe>>,
    pub project_default_harnesses: RefCell<BTreeMap<String, HarnessKind>>,
    pub project_harness_prefs_path: Option<PathBuf>,
    pub feedback: RefCell<Option<(bool, String)>>,
    pub toast: RefCell<ToastController>,
    pub inline_check: RefCell<InlineCheckState>,
    pub copied_key: RefCell<Option<String>>,
    pub input_composing: RefCell<bool>,
    pub updater: AppUpdaterState,
    pub archived_loaded_for_mount: RefCell<bool>,
}

impl SettingsShellState {
    pub fn new(ui: &UiStore) -> Self {
        let prefs = ui.preferences.get_untracked();
        let db_path = bootstrap_snapshot().and_then(|s| s.db_path);
        let prefs_path = db_path.as_deref().map(workspace_harness_prefs_path_for_db);
        let project_harnesses = load_project_default_harnesses(prefs_path.as_deref());
        let mut drafts = SettingsFormDrafts::from_preferences(&prefs);
        let active_ws = ui.model.borrow().active_workspace_id.clone();
        if !active_ws.trim().is_empty() {
            drafts.marked_workspace_id = Some(active_ws);
        }
        Self {
            rev: signal(0),
            drafts: RefCell::new(drafts),
            confirm_modal: RefCell::new(None),
            engine_probes: RefCell::new(collect_engine_probes(&prefs)),
            project_default_harnesses: RefCell::new(project_harnesses),
            project_harness_prefs_path: prefs_path,
            feedback: RefCell::new(None),
            toast: RefCell::new(ToastController::default()),
            inline_check: RefCell::new(InlineCheckState::default()),
            copied_key: RefCell::new(None),
            input_composing: RefCell::new(false),
            updater: AppUpdaterState::new(),
            archived_loaded_for_mount: RefCell::new(false),
        }
    }

    /// Idempotently claims the one-time initial `ListArchivedThreads` dispatch per mount cycle.
    pub fn claim_initial_archived_load(&self) -> bool {
        let mut loaded = self.archived_loaded_for_mount.borrow_mut();
        if *loaded {
            return false;
        }
        *loaded = true;
        true
    }

    /// Re-derives all editable form drafts from the current authoritative `UiPreferences`,
    /// clears every transient modal/toast/feedback/IME flag, and refreshes engine probes when
    /// the Settings window opens or re-mounts (`DECISION-MEMO §6.4`).
    pub fn reset_for_window_open(&self, ui: &UiStore) {
        let prefs = ui.preferences.get_untracked();
        let mut next_drafts = SettingsFormDrafts::from_preferences(&prefs);
        let active_ws = ui.model.borrow().active_workspace_id.clone();
        if !active_ws.trim().is_empty() {
            next_drafts.marked_workspace_id = Some(active_ws);
        }
        *self.drafts.borrow_mut() = next_drafts;
        *self.confirm_modal.borrow_mut() = None;
        *self.feedback.borrow_mut() = None;
        self.toast.borrow_mut().dismiss();
        *self.inline_check.borrow_mut() = InlineCheckState::default();
        *self.copied_key.borrow_mut() = None;
        *self.input_composing.borrow_mut() = false;
        *self.archived_loaded_for_mount.borrow_mut() = false;
        *self.engine_probes.borrow_mut() = collect_engine_probes(&prefs);
        if let Some(ref path) = self.project_harness_prefs_path {
            *self.project_default_harnesses.borrow_mut() =
                load_project_default_harnesses(Some(path.as_path()));
        }
        self.bump();
    }

    /// Clears transient Settings-window UI overlays, toasts, and IME flags on close/unmount.
    pub fn reset_ephemeral_on_close(&self) {
        *self.confirm_modal.borrow_mut() = None;
        *self.feedback.borrow_mut() = None;
        self.toast.borrow_mut().dismiss();
        *self.inline_check.borrow_mut() = InlineCheckState::default();
        *self.copied_key.borrow_mut() = None;
        *self.input_composing.borrow_mut() = false;
        *self.archived_loaded_for_mount.borrow_mut() = false;
    }

    pub fn bump(&self) {
        let next = self.rev.get_untracked().wrapping_add(1);
        self.rev.set(next);
    }

    pub fn set_feedback(&self, is_error: bool, message: impl Into<String>) {
        *self.feedback.borrow_mut() = Some((is_error, message.into()));
        self.bump();
    }

    pub fn clear_feedback(&self) {
        if self.feedback.borrow_mut().take().is_some() {
            self.bump();
        }
    }

    pub fn show_toast(self: &Rc<Self>, tone: ToastTone, message: impl Into<String>) -> u64 {
        let seq = self.toast.borrow_mut().show(tone, message);
        self.bump();
        if try_os().is_some() {
            let weak = Rc::downgrade(self);
            spawn(async move {
                timer(TOAST_DEFAULT_DURATION).await;
                if let Some(st) = weak.upgrade()
                    && st.toast.borrow_mut().dismiss_if_id(seq)
                {
                    st.bump();
                }
            });
        }
        seq
    }

    pub fn dismiss_toast(&self) -> bool {
        if self.toast.borrow_mut().dismiss() {
            self.bump();
            true
        } else {
            false
        }
    }

    pub fn mark_inline_check(self: &Rc<Self>, key: impl Into<String>) {
        let seq = self.inline_check.borrow_mut().trigger(key);
        self.bump();
        if try_os().is_some() {
            let weak = Rc::downgrade(self);
            spawn(async move {
                timer(INLINE_CHECK_DURATION).await;
                if let Some(st) = weak.upgrade()
                    && st.inline_check.borrow_mut().clear_if_seq(seq)
                {
                    st.bump();
                }
            });
        }
    }

    pub fn is_inline_checked(&self, key: &str) -> bool {
        self.inline_check.borrow().is_active(key)
    }

    pub fn mark_copied(self: &Rc<Self>, key: String) {
        *self.copied_key.borrow_mut() = Some(key.clone());
        self.bump();
        if try_os().is_some() {
            let weak = Rc::downgrade(self);
            spawn(async move {
                timer(INLINE_CHECK_DURATION).await;
                if let Some(st) = weak.upgrade()
                    && st.copied_key.borrow().as_deref() == Some(key.as_str())
                {
                    *st.copied_key.borrow_mut() = None;
                    st.bump();
                }
            });
        }
    }

    pub fn refresh_engine_probes(&self, prefs: &UiPreferences) {
        *self.engine_probes.borrow_mut() = collect_engine_probes(prefs);
        self.bump();
    }

    pub fn set_confirm_modal(&self, modal: Option<SettingsConfirmModal>) {
        *self.confirm_modal.borrow_mut() = modal;
        self.bump();
    }

    pub fn clear_section_ephemeral_modals(&self, next_section: SettingsSection) {
        let should_clear = match self.confirm_modal.borrow().as_ref() {
            Some(SettingsConfirmModal::DeleteSlashTemplate { .. }) => {
                next_section != SettingsSection::Engines
            }
            Some(SettingsConfirmModal::RemoveWorkspace { .. }) => {
                next_section != SettingsSection::Workspaces
            }
            Some(SettingsConfirmModal::PurgeAllArchived { .. }) => {
                next_section != SettingsSection::Archived
            }
            Some(SettingsConfirmModal::DiscardUnsavedAndClose) => true,
            None => false,
        };
        if should_clear {
            *self.confirm_modal.borrow_mut() = None;
            self.bump();
        }
    }

    pub fn set_project_default_harness(
        &self,
        project_id: String,
        harness: Option<HarnessKind>,
    ) -> Result<(), String> {
        {
            let mut map = self.project_default_harnesses.borrow_mut();
            match harness {
                Some(kind) => {
                    map.insert(project_id, kind);
                }
                None => {
                    map.remove(&project_id);
                }
            }
        }
        if let Some(ref path) = self.project_harness_prefs_path {
            let snapshot = self.project_default_harnesses.borrow().clone();
            persist_project_default_harnesses(path, &snapshot)
                .map_err(|err| format!("保存工作区默认引擎偏好失败：{err}"))?;
        }
        self.bump();
        Ok(())
    }

    pub fn has_unsaved_edits(&self, ui: &UiStore) -> bool {
        let prefs = ui.preferences.get_untracked();
        let templates = ui.model.borrow().slash_templates.clone();
        self.drafts.borrow().has_unsaved_edits(&prefs, &templates)
    }

    /// Synchronizes the slash template editor after external `CoreEvent::SlashTemplatesUpdated`
    /// arrives (e.g. edited from `208` composer slash modal) without clobbering active unsaved edits.
    pub fn sync_from_slash_templates_updated(&self, templates: &[SlashPromptTemplate]) {
        let mut drafts = self.drafts.borrow_mut();
        let Some(orig_name) = drafts.tpl_editing_original_name.clone() else {
            return;
        };
        let is_dirty = drafts.has_slash_template_unsaved_edits(templates);
        if let Some(found) = templates
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(&orig_name))
        {
            if !is_dirty {
                drafts.load_template_form(found);
            } else {
                // Keep user's unsaved form edits intact; update baseline for dirty/revert tracking.
                drafts.tpl_baseline = Some(found.clone());
            }
        } else if !is_dirty {
            // Template was deleted externally (e.g. from `208`) while clean. Reset editor cleanly.
            drafts.clear_template_form();
        } else {
            // Template was deleted externally while user had unsaved edits: preserve typed content
            // and detach original name so user can still save as a new template.
            drafts.tpl_editing_original_name = None;
            drafts.tpl_baseline = None;
        }
        drop(drafts);
        if let Some(SettingsConfirmModal::DeleteSlashTemplate { name }) =
            self.confirm_modal.borrow().as_ref()
            && !templates.iter().any(|t| t.name.eq_ignore_ascii_case(name))
        {
            *self.confirm_modal.borrow_mut() = None;
        }
        self.bump();
    }

    /// Evaluates and executes the Settings close interceptor (`Esc` / `mod+w`).
    /// Returns `true` when the key was consumed (preventing window close), or `false` when the
    /// Settings window is clean and may close immediately.
    pub fn intercept_close(self: &Rc<Self>, ui: &UiStore, is_escape: bool) -> bool {
        let composing = ui.overlays.borrow().is_composing || *self.input_composing.borrow();
        let has_sub_overlay = self.confirm_modal.borrow().is_some();
        let has_unsaved = self.has_unsaved_edits(ui);
        let toast_visible = self.toast.borrow().is_visible();

        match decide_settings_close_action(
            composing,
            has_sub_overlay,
            has_unsaved,
            toast_visible,
            is_escape,
        ) {
            SettingsCloseAction::PassThroughIme => true,
            SettingsCloseAction::DismissSubOverlay => {
                *self.confirm_modal.borrow_mut() = None;
                self.bump();
                true
            }
            SettingsCloseAction::RevertUnsavedEdits => {
                let prefs = ui.preferences.get_untracked();
                let templates = ui.model.borrow().slash_templates.clone();
                self.drafts
                    .borrow_mut()
                    .revert_unsaved_edits(&prefs, &templates);
                self.show_toast(ToastTone::Info, "已还原未保存的修改");
                true
            }
            SettingsCloseAction::PromptUnsavedConfirm => {
                *self.confirm_modal.borrow_mut() =
                    Some(SettingsConfirmModal::DiscardUnsavedAndClose);
                self.bump();
                true
            }
            SettingsCloseAction::DismissToast => {
                self.dismiss_toast();
                true
            }
            SettingsCloseAction::AllowClose => {
                ui.signals.monitor_live_enabled.set(false);
                false
            }
        }
    }
}

thread_local! {
    static SETTINGS_STATES: RefCell<HashMap<usize, Rc<SettingsShellState>>> =
        RefCell::new(HashMap::new());
}

fn store_key(ui: &UiStore) -> usize {
    (ui as *const UiStore) as usize
}

/// Retrieves or lazily constructs the [`SettingsShellState`] bound to `ui`.
pub fn ensure_settings_state(ui: &UiStore) -> Rc<SettingsShellState> {
    let key = store_key(ui);
    SETTINGS_STATES.with(|map| {
        if let Some(existing) = map.borrow().get(&key) {
            return Rc::clone(existing);
        }
        let created = Rc::new(SettingsShellState::new(ui));
        map.borrow_mut().insert(key, Rc::clone(&created));
        created
    })
}

/// Removes the [`SettingsShellState`] bound to `ui` (used for deterministic test isolation and teardown).
pub fn remove_settings_state(ui: &UiStore) {
    let key = store_key(ui);
    SETTINGS_STATES.with(|map| {
        map.borrow_mut().remove(&key);
    });
}
