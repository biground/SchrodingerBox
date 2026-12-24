//! Window backdrop materials, chrome/CSD titlebar rules, 8-edge resize calculations,
//! dual-window lifecycle state machine, and NSH system tray integration.

pub mod tray;

use std::sync::Mutex;

use nsh_core::desktop::{
    Backdrop as NshBackdrop, QuitMode, ResizeEdge, TitleBarControls, TitleBarOptions,
    TitleBarStyle, WindowAttributes, WindowControl, WindowFrameStyle, WindowKind,
};
use nsh_core::element::desktop::set_quit_mode;
use nsh_core::element::try_os;
use nsh_core::geometry::{Bounds, Points, point, px, size};
use nsh_core::prelude::*;
use workbench_core::layout::WindowChromeMode;
use workbench_core::process::LifecycleMode;

use crate::config::{APP_DISPLAY_NAME, backdrop_from_env};
use crate::theme::NshTheme;

pub use crate::config::{WindowBackdrop as Backdrop, select_backdrop};
pub use tray::{
    MENU_ID_OPEN_WORKBENCH, MENU_ID_QUIT_COMPLETELY, MENU_ID_TOGGLE_BACKGROUND_MODE,
    TRAY_CLICK_RESTORE_ID, TRAY_COMMAND_CHANNEL_CAPACITY, TrayCommand, TrayIconState,
    TrayMenuItemSpec, TraySyncOp, build_nsh_tray, build_nsh_tray_descriptor, build_tray_menu_items,
    build_tray_tooltip, map_menu_command_id, sync_nsh_tray,
};

pub const TOPBAR_HEIGHT: f32 = 44.0;
pub const CAPTION_WIDTH: f32 = 46.0;
pub const MAIN_WINDOW_MIN_WIDTH: f32 = 640.0;
pub const MAIN_WINDOW_MIN_HEIGHT: f32 = 480.0;
pub const SETTINGS_WINDOW_DEFAULT_WIDTH: f32 = 1200.0;
pub const SETTINGS_WINDOW_DEFAULT_HEIGHT: f32 = 800.0;
pub const SETTINGS_WINDOW_MIN_WIDTH: f32 = 640.0;
pub const SETTINGS_WINDOW_MIN_HEIGHT: f32 = 460.0;
const SETTINGS_WINDOW_WORK_AREA_MARGIN: f32 = 48.0;
const RESIZE_EDGE_THICKNESS: f32 = 5.0;
const RESIZE_CORNER_SIZE: f32 = 10.0;

static ACTIVE_BACKDROP: Mutex<Option<Backdrop>> = Mutex::new(None);
static INITIAL_LIFECYCLE_MODE: Mutex<LifecycleMode> = Mutex::new(LifecycleMode::DesktopCoupled);

/// Records the startup [`LifecycleMode`] resolved from CLI flags so root NSH components
/// can initialize system tray behavior without coupling to `runtime.rs`.
pub fn set_initial_lifecycle_mode(mode: LifecycleMode) {
    *INITIAL_LIFECYCLE_MODE
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = mode;
}

/// Returns the recorded startup [`LifecycleMode`].
pub fn initial_lifecycle_mode() -> LifecycleMode {
    *INITIAL_LIFECYCLE_MODE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Maps SchrodingerBox's [`LifecycleMode`] to NSH's [`QuitMode`] (`WO-200 §6.4`, `R2-01`):
/// BOTH `BackgroundHost` and `DesktopCoupled` MUST stay under `QuitMode::Explicit` from startup
/// so NSH's `flush_windows` NEVER emits an automatic `DesktopCommand::Quit` upon removing the
/// last visible window; the App root solely owns the async `DraftSaved` + `shutdown_core()`
/// teardown before emitting a single explicit `Quit`.
pub const fn quit_mode_for_lifecycle(_mode: LifecycleMode) -> QuitMode {
    QuitMode::Explicit
}

/// Applies NSH's [`set_quit_mode`] for `mode` when invoked inside a live desktop NSH engine.
pub fn sync_quit_mode_for_lifecycle(mode: LifecycleMode) {
    if try_os().is_some() {
        set_quit_mode(quit_mode_for_lifecycle(mode));
    }
}

/// Returns the active window backdrop material preference (lazy-initialized from env).
pub fn active_backdrop() -> Backdrop {
    let mut guard = ACTIVE_BACKDROP.lock().unwrap_or_else(|e| e.into_inner());
    *guard.get_or_insert_with(backdrop_from_env)
}

/// Overrides the active process window backdrop preference (called during startup from `LaunchConfig`).
pub fn set_active_backdrop(backdrop: Backdrop) {
    *ACTIVE_BACKDROP.lock().unwrap_or_else(|e| e.into_inner()) = Some(backdrop);
}

/// Returns `true` when translucent desktop backdrop material (Acrylic / Mica) is enabled.
pub fn mica_enabled() -> bool {
    active_backdrop() != Backdrop::Opaque
}

/// Maps SchrodingerBox's [`Backdrop`] setting to NSH's native [`nsh_core::desktop::Backdrop`].
pub const fn to_nsh_backdrop(setting: Backdrop, enabled: bool) -> NshBackdrop {
    if !enabled {
        return NshBackdrop::None;
    }
    match setting {
        Backdrop::Opaque => NshBackdrop::None,
        Backdrop::Mica => NshBackdrop::Window,
        Backdrop::Acrylic => NshBackdrop::Popover,
    }
}

/// Formats the main or secondary window title (e.g. `外观与动效 — 薛定谔的魔盒`).
pub fn format_window_title(section: &str) -> String {
    let trimmed = section.trim();
    if trimmed.is_empty() {
        APP_DISPLAY_NAME.to_string()
    } else {
        format!("{trimmed} — {APP_DISPLAY_NAME}")
    }
}

/// Describes the active NSH native rendering backend & backdrop pipeline for Settings diagnostics.
pub fn render_pipeline_label() -> &'static str {
    #[cfg(windows)]
    {
        match active_backdrop() {
            Backdrop::Acrylic => "Direct2D / DirectWrite · Composition Acrylic",
            Backdrop::Mica => "Direct2D / DirectWrite · Composition Mica",
            Backdrop::Opaque => "Direct2D / DirectWrite · Opaque",
        }
    }
    #[cfg(target_os = "macos")]
    {
        if mica_enabled() {
            "AppKit / Metal · VisualEffect"
        } else {
            "AppKit / Metal · Opaque"
        }
    }
    #[cfg(target_os = "linux")]
    {
        if mica_enabled() {
            "GTK4 · Translucent Tint"
        } else {
            "GTK4 · Opaque"
        }
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        "NSH Native"
    }
}

/// Which edges of a client-decorated window are currently snapped/tiled against a monitor edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Tiling {
    pub top: bool,
    pub bottom: bool,
    pub left: bool,
    pub right: bool,
}

impl Tiling {
    pub const fn tiled() -> Self {
        Self {
            top: true,
            bottom: true,
            left: true,
            right: true,
        }
    }
}

/// Platform/compositor decoration mode used to decide whether in-window CSD titlebars and
/// 8-direction resize borders are required (e.g. GNOME Wayland / Mutter).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowDecorations {
    Server,
    Client { tiling: Tiling },
}

/// Resolves the effective chrome mode from the configured preference and compositor decorations.
///
/// Under Linux Wayland/GNOME CSD (`WindowDecorations::Client`), custom chrome is forced so the
/// window always exposes drag & min/max/close controls.
pub const fn effective_chrome_mode(
    configured: WindowChromeMode,
    decorations: WindowDecorations,
) -> WindowChromeMode {
    match decorations {
        WindowDecorations::Client { .. } => WindowChromeMode::Custom,
        WindowDecorations::Server => configured,
    }
}

/// Returns whether a secondary window configured for native chrome must render an in-window
/// custom titlebar (e.g. under Linux Wayland/GNOME CSD).
pub const fn secondary_window_needs_custom_titlebar(decorations: WindowDecorations) -> bool {
    matches!(
        effective_chrome_mode(WindowChromeMode::Native, decorations),
        WindowChromeMode::Custom
    )
}

/// Computes which of the 8 outer resize edges/corners remain active for a client-decorated window.
pub fn client_resize_edges(tiling: Tiling) -> Vec<ResizeEdge> {
    let mut edges = Vec::with_capacity(8);
    if !tiling.top {
        edges.push(ResizeEdge::Top);
    }
    if !tiling.bottom {
        edges.push(ResizeEdge::Bottom);
    }
    if !tiling.left {
        edges.push(ResizeEdge::Left);
    }
    if !tiling.right {
        edges.push(ResizeEdge::Right);
    }
    if !tiling.top && !tiling.left {
        edges.push(ResizeEdge::TopLeft);
    }
    if !tiling.top && !tiling.right {
        edges.push(ResizeEdge::TopRight);
    }
    if !tiling.bottom && !tiling.left {
        edges.push(ResizeEdge::BottomLeft);
    }
    if !tiling.bottom && !tiling.right {
        edges.push(ResizeEdge::BottomRight);
    }
    edges
}

/// Top-level navigation groups in the secondary Settings window (`V4-22`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingsGroup {
    Preferences,
    Management,
    Diagnostics,
}

impl SettingsGroup {
    pub const ALL: [Self; 3] = [Self::Preferences, Self::Management, Self::Diagnostics];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Preferences => "偏好设置",
            Self::Management => "管理",
            Self::Diagnostics => "诊断",
        }
    }

    pub const fn sections(self) -> &'static [SettingsSection] {
        match self {
            Self::Preferences => &[
                SettingsSection::Appearance,
                SettingsSection::Engines,
                SettingsSection::Background,
            ],
            Self::Management => &[
                SettingsSection::Workspaces,
                SettingsSection::Archived,
                SettingsSection::Peers,
            ],
            Self::Diagnostics => &[SettingsSection::Usage, SettingsSection::Monitor],
        }
    }
}

/// All 8 sections across 3 groups inside the independent Settings window (`V4-22` / `WO-007`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum SettingsSection {
    #[default]
    Appearance,
    Engines,
    Background,
    Workspaces,
    Archived,
    Peers,
    Usage,
    Monitor,
}

impl SettingsSection {
    pub const ALL: [Self; 8] = [
        Self::Appearance,
        Self::Engines,
        Self::Background,
        Self::Workspaces,
        Self::Archived,
        Self::Peers,
        Self::Usage,
        Self::Monitor,
    ];

    pub const fn key(self) -> &'static str {
        match self {
            Self::Appearance => "appearance",
            Self::Engines => "engines",
            Self::Background => "background",
            Self::Workspaces => "workspaces",
            Self::Archived => "archived",
            Self::Peers => "peers",
            Self::Usage => "usage",
            Self::Monitor => "monitor",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Appearance => "外观与动效",
            Self::Engines => "引擎与模型",
            Self::Background => "后台与托盘",
            Self::Workspaces => "工作区管理",
            Self::Archived => "归档会话",
            Self::Peers => "跨机互联",
            Self::Usage => "用量统计",
            Self::Monitor => "运行监控",
        }
    }

    pub const fn nav_element_id(self) -> &'static str {
        match self {
            Self::Appearance => "settings-nav-appearance",
            Self::Engines => "settings-nav-engines",
            Self::Background => "settings-nav-background",
            Self::Workspaces => "settings-nav-workspaces",
            Self::Archived => "settings-nav-archived",
            Self::Peers => "settings-nav-peers",
            Self::Usage => "settings-nav-usage",
            Self::Monitor => "settings-nav-monitor",
        }
    }

    pub fn from_key(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "appearance" => Some(Self::Appearance),
            "engines" => Some(Self::Engines),
            "background" => Some(Self::Background),
            "workspaces" => Some(Self::Workspaces),
            "archived" => Some(Self::Archived),
            "peers" => Some(Self::Peers),
            "usage" => Some(Self::Usage),
            "monitor" => Some(Self::Monitor),
            _ => None,
        }
    }
}

/// Action returned by [`plan_settings_open`] to coalesce rapid clicks into at most one secondary
/// Settings window (`V4-22`, P0 Red Line 5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsOpenAction {
    FocusAndSwitch(SettingsSection),
    CoalescedInFlight(SettingsSection),
    SpawnWindow(SettingsSection),
}

/// Evaluates one `open_or_focus_settings` request against window/opening flags, updating `opening`
/// and `last_section` atomically so rapid calls spawn at most 1 window.
pub fn plan_settings_open(
    has_window: bool,
    opening: &mut bool,
    last_section: &mut SettingsSection,
    requested: Option<SettingsSection>,
) -> SettingsOpenAction {
    let target = requested.unwrap_or(*last_section);
    *last_section = target;
    if has_window {
        SettingsOpenAction::FocusAndSwitch(target)
    } else if *opening {
        SettingsOpenAction::CoalescedInFlight(target)
    } else {
        *opening = true;
        SettingsOpenAction::SpawnWindow(target)
    }
}

/// Deterministic state machine ensuring rapid repeated `open_or_focus_settings` calls create
/// exactly 1 Settings window and land on the last requested section.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SettingsOpenCoordinator {
    pub has_window: bool,
    pub opening: bool,
    pub target_section: SettingsSection,
}

impl SettingsOpenCoordinator {
    pub fn request_open(&mut self, section: Option<SettingsSection>) -> SettingsOpenAction {
        plan_settings_open(
            self.has_window,
            &mut self.opening,
            &mut self.target_section,
            section,
        )
    }

    pub fn finish_open(
        &mut self,
        succeeded: bool,
        main_window_alive: bool,
    ) -> Option<SettingsSection> {
        self.opening = false;
        if succeeded && main_window_alive {
            self.has_window = true;
            Some(self.target_section)
        } else {
            self.has_window = false;
            None
        }
    }

    pub fn on_closed(&mut self) {
        self.has_window = false;
        self.opening = false;
    }
}

/// Pure routing decision for `on_window_closed` across the main and settings windows (`V4-23`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DualWindowCloseTarget {
    MainWindow,
    SettingsWindow,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DualWindowClosePlan {
    pub target: DualWindowCloseTarget,
    pub flush_main_draft: bool,
    pub close_settings_window: bool,
    pub update_tray_hidden: bool,
    pub quit_app: bool,
    pub auto_reopen_settings_on_restore: bool,
}

/// Evaluates the dual-window close state machine strictly by window ID (`V4-23`, P0 Red Line 6).
pub const fn plan_dual_window_close(
    main_window_id: Option<u64>,
    settings_window_id: Option<u64>,
    closed_id: u64,
    background_host_mode: bool,
    explicit_exit_requested: bool,
) -> DualWindowClosePlan {
    if let Some(sid) = settings_window_id
        && sid == closed_id
    {
        return DualWindowClosePlan {
            target: DualWindowCloseTarget::SettingsWindow,
            flush_main_draft: false,
            close_settings_window: false,
            update_tray_hidden: false,
            quit_app: false,
            auto_reopen_settings_on_restore: false,
        };
    }

    if let Some(mid) = main_window_id
        && mid == closed_id
    {
        let should_quit = explicit_exit_requested || !background_host_mode;
        return DualWindowClosePlan {
            target: DualWindowCloseTarget::MainWindow,
            flush_main_draft: true,
            close_settings_window: settings_window_id.is_some(),
            update_tray_hidden: background_host_mode && !explicit_exit_requested,
            quit_app: should_quit,
            auto_reopen_settings_on_restore: false,
        };
    }

    DualWindowClosePlan {
        target: DualWindowCloseTarget::Unknown,
        flush_main_draft: false,
        close_settings_window: false,
        update_tray_hidden: false,
        quit_app: false,
        auto_reopen_settings_on_restore: false,
    }
}

fn clamp_axis_to_work_area(default: f32, min: f32, work_area: f32) -> f32 {
    let available = (work_area - SETTINGS_WINDOW_WORK_AREA_MARGIN)
        .max(min)
        .min(work_area);
    default.min(available)
}

/// Computes centered secondary Settings window bounds clamped to the display's visible work area.
pub fn settings_window_bounds_for_work_area(
    visible_bounds: Option<Bounds<Points>>,
) -> Bounds<Points> {
    let default_size = size(
        px(SETTINGS_WINDOW_DEFAULT_WIDTH),
        px(SETTINGS_WINDOW_DEFAULT_HEIGHT),
    );
    let Some(work_area) = visible_bounds.filter(|b| b.size.width.0 > 0.0 && b.size.height.0 > 0.0)
    else {
        return Bounds::new(point(px(0.), px(0.)), default_size);
    };

    let width = clamp_axis_to_work_area(
        SETTINGS_WINDOW_DEFAULT_WIDTH,
        SETTINGS_WINDOW_MIN_WIDTH,
        work_area.size.width.0,
    );
    let height = clamp_axis_to_work_area(
        SETTINGS_WINDOW_DEFAULT_HEIGHT,
        SETTINGS_WINDOW_MIN_HEIGHT,
        work_area.size.height.0,
    );
    Bounds::centered_at(work_area.center(), size(px(width), px(height)))
}

/// Builds NSH [`WindowAttributes`] for the main SchrodingerBox window, honoring custom/native
/// titlebar mode and active backdrop material.
pub fn build_main_window_attributes(
    chrome_mode: WindowChromeMode,
    backdrop: Backdrop,
) -> WindowAttributes {
    let mut title_bar = TitleBarOptions::default();
    if chrome_mode == WindowChromeMode::Custom {
        title_bar.style = TitleBarStyle::Hidden;
        title_bar.height = Some(px(TOPBAR_HEIGHT));
        title_bar.controls = TitleBarControls::App;
    } else {
        title_bar.style = TitleBarStyle::Default;
        title_bar.controls = TitleBarControls::System;
    }

    let mut attrs = WindowAttributes::default();
    attrs.title = Some(format_window_title(""));
    attrs.title_bar = Some(title_bar);
    attrs.frame = Some(WindowFrameStyle::Default);
    attrs.min_size = Some(Some(size(
        px(MAIN_WINDOW_MIN_WIDTH),
        px(MAIN_WINDOW_MIN_HEIGHT),
    )));
    attrs.resizable = Some(true);
    attrs.minimizable = Some(true);
    attrs.maximizable = Some(true);
    attrs.closable = Some(true);
    attrs.backdrop = Some(to_nsh_backdrop(backdrop, backdrop != Backdrop::Opaque));
    attrs.transparent = Some(backdrop != Backdrop::Opaque);
    attrs
}

/// Builds non-modal `WindowKind::Normal` NSH [`WindowAttributes`] for the independent Settings
/// window (`V4-22`, P0 Red Line 5: never `Dialog` or `Popup`), clamping `min_size` to fit compact screens.
pub fn build_settings_window_attributes(
    section_title: &str,
    visible_bounds: Option<Bounds<Points>>,
) -> (WindowKind, Bounds<Points>, WindowAttributes) {
    let bounds = settings_window_bounds_for_work_area(visible_bounds);
    let mut title_bar = TitleBarOptions::default();
    title_bar.style = TitleBarStyle::Default;
    title_bar.controls = TitleBarControls::System;

    let mut attrs = WindowAttributes::default();
    attrs.title = Some(format_window_title(section_title));
    attrs.title_bar = Some(title_bar);
    attrs.frame = Some(WindowFrameStyle::Default);
    attrs.min_size = Some(Some(size(
        px(SETTINGS_WINDOW_MIN_WIDTH.min(bounds.size.width.0)),
        px(SETTINGS_WINDOW_MIN_HEIGHT.min(bounds.size.height.0)),
    )));
    attrs.resizable = Some(true);
    attrs.minimizable = Some(true);
    attrs.maximizable = Some(true);
    attrs.closable = Some(true);
    attrs.activate = Some(true);
    attrs.taskbar = Some(true);
    (WindowKind::Normal, bounds, attrs)
}

/// Empty flexible spacer inside custom titlebars marked with NSH's native `window_drag(true)`.
pub fn drag_spacer(chrome_mode: WindowChromeMode) -> impl IntoElement {
    view()
        .flex_1()
        .h_full()
        .min_w(px(16.))
        .when(chrome_mode == WindowChromeMode::Custom, |el| {
            el.window_drag(true)
        })
}

/// Renders the 3 native-hit-tested window control buttons (Minimize, Maximize/Restore, Close)
/// using NSH's `Interactive::window_control` (preserving Windows 11 Snap Layouts on Maximize).
pub fn render_window_controls(
    theme: &NshTheme,
    resizable: bool,
    window_active: bool,
    is_maximized: bool,
) -> impl IntoElement {
    let control_count = if resizable { 3.0 } else { 2.0 };
    let icon_color = if window_active {
        theme.text_muted
    } else {
        theme.text_ghost
    };
    let hover_bg = theme.hover;
    let hover_fg = theme.text;
    let close_hover_bg = theme.close_hover_bg();
    let close_hover_fg = theme.bad;
    let max_glyph = if is_maximized { "❐" } else { "□" };

    view()
        .flex()
        .flex_row()
        .items_center()
        .w(px(control_count * CAPTION_WIDTH))
        .flex_shrink_0()
        .child(caption_button(
            "win-btn-min",
            "—",
            WindowControl::Minimize,
            icon_color,
            hover_bg,
            hover_fg,
        ))
        .when(resizable, |controls| {
            controls.child(caption_button(
                "win-btn-max",
                max_glyph,
                WindowControl::Maximize,
                icon_color,
                hover_bg,
                hover_fg,
            ))
        })
        .child(caption_button(
            "win-btn-close",
            "×",
            WindowControl::Close,
            icon_color,
            close_hover_bg,
            close_hover_fg,
        ))
}

fn caption_button(
    test_id: &'static str,
    glyph: &'static str,
    control: WindowControl,
    fg: Hsla,
    hover_bg: Hsla,
    hover_fg: Hsla,
) -> impl IntoElement {
    view()
        .test_id(test_id)
        .w(px(CAPTION_WIDTH))
        .h(px(TOPBAR_HEIGHT))
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        .window_control(control)
        .child(text(glyph).text_size(px(15.)).text_color(fg))
}

/// Renders a full-width client-side titlebar for secondary windows (such as Settings) when the
/// compositor uses client-side decorations (`WindowDecorations::Client`).
///
/// Returns `None` under server-side decorations so the OS native titlebar is never duplicated.
pub fn render_secondary_window_titlebar(
    id: &'static str,
    title: impl Into<SharedString>,
    theme: &NshTheme,
    decorations: WindowDecorations,
    resizable: bool,
    window_active: bool,
    is_maximized: bool,
) -> Option<AnyElement> {
    if !secondary_window_needs_custom_titlebar(decorations) {
        return None;
    }

    let title_color = if window_active {
        theme.text
    } else {
        theme.text_muted
    };

    Some(
        view()
            .test_id(id)
            .w_full()
            .h(px(TOPBAR_HEIGHT))
            .flex_shrink_0()
            .bg(theme.inset)
            .border_b_1()
            .border_color(theme.line)
            .flex()
            .flex_row()
            .items_center()
            .child(
                view()
                    .flex_1()
                    .h_full()
                    .min_w(px(16.))
                    .pl(px(14.))
                    .pr(px(8.))
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .window_drag(true)
                    .child(
                        text(title.into())
                            .truncate()
                            .text_size(px(theme.typo.ui_size.max(15.)))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(title_color),
                    ),
            )
            .child(render_window_controls(
                theme,
                resizable,
                window_active,
                is_maximized,
            ))
            .into_element(),
    )
}

/// Renders invisible 8-direction outer edge/corner resize handles for CSD windows using NSH's
/// native `Interactive::window_resize`. Returns empty when server-decorated, non-resizable,
/// maximized, or fullscreen.
pub fn render_client_resize_handles(
    resizable: bool,
    maximized: bool,
    fullscreen: bool,
    decorations: WindowDecorations,
) -> Vec<AnyElement> {
    if !resizable || maximized || fullscreen {
        return Vec::new();
    }
    let WindowDecorations::Client { tiling } = decorations else {
        return Vec::new();
    };
    client_resize_edges(tiling)
        .into_iter()
        .map(|edge| resize_handle(edge).into_element())
        .collect()
}

fn resize_handle(edge: ResizeEdge) -> impl IntoElement {
    let e = px(RESIZE_EDGE_THICKNESS);
    let c = px(RESIZE_CORNER_SIZE);
    let (id, cursor) = match edge {
        ResizeEdge::Top => ("win-resize-top", Cursor::NsResize),
        ResizeEdge::Bottom => ("win-resize-bottom", Cursor::NsResize),
        ResizeEdge::Left => ("win-resize-left", Cursor::EwResize),
        ResizeEdge::Right => ("win-resize-right", Cursor::EwResize),
        ResizeEdge::TopLeft => ("win-resize-top-left", Cursor::NwseResize),
        ResizeEdge::TopRight => ("win-resize-top-right", Cursor::NeswResize),
        ResizeEdge::BottomLeft => ("win-resize-bottom-left", Cursor::NeswResize),
        ResizeEdge::BottomRight => ("win-resize-bottom-right", Cursor::NwseResize),
    };

    let base = view().test_id(id).absolute().cursor(cursor);
    let positioned = match edge {
        ResizeEdge::Top => base.top(px(0.)).left(c).right(c).h(e),
        ResizeEdge::Bottom => base.bottom(px(0.)).left(c).right(c).h(e),
        ResizeEdge::Left => base.left(px(0.)).top(c).bottom(c).w(e),
        ResizeEdge::Right => base.right(px(0.)).top(c).bottom(c).w(e),
        ResizeEdge::TopLeft => base.top(px(0.)).left(px(0.)).w(c).h(c),
        ResizeEdge::TopRight => base.top(px(0.)).right(px(0.)).w(c).h(c),
        ResizeEdge::BottomLeft => base.bottom(px(0.)).left(px(0.)).w(c).h(c),
        ResizeEdge::BottomRight => base.bottom(px(0.)).right(px(0.)).w(c).h(c),
    };

    positioned.window_resize(edge)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chrome_mode_csd_titlebar_and_8_way_resize_edges_behave_correctly() {
        assert_eq!(
            effective_chrome_mode(
                WindowChromeMode::Native,
                WindowDecorations::Client {
                    tiling: Tiling::default(),
                }
            ),
            WindowChromeMode::Custom
        );
        assert_eq!(
            effective_chrome_mode(WindowChromeMode::Native, WindowDecorations::Server),
            WindowChromeMode::Native
        );
        assert!(secondary_window_needs_custom_titlebar(
            WindowDecorations::Client {
                tiling: Tiling::default(),
            }
        ));
        assert!(!secondary_window_needs_custom_titlebar(
            WindowDecorations::Server
        ));

        let untiled = client_resize_edges(Tiling::default());
        assert_eq!(
            untiled,
            vec![
                ResizeEdge::Top,
                ResizeEdge::Bottom,
                ResizeEdge::Left,
                ResizeEdge::Right,
                ResizeEdge::TopLeft,
                ResizeEdge::TopRight,
                ResizeEdge::BottomLeft,
                ResizeEdge::BottomRight,
            ]
        );
        let left_half = client_resize_edges(Tiling {
            top: true,
            bottom: true,
            left: true,
            right: false,
        });
        assert_eq!(left_half, vec![ResizeEdge::Right]);
    }

    #[test]
    fn settings_window_bounds_and_nsh_attributes_clamp_safely() {
        let (kind, bounds, attrs) = build_settings_window_attributes(
            "外观与动效",
            Some(Bounds::new(
                point(px(0.), px(0.)),
                size(px(1920.), px(1080.)),
            )),
        );
        assert_eq!(kind, WindowKind::Normal);
        assert_eq!(bounds.size, size(px(1200.), px(800.)));
        assert_eq!(bounds.origin, point(px(360.), px(140.)));
        assert_eq!(attrs.title.as_deref(), Some("外观与动效 — 薛定谔的魔盒"));
        assert_eq!(attrs.resizable, Some(true));
        assert_eq!(
            attrs.min_size,
            Some(Some(size(
                px(SETTINGS_WINDOW_MIN_WIDTH),
                px(SETTINGS_WINDOW_MIN_HEIGHT)
            )))
        );

        // Compact 1024x600 display clamps cleanly with breathing margin.
        let (_, compact, _) = build_settings_window_attributes(
            "外观与动效",
            Some(Bounds::new(
                point(px(0.), px(0.)),
                size(px(1024.), px(600.)),
            )),
        );
        assert_eq!(compact.size, size(px(976.), px(552.)));
        assert_eq!(compact.origin, point(px(24.), px(24.)));

        // Pathological tiny display clamps min_size so it never exceeds initial bounds.
        let (_, tiny_bounds, tiny_attrs) = build_settings_window_attributes(
            "外观与动效",
            Some(Bounds::new(point(px(0.), px(0.)), size(px(500.), px(400.)))),
        );
        assert_eq!(tiny_bounds.size, size(px(500.), px(400.)));
        assert_eq!(tiny_attrs.min_size, Some(Some(size(px(500.), px(400.)))));
    }

    #[test]
    fn dual_window_close_and_settings_open_coordinator_enforce_lifecycle_rules() {
        let mut coord = SettingsOpenCoordinator::default();
        assert_eq!(
            coord.request_open(Some(SettingsSection::Engines)),
            SettingsOpenAction::SpawnWindow(SettingsSection::Engines)
        );
        // Rapid duplicate click while spawn is in flight coalesces and updates target section.
        assert_eq!(
            coord.request_open(Some(SettingsSection::Peers)),
            SettingsOpenAction::CoalescedInFlight(SettingsSection::Peers)
        );
        assert_eq!(coord.finish_open(true, true), Some(SettingsSection::Peers));
        assert_eq!(
            coord.request_open(Some(SettingsSection::Usage)),
            SettingsOpenAction::FocusAndSwitch(SettingsSection::Usage)
        );
        coord.on_closed();
        assert!(!coord.has_window && !coord.opening);

        // Closing Settings window never quits or hides the main window.
        let close_settings = plan_dual_window_close(Some(1), Some(2), 2, false, false);
        assert_eq!(close_settings.target, DualWindowCloseTarget::SettingsWindow);
        assert!(!close_settings.quit_app);
        assert!(!close_settings.flush_main_draft);

        // Closing Main window in DesktopCoupled quits app and closes Settings.
        let close_main_coupled = plan_dual_window_close(Some(1), Some(2), 1, false, false);
        assert_eq!(close_main_coupled.target, DualWindowCloseTarget::MainWindow);
        assert!(close_main_coupled.flush_main_draft);
        assert!(close_main_coupled.close_settings_window);
        assert!(!close_main_coupled.update_tray_hidden);
        assert!(close_main_coupled.quit_app);

        // Closing Main window in BackgroundHost hides to tray without quitting.
        let close_main_bg = plan_dual_window_close(Some(1), Some(2), 1, true, false);
        assert!(close_main_bg.update_tray_hidden);
        assert!(!close_main_bg.quit_app);
        assert!(close_main_bg.close_settings_window);

        // Explicit quit in BackgroundHost quits cleanly without marking tray hidden.
        let close_main_exit = plan_dual_window_close(Some(1), Some(2), 1, true, true);
        assert!(!close_main_exit.update_tray_hidden);
        assert!(close_main_exit.quit_app);
    }

    #[test]
    fn backdrop_mapping_and_render_pipeline_label_are_non_empty() {
        assert_eq!(to_nsh_backdrop(Backdrop::Opaque, true), NshBackdrop::None);
        assert_eq!(to_nsh_backdrop(Backdrop::Mica, true), NshBackdrop::Window);
        assert_eq!(
            to_nsh_backdrop(Backdrop::Acrylic, true),
            NshBackdrop::Popover
        );
        assert_eq!(to_nsh_backdrop(Backdrop::Acrylic, false), NshBackdrop::None);
        assert_eq!(
            quit_mode_for_lifecycle(LifecycleMode::BackgroundHost),
            QuitMode::Explicit
        );
        assert_eq!(
            quit_mode_for_lifecycle(LifecycleMode::DesktopCoupled),
            QuitMode::Explicit
        );
        assert!(!render_pipeline_label().is_empty());
    }
}
