//! Unified `Ctrl+K` five-domain command palette overlay (`WO-213`).
//!
//! 1:1 migration of `crates/app/src/layout/palette.rs` into the NSH reactive architecture:
//! - Five domains:
//!   1. Session jump (local threads, FTS5 message body hits with snippets, current-session prompts)
//!   2. Global quick actions (all 23 built-in commands)
//!   3. Workspace switching & active-thread confirmed file changes
//!   4. Direct jump to all 8 `SettingsSection` segments
//!   5. Externally registered `PaletteCommandRegistry` domain commands
//! - Strictly isolated search consumer: `UiIntent::SearchThreads { consumer: SearchConsumer::Palette, .. }`
//! - Fuzzy matching, relevance ranking, and UTF-8-safe inline highlight spans
//! - Keyboard `Up`/`Down`/`Enter`/`Tab`/`Shift+Tab` navigation + Chinese IME `is_composing` guard
//! - Paginated search results (`LoadMoreThreads`)
//! - Strictly reuses parent shell `Ctrl+K` & `Esc` bindings and `>= 15px` UI typography floor.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Duration;

use nsh_core::element::input;
use nsh_core::keymap::{Key, Keystroke, Modifiers, When};
use nsh_core::prelude::*;
use workbench_core::model::{
    HarnessKind, SearchHighlightSpan, SearchMatchRole, ThreadPromptAnchor, ThreadSearchPage,
    ThreadSearchResult, ThreadSummary, TranscriptItem, TranscriptSearchHit, WorkbenchStore,
    WorkspaceProject, build_match_snippet, find_highlight_spans, split_search_terms,
};
use workbench_core::theme::ThemeMode;

use crate::config::shortcut_label;
use crate::contracts::{
    FeatureCtx, FilesSubTab, OverlayDismissTarget, PaletteCommandRegistry,
    PaletteCommandSpec as RegistryCommandSpec, ReviewSubTab, RightPanelRoute, SearchConsumer,
    UiIntent, UiPreferencePatch,
};
use crate::shell::shortcuts::ShellFocusRegion;
use crate::theme::{
    GlassRole, MotionPreference, NshTheme, SessionNavMode, ToastTone, current_theme,
    current_theme_mode, effective_reduce_motion, glass,
};
use crate::window::{SettingsSection, mica_enabled};

use super::{
    CommandsFeatureState, UI_MIN_FONT_PX, code_font_px, show_local_toast,
    sync_overlay_composing_flag, ui_font_px, ui_primary_font_px,
};

/// Page size for `Ctrl+K` FTS5 local thread search (`SearchConsumer::Palette`).
pub const PALETTE_SEARCH_PAGE_SIZE: usize = 20;

/// Debounce interval before dispatching SQLite FTS5 search from palette input.
pub const PALETTE_SEARCH_DEBOUNCE: Duration = Duration::from_millis(90);

/// Built-in application commands surfaced in `Ctrl+K` (1:1 parity with GPUI `PALETTE_COMMANDS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PaletteCommandKind {
    NewThreadDefault,
    NewThreadCodex,
    NewThreadPi,
    NewThreadAgy,
    FilterSidebar,
    FocusComposer,
    SelectModel,
    SelectThinking,
    SelectAgyMode,
    OpenPending,
    OpenChanges,
    OpenLibrary,
    OpenSessionPrompts,
    OpenSettings,
    OpenWorkspaces,
    OpenPeers,
    OpenMonitor,
    OpenLocalDir,
    ImportLocalSessions,
    ToggleTheme,
    ToggleReduceMotion,
    ToggleRightPanel,
    ToggleSessionNavMode,
}

/// Metadata for a built-in palette quick action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuiltinCommandSpec {
    pub id: &'static str,
    pub kind: PaletteCommandKind,
    pub title: &'static str,
    pub description: &'static str,
    pub category: &'static str,
    pub shortcut: Option<&'static str>,
    pub keywords: &'static str,
}

/// All 23 built-in global quick actions (1:1 with `crates/app/src/layout/palette.rs`).
pub const PALETTE_COMMANDS: [BuiltinCommandSpec; 23] = [
    BuiltinCommandSpec {
        id: "builtin.new_thread_default",
        kind: PaletteCommandKind::NewThreadDefault,
        title: "按默认引擎新建会话",
        description: "按当前项目或全局解析出的默认引擎创建新会话",
        category: "会话",
        shortcut: Some("Ctrl+N"),
        keywords: "new thread default 新建 默认 会话",
    },
    BuiltinCommandSpec {
        id: "builtin.new_thread_codex",
        kind: PaletteCommandKind::NewThreadCodex,
        title: "新建 Codex 会话",
        description: "在当前工作区以 Codex 引擎创建新会话",
        category: "会话",
        shortcut: None,
        keywords: "new thread codex 新建 会话 引擎",
    },
    BuiltinCommandSpec {
        id: "builtin.new_thread_pi",
        kind: PaletteCommandKind::NewThreadPi,
        title: "新建 Pi 会话",
        description: "在当前工作区以 Pi 引擎创建新会话",
        category: "会话",
        shortcut: None,
        keywords: "new thread pi 新建 会话 引擎",
    },
    BuiltinCommandSpec {
        id: "builtin.new_thread_agy",
        kind: PaletteCommandKind::NewThreadAgy,
        title: "新建 agy 会话",
        description: "在当前工作区以 agy 引擎创建新会话",
        category: "会话",
        shortcut: None,
        keywords: "new thread agy antigravity 新建 会话 引擎",
    },
    BuiltinCommandSpec {
        id: "builtin.filter_sidebar",
        kind: PaletteCommandKind::FilterSidebar,
        title: "筛选侧栏会话",
        description: "展开并聚焦侧栏行内过滤输入框",
        category: "导航",
        shortcut: None,
        keywords: "filter sidebar tree 筛选 过滤 侧栏",
    },
    BuiltinCommandSpec {
        id: "builtin.focus_composer",
        kind: PaletteCommandKind::FocusComposer,
        title: "聚焦输入坞",
        description: "将键盘焦点直接移动到对话输入区",
        category: "导航",
        shortcut: None,
        keywords: "focus composer input 聚焦 输入 输入框",
    },
    BuiltinCommandSpec {
        id: "builtin.select_model",
        kind: PaletteCommandKind::SelectModel,
        title: "选择模型",
        description: "打开当前引擎的模型选择器",
        category: "引擎",
        shortcut: Some("Ctrl+Shift+M"),
        keywords: "model picker 选择 模型 切换",
    },
    BuiltinCommandSpec {
        id: "builtin.select_thinking",
        kind: PaletteCommandKind::SelectThinking,
        title: "选择思考档位",
        description: "打开推理/思考深度档位选择器",
        category: "引擎",
        shortcut: Some("Ctrl+Shift+T"),
        keywords: "thinking reasoning 思考 推理 档位",
    },
    BuiltinCommandSpec {
        id: "builtin.select_agy_mode",
        kind: PaletteCommandKind::SelectAgyMode,
        title: "切换 agy 执行模式",
        description: "在本地 agy 会话中打开权限/执行模式菜单",
        category: "引擎",
        shortcut: Some("Ctrl+Shift+P"),
        keywords: "agy mode permission 模式 权限",
    },
    BuiltinCommandSpec {
        id: "builtin.open_pending",
        kind: PaletteCommandKind::OpenPending,
        title: "查看待处理交互",
        description: "在右栏打开待审批与待回答列表",
        category: "面板",
        shortcut: None,
        keywords: "pending approval interaction 待处理 审批 交互",
    },
    BuiltinCommandSpec {
        id: "builtin.open_changes",
        kind: PaletteCommandKind::OpenChanges,
        title: "查看会话改动 / Git",
        description: "在右栏打开已确认改动与工作区 Git 状态",
        category: "面板",
        shortcut: None,
        keywords: "changes diff git 改动 差异",
    },
    BuiltinCommandSpec {
        id: "builtin.open_library",
        kind: PaletteCommandKind::OpenLibrary,
        title: "打开文件库",
        description: "在右栏打开本会话资产与文件预览库",
        category: "面板",
        shortcut: None,
        keywords: "library files assets 文件库 资产 预览",
    },
    BuiltinCommandSpec {
        id: "builtin.open_session_prompts",
        kind: PaletteCommandKind::OpenSessionPrompts,
        title: "查看本会话提问",
        description: "在面板中浏览当前会话的全部历史提问并跳转",
        category: "导航",
        shortcut: None,
        keywords: "prompts rail jump 提问 历史 跳转",
    },
    BuiltinCommandSpec {
        id: "builtin.open_settings",
        kind: PaletteCommandKind::OpenSettings,
        title: "打开设置",
        description: "打开独立设置窗口（外观与动效）",
        category: "设置",
        shortcut: Some("Ctrl+,"),
        keywords: "settings preferences appearance 设置 外观 偏好",
    },
    BuiltinCommandSpec {
        id: "builtin.open_workspaces",
        kind: PaletteCommandKind::OpenWorkspaces,
        title: "打开工作区管理",
        description: "管理本地目录、默认引擎与 Worktree 策略",
        category: "设置",
        shortcut: None,
        keywords: "workspaces projects worktree 工作区 项目 管理",
    },
    BuiltinCommandSpec {
        id: "builtin.open_peers",
        kind: PaletteCommandKind::OpenPeers,
        title: "打开远程访问",
        description: "将本机安全共享给手机或其他设备，并管理互联的远程主机",
        category: "设置",
        shortcut: None,
        keywords: "peers remote access relay tailscale 远程访问 多主机 配对 中继",
    },
    BuiltinCommandSpec {
        id: "builtin.open_monitor",
        kind: PaletteCommandKind::OpenMonitor,
        title: "打开运行监控",
        description: "查看进程树内存遥测与空闲回收门禁",
        category: "设置",
        shortcut: None,
        keywords: "monitor memory telemetry process 运行 监控 内存 进程",
    },
    BuiltinCommandSpec {
        id: "builtin.open_local_dir",
        kind: PaletteCommandKind::OpenLocalDir,
        title: "打开本地目录",
        description: "选择本地项目文件夹并加入工作区树",
        category: "工作区",
        shortcut: Some("Ctrl+O"),
        keywords: "open folder directory local workspace 打开 本地 目录 文件夹",
    },
    BuiltinCommandSpec {
        id: "builtin.import_local_sessions",
        kind: PaletteCommandKind::ImportLocalSessions,
        title: "扫描并导入本地会话",
        description: "只读扫描本机 Codex / agy / Pi 历史会话并批量导入",
        category: "会话",
        shortcut: None,
        keywords: "import scan local sessions codex agy pi 扫描 导入 本地 历史 会话",
    },
    BuiltinCommandSpec {
        id: "builtin.toggle_theme",
        kind: PaletteCommandKind::ToggleTheme,
        title: "切换浅色/深色主题",
        description: "在深色主题与浅色主题之间即时切换",
        category: "设置",
        shortcut: None,
        keywords: "theme dark light mode 切换 浅色 深色 主题",
    },
    BuiltinCommandSpec {
        id: "builtin.toggle_reduce_motion",
        kind: PaletteCommandKind::ToggleReduceMotion,
        title: "切换减弱动态",
        description: "切换减弱动态 / 完整动态并同步双窗",
        category: "设置",
        shortcut: None,
        keywords: "reduce motion animation accessibility 切换 减弱动态 动效",
    },
    BuiltinCommandSpec {
        id: "builtin.toggle_right_panel",
        kind: PaletteCommandKind::ToggleRightPanel,
        title: "切换右栏检查器",
        description: "展开或收起右侧检查器面板",
        category: "面板",
        shortcut: None,
        keywords: "right panel inspector changes files session 切换 右栏 检查器",
    },
    BuiltinCommandSpec {
        id: "builtin.toggle_session_nav_mode",
        kind: PaletteCommandKind::ToggleSessionNavMode,
        title: "切换会话布局：侧栏 / 顶部标签",
        description: "在左侧栏列表模式与主区域顶部会话标签页模式间切换",
        category: "设置",
        shortcut: None,
        keywords: "tabs sidebar nav session layout 切换 会话 布局 侧栏 顶部 标签",
    },
];

impl BuiltinCommandSpec {
    pub const fn glyph(self) -> &'static str {
        match self.kind {
            PaletteCommandKind::NewThreadDefault
            | PaletteCommandKind::NewThreadCodex
            | PaletteCommandKind::NewThreadPi
            | PaletteCommandKind::NewThreadAgy => "+",
            PaletteCommandKind::FilterSidebar => "⌕",
            PaletteCommandKind::FocusComposer => "✎",
            PaletteCommandKind::SelectModel
            | PaletteCommandKind::SelectThinking
            | PaletteCommandKind::SelectAgyMode
            | PaletteCommandKind::OpenSettings => "⚙",
            PaletteCommandKind::OpenPending => "⚑",
            PaletteCommandKind::OpenChanges => "±",
            PaletteCommandKind::OpenLibrary | PaletteCommandKind::OpenWorkspaces => "▤",
            PaletteCommandKind::OpenSessionPrompts => "≡",
            PaletteCommandKind::OpenPeers => "◎",
            PaletteCommandKind::OpenMonitor => "◈",
            PaletteCommandKind::OpenLocalDir => "⊞",
            PaletteCommandKind::ImportLocalSessions => "⇣",
            PaletteCommandKind::ToggleTheme => "◐",
            PaletteCommandKind::ToggleReduceMotion => "✦",
            PaletteCommandKind::ToggleRightPanel => "◧",
            PaletteCommandKind::ToggleSessionNavMode => "▭",
        }
    }
}

/// Keywords & subtitle metadata for direct jumps to all 8 [`SettingsSection`] pages.
pub fn settings_section_keywords(section: SettingsSection) -> (&'static str, &'static str) {
    match section {
        SettingsSection::Appearance => (
            "主题配色、字号、密度与减弱动态",
            "settings appearance theme font motion 外观 主题 字号 动效",
        ),
        SettingsSection::Engines => (
            "默认引擎、二进制路径、模型与思考档位",
            "settings engines codex pi agy model thinking 引擎 模型 思考",
        ),
        SettingsSection::Background => (
            "系统托盘常驻、关闭行为与自动检查更新",
            "settings background tray close update 后台 托盘 更新",
        ),
        SettingsSection::Workspaces => (
            "本地目录、默认引擎与 Git Worktree 策略",
            "settings workspaces projects worktree 工作区 项目 目录",
        ),
        SettingsSection::Archived => (
            "浏览、恢复或彻底清理已归档历史会话",
            "settings archived restore purge 归档 会话 恢复",
        ),
        SettingsSection::Peers => (
            "远程主机配对、中继地址与共享工作区权限",
            "settings peers remote relay pairing 跨机 互联 远程 访问",
        ),
        SettingsSection::Usage => (
            "Token 消耗、费用统计与引擎配额状态",
            "settings usage quota tokens cost 用量 统计 配额",
        ),
        SettingsSection::Monitor => (
            "进程树内存遥测、活跃子进程与空闲回收",
            "settings monitor memory telemetry process 运行 监控 内存",
        ),
    }
}

/// Five navigation scopes surfaced in the `Ctrl+K` command palette.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Scope {
    #[default]
    All,
    Threads,
    Messages,
    Workspaces,
    Settings,
}

impl Scope {
    pub fn from_key(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "all" => Some(Self::All),
            "threads" => Some(Self::Threads),
            "messages" => Some(Self::Messages),
            "workspaces" => Some(Self::Workspaces),
            "settings" => Some(Self::Settings),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Threads => "会话",
            Self::Messages => "消息",
            Self::Workspaces => "工作区",
            Self::Settings => "设置",
        }
    }
}

/// Ordered tab list for the five palette scopes.
pub const SCOPES: [(Scope, &str); 5] = [
    (Scope::All, "全部"),
    (Scope::Threads, "会话"),
    (Scope::Messages, "消息"),
    (Scope::Workspaces, "工作区"),
    (Scope::Settings, "设置"),
];

/// Wraps an index step cleanly within `0..len`.
pub fn step_wrapped_index(current: usize, len: usize, delta: isize) -> usize {
    if len == 0 {
        return 0;
    }
    let len_i = len as isize;
    let base = (current % len) as isize;
    ((base + delta).rem_euclid(len_i)) as usize
}

/// Returns `true` iff `raw_query` activates `>`-prefixed application command mode.
pub fn is_palette_command_mode(raw_query: &str) -> bool {
    raw_query.trim_start().starts_with('>')
}

/// Strips an optional leading `>` command prefix and trims whitespace.
pub fn strip_command_prefix(raw_query: &str) -> &str {
    raw_query
        .trim_start()
        .strip_prefix('>')
        .unwrap_or(raw_query)
        .trim()
}

/// Fuzzy-matches `needle` against `(primary_title, secondary_fields)` and returns a relevance
/// score (`Some(score)` higher is better) plus UTF-8-safe highlight spans on `primary_title`.
///
/// Ranking tiers per query term:
/// - Exact title equality: +400
/// - Title prefix match: +260
/// - Title substring match: +180
/// - Secondary field substring match: +110
/// - Fuzzy subsequence match on title: +70 (scaled by compactness)
/// - Fuzzy subsequence match on secondary fields: +35
pub fn fuzzy_score_candidate(
    query: &str,
    primary_title: &str,
    secondary_fields: &[&str],
) -> Option<(u32, Vec<SearchHighlightSpan>)> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Some((0, Vec::new()));
    }
    let terms = split_search_terms(trimmed);
    if terms.is_empty() {
        return Some((0, Vec::new()));
    }

    let title_lower = primary_title.to_lowercase();
    let secondary_lower: Vec<String> = secondary_fields
        .iter()
        .map(|field| field.to_lowercase())
        .collect();

    let mut total_score = 0u32;
    for term in &terms {
        let t = term.to_lowercase();
        let term_score = if title_lower == t {
            Some(400u32)
        } else if title_lower.starts_with(&t) {
            Some(260u32)
        } else if let Some(pos) = title_lower.find(&t) {
            Some(180u32.saturating_sub((pos.min(40)) as u32))
        } else if secondary_lower.iter().any(|s| s.contains(&t)) {
            Some(110u32)
        } else if let Some(bonus) = subsequence_score(&title_lower, &t) {
            Some(70u32.saturating_add(bonus))
        } else if secondary_lower
            .iter()
            .filter_map(|s| subsequence_score(s, &t))
            .max()
            .is_some()
        {
            Some(35u32)
        } else {
            None
        };
        total_score = total_score.saturating_add(term_score?);
    }

    let highlights = find_highlight_spans(primary_title, &terms);
    Some((total_score, highlights))
}

fn subsequence_score(haystack: &str, needle: &str) -> Option<u32> {
    let needle_chars: Vec<char> = needle.chars().collect();
    if needle_chars.is_empty() {
        return Some(0);
    }
    let mut ni = 0usize;
    let mut first_pos = None;
    let mut consecutive = 0u32;
    let mut prev_matched = false;

    for (idx, ch) in haystack.chars().enumerate() {
        if ch == needle_chars[ni] {
            if first_pos.is_none() {
                first_pos = Some(idx);
            }
            if prev_matched {
                consecutive = consecutive.saturating_add(1);
            }
            prev_matched = true;
            ni += 1;
            if ni == needle_chars.len() {
                let span = idx.saturating_sub(first_pos.unwrap_or(0)) + 1;
                let gap_penalty = span.saturating_sub(needle_chars.len()).min(30) as u32;
                return Some(
                    30u32
                        .saturating_add(consecutive.saturating_mul(6))
                        .saturating_sub(gap_penalty),
                );
            }
        } else {
            prev_matched = false;
        }
    }
    None
}

/// Filters and ranks built-in commands for a query (`>` shows all 23 commands in canonical order).
pub fn filter_palette_commands(raw_query: &str) -> Vec<BuiltinCommandSpec> {
    let needle = strip_command_prefix(raw_query);
    if needle.is_empty() {
        return PALETTE_COMMANDS.to_vec();
    }
    let mut scored: Vec<(u32, usize, BuiltinCommandSpec)> = PALETTE_COMMANDS
        .iter()
        .copied()
        .enumerate()
        .filter_map(|(idx, spec)| {
            let (score, _) = fuzzy_score_candidate(
                needle,
                spec.title,
                &[
                    spec.description,
                    spec.keywords,
                    spec.category,
                    spec.shortcut.unwrap_or(""),
                    spec.id,
                ],
            )?;
            Some((score, idx, spec))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, _, spec)| spec).collect()
}

/// Filters and ranks externally registered [`RegistryCommandSpec`] entries from
/// [`PaletteCommandRegistry`], deduplicating against built-in command IDs.
pub fn filter_registered_commands(
    raw_query: &str,
    registered: &[RegistryCommandSpec],
) -> Vec<(usize, u32)> {
    let needle = strip_command_prefix(raw_query);
    let mut scored: Vec<(u32, usize)> = registered
        .iter()
        .enumerate()
        .filter(|(_, spec)| !PALETTE_COMMANDS.iter().any(|b| b.id == spec.id))
        .filter_map(|(idx, spec)| {
            if needle.is_empty() {
                return Some((0, idx));
            }
            let kw_joined = spec.keywords.join(" ");
            let (score, _) = fuzzy_score_candidate(
                needle,
                spec.title,
                &[
                    spec.subtitle,
                    spec.category,
                    spec.shortcut_hint.unwrap_or(""),
                    spec.id,
                    kw_joined.as_str(),
                ],
            )?;
            Some((score, idx))
        })
        .collect();
    if !needle.is_empty() {
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    }
    scored
        .into_iter()
        .map(|(score, idx)| (idx, score))
        .collect()
}

/// Pure planning result for dispatching a `Ctrl+K` query change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteQueryDispatchPlan {
    /// `>` prefix entered: strictly intercepted in-memory, NEVER dispatches SQLite or remote search.
    CommandMode { commands: Vec<PaletteCommandKind> },
    /// Normal keyword search: searches local SQLite/FTS5 via `SearchConsumer::Palette`.
    LocalSearch { query: String },
}

/// Plans how a query edit in `Ctrl+K` should be dispatched.
pub fn plan_palette_query_change(raw_query: &str) -> PaletteQueryDispatchPlan {
    if is_palette_command_mode(raw_query) {
        let commands = filter_palette_commands(raw_query)
            .into_iter()
            .map(|c| c.kind)
            .collect();
        PaletteQueryDispatchPlan::CommandMode { commands }
    } else {
        PaletteQueryDispatchPlan::LocalSearch {
            query: raw_query.to_string(),
        }
    }
}

/// Pure in-memory fallback search over `WorkbenchStore::threads` when running without `CoreRuntime`.
pub fn search_store_threads_in_memory(
    store: &WorkbenchStore,
    raw_query: &str,
    limit: usize,
) -> (Vec<ThreadSummary>, BTreeMap<String, ThreadSearchResult>) {
    let trimmed = raw_query.trim();
    if trimmed.is_empty() {
        let threads: Vec<ThreadSummary> = store.threads.iter().take(limit).cloned().collect();
        return (threads, BTreeMap::new());
    }
    let terms = split_search_terms(trimmed);
    let mut ranked: Vec<(u32, usize, ThreadSummary, ThreadSearchResult)> = Vec::new();

    for (ord, thread) in store.threads.iter().enumerate() {
        let title_spans = find_highlight_spans(&thread.title, &terms);
        let title_score = fuzzy_score_candidate(trimmed, &thread.title, &[]).map(|(s, _)| s);
        let title_matched = !title_spans.is_empty() || title_score.is_some();

        let mut body_hit = None;
        let mut body_match_count = 0usize;
        for (idx, item) in thread.transcript.iter().enumerate() {
            let (role, content) = match item {
                TranscriptItem::UserMessage { content, .. } => {
                    (SearchMatchRole::User, content.as_str())
                }
                TranscriptItem::AssistantMessage {
                    content,
                    is_streaming: false,
                    ..
                } => (SearchMatchRole::Assistant, content.as_str()),
                _ => continue,
            };
            let spans = find_highlight_spans(content, &terms);
            if !spans.is_empty() {
                body_match_count += 1;
                if body_hit.is_none() {
                    let (snippet, snippet_highlights, _) = build_match_snippet(content, &terms, 72);
                    body_hit = Some(TranscriptSearchHit {
                        item_seq: (idx + 1) as i64,
                        item_id: item.id().to_string(),
                        role,
                        snippet,
                        snippet_highlights,
                        source_highlight: spans.into_iter().next(),
                    });
                }
            }
        }

        if title_matched || body_hit.is_some() {
            let score = title_score.unwrap_or(0)
                + if body_hit.is_some() { 50 } else { 0 }
                + (body_match_count.min(20) as u32);
            let tid = thread.id.clone();
            ranked.push((
                score,
                ord,
                thread.clone(),
                ThreadSearchResult {
                    thread_id: tid,
                    title_matched,
                    title_highlights: title_spans,
                    body_hit,
                    body_match_count,
                },
            ));
        }
    }

    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut matched_threads = Vec::new();
    let mut results = BTreeMap::new();
    for (_, _, thread, res) in ranked.into_iter().take(limit) {
        results.insert(thread.id.clone(), res);
        matched_threads.push(thread);
    }

    (matched_threads, results)
}

/// Key action resolved for `Ctrl+K` palette (respecting IME composition).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteKeyAction {
    PassThrough,
    MovePrev,
    MoveNext,
    AcceptSelected,
    CycleScopeNext,
    CycleScopePrev,
    Dismiss,
}

/// Pure key decision helper for palette keyboard navigation (respects IME `is_composing`).
pub fn decide_palette_key_action(
    open: bool,
    is_composing: bool,
    item_count: usize,
    key: &str,
    ctrl_or_alt: bool,
    shift: bool,
) -> PaletteKeyAction {
    if !open || is_composing || ctrl_or_alt {
        return PaletteKeyAction::PassThrough;
    }
    if key.eq_ignore_ascii_case("escape") {
        return PaletteKeyAction::Dismiss;
    }
    if key.eq_ignore_ascii_case("tab") {
        return if shift {
            PaletteKeyAction::CycleScopePrev
        } else {
            PaletteKeyAction::CycleScopeNext
        };
    }
    if item_count == 0 {
        return PaletteKeyAction::PassThrough;
    }
    if key.eq_ignore_ascii_case("up") || key.eq_ignore_ascii_case("arrowup") {
        PaletteKeyAction::MovePrev
    } else if key.eq_ignore_ascii_case("down") || key.eq_ignore_ascii_case("arrowdown") {
        PaletteKeyAction::MoveNext
    } else if key.eq_ignore_ascii_case("enter") || key.eq_ignore_ascii_case("return") {
        PaletteKeyAction::AcceptSelected
    } else {
        PaletteKeyAction::PassThrough
    }
}

/// Unified row projection across all five command palette domains plus pagination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteRow {
    Thread(usize),
    Message(usize),
    Prompt(usize),
    Workspace(usize),
    File(usize),
    SettingsSection(SettingsSection),
    Command(PaletteCommandKind),
    RegisteredCommand(usize),
    LoadMoreThreads,
}

/// Tracks the exact in-flight `SearchConsumer::Palette` request awaited by this palette state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteAwaitingSearch {
    pub query: String,
    pub page: usize,
    pub generation: u64,
    /// `false` while waiting inside the debounce timer; flipped to `true` only once
    /// [`dispatch_palette_search`] actually sends `UiIntent::SearchThreads`.
    pub dispatched: bool,
    /// Exact `SearchCoordinatorState::palette_generation` assigned when dispatched (`P1-14`).
    pub coordinator_generation: Option<u64>,
    /// `SearchCoordinatorState::palette_generation` observed when this wait started (`P1-14`).
    pub base_coordinator_generation: u64,
}

/// Complete state for the independent `Ctrl+K` five-domain command palette (`WO-213`).
#[derive(Debug, Clone, Default)]
pub struct CommandPaletteState {
    pub scope: Scope,
    pub open_generation: u64,
    pub search_generation: u64,
    /// Monotonic `palette_search_result_seq` last consumed by this palette (`P1-14`).
    pub last_consumed_result_seq: u64,
    pub workspaces: Vec<WorkspaceProject>,
    pub source_key: Option<String>,
    pub prompts: Vec<ThreadPromptAnchor>,
    pub changes: Vec<(String, String)>,
    pub registered_commands: Vec<RegistryCommandSpec>,
    pub open: bool,
    pub is_composing: bool,
    pub query: String,
    pub awaiting_request: Option<PaletteAwaitingSearch>,
    pub search_error: Option<String>,
    pub loaded_page: usize,
    pub total_matches: usize,
    pub has_more: bool,
    pub threads: Vec<ThreadSummary>,
    pub results_by_thread: BTreeMap<String, ThreadSearchResult>,
    pub selected_index: usize,
}

impl CommandPaletteState {
    /// Seeds local snapshots from `WorkbenchStore` and `PaletteCommandRegistry`.
    pub fn seed_from_store(&mut self, store: &WorkbenchStore, registry: &PaletteCommandRegistry) {
        self.workspaces.clone_from(&store.workspaces);
        self.source_key = store.active_composer_draft_key();
        self.registered_commands = registry.list();
        self.prompts.clear();
        self.changes.clear();
        if let Some(thread) = store.active_display_thread() {
            self.prompts = store
                .prompt_anchors_for_thread(thread)
                .into_iter()
                .rev()
                .take(PALETTE_SEARCH_PAGE_SIZE)
                .collect();
            if store.active_remote_thread.is_none() {
                self.changes.extend(
                    thread
                        .turn_changes
                        .iter()
                        .filter(|file| file.confirmed)
                        .map(|file| {
                            (
                                file.path.clone(),
                                format!("本回合 · +{} −{}", file.additions, file.deletions),
                            )
                        }),
                );
            }
        }
        self.threads = store
            .threads
            .iter()
            .take(PALETTE_SEARCH_PAGE_SIZE)
            .cloned()
            .collect();
        self.results_by_thread.clear();
        self.loaded_page = 0;
        self.total_matches = self.threads.len();
        self.has_more = false;
        self.search_error = None;
        self.selected_index = 0;
    }

    /// Transitions the palette into an open state, invalidating any prior search generation.
    pub fn on_opened(
        &mut self,
        store: &WorkbenchStore,
        registry: &PaletteCommandRegistry,
        initial_query: String,
        initial_scope: Scope,
    ) {
        self.open_generation = self.open_generation.saturating_add(1);
        self.search_generation = self.search_generation.saturating_add(1);
        self.open = true;
        self.is_composing = false;
        self.scope = initial_scope;
        self.query = initial_query;
        self.awaiting_request = None;
        self.search_error = None;
        self.seed_from_store(store, registry);
    }

    /// Closes the palette and immediately invalidates any awaiting search generation.
    pub fn on_closed(&mut self) {
        self.open = false;
        self.is_composing = false;
        self.awaiting_request = None;
        self.search_error = None;
        self.search_generation = self.search_generation.saturating_add(1);
    }

    /// Marks `(query, page)` as the sole awaited `SearchConsumer::Palette` reply.
    pub fn mark_awaiting(&mut self, query: String, page: usize) -> u64 {
        self.mark_awaiting_with_base(query, page, 0)
    }

    /// Marks `(query, page)` as awaiting a fresh `SearchConsumer::Palette` reply strictly newer
    /// than `base_coordinator_generation` (`P1-14`).
    pub fn mark_awaiting_with_base(
        &mut self,
        query: String,
        page: usize,
        base_coordinator_generation: u64,
    ) -> u64 {
        self.search_generation = self.search_generation.saturating_add(1);
        let gen_id = self.search_generation;
        self.search_error = None;
        self.awaiting_request = Some(PaletteAwaitingSearch {
            query,
            page,
            generation: gen_id,
            dispatched: false,
            coordinator_generation: None,
            base_coordinator_generation,
        });
        gen_id
    }

    /// Marks the currently awaited `(query, page)` request as dispatched to `SearchCoordinator`.
    pub fn mark_awaiting_dispatched(&mut self, query: &str, page: usize) {
        if let Some(req) = self.awaiting_request.as_mut()
            && req.query == query
            && req.page == page
        {
            req.dispatched = true;
        }
    }

    /// Binds the exact `SearchCoordinatorState::palette_generation` assigned on dispatch (`P1-14`).
    pub fn bind_awaiting_coordinator_generation(
        &mut self,
        query: &str,
        page: usize,
        coordinator_generation: u64,
    ) {
        if let Some(req) = self.awaiting_request.as_mut()
            && req.query == query
            && req.page == page
        {
            req.dispatched = true;
            req.coordinator_generation = Some(coordinator_generation);
        }
    }

    /// Consumes a freshly landed `SearchConsumer::Palette` page AT MOST ONCE by requiring a
    /// strictly newer `result_seq` and matching `result_generation` (`P1-14`).
    pub fn apply_search_page_with_receipt(
        &mut self,
        page: &ThreadSearchPage,
        result_seq: u64,
        result_generation: u64,
        current_coord_generation: u64,
    ) -> bool {
        if !self.open || page.inbox_only || is_palette_command_mode(&self.query) {
            return false;
        }
        if result_seq == 0 || result_seq <= self.last_consumed_result_seq {
            return false;
        }
        let Some(ref awaiting) = self.awaiting_request else {
            return false;
        };
        if awaiting.query != page.query || awaiting.page != page.page || page.query != self.query {
            return false;
        }
        if result_generation != current_coord_generation {
            return false;
        }
        // P2-3: strictly require `awaiting.dispatched == true` before consuming any result page.
        if !awaiting.dispatched {
            return false;
        }
        if let Some(expected_gen) = awaiting.coordinator_generation
            && expected_gen != result_generation
        {
            return false;
        }

        if self.apply_search_page(page) {
            self.last_consumed_result_seq = result_seq;
            true
        } else {
            false
        }
    }

    /// Applies an authoritative `SearchConsumer::Palette` page reply.
    ///
    /// Strictly rejects pages when closed, in `>` command mode, `inbox_only`, mismatched query,
    /// or not matching the currently awaited `(query, page)` request so stale replies from an
    /// older query or prior open/close cycle can NEVER overwrite fresh results.
    pub fn apply_search_page(&mut self, page: &ThreadSearchPage) -> bool {
        if !self.open || page.inbox_only || is_palette_command_mode(&self.query) {
            return false;
        }
        let Some(ref awaiting) = self.awaiting_request else {
            return false;
        };
        if awaiting.query != page.query || awaiting.page != page.page || page.query != self.query {
            return false;
        }

        self.awaiting_request = None;
        self.search_error = None;
        self.loaded_page = page.page;
        self.total_matches = page.total_matches;
        self.has_more = page.has_more;

        if page.page == 0 {
            self.threads = page.threads.clone();
            self.results_by_thread.clear();
            if !page.query.trim().is_empty() {
                for res in &page.results {
                    self.results_by_thread
                        .insert(res.thread_id.clone(), res.clone());
                }
            }
            self.clamp_selection();
        } else {
            for thread in &page.threads {
                if !self.threads.iter().any(|existing| existing.id == thread.id) {
                    self.threads.push(thread.clone());
                }
            }
            if !page.query.trim().is_empty() {
                for res in &page.results {
                    self.results_by_thread
                        .insert(res.thread_id.clone(), res.clone());
                }
            }
            self.clamp_selection();
        }
        true
    }

    /// Returns `true` when page-0 thread/message search is still awaiting its reply.
    pub fn is_awaiting_page_zero(&self) -> bool {
        self.awaiting_request
            .as_ref()
            .is_some_and(|req| req.page == 0)
    }

    /// Returns `true` when loading the next search page (`page > 0`).
    pub fn is_loading_more(&self) -> bool {
        self.awaiting_request
            .as_ref()
            .is_some_and(|req| req.page > 0)
    }

    /// Single authoritative ordered row projection shared by render, keyboard navigation,
    /// and mouse click activation across all 5 domains.
    pub fn rows(&self) -> Vec<PaletteRow> {
        let mut rows = Vec::new();
        let commands_only = is_palette_command_mode(&self.query);

        if !commands_only {
            // While page-0 search is in flight, hide thread/message rows in search scopes so
            // pressing Enter never executes a stale item occupying row 0.
            if self.is_awaiting_page_zero()
                && matches!(self.scope, Scope::All | Scope::Threads | Scope::Messages)
            {
                return rows;
            }

            // Domain 1: Threads & Message body hits.
            if matches!(self.scope, Scope::All | Scope::Threads | Scope::Messages) {
                for (index, thread) in self.threads.iter().enumerate() {
                    let result = self.results_by_thread.get(&thread.id);
                    if self.scope != Scope::Messages
                        && (self.query.trim().is_empty() || result.is_some_and(|r| r.title_matched))
                    {
                        rows.push(PaletteRow::Thread(index));
                    }
                    if self.scope != Scope::Threads && result.is_some_and(|r| r.body_hit.is_some())
                    {
                        rows.push(PaletteRow::Message(index));
                    }
                }
                if self.has_more && !self.threads.is_empty() {
                    rows.push(PaletteRow::LoadMoreThreads);
                }
            }

            // Domain 1b: Active session prompt anchors (in Messages/All when query is blank or matches).
            if matches!(self.scope, Scope::All | Scope::Messages) {
                let needle = self.query.trim();
                for (i, prompt) in self.prompts.iter().enumerate() {
                    if needle.is_empty()
                        || fuzzy_score_candidate(
                            needle,
                            &prompt.prompt_preview,
                            &[prompt.reply_preview.as_deref().unwrap_or("")],
                        )
                        .is_some()
                    {
                        rows.push(PaletteRow::Prompt(i));
                    }
                }
            }

            // Domain 3: Workspaces & active thread confirmed files.
            if matches!(self.scope, Scope::All | Scope::Workspaces) {
                let needle = self.query.trim();
                for (i, (path, summary)) in self.changes.iter().enumerate() {
                    if needle.is_empty()
                        || fuzzy_score_candidate(needle, path, &[summary.as_str()]).is_some()
                    {
                        rows.push(PaletteRow::File(i));
                    }
                }
                let mut ws_matches: Vec<(u32, usize)> = self
                    .workspaces
                    .iter()
                    .enumerate()
                    .filter_map(|(i, ws)| {
                        if needle.is_empty() {
                            return Some((0, i));
                        }
                        let (score, _) = fuzzy_score_candidate(needle, &ws.name, &[&ws.path])?;
                        Some((score, i))
                    })
                    .collect();
                if !needle.is_empty() {
                    ws_matches.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
                }
                rows.extend(
                    ws_matches
                        .into_iter()
                        .map(|(_, i)| PaletteRow::Workspace(i)),
                );
            }

            // Domain 4: Direct jumps to all 8 SettingsSection segments.
            if matches!(self.scope, Scope::Settings)
                || (self.scope == Scope::All && !self.query.trim().is_empty())
            {
                let needle = self.query.trim();
                let mut sec_matches: Vec<(u32, usize, SettingsSection)> = SettingsSection::ALL
                    .into_iter()
                    .enumerate()
                    .filter_map(|(idx, section)| {
                        let (desc, kw) = settings_section_keywords(section);
                        if needle.is_empty() {
                            return Some((0, idx, section));
                        }
                        let (score, _) = fuzzy_score_candidate(
                            needle,
                            section.label(),
                            &[desc, kw, section.key()],
                        )?;
                        Some((score, idx, section))
                    })
                    .collect();
                if !needle.is_empty() {
                    sec_matches.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
                }
                rows.extend(
                    sec_matches
                        .into_iter()
                        .map(|(_, _, sec)| PaletteRow::SettingsSection(sec)),
                );
            }
        }

        // Domain 2 & Domain 5: Global quick actions + registered `PaletteCommandRegistry` commands.
        if commands_only || matches!(self.scope, Scope::All | Scope::Settings) {
            for cmd in filter_palette_commands(&self.query) {
                if commands_only
                    || self.scope == Scope::All
                    || matches!(
                        cmd.kind,
                        PaletteCommandKind::ToggleTheme
                            | PaletteCommandKind::ToggleReduceMotion
                            | PaletteCommandKind::ToggleSessionNavMode
                    )
                {
                    rows.push(PaletteRow::Command(cmd.kind));
                }
            }
            for (reg_idx, _) in filter_registered_commands(&self.query, &self.registered_commands) {
                let spec = &self.registered_commands[reg_idx];
                let matches_settings = spec.category.contains("设置")
                    || spec.category.eq_ignore_ascii_case("settings");
                if commands_only || self.scope == Scope::All || matches_settings {
                    rows.push(PaletteRow::RegisteredCommand(reg_idx));
                }
            }
        }

        rows
    }

    pub fn active_item_count(&self) -> usize {
        self.rows().len()
    }

    pub fn clamp_selection(&mut self) {
        let len = self.active_item_count();
        if len == 0 {
            self.selected_index = 0;
        } else if self.selected_index >= len {
            self.selected_index = len - 1;
        }
    }

    pub fn step_selection(&mut self, delta: isize) {
        let len = self.active_item_count();
        if len == 0 {
            self.selected_index = 0;
            return;
        }
        self.selected_index = step_wrapped_index(self.selected_index, len, delta);
    }

    pub fn set_scope(&mut self, scope: Scope) -> bool {
        let exited_command_mode = is_palette_command_mode(&self.query);
        self.scope = scope;
        self.selected_index = 0;
        if exited_command_mode {
            self.query.clear();
        }
        exited_command_mode
    }

    pub fn cycle_scope(&mut self, reverse: bool) -> bool {
        let current_scope = if is_palette_command_mode(&self.query) {
            Scope::All
        } else {
            self.scope
        };
        let current = SCOPES
            .iter()
            .position(|(s, _)| *s == current_scope)
            .unwrap_or(0);
        let next = step_wrapped_index(current, SCOPES.len(), if reverse { -1 } else { 1 });
        self.set_scope(SCOPES[next].0)
    }
}

/// Dispatches an isolated `SearchConsumer::Palette` thread search intent and marks the
/// matching `awaiting_request` as dispatched with its exact coordinator generation (`P1-2` / `P1-14`).
pub fn dispatch_palette_search(
    cx: &FeatureCtx,
    state: &CommandsFeatureState,
    query: String,
    page: usize,
) {
    let query_key = query.clone();
    state
        .palette
        .borrow_mut()
        .mark_awaiting_dispatched(&query_key, page);
    cx.dispatch(UiIntent::SearchThreads {
        consumer: SearchConsumer::Palette,
        query,
        inbox_only: false,
        page,
        page_size: PALETTE_SEARCH_PAGE_SIZE,
    });
    let coord_gen = cx.store.search_coordinator.borrow().palette_generation;
    state
        .palette
        .borrow_mut()
        .bind_awaiting_coordinator_generation(&query_key, page, coord_gen);
}

/// Handles a live query edit from the palette search box (supports debounced Core FTS5 search,
/// offline in-memory search, and strict `>` command mode interception).
pub fn on_palette_query_changed(
    cx: &FeatureCtx,
    state: &Rc<CommandsFeatureState>,
    raw_query: String,
) {
    if state.palette_query_sig.get_untracked() != raw_query {
        state.palette_query_sig.set(raw_query.clone());
    }
    let seq = state.next_palette_search_seq();
    let plan = plan_palette_query_change(&raw_query);

    match plan {
        PaletteQueryDispatchPlan::CommandMode { .. } => {
            let mut pal = state.palette.borrow_mut();
            pal.query = raw_query;
            pal.selected_index = 0;
            pal.awaiting_request = None;
            pal.search_error = None;
            pal.search_generation = pal.search_generation.saturating_add(1);
            drop(pal);
            state.bump_ui();
        }
        PaletteQueryDispatchPlan::LocalSearch { query } => {
            let has_core = cx.store.core.is_some();
            if has_core {
                let sidebar_filter_active = cx.store.model.borrow().filter.is_active();
                if query.trim().is_empty() && !sidebar_filter_active {
                    let model = cx.store.model.borrow();
                    let mut pal = state.palette.borrow_mut();
                    pal.query = query;
                    pal.awaiting_request = None;
                    pal.search_generation = pal.search_generation.saturating_add(1);
                    pal.seed_from_store(&model, &cx.ports.palette_commands);
                    drop(pal);
                    state.bump_ui();
                    return;
                }
                let target_query = query.clone();
                let base_coord_gen = cx.store.search_coordinator.borrow().palette_generation;
                let open_gen = {
                    let mut pal = state.palette.borrow_mut();
                    pal.query = query;
                    pal.selected_index = 0;
                    pal.loaded_page = 0;
                    pal.has_more = false;
                    pal.mark_awaiting_with_base(target_query.clone(), 0, base_coord_gen);
                    pal.open_generation
                };
                state.bump_ui();

                if nsh_core::element::try_os().is_some() {
                    let cx_async = cx.clone();
                    let state_async = Rc::clone(state);
                    cx.store.app_owner.run(move || {
                        spawn(async move {
                            timer(PALETTE_SEARCH_DEBOUNCE).await;
                            if state_async.palette_search_seq.get() != seq {
                                return;
                            }
                            let still_valid = {
                                let pal = state_async.palette.borrow();
                                pal.open
                                    && pal.open_generation == open_gen
                                    && pal.query == target_query
                                    && !is_palette_command_mode(&pal.query)
                            };
                            if still_valid {
                                dispatch_palette_search(&cx_async, &state_async, target_query, 0);
                            }
                        });
                    });
                } else {
                    // Synchronous path in headless/unit tests without an active NSH OS timer loop.
                    dispatch_palette_search(cx, state, target_query, 0);
                }
            } else {
                let model = cx.store.model.borrow();
                let (threads, results) =
                    search_store_threads_in_memory(&model, &query, PALETTE_SEARCH_PAGE_SIZE);
                let mut pal = state.palette.borrow_mut();
                pal.query = query;
                pal.selected_index = 0;
                pal.awaiting_request = None;
                pal.search_error = None;
                pal.loaded_page = 0;
                pal.has_more = false;
                pal.total_matches = threads.len();
                pal.threads = threads;
                pal.results_by_thread = results;
                pal.clamp_selection();
                drop(pal);
                state.bump_ui();
            }
        }
    }
}

/// Requests the next page of `SearchConsumer::Palette` results (`loaded_page + 1`).
pub fn request_next_palette_page(cx: &FeatureCtx, state: &CommandsFeatureState) {
    let base_coord_gen = cx.store.search_coordinator.borrow().palette_generation;
    let next_req = {
        let mut pal = state.palette.borrow_mut();
        if !pal.open
            || !pal.has_more
            || pal.awaiting_request.is_some()
            || is_palette_command_mode(&pal.query)
        {
            return;
        }
        let next_page = pal.loaded_page.saturating_add(1);
        let query = pal.query.clone();
        pal.mark_awaiting_with_base(query.clone(), next_page, base_coord_gen);
        (query, next_page)
    };
    state.bump_ui();
    dispatch_palette_search(cx, state, next_req.0, next_req.1);
}

/// Executes one built-in [`PaletteCommandKind`] through `UiIntent`.
pub fn execute_builtin_command(
    cx: &FeatureCtx,
    state: &CommandsFeatureState,
    kind: PaletteCommandKind,
) {
    if kind == PaletteCommandKind::OpenSessionPrompts {
        let mut pal = state.palette.borrow_mut();
        pal.query.clear();
        pal.scope = Scope::Messages;
        pal.selected_index = 0;
        pal.awaiting_request = None;
        drop(pal);
        state.palette_query_sig.set(String::new());
        state.bump_ui();
        return;
    }

    cx.dispatch(UiIntent::ClosePalette);

    match kind {
        PaletteCommandKind::NewThreadDefault => {
            cx.dispatch(UiIntent::NewThread {
                workspace_id: None,
                harness: None,
                host_id: None,
                shared_workspace_id: None,
            });
        }
        PaletteCommandKind::NewThreadCodex => {
            cx.dispatch(UiIntent::NewThread {
                workspace_id: None,
                harness: Some(HarnessKind::Codex),
                host_id: None,
                shared_workspace_id: None,
            });
        }
        PaletteCommandKind::NewThreadPi => {
            cx.dispatch(UiIntent::NewThread {
                workspace_id: None,
                harness: Some(HarnessKind::Pi),
                host_id: None,
                shared_workspace_id: None,
            });
        }
        PaletteCommandKind::NewThreadAgy => {
            cx.dispatch(UiIntent::NewThread {
                workspace_id: None,
                harness: Some(HarnessKind::Agy),
                host_id: None,
                shared_workspace_id: None,
            });
        }
        PaletteCommandKind::FilterSidebar => {
            if cx.store.signals.sidebar_collapsed.get_untracked() {
                cx.dispatch(UiIntent::ToggleSidebar);
            }
            if !cx
                .ports
                .focus_consumers
                .focus_region(ShellFocusRegion::Sidebar)
            {
                cx.dispatch(UiIntent::Custom {
                    domain: "sidebar",
                    action: "focus_filter".to_owned(),
                    payload: None,
                });
            }
        }
        PaletteCommandKind::FocusComposer => {
            if !cx
                .ports
                .focus_consumers
                .focus_region(ShellFocusRegion::Composer)
            {
                cx.dispatch(UiIntent::Custom {
                    domain: "composer",
                    action: "focus_input".to_owned(),
                    payload: None,
                });
            }
        }
        PaletteCommandKind::SelectModel => {
            cx.dispatch(UiIntent::Custom {
                domain: "composer",
                action: "open_model_picker".to_owned(),
                payload: None,
            });
        }
        PaletteCommandKind::SelectThinking => {
            cx.dispatch(UiIntent::Custom {
                domain: "composer",
                action: "open_thinking_picker".to_owned(),
                payload: None,
            });
        }
        PaletteCommandKind::SelectAgyMode => {
            let is_local_agy = {
                let model = cx.store.model.borrow();
                model.active_remote_thread.is_none() && model.active_harness() == HarnessKind::Agy
            };
            if is_local_agy {
                cx.dispatch(UiIntent::Custom {
                    domain: "composer",
                    action: "open_agy_mode_picker".to_owned(),
                    payload: None,
                });
            } else {
                show_local_toast(
                    &cx.store,
                    ToastTone::Info,
                    "当前会话非本地 agy 引擎，无法切换 agy 模式",
                );
            }
        }
        PaletteCommandKind::OpenPending => {
            cx.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Review(
                ReviewSubTab::Pending,
            )));
        }
        PaletteCommandKind::OpenChanges => {
            cx.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Review(
                ReviewSubTab::Diff,
            )));
        }
        PaletteCommandKind::OpenLibrary => {
            cx.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Files(
                FilesSubTab::Library,
            )));
        }
        PaletteCommandKind::OpenSessionPrompts => {}
        PaletteCommandKind::OpenSettings => {
            cx.dispatch(UiIntent::OpenSettings(SettingsSection::Appearance));
        }
        PaletteCommandKind::OpenWorkspaces => {
            cx.dispatch(UiIntent::OpenSettings(SettingsSection::Workspaces));
        }
        PaletteCommandKind::OpenPeers => {
            cx.dispatch(UiIntent::OpenSettings(SettingsSection::Peers));
        }
        PaletteCommandKind::OpenMonitor => {
            cx.dispatch(UiIntent::OpenSettings(SettingsSection::Monitor));
        }
        PaletteCommandKind::OpenLocalDir => {
            cx.dispatch(UiIntent::OpenWorkspacePicker);
        }
        PaletteCommandKind::ImportLocalSessions => {
            cx.dispatch(UiIntent::OpenImportModal);
        }
        PaletteCommandKind::ToggleTheme => {
            let next = current_theme_mode().toggle();
            cx.dispatch(UiIntent::SetThemeMode(next));
            let msg = if next == ThemeMode::Dark {
                "已切换至深色主题"
            } else {
                "已切换至浅色主题"
            };
            show_local_toast(&cx.store, ToastTone::Info, msg);
        }
        PaletteCommandKind::ToggleReduceMotion => {
            let next = if effective_reduce_motion() {
                MotionPreference::Allow
            } else {
                MotionPreference::Reduce
            };
            cx.dispatch(UiIntent::UpdatePreferencePatch(UiPreferencePatch::Motion(
                next,
            )));
            let msg = if next == MotionPreference::Reduce {
                "已开启减弱动态"
            } else {
                "已恢复完整动态"
            };
            show_local_toast(&cx.store, ToastTone::Info, msg);
        }
        PaletteCommandKind::ToggleRightPanel => {
            if cx.store.signals.right_panel_open.get_untracked() {
                cx.dispatch(UiIntent::CloseRightPanel);
            } else {
                let route = cx.store.signals.right_panel_route.get_untracked();
                cx.dispatch(UiIntent::OpenRightRoute(route));
            }
        }
        PaletteCommandKind::ToggleSessionNavMode => {
            let next = match cx.store.preferences.get_untracked().session_nav_mode {
                SessionNavMode::Sidebar => SessionNavMode::Tabs,
                SessionNavMode::Tabs => SessionNavMode::Sidebar,
            };
            cx.dispatch(UiIntent::UpdatePreferencePatch(
                UiPreferencePatch::SessionNavMode(next),
            ));
            let msg = match next {
                SessionNavMode::Tabs => "已切换至顶部会话标签页模式",
                SessionNavMode::Sidebar => "已切换至左侧栏会话树模式",
            };
            show_local_toast(&cx.store, ToastTone::Info, msg);
        }
    }
}

/// Activates the currently selected row (or row at `override_index`) in the command palette.
pub fn accept_palette_row(
    cx: &FeatureCtx,
    state: &CommandsFeatureState,
    override_index: Option<usize>,
) {
    let selected_row = {
        let mut pal = state.palette.borrow_mut();
        if !pal.open || pal.is_composing {
            return;
        }
        let rows = pal.rows();
        let idx = override_index.unwrap_or(pal.selected_index);
        let Some(&row) = rows.get(idx) else {
            return;
        };
        pal.selected_index = idx;
        row
    };

    match selected_row {
        PaletteRow::LoadMoreThreads => {
            request_next_palette_page(cx, state);
        }
        PaletteRow::Command(kind) => {
            execute_builtin_command(cx, state, kind);
        }
        PaletteRow::RegisteredCommand(reg_idx) => {
            let spec = state
                .palette
                .borrow()
                .registered_commands
                .get(reg_idx)
                .cloned();
            cx.dispatch(UiIntent::ClosePalette);
            if let Some(spec) = spec
                && !cx.ports.palette_commands.execute(cx, spec.id)
            {
                cx.dispatch(UiIntent::Custom {
                    domain: "palette",
                    action: spec.id.to_owned(),
                    payload: Some(spec.category.to_owned()),
                });
            }
        }
        PaletteRow::SettingsSection(section) => {
            cx.dispatch(UiIntent::ClosePalette);
            cx.dispatch(UiIntent::OpenSettings(section));
        }
        PaletteRow::Workspace(i) => {
            let ws_id = state
                .palette
                .borrow()
                .workspaces
                .get(i)
                .map(|ws| ws.id.clone());
            cx.dispatch(UiIntent::ClosePalette);
            if let Some(workspace_id) = ws_id {
                cx.dispatch(UiIntent::NewThread {
                    workspace_id: Some(workspace_id),
                    harness: None,
                    host_id: None,
                    shared_workspace_id: None,
                });
            }
        }
        PaletteRow::Prompt(i) => {
            let (anchor, source_key) = {
                let pal = state.palette.borrow();
                (pal.prompts.get(i).cloned(), pal.source_key.clone())
            };
            cx.dispatch(UiIntent::ClosePalette);
            let Some(anchor) = anchor else {
                return;
            };
            let current_target = {
                let model = cx.store.model.borrow();
                if model.active_composer_draft_key() != source_key {
                    None
                } else if let Some(remote) = model.active_remote_thread.as_ref() {
                    Some((
                        Some(remote.host_id.clone()),
                        Some(remote.shared_workspace_id.clone()),
                        remote.summary.thread_id.clone(),
                    ))
                } else {
                    model.active_thread_id.clone().map(|tid| (None, None, tid))
                }
            };
            if let Some((host_id, shared_workspace_id, thread_id)) = current_target {
                cx.dispatch(UiIntent::SelectThread {
                    host_id,
                    shared_workspace_id,
                    thread_id,
                    target_seq: Some(anchor.item_seq),
                });
            }
        }
        PaletteRow::File(i) => {
            let (path, source_key) = {
                let pal = state.palette.borrow();
                (
                    pal.changes.get(i).map(|(p, _)| p.clone()),
                    pal.source_key.clone(),
                )
            };
            cx.dispatch(UiIntent::ClosePalette);
            let same_source = cx.store.model.borrow().active_composer_draft_key() == source_key;
            if same_source && let Some(file_path) = path {
                cx.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Files(
                    FilesSubTab::WorkspaceTree,
                )));
                cx.dispatch(UiIntent::Custom {
                    domain: "workspace",
                    action: "preview_artifact".to_owned(),
                    payload: Some(file_path),
                });
            }
        }
        PaletteRow::Thread(i) | PaletteRow::Message(i) => {
            let target = {
                let pal = state.palette.borrow();
                pal.threads.get(i).map(|thread| {
                    let seq = if matches!(selected_row, PaletteRow::Message(_)) {
                        pal.results_by_thread
                            .get(&thread.id)
                            .and_then(|r| r.body_hit.as_ref())
                            .map(|hit| hit.item_seq)
                    } else {
                        None
                    };
                    (thread.id.clone(), seq)
                })
            };
            cx.dispatch(UiIntent::ClosePalette);
            if let Some((thread_id, target_seq)) = target {
                cx.dispatch(UiIntent::SelectThread {
                    host_id: None,
                    shared_workspace_id: None,
                    thread_id,
                    target_seq,
                });
            }
        }
    }
}

/// Renders `source_text` with UTF-8-safe highlight spans styled using `theme.search_match_highlight()`.
pub fn render_highlighted_text(
    theme: &NshTheme,
    source_text: &str,
    spans: &[SearchHighlightSpan],
    base_color: Hsla,
    font_size: Points,
    weight: FontWeight,
) -> AnyElement {
    let clamped_size = px(font_size.0.max(UI_MIN_FONT_PX));
    let valid_spans: Vec<(usize, usize)> = spans
        .iter()
        .filter(|s| {
            s.start < s.end
                && s.end <= source_text.len()
                && source_text.is_char_boundary(s.start)
                && source_text.is_char_boundary(s.end)
        })
        .map(|s| (s.start, s.end))
        .collect();

    if valid_spans.is_empty() {
        return text(SharedString::from(source_text.to_owned()))
            .flex_1()
            .min_w(px(0.))
            .truncate()
            .text_size(clamped_size)
            .font_weight(weight)
            .text_color(base_color)
            .into_element();
    }

    let hl_bg = theme.search_match_highlight();
    let hl_fg = theme.text;
    let mut container = text("")
        .flex_1()
        .min_w(px(0.))
        .truncate()
        .text_size(clamped_size)
        .font_weight(weight)
        .text_color(base_color);

    let mut cursor = 0usize;
    for (start, end) in valid_spans {
        if start < cursor {
            continue;
        }
        if start > cursor {
            let plain = &source_text[cursor..start];
            container = container.child(
                text(SharedString::from(plain.to_owned()))
                    .text_size(clamped_size)
                    .font_weight(weight)
                    .text_color(base_color),
            );
        }
        let matched = &source_text[start..end];
        container = container.child(
            text(SharedString::from(matched.to_owned()))
                .text_size(clamped_size)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(hl_fg)
                .bg(hl_bg),
        );
        cursor = end;
    }
    if cursor < source_text.len() {
        let tail = &source_text[cursor..];
        container = container.child(
            text(SharedString::from(tail.to_owned()))
                .text_size(clamped_size)
                .font_weight(weight)
                .text_color(base_color),
        );
    }

    container.into_element()
}

const PALETTE_ROW_HEIGHT_PX: f32 = 42.0;
const PALETTE_ROW_STRIDE_PX: f32 = 44.0;
const PALETTE_LIST_PAD_Y_PX: f32 = 6.0;
const PALETTE_ERROR_BANNER_H_PX: f32 = 48.0;

fn palette_card_width(vw: f32) -> f32 {
    (vw.max(640.0) - 32.0).clamp(480.0, 660.0)
}

fn palette_max_card_height(vh: f32) -> f32 {
    (vh.max(480.0) * 0.84).clamp(320.0, 560.0)
}

fn palette_top_pad(vh: f32) -> f32 {
    (vh.max(480.0) * 0.10).clamp(48.0, 110.0)
}

fn palette_max_list_height(vh: f32) -> f32 {
    (palette_max_card_height(vh) - 140.0).max(160.0)
}

fn palette_list_height(row_count: usize, vh: f32) -> f32 {
    ((row_count as f32) * PALETTE_ROW_STRIDE_PX + 16.0)
        .max(88.0)
        .min(palette_max_list_height(vh))
}

/// Computes the vertical scroll offset required to keep `selected_index` wholly visible inside a
/// viewport of height `viewport_h` currently scrolled to `current_scroll_y` (`P2-1`).
pub fn compute_palette_scroll_target(
    selected_index: usize,
    current_scroll_y: f32,
    viewport_h: f32,
    has_error_banner: bool,
) -> Option<f32> {
    if viewport_h <= 0.0 {
        return None;
    }
    let top_offset = PALETTE_LIST_PAD_Y_PX
        + if has_error_banner {
            PALETTE_ERROR_BANNER_H_PX
        } else {
            0.0
        };
    let row_top = top_offset + (selected_index as f32) * PALETTE_ROW_STRIDE_PX;
    let row_bottom = row_top + PALETTE_ROW_HEIGHT_PX;
    if row_top < current_scroll_y {
        Some((row_top - PALETTE_LIST_PAD_Y_PX).max(0.0))
    } else if row_bottom > current_scroll_y + viewport_h {
        Some((row_bottom - viewport_h + PALETTE_LIST_PAD_Y_PX).max(0.0))
    } else {
        None
    }
}

/// Unified keyboard router shared by modal-scoped `When::Always` keybindings, native input
/// `on_key_press`, and card `on_key_down` (`P1-1`).
pub fn handle_palette_key_input(
    cx: &FeatureCtx,
    state: &Rc<CommandsFeatureState>,
    key: &str,
    is_composing_ev: bool,
    ctrl_or_alt: bool,
    shift: bool,
    input_ref: Option<ElementRef>,
) -> PaletteKeyAction {
    let (palette_open, is_composing, count) = {
        let pal = state.palette.borrow();
        (
            pal.open,
            is_composing_ev || pal.is_composing,
            pal.active_item_count(),
        )
    };
    let action =
        decide_palette_key_action(palette_open, is_composing, count, key, ctrl_or_alt, shift);
    match action {
        PaletteKeyAction::CycleScopeNext => {
            let exited = state.palette.borrow_mut().cycle_scope(false);
            if exited {
                on_palette_query_changed(cx, state, String::new());
            } else {
                state.bump_ui();
            }
            if state.palette.borrow().open
                && cx.store.overlays.borrow().palette_open
                && let Some(r) = input_ref
            {
                r.focus();
            }
        }
        PaletteKeyAction::CycleScopePrev => {
            let exited = state.palette.borrow_mut().cycle_scope(true);
            if exited {
                on_palette_query_changed(cx, state, String::new());
            } else {
                state.bump_ui();
            }
            if state.palette.borrow().open
                && cx.store.overlays.borrow().palette_open
                && let Some(r) = input_ref
            {
                r.focus();
            }
        }
        PaletteKeyAction::MovePrev => {
            state.palette.borrow_mut().step_selection(-1);
            state.bump_ui();
        }
        PaletteKeyAction::MoveNext => {
            state.palette.borrow_mut().step_selection(1);
            state.bump_ui();
        }
        PaletteKeyAction::AcceptSelected => {
            let manages_own_focus = {
                let pal = state.palette.borrow();
                pal.rows()
                    .get(pal.selected_index)
                    .copied()
                    .is_some_and(|row| palette_row_manages_own_focus(&pal, row))
            };
            accept_palette_row(cx, state, None);
            // P2-04 / P2-6: never refocus an input belonging to an overlay that has already closed;
            // restore workbench focus when the action closed the palette without targeting another focus region.
            if state.palette.borrow().open && cx.store.overlays.borrow().palette_open {
                if let Some(r) = input_ref {
                    r.focus();
                }
            } else if !manages_own_focus {
                restore_focus_after_palette_close(cx);
            }
        }
        PaletteKeyAction::Dismiss => {
            cx.dispatch(UiIntent::DismissOverlay(
                OverlayDismissTarget::CommandPalette,
            ));
            restore_focus_after_palette_close(cx);
        }
        PaletteKeyAction::PassThrough => {}
    }
    action
}

fn palette_row_manages_own_focus(pal: &CommandPaletteState, row: PaletteRow) -> bool {
    match row {
        PaletteRow::Command(
            PaletteCommandKind::FilterSidebar
            | PaletteCommandKind::FocusComposer
            | PaletteCommandKind::OpenSettings
            | PaletteCommandKind::OpenWorkspaces
            | PaletteCommandKind::OpenPeers
            | PaletteCommandKind::OpenMonitor
            | PaletteCommandKind::ImportLocalSessions,
        )
        | PaletteRow::SettingsSection(_) => true,
        PaletteRow::RegisteredCommand(reg_idx) => pal
            .registered_commands
            .get(reg_idx)
            .is_some_and(|spec| matches!(spec.id, "sidebar.focus_search" | "sidebar.open_peers")),
        _ => false,
    }
}

/// Restores keyboard focus to a live workbench landmark when the command palette dismisses (`P2-04` / `P2-6`).
pub(crate) fn restore_focus_after_palette_close(cx: &FeatureCtx) {
    let overlays = cx.store.overlays.borrow();
    if overlays.palette_open || overlays.import_sessions_open {
        return;
    }
    drop(overlays);
    if cx.store.signals.settings_open.get_untracked() {
        return;
    }
    let preferred = cx
        .store
        .signals
        .active_focus_region
        .get_untracked()
        .unwrap_or(ShellFocusRegion::Composer);
    if !cx.ports.focus_consumers.focus_region(preferred) && preferred != ShellFocusRegion::Composer
    {
        let _ = cx
            .ports
            .focus_consumers
            .focus_region(ShellFocusRegion::Composer);
    }
}

/// Installs modal-scoped `When::Always` keyboard bindings (`up`/`down`/`enter`/`escape`) that
/// live strictly while the command palette overlay is mounted and auto-unregister on close (`P1-1`).
///
/// Mirrors `nsh-base/src/command.rs:936-1020` so arrow navigation works on Windows/Linux and
/// first-press `Esc` closes the palette even while the native text input holds keyboard focus.
fn install_palette_modal_keybindings(
    cx: &FeatureCtx,
    state: &Rc<CommandsFeatureState>,
    input_ref: Option<ElementRef>,
) {
    if try_os().is_none() {
        return;
    }
    let nav_opts = KeyOptions {
        scope: KeyScope::Window,
        when: When::Always,
        repeat: true,
        for_focus: true,
        ..Default::default()
    };
    {
        let cx_up = cx.clone();
        let state_up = Rc::clone(state);
        on_key_with("up", nav_opts, move |_| {
            let _ = handle_palette_key_input(
                &cx_up, &state_up, "ArrowUp", false, false, false, input_ref,
            );
        });
    }
    {
        let cx_down = cx.clone();
        let state_down = Rc::clone(state);
        on_key_with("down", nav_opts, move |_| {
            let _ = handle_palette_key_input(
                &cx_down,
                &state_down,
                "ArrowDown",
                false,
                false,
                false,
                input_ref,
            );
        });
    }
    {
        let cx_enter = cx.clone();
        let state_enter = Rc::clone(state);
        on_key_with(
            "enter",
            KeyOptions {
                scope: KeyScope::Window,
                when: When::Always,
                repeat: false,
                for_focus: true,
                ..Default::default()
            },
            move |_| {
                let _ = handle_palette_key_input(
                    &cx_enter,
                    &state_enter,
                    "Enter",
                    false,
                    false,
                    false,
                    input_ref,
                );
            },
        );
    }
    {
        let cx_esc = cx.clone();
        let state_esc = Rc::clone(state);
        on_key_with(
            "escape",
            KeyOptions {
                scope: KeyScope::Window,
                when: When::Always,
                repeat: false,
                ..Default::default()
            },
            move |_| {
                let _ = handle_palette_key_input(
                    &cx_esc, &state_esc, "Escape", false, false, false, input_ref,
                );
            },
        );
    }
}

/// Renders the `Ctrl+K` five-domain command palette overlay using sibling scrim backdrop +
/// centered foreground card (`WO-213`).
pub fn render_command_palette_overlay(
    cx: FeatureCtx,
    state: Rc<CommandsFeatureState>,
) -> AnyElement {
    let theme = current_theme();
    let palette_glass = glass(
        GlassRole::Palette,
        theme.mode == ThemeMode::Dark,
        !mica_enabled(),
    );

    let input_ref = try_os().map(|_| element_ref());
    let scroll_ref = try_os().map(|_| element_ref());
    let scroll_y = Rc::new(Cell::new(0.0f32));
    let query_sig = state.palette_query_sig;

    // Modal-scoped `When::Always` bindings (disposed automatically when palette unmounts).
    install_palette_modal_keybindings(&cx, &state, input_ref);

    // Keep the keyboard-selected row scrolled inside the viewport whenever selection changes (`P2-1`).
    {
        let store_sc = Rc::clone(&cx.store);
        let state_sc = Rc::clone(&state);
        let scroll_y_eff = Rc::clone(&scroll_y);
        let last_synced: Rc<Cell<Option<(u64, usize)>>> = Rc::new(Cell::new(None));
        effect(move || {
            let _ = state_sc.ui_rev.get();
            let vh = store_sc.signals.viewport_height.get();
            let (open, open_gen, selected_index, row_count, has_error) = {
                let pal = state_sc.palette.borrow();
                (
                    pal.open,
                    pal.open_generation,
                    pal.selected_index,
                    pal.active_item_count(),
                    pal.search_error.is_some(),
                )
            };
            if !open || row_count == 0 {
                return;
            }
            let key = (open_gen, selected_index);
            if last_synced.get() == Some(key) {
                return;
            }
            last_synced.set(Some(key));
            let viewport_h = palette_list_height(row_count, vh);
            if let Some(target_y) = compute_palette_scroll_target(
                selected_index,
                scroll_y_eff.get(),
                viewport_h,
                has_error,
            ) {
                scroll_y_eff.set(target_y);
                if let Some(r) = scroll_ref {
                    r.scroll_to(point(px(0.), px(target_y)), false);
                }
            }
        });
    }

    let cx_backdrop = cx.clone();
    let state_backdrop = Rc::clone(&state);

    let cx_change = cx.clone();
    let state_change = Rc::clone(&state);

    let cx_submit = cx.clone();
    let state_submit = Rc::clone(&state);

    let cx_keypress = cx.clone();
    let state_keypress = Rc::clone(&state);

    let cx_comp = cx.clone();
    let state_comp = Rc::clone(&state);

    let cx_keydown = cx.clone();
    let state_keydown = Rc::clone(&state);

    let store_w = Rc::clone(&cx.store);
    let store_max_h = Rc::clone(&cx.store);
    let store_top_pad = Rc::clone(&cx.store);
    let store_list_h = Rc::clone(&cx.store);

    // Tab / Shift+Tab scope switching captured on the palette card without duplicating root Esc/Ctrl+K.
    let capture_tab = KeyCapture::keys([
        Keystroke {
            modifiers: Modifiers::default(),
            key: Key::Tab,
        },
        Keystroke {
            modifiers: Modifiers {
                shift: true,
                ..Default::default()
            },
            key: Key::Tab,
        },
    ]);

    // Reactive badge + scope tabs + scrollable results list driven by `state.ui_rev` so typing
    // never unmounts the search `input()`.
    let badge_host = {
        let state_b = Rc::clone(&state);
        dynamic(move || {
            let _ = state_b.ui_rev.get();
            let theme = current_theme();
            let pal = state_b.palette.borrow();
            let command_mode = is_palette_command_mode(&pal.query);
            let searching = pal.is_awaiting_page_zero()
                && matches!(pal.scope, Scope::All | Scope::Threads | Scope::Messages);
            let label = if pal.is_composing {
                "组词中"
            } else if searching {
                "搜索中…"
            } else if command_mode {
                "应用命令"
            } else {
                "输入 > 切命令"
            };
            view()
                .test_id("command-palette-mode-badge")
                .px(px(8.))
                .h(px(28.))
                .rounded(theme.r_chip)
                .bg(theme.inset)
                .border_1()
                .border_color(if command_mode {
                    theme.brand
                } else {
                    theme.line
                })
                .flex()
                .items_center()
                .flex_shrink_0()
                .child(
                    text(label)
                        .text_size(ui_font_px(&theme))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if command_mode {
                            theme.brand
                        } else {
                            theme.text_muted
                        }),
                )
                .into_element()
        })
    };

    let tabs_host = {
        let cx_tabs = cx.clone();
        let state_tabs = Rc::clone(&state);
        dynamic(move || {
            let _ = state_tabs.ui_rev.get();
            let theme = current_theme();
            let (scope, command_mode) = {
                let pal = state_tabs.palette.borrow();
                (pal.scope, is_palette_command_mode(&pal.query))
            };
            let hover_bg = theme.hover;
            let mut row = view()
                .test_id("command-palette-scope-tabs")
                .h(px(38.))
                .flex_shrink_0()
                .flex()
                .flex_row()
                .items_center()
                .px(px(8.))
                .gap(px(2.))
                .border_b_1()
                .border_color(theme.line);

            for (tab, label) in SCOPES {
                let active = if command_mode {
                    tab == Scope::All
                } else {
                    scope == tab
                };
                let cx_click = cx_tabs.clone();
                let state_click = Rc::clone(&state_tabs);
                let tab_id = format!("palette-tab-{label}");
                row = row.child(
                    view()
                        .test_id(&tab_id)
                        .relative()
                        .h_full()
                        .px(px(10.))
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_press(move || {
                            if state_click.palette.borrow().is_composing {
                                return;
                            }
                            let exited_cmd = state_click.palette.borrow_mut().set_scope(tab);
                            if exited_cmd {
                                on_palette_query_changed(&cx_click, &state_click, String::new());
                            } else {
                                state_click.bump_ui();
                            }
                            if let Some(r) = input_ref {
                                r.focus();
                            }
                        })
                        .child(
                            text(label)
                                .text_size(ui_font_px(&theme))
                                .font_weight(if active {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if active { theme.text } else { theme.text_muted }),
                        )
                        .when(active, |el| {
                            el.child(
                                view()
                                    .absolute()
                                    .bottom(px(0.))
                                    .left(px(8.))
                                    .right(px(8.))
                                    .h(px(2.))
                                    .bg(theme.brand),
                            )
                        }),
                );
            }
            row.into_element()
        })
    };

    let list_scroll = {
        let cx_list = cx.clone();
        let state_list = Rc::clone(&state);
        let state_list_h = Rc::clone(&state);
        let scroll_y_cb = Rc::clone(&scroll_y);
        let inner_host = dynamic(move || {
            let _ = state_list.ui_rev.get();
            let theme = current_theme();
            render_palette_results_inner(&cx_list, &state_list, &theme, input_ref)
        });
        scroll()
            .test_id("command-palette-list")
            .when_some(scroll_ref, |el, r| el.element_ref(&r))
            .w_full()
            .h(move || {
                let _ = state_list_h.ui_rev.get();
                let vh = store_list_h.signals.viewport_height.get();
                let count = state_list_h.palette.borrow().active_item_count();
                px(palette_list_height(count, vh))
            })
            .min_h(px(0.))
            .on_scroll(move |ev: &ScrollEvent| {
                scroll_y_cb.set(ev.offset.y.0);
            })
            .child(inner_host)
    };

    let search_icon = {
        let state_ic = Rc::clone(&state);
        dynamic(move || {
            let _ = state_ic.ui_rev.get();
            let theme = current_theme();
            let command_mode = is_palette_command_mode(&state_ic.palette.borrow().query);
            text(if command_mode { ">" } else { "⌕" })
                .text_size(ui_primary_font_px(&theme))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if command_mode {
                    theme.brand
                } else {
                    theme.text_muted
                })
                .flex_shrink_0()
                .into_element()
        })
    };

    let card = view()
        .test_id("command-palette-card")
        .relative()
        .w(move || px(palette_card_width(store_w.signals.viewport_width.get())))
        .max_w_full()
        .max_h(move || {
            px(palette_max_card_height(
                store_max_h.signals.viewport_height.get(),
            ))
        })
        .rounded(palette_glass.radius)
        .bg(palette_glass.tint)
        .when_some(palette_glass.blur, |el, radius| el.backdrop_blur(radius))
        .border_1()
        .border_color(theme.line_strong)
        .shadow(palette_glass.shadow)
        .overflow_hidden()
        .flex()
        .flex_col()
        .capture_keys(capture_tab)
        .on_key_down(move |ev: &KeyEvent| {
            let ctrl_or_alt = ev.modifiers.ctrl || ev.modifiers.alt || ev.modifiers.cmd;
            let _ = handle_palette_key_input(
                &cx_keydown,
                &state_keydown,
                ev.key.as_str(),
                ev.is_composing,
                ctrl_or_alt,
                ev.modifiers.shift,
                input_ref,
            );
        })
        // 1px specular glass top edge highlight
        .child(
            view()
                .absolute()
                .top(px(0.))
                .left(px(12.))
                .right(px(12.))
                .h(px(1.))
                .bg(palette_glass.edge),
        )
        // Top search / command input bar
        .child(
            view()
                .test_id("command-palette-input-bar")
                .px(px(14.))
                .h(px(52.))
                .flex_shrink_0()
                .border_b_1()
                .border_color(theme.line)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.))
                .child(search_icon)
                .child(
                    input()
                        .test_id("command-palette-input")
                        .when_some(input_ref, |el, r| el.element_ref(&r))
                        .flex_1()
                        .min_w(px(0.))
                        .h(px(36.))
                        .bg(Hsla::transparent_black())
                        .text_size(ui_primary_font_px(&theme))
                        .text_color(theme.text)
                        .placeholder("搜索会话、消息、工作区、设置，或输入 > 执行命令…".to_owned())
                        .placeholder_color(theme.text_faint)
                        .caret_color(theme.brand)
                        .auto_focus(true)
                        .submit_behavior(SubmitBehavior::Submit)
                        .value(query_sig)
                        .on_composition_change(move |comp: &Composition| {
                            state_comp.palette.borrow_mut().is_composing = comp.composing;
                            sync_overlay_composing_flag(&cx_comp.store, &state_comp);
                            state_comp.bump_ui();
                        })
                        .on_change(move |val: &str| {
                            on_palette_query_changed(&cx_change, &state_change, val.to_owned());
                        })
                        .on_submit(move |_: &str| {
                            let _ = handle_palette_key_input(
                                &cx_submit,
                                &state_submit,
                                "Enter",
                                false,
                                false,
                                false,
                                input_ref,
                            );
                        })
                        .on_key_press(move |key: &str| {
                            let _ = handle_palette_key_input(
                                &cx_keypress,
                                &state_keypress,
                                key,
                                false,
                                false,
                                false,
                                input_ref,
                            );
                        }),
                )
                .child(badge_host),
        )
        .child(tabs_host)
        .child(list_scroll)
        // Bottom keyboard hint bar (>= 15px UI font floor)
        .child(
            view()
                .test_id("command-palette-footer")
                .px(px(14.))
                .h(px(38.))
                .border_t_1()
                .border_color(theme.line)
                .bg(theme.inset)
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .flex_shrink_0()
                .child(
                    text("Tab 切换范围")
                        .text_size(ui_font_px(&theme))
                        .text_color(theme.text_muted),
                )
                .child(
                    text("↑↓ 选择 · Enter 确认 · Esc 返回")
                        .text_size(ui_font_px(&theme))
                        .text_color(theme.text_muted),
                ),
        );

    // Strictly two sibling children: full-window scrim backdrop + centered foreground card.
    view()
        .test_id("slot-commands-213")
        .absolute()
        .top(px(0.))
        .bottom(px(0.))
        .left(px(0.))
        .right(px(0.))
        .flex()
        .items_start()
        .justify_center()
        .pt(move || px(palette_top_pad(store_top_pad.signals.viewport_height.get())))
        .px(px(16.))
        .child(
            view()
                .test_id("command-palette-backdrop")
                .absolute()
                .top(px(0.))
                .bottom(px(0.))
                .left(px(0.))
                .right(px(0.))
                .bg(theme.scrim)
                .on_press(move || {
                    let composing = state_backdrop.palette.borrow().is_composing;
                    if !composing {
                        cx_backdrop.dispatch(UiIntent::ClosePalette);
                        restore_focus_after_palette_close(&cx_backdrop);
                    }
                }),
        )
        .child(card)
        .into_element()
}

fn render_palette_results_inner(
    cx: &FeatureCtx,
    state: &Rc<CommandsFeatureState>,
    theme: &NshTheme,
    input_ref: Option<ElementRef>,
) -> AnyElement {
    let (
        rows,
        selected_index,
        searching,
        loading_more,
        search_error,
        scope,
        query,
        open_gen,
        total_matches,
        loaded_count,
    ) = {
        let mut pal = state.palette.borrow_mut();
        pal.clamp_selection();
        let rows = pal.rows();
        let searching = pal.is_awaiting_page_zero()
            && matches!(pal.scope, Scope::All | Scope::Threads | Scope::Messages);
        (
            rows,
            pal.selected_index,
            searching,
            pal.is_loading_more(),
            pal.search_error.clone(),
            pal.scope,
            pal.query.clone(),
            pal.open_generation,
            pal.total_matches,
            pal.threads.len(),
        )
    };

    let mut inner = view().flex().flex_col().gap(px(2.)).p(px(6.));

    if let Some(err) = search_error {
        inner = inner.child(
            view()
                .test_id("command-palette-error")
                .px(px(12.))
                .py(px(10.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.bad)
                .child(
                    text(SharedString::from(format!("搜索失败：{err}")))
                        .text_size(ui_font_px(theme))
                        .text_color(theme.bad_ink),
                ),
        );
    }

    if rows.is_empty() {
        let notice = if searching {
            "正在搜索…"
        } else if scope == Scope::Messages && query.trim().is_empty() {
            "输入关键词搜索消息正文，或浏览当前会话提问"
        } else {
            "没有匹配的结果"
        };
        inner = inner.child(
            view()
                .test_id("command-palette-empty")
                .px(px(14.))
                .py(px(24.))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    text(notice)
                        .text_size(ui_font_px(theme))
                        .text_color(theme.text_muted),
                ),
        );
    } else {
        let needle = strip_command_prefix(&query);
        let terms = split_search_terms(needle);
        let pal = state.palette.borrow();
        let model = cx.store.model.borrow();
        let hover_bg = theme.hover;
        let press_bg = theme.press_bg();

        for (idx, &row) in rows.iter().enumerate() {
            let selected = idx == selected_index;
            let row_id = format!("palette-result-{idx}");
            let cx_click = cx.clone();
            let state_click = Rc::clone(state);
            let expected_query = query.clone();

            let (glyph, category, title, spans, detail, detail_is_code): (
                &'static str,
                &'static str,
                String,
                Vec<SearchHighlightSpan>,
                String,
                bool,
            ) = match row {
                PaletteRow::Command(kind) => {
                    let spec = PALETTE_COMMANDS
                        .iter()
                        .find(|c| c.kind == kind)
                        .copied()
                        .unwrap_or(PALETTE_COMMANDS[0]);
                    let spans = find_highlight_spans(spec.title, &terms);
                    let detail = spec
                        .shortcut
                        .map(shortcut_label)
                        .unwrap_or_else(|| spec.description.to_owned());
                    (
                        spec.glyph(),
                        spec.category,
                        spec.title.to_owned(),
                        spans,
                        detail,
                        false,
                    )
                }
                PaletteRow::RegisteredCommand(reg_idx) => {
                    let Some(spec) = pal.registered_commands.get(reg_idx) else {
                        continue;
                    };
                    let spans = find_highlight_spans(spec.title, &terms);
                    let detail = spec
                        .shortcut_hint
                        .map(shortcut_label)
                        .unwrap_or_else(|| spec.subtitle.to_owned());
                    (
                        "⌘",
                        spec.category,
                        spec.title.to_owned(),
                        spans,
                        detail,
                        false,
                    )
                }
                PaletteRow::SettingsSection(section) => {
                    let (desc, _) = settings_section_keywords(section);
                    let title = format!("设置 · {}", section.label());
                    let spans = find_highlight_spans(&title, &terms);
                    ("⚙", "设置", title, spans, desc.to_owned(), false)
                }
                PaletteRow::Workspace(i) => {
                    let Some(ws) = pal.workspaces.get(i) else {
                        continue;
                    };
                    let spans = find_highlight_spans(&ws.name, &terms);
                    ("▤", "工作区", ws.name.clone(), spans, ws.path.clone(), true)
                }
                PaletteRow::Prompt(i) => {
                    let Some(prompt) = pal.prompts.get(i) else {
                        continue;
                    };
                    let spans = find_highlight_spans(&prompt.prompt_preview, &terms);
                    (
                        "≡",
                        "提问",
                        prompt.prompt_preview.clone(),
                        spans,
                        format!("第 {} 问 · {}", prompt.turn_index, prompt.timestamp),
                        false,
                    )
                }
                PaletteRow::File(i) => {
                    let Some((path, summary)) = pal.changes.get(i) else {
                        continue;
                    };
                    let spans = find_highlight_spans(path, &terms);
                    ("±", "改动", path.clone(), spans, summary.clone(), false)
                }
                PaletteRow::Thread(i) => {
                    let Some(thread) = pal.threads.get(i) else {
                        continue;
                    };
                    let ws_name = model
                        .workspace_by_id(&thread.workspace_id)
                        .map_or("本地项目", |ws| ws.name.as_str());
                    let spans = pal
                        .results_by_thread
                        .get(&thread.id)
                        .map(|r| r.title_highlights.clone())
                        .unwrap_or_else(|| find_highlight_spans(&thread.title, &terms));
                    (
                        "●",
                        "会话",
                        thread.title.clone(),
                        spans,
                        format!("{} · {}", ws_name, thread.harness.label()),
                        false,
                    )
                }
                PaletteRow::Message(i) => {
                    let Some(thread) = pal.threads.get(i) else {
                        continue;
                    };
                    let Some(hit) = pal
                        .results_by_thread
                        .get(&thread.id)
                        .and_then(|r| r.body_hit.as_ref())
                    else {
                        continue;
                    };
                    (
                        "⌕",
                        "消息",
                        hit.snippet.clone(),
                        hit.snippet_highlights.clone(),
                        thread.title.clone(),
                        false,
                    )
                }
                PaletteRow::LoadMoreThreads => {
                    let label = if loading_more {
                        "正在加载更多会话…".to_owned()
                    } else if total_matches > loaded_count {
                        format!("加载更多会话（已显示 {loaded_count} / {total_matches}）")
                    } else {
                        format!("加载更多会话（当前已显示 {loaded_count}）")
                    };
                    (
                        "↓",
                        "分页",
                        label,
                        Vec::new(),
                        "Enter 加载下一页".to_owned(),
                        false,
                    )
                }
            };

            let detail_font = if detail_is_code {
                code_font_px(theme)
            } else {
                ui_font_px(theme)
            };

            inner = inner.child(
                view()
                    .test_id(&row_id)
                    .relative()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.))
                    .flex_shrink_0()
                    .min_h(px(42.))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(theme.r_control)
                    .cursor_pointer()
                    .when(selected, |el| {
                        el.bg(theme.active).child(
                            view()
                                .absolute()
                                .left(px(0.))
                                .top(px(10.))
                                .w(px(2.))
                                .h(px(22.))
                                .bg(theme.brand),
                        )
                    })
                    .when(!selected, |el| el.hover(move |s| s.bg(hover_bg)))
                    .active(move |s| s.bg(press_bg))
                    .on_press(move || {
                        let still_same = {
                            let pal = state_click.palette.borrow();
                            pal.open
                                && pal.query == expected_query
                                && pal.scope == scope
                                && pal.open_generation == open_gen
                                && pal.rows().get(idx) == Some(&row)
                        };
                        if still_same {
                            let manages_own_focus =
                                palette_row_manages_own_focus(&state_click.palette.borrow(), row);
                            accept_palette_row(&cx_click, &state_click, Some(idx));
                            if state_click.palette.borrow().open
                                && cx_click.store.overlays.borrow().palette_open
                            {
                                if let Some(r) = input_ref {
                                    r.focus();
                                }
                            } else if !manages_own_focus {
                                restore_focus_after_palette_close(&cx_click);
                            }
                        }
                    })
                    .child(
                        text(glyph)
                            .w(px(18.))
                            .text_size(ui_font_px(theme))
                            .text_color(if selected {
                                theme.brand
                            } else {
                                theme.text_muted
                            })
                            .flex_shrink_0(),
                    )
                    .child(
                        view()
                            .px(px(6.))
                            .py(px(1.))
                            .rounded(theme.r_chip)
                            .bg(theme.inset)
                            .border_1()
                            .border_color(theme.line)
                            .flex_shrink_0()
                            .child(
                                text(category)
                                    .text_size(ui_font_px(theme))
                                    .text_color(theme.text_muted),
                            ),
                    )
                    .child(render_highlighted_text(
                        theme,
                        &title,
                        &spans,
                        theme.text,
                        ui_font_px(theme),
                        FontWeight::MEDIUM,
                    ))
                    .child(
                        view()
                            .max_w(px(200.))
                            .overflow_hidden()
                            .flex_shrink_0()
                            .child(
                                text(SharedString::from(detail))
                                    .truncate()
                                    .text_size(detail_font)
                                    .when(detail_is_code, |el| {
                                        el.font_family(theme.fonts.mono_stack.clone())
                                    })
                                    .text_color(theme.text_muted),
                            ),
                    ),
            );
        }
    }

    inner.into_element()
}
