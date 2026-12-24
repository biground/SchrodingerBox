//! NSH visual tokens (`NshTheme`) derived 1:1 from `workbench_core::theme` v7.2
//! (warm matte plaster Light + medium graphite Dark 5-layer material ladder).

use std::sync::Arc;

use nsh_core::color::{Hsla, rgb};
use nsh_core::element::{
    AdaptiveColor, FONT_MONO, FONT_SANS, SharedString, Tokens, set_color_scheme, set_tokens,
    try_global, try_os,
};
use nsh_core::geometry::{Points, px};
use nsh_core::platform::Appearance;
use nsh_core::{BoxShadow, Color};
use workbench_core::model::{
    AgyModeOption, CODEX_MODE_AUTO, is_codex_full_access_mode, normalize_codex_permission_mode,
};
use workbench_core::theme::{
    ArchitecturalRadii, ColorPalette, MIN_FONT_SIZE_DIP, MONO_FONT_STACK, SignalPriority,
    ThemeMode, ToolCategory, TypographyScale, UI_FONT_STACK,
};

use super::preferences::{
    MotionPreference, THEME_PREF_STATE, ThemePreferenceState, UiDensity, UiPreferences,
    current_ui_preferences, persist_theme_mode_to_path, set_motion_preference,
};
use crate::window::{Backdrop, active_backdrop, mica_enabled};

/// Hard minimum body/prose font size floor in logical pixels (`15.0 px`, `WO-003`).
pub const MIN_FONT_SIZE_PX: f32 = MIN_FONT_SIZE_DIP;

/// Clamps any body/UI font size so it never falls below [`MIN_FONT_SIZE_PX`] (`15.0 px`).
pub const fn clamp_min_font_size(size_px: f32) -> f32 {
    TypographyScale::clamp_min_font_size(size_px)
}

/// Reactive revision token inside the NSH engine so any component reading [`current_theme`]
/// subscribes to theme polarity, typography, density, and reduced-motion updates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ThemeRevision(u64);

/// Resolved `(dot/accent, accessible_ink, soft_bg, border)` colors for one [`SignalPriority`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SignalColors {
    pub dot: Hsla,
    pub ink: Hsla,
    pub bg: Hsla,
    pub border: Hsla,
}

/// Wish Slip warm-charcoal / warm-paper background RGB constants (`WO-027`).
pub const WISH_SLIP_DARK_BG_RGB: u32 = 0x262321;
pub const WISH_SLIP_LIGHT_BG_RGB: u32 = 0xf6f1e7;

/// Derived palette for user message Wish Slip cards (`WO-027`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WishSlipColors {
    pub bg: Hsla,
    pub border: Hsla,
    pub border_hover: Hsla,
    pub border_focus: Hsla,
    pub ribbon: Hsla,
    pub ribbon_lit: Hsla,
    pub ribbon_ghost: Hsla,
    pub divider: Hsla,
    pub chip_bg: Hsla,
    pub chip_border: Hsla,
    pub chip_hover: Hsla,
}

/// Six backdrop-aware surface tint roles synchronized with `mica_enabled()` / [`Backdrop`].
///
/// Centralizes every translucent surface so toggling `Acrylic` / `Mica` / `Opaque` keeps
/// window root, shell chrome, titlebar, floating popovers, modal glass, and sidebar tint coherent.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BackdropSurfaceTints {
    /// Window root canvas behind the shell (`TRANSPARENT` when DWM/compositor blur is active).
    pub window_root: Hsla,
    /// Outer navigation shell chrome tint (`shell_tint` @ 0.42/0.45 when translucent, else opaque).
    pub shell: Hsla,
    /// Header / topbar surface tint.
    pub titlebar: Hsla,
    /// Sidebar backdrop wash.
    pub sidebar: Hsla,
    /// Floating popover / menu / toast surface.
    pub popover: Hsla,
    /// Modal / runtime monitor glass overlay surface (`0.88` dark / `0.90` light).
    pub glass_overlay: Hsla,
}

/// Frozen floating glass surface roles across the workbench (`WO-200 §4`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GlassRole {
    /// Bottom composer dock (`A/composer/mod.rs:2384-2399`).
    Dock,
    /// Command palette modal (`A/layout/palette.rs:996-1011`).
    Palette,
    /// Runtime monitor / floating diagnostics overlay (`A/layout/view.rs:2957-2958`).
    Monitor,
    /// Right panel drawer or decision bar (`A/right_panel/mod.rs:1317-1324`).
    Drawer,
}

impl GlassRole {
    pub const ALL: [Self; 4] = [Self::Dock, Self::Palette, Self::Monitor, Self::Drawer];
}

/// Frozen style contract for floating glass surfaces (`WO-200 §4`), shared by Windows/macOS
/// backdrop blur and Linux GTK4's approved high-opacity translucent fallback.
#[derive(Debug, Clone, PartialEq)]
pub struct GlassStyle {
    /// Background surface tint (alpha = `1.0` when `opaque == true`).
    pub tint: Hsla,
    /// 1px specular perimeter/top highlight (`--shine`).
    pub edge: Hsla,
    /// Elevation box shadows matching the role tier.
    pub shadow: Vec<BoxShadow>,
    /// Corner radius in logical points (`16` for Dock, `12` for Palette/Monitor/Drawer).
    pub radius: Points,
    /// Optional backdrop blur radius in logical points (`None` when `opaque == true` or on Linux GTK4).
    pub blur: Option<Points>,
}

/// Resolves the frozen [`GlassStyle`] for `role`, polarity (`dark`), `opaque` override, and
/// explicit `linux_gtk4` fallback flag (`WO-200 §4`).
///
/// Built-in tables:
/// - GPUI / Windows / macOS (`linux_gtk4 == false`, `opaque == false`):
///   - `Dock`: blur `18`, alpha `0.74` (dark) / `0.78` (light)
///   - `Palette`: blur `22`, alpha `0.82` (dark) / `0.86` (light)
///   - `Monitor`: blur `24`, alpha `0.88` (dark) / `0.90` (light)
///   - `Drawer`: blur `16`, alpha `0.84` (dark) / `0.86` (light)
/// - Linux GTK4 (`linux_gtk4 == true`, `opaque == false`, `blur == None`):
///   - `Dock`: alpha `0.92` (dark) / `0.94` (light)
///   - `Palette`: alpha `0.94` (dark) / `0.96` (light)
///   - `Monitor`: alpha `0.94` (dark) / `0.96` (light)
///   - `Drawer`: alpha `0.93` (dark) / `0.95` (light)
/// - `opaque == true`: alpha `1.0`, `blur == None` on all platforms.
pub fn glass_for_platform(
    role: GlassRole,
    dark: bool,
    opaque: bool,
    linux_gtk4: bool,
) -> GlassStyle {
    let mode = if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    let p = ColorPalette::for_mode(mode);
    let r = ArchitecturalRadii::DEFAULT;
    let choose = |d: f32, l: f32| if dark { d } else { l };

    let base = Hsla::from(rgb(p.floating_surface(mode)));
    let (alpha, blur) = if opaque {
        (1.0, None)
    } else if linux_gtk4 {
        let a = match role {
            GlassRole::Dock => choose(0.92, 0.94),
            GlassRole::Palette => choose(0.94, 0.96),
            GlassRole::Monitor => choose(0.94, 0.96),
            GlassRole::Drawer => choose(0.93, 0.95),
        };
        (a, None)
    } else {
        match role {
            GlassRole::Dock => (choose(0.74, 0.78), Some(px(18.0))),
            GlassRole::Palette => (choose(0.82, 0.86), Some(px(22.0))),
            GlassRole::Monitor => (choose(0.88, 0.90), Some(px(24.0))),
            GlassRole::Drawer => (choose(0.84, 0.86), Some(px(16.0))),
        }
    };

    let edge = Hsla::from(rgb(if dark { 0xffffff } else { 0xfcf9ef })).opacity(choose(0.09, 0.72));
    let pigment = Hsla::from(rgb(if dark { 0x000000 } else { 0x1f1a12 }));
    let shadow_layer = |x: f32, y: f32, blur_r: f32, spread: f32, a: f32| BoxShadow {
        offset_x: px(x),
        offset_y: px(y),
        blur: px(blur_r),
        spread: px(spread),
        color: Color::from(pigment.opacity(a)),
        inset: false,
    };

    let (radius, shadow) = match role {
        GlassRole::Dock => (
            px(r.dock),
            vec![
                shadow_layer(0., 2., 4., 0., choose(0.30, 0.05)),
                shadow_layer(0., 18., 40., choose(-10., -14.), choose(0.62, 0.20)),
            ],
        ),
        GlassRole::Palette | GlassRole::Monitor => (
            px(r.shell),
            vec![
                shadow_layer(0., 2., 6., 0., choose(0.35, 0.06)),
                shadow_layer(0., 32., 80., choose(-16., -20.), choose(0.70, 0.26)),
            ],
        ),
        GlassRole::Drawer => (
            px(r.shell),
            vec![shadow_layer(-12., 0., 32., -16., choose(0.45, 0.12))],
        ),
    };

    GlassStyle {
        tint: base.opacity(alpha),
        edge,
        shadow,
        radius,
        blur,
    }
}

/// Resolves the frozen [`GlassStyle`] for `role` on the current build target (`WO-200 §4`).
pub fn glass(role: GlassRole, dark: bool, opaque: bool) -> GlassStyle {
    glass_for_platform(role, dark, opaque, cfg!(target_os = "linux"))
}

/// Cross-platform UI sans-serif & monospace font stacks (with CJK fallbacks) for NSH.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontConfig {
    /// Primary UI family name (first preferred entry for the active platform).
    pub ui_primary: SharedString,
    /// Full CSS `font-family` fallback stack for UI and prose text (`--font-sans`).
    pub ui_stack: SharedString,
    /// Primary monospace family name.
    pub mono_primary: SharedString,
    /// Full CSS `font-family` fallback stack for code, commands, and diff wells (`--font-mono`).
    pub mono_stack: SharedString,
}

impl Default for FontConfig {
    fn default() -> Self {
        Self::platform_default()
    }
}

impl FontConfig {
    // Fixed v4 chrome sizes keep the engine mark, group labels and keycaps
    // aligned with their slots independently of the reading density.
    const ENGINE_BADGE_DIP: f32 = 10.0;
    const MICRO_LABEL_DIP: f32 = 11.0;

    pub fn engine_badge(&self) -> Points {
        px(Self::ENGINE_BADGE_DIP)
    }

    pub fn micro_label(&self) -> Points {
        px(Self::MICRO_LABEL_DIP)
    }

    pub fn meta(&self) -> Points {
        px(workbench_core::theme::METADATA_DIP)
    }

    pub fn caption(&self) -> Points {
        px(TypographyScale::DEFAULT.caption_size)
    }

    pub fn ui_sm(&self) -> Points {
        px(TypographyScale::DEFAULT.ui_sm_size)
    }

    /// Builds the platform-native UI + monospace + CJK font stacks from `workbench_core::theme`.
    pub fn platform_default() -> Self {
        Self::from_stacks(UI_FONT_STACK, MONO_FONT_STACK)
    }

    /// Resolves primary & CSS fallback stacks against an explicit installed-font list
    /// (preserving preference order over enumeration order).
    pub fn resolve_installed(installed: &[String]) -> Self {
        let (ui_default, mono_default) = if cfg!(target_os = "linux") {
            ("DejaVu Sans", "DejaVu Sans Mono")
        } else if cfg!(target_os = "macos") {
            ("PingFang SC", "Menlo")
        } else {
            ("Segoe UI", "Consolas")
        };
        let ui_matched = filter_preferred_stack(UI_FONT_STACK, installed, ui_default);
        let mono_matched = filter_preferred_stack(MONO_FONT_STACK, installed, mono_default);
        let ui_refs: Vec<&str> = ui_matched.iter().map(String::as_str).collect();
        let mono_refs: Vec<&str> = mono_matched.iter().map(String::as_str).collect();
        Self::from_stacks(&ui_refs, &mono_refs)
    }

    pub fn from_stacks(ui_families: &[&str], mono_families: &[&str]) -> Self {
        let ui_primary = ui_families
            .first()
            .copied()
            .unwrap_or("sans-serif")
            .to_owned();
        let mono_primary = mono_families
            .first()
            .copied()
            .unwrap_or("monospace")
            .to_owned();
        let ui_stack = format_css_font_stack(ui_families, "sans-serif");
        let mono_stack = format_css_font_stack(mono_families, "monospace");
        Self {
            ui_primary: SharedString::from(ui_primary),
            ui_stack: SharedString::from(ui_stack),
            mono_primary: SharedString::from(mono_primary),
            mono_stack: SharedString::from(mono_stack),
        }
    }
}

fn filter_preferred_stack(
    preferred: &[&str],
    installed: &[String],
    default_family: &str,
) -> Vec<String> {
    let mut matched: Vec<String> = preferred
        .iter()
        .filter(|name| {
            installed
                .iter()
                .any(|avail| avail.eq_ignore_ascii_case(name))
        })
        .map(|name| (*name).to_string())
        .collect();
    if matched.is_empty() {
        matched.push(default_family.to_string());
    }
    matched
}

fn format_css_font_stack(families: &[&str], generic_tail: &str) -> String {
    let mut parts: Vec<String> = families
        .iter()
        .map(|name| {
            let trimmed = name.trim();
            if trimmed.contains(' ') {
                format!("\"{trimmed}\"")
            } else {
                trimmed.to_string()
            }
        })
        .collect();
    parts.push(generic_tail.to_string());
    parts.join(", ")
}

/// Ready-to-use NSH color, shadow, radius, and typography tokens for the active theme mode.
#[derive(Debug, Clone)]
pub struct NshTheme {
    tokens: Arc<ThemeTokens>,
    pub humorous_process_copy: bool,
    pub auto_check_updates: bool,
    /// Primary neutral ink button background (composer opts into `brand` via [`Self::for_composer`]).
    pub ink: Hsla,
    pub ink_fg: Hsla,
}

impl std::ops::Deref for NshTheme {
    type Target = ThemeTokens;

    fn deref(&self) -> &Self::Target {
        &self.tokens
    }
}

#[derive(Debug)]
pub struct ThemeTokens {
    pub mode: ThemeMode,
    pub backdrop: Backdrop,
    pub palette: ColorPalette,

    /// Five-layer material surface ladder (`bg` / `panel` / `raised` / `floating` / `inset`).
    pub bg: Hsla,
    pub panel: Hsla,
    pub raised: Hsla,
    pub floating: Hsla,
    pub inset: Hsla,
    pub hover: Hsla,
    pub active: Hsla,
    pub line: Hsla,
    pub line_strong: Hsla,

    pub text: Hsla,
    pub text_muted: Hsla,
    pub text_faint: Hsla,
    pub text_ghost: Hsla,

    pub shell: Hsla,
    pub backdrop_tints: BackdropSurfaceTints,
    pub beacon: Hsla,
    pub line_subtle: Hsla,
    pub glass_edge: Hsla,
    pub scrim: Hsla,
    pub r_canvas: Points,
    pub reading_width: Points,
    pub brand_hover: Hsla,
    pub brand_press: Hsla,

    /// Low-contrast neutral accent surface (inline code / hover rows — never electric cyan).
    pub accent: Hsla,
    pub accent_fg: Hsla,

    pub brand: Hsla,
    pub brand_fg: Hsla,
    pub accent_soft: Hsla,
    pub accent_ink: Hsla,

    pub good: Hsla,
    pub good_ink: Hsla,
    pub caution: Hsla,
    pub caution_ink: Hsla,
    pub bad: Hsla,
    pub bad_ink: Hsla,

    pub signal_running: Hsla,
    pub signal_running_ink: Hsla,
    pub signal_pending: Hsla,
    pub signal_pending_ink: Hsla,
    pub signal_error: Hsla,
    pub signal_error_ink: Hsla,
    pub signal_success: Hsla,
    pub signal_success_ink: Hsla,
    pub signal_idle: Hsla,
    pub signal_idle_ink: Hsla,

    /// Architectural precision radii (`12 / 16 / 6 / 4 DIP`, `V4-05`).
    pub r_shell: Points,
    pub r_dock: Points,
    pub r_control: Points,
    pub r_chip: Points,

    pub r_xs: Points,
    pub r_sm: Points,
    pub r_md: Points,
    pub r_lg: Points,
    pub r_xl: Points,
    pub r_2xl: Points,

    pub sh_xs: Vec<BoxShadow>,
    pub sh_sm: Vec<BoxShadow>,
    pub sh_md: Vec<BoxShadow>,
    /// e2 menus, e3 dock, e4 overlays. Highlights are separate 1 DIP edges.
    pub sh_floating: Vec<BoxShadow>,
    pub sh_dock: Vec<BoxShadow>,
    pub sh_overlay: Vec<BoxShadow>,
    pub sh_drawer: Vec<BoxShadow>,

    pub typo: TypographyScale,
    pub fonts: FontConfig,
    pub density: UiDensity,
    pub density_scale: f32,
    pub space_card_pad: Points,
    pub space_row_gap: Points,
    pub space_control_h: Points,
    pub reduce_motion: bool,
}

impl NshTheme {
    pub fn new(mode: ThemeMode, fonts: FontConfig) -> Self {
        Self::with_preferences(mode, fonts, &UiPreferences::default(), false)
    }

    pub fn with_preferences(
        mode: ThemeMode,
        fonts: FontConfig,
        prefs: &UiPreferences,
        reduce_motion: bool,
    ) -> Self {
        Self::with_preferences_and_backdrop(mode, fonts, prefs, reduce_motion, active_backdrop())
    }

    pub fn with_preferences_and_backdrop(
        mode: ThemeMode,
        fonts: FontConfig,
        prefs: &UiPreferences,
        reduce_motion: bool,
        backdrop: Backdrop,
    ) -> Self {
        let p = ColorPalette::for_mode(mode);
        let r = ArchitecturalRadii::DEFAULT;
        let floating = Hsla::from(rgb(p.floating_surface(mode)));
        let dark = mode == ThemeMode::Dark;
        let translucent = backdrop != Backdrop::Opaque;
        let choose = |d: f32, l: f32| if dark { d } else { l };
        let pigment = Hsla::from(rgb(if dark { 0x000000 } else { 0x1f1a12 }));
        let shadow = |x: f32, y: f32, blur: f32, spread: f32, alpha: f32| BoxShadow {
            offset_x: px(x),
            offset_y: px(y),
            blur: px(blur),
            spread: px(spread),
            color: Color::from(pigment.opacity(alpha)),
            inset: false,
        };
        let sh_xs = vec![shadow(0., 1., 2., 0., choose(0.28, 0.06))];
        let sh_sm = sh_xs.clone();
        let sh_floating = vec![
            shadow(0., 1., 1., 0., choose(0.30, 0.05)),
            shadow(0., 8., 24., choose(-6., -8.), choose(0.50, 0.14)),
        ];
        let sh_md = sh_floating.clone();
        let sh_dock = vec![
            shadow(0., 2., 4., 0., choose(0.30, 0.05)),
            shadow(0., 18., 40., choose(-10., -14.), choose(0.62, 0.20)),
        ];
        let sh_overlay = vec![
            shadow(0., 2., 6., 0., choose(0.35, 0.06)),
            shadow(0., 32., 80., choose(-16., -20.), choose(0.70, 0.26)),
        ];
        let sh_drawer = vec![shadow(-12., 0., 32., -16., choose(0.45, 0.12))];

        let bg = Hsla::from(rgb(p.bg));
        let shell_tint = Hsla::from(rgb(p.shell_tint));
        let shell = if translucent {
            shell_tint.opacity(choose(0.42, 0.45))
        } else if cfg!(target_os = "linux") && dark {
            shell_tint
        } else {
            bg
        };
        let glass_overlay = floating.opacity(choose(0.88, 0.90));
        let backdrop_tints = BackdropSurfaceTints {
            window_root: if translucent {
                Hsla::transparent_black()
            } else {
                bg
            },
            shell,
            titlebar: if translucent {
                shell_tint.opacity(choose(0.36, 0.40))
            } else {
                bg
            },
            sidebar: if translucent {
                shell_tint.opacity(choose(0.52, 0.56))
            } else {
                shell
            },
            popover: if translucent {
                floating.opacity(choose(0.94, 0.96))
            } else {
                floating
            },
            glass_overlay,
        };

        let tokens = ThemeTokens {
            mode,
            backdrop,
            palette: p,
            bg,
            panel: Hsla::from(rgb(p.panel)),
            raised: Hsla::from(rgb(p.raised)),
            floating,
            inset: Hsla::from(rgb(p.inset)),
            hover: Hsla::from(rgb(p.hover)),
            active: Hsla::from(rgb(p.active)),
            line: Hsla::from(rgb(p.line)).opacity(choose(0.08, 0.11)),
            line_strong: Hsla::from(rgb(p.line_strong)).opacity(choose(0.14, 0.20)),
            text: Hsla::from(rgb(p.text)),
            text_muted: Hsla::from(rgb(p.text_muted)),
            text_faint: Hsla::from(rgb(p.text_faint)),
            text_ghost: Hsla::from(rgb(p.text_ghost)),
            shell,
            backdrop_tints,
            beacon: Hsla::from(rgb(p.beacon)),
            line_subtle: Hsla::from(rgb(p.line)).opacity(choose(0.05, 0.08)),
            // v7.2 1px top highlight line (`--shine`).
            glass_edge: Hsla::from(rgb(if dark { 0xffffff } else { 0xfcf9ef }))
                .opacity(choose(0.09, 0.72)),
            scrim: Hsla::from(rgb(if dark { 0x090a0c } else { 0x292722 }))
                .opacity(choose(0.45, 0.25)),
            r_canvas: px(10.),
            reading_width: px(workbench_core::layout::MAIN_CONTENT_DEFAULT_WIDTH),
            brand_hover: Hsla::from(rgb(p.brand_hover)),
            brand_press: Hsla::from(rgb(p.brand_press)),
            accent: Hsla::from(rgb(p.accent)),
            accent_fg: Hsla::from(rgb(p.accent_fg)),
            brand: Hsla::from(rgb(p.brand)),
            brand_fg: Hsla::from(rgb(p.brand_fg)),
            accent_soft: Hsla::from(rgb(p.accent_soft)),
            accent_ink: Hsla::from(rgb(p.accent_ink)),
            good: Hsla::from(rgb(p.good)),
            good_ink: Hsla::from(rgb(p.good_ink)),
            caution: Hsla::from(rgb(p.caution)),
            caution_ink: Hsla::from(rgb(p.caution_ink)),
            bad: Hsla::from(rgb(p.bad)),
            bad_ink: Hsla::from(rgb(p.bad_ink)),
            signal_running: Hsla::from(rgb(p.signal_running)),
            signal_running_ink: Hsla::from(rgb(p.signal_running_ink)),
            signal_pending: Hsla::from(rgb(p.signal_pending)),
            signal_pending_ink: Hsla::from(rgb(p.signal_pending_ink)),
            signal_error: Hsla::from(rgb(p.signal_error)),
            signal_error_ink: Hsla::from(rgb(p.signal_error_ink)),
            signal_success: Hsla::from(rgb(p.signal_success)),
            signal_success_ink: Hsla::from(rgb(p.signal_success_ink)),
            signal_idle: Hsla::from(rgb(p.signal_idle)),
            signal_idle_ink: Hsla::from(rgb(p.signal_idle_ink)),
            r_shell: px(r.shell),
            r_dock: px(r.dock),
            r_control: px(r.control),
            r_chip: px(r.chip),
            r_xs: px(r.chip),
            r_sm: px(r.control),
            r_md: px(8.),
            r_lg: px(r.shell),
            r_xl: px(r.shell),
            r_2xl: px(r.shell),
            sh_xs,
            sh_sm,
            sh_md,
            sh_floating,
            sh_dock,
            sh_overlay,
            sh_drawer,
            typo: prefs.density.typography_scale_with_custom(
                prefs.prose_size,
                prefs.code_size,
                prefs.prose_size_px_x10,
                prefs.code_size_px_x10,
            ),
            fonts,
            density: prefs.density,
            density_scale: prefs.density.scale(),
            space_card_pad: px(prefs.density.card_pad()),
            space_row_gap: px(prefs.density.row_gap()),
            space_control_h: px(prefs.density.control_height()),
            reduce_motion,
        };
        Self {
            tokens: Arc::new(tokens),
            humorous_process_copy: prefs.humorous_process_copy,
            auto_check_updates: prefs.auto_check_updates,
            ink: Hsla::from(rgb(p.ink)),
            ink_fg: Hsla::from(rgb(p.ink_fg)),
        }
    }

    /// Converts an [`Hsla`] token into NSH's packed `0xRRGGBBAA` [`Color`].
    pub fn pack(color: Hsla) -> Color {
        Color::from(color)
    }

    pub fn subtle_fill(&self) -> Hsla {
        self.line.alpha(if self.mode == ThemeMode::Dark {
            0.05
        } else {
            0.045
        })
    }

    pub fn ghost_hover(&self) -> Hsla {
        self.line.alpha(if self.mode == ThemeMode::Dark {
            0.07
        } else {
            0.06
        })
    }

    /// Translucent backdrop-blur surface for floating modals & runtime monitor overlays (`WO-048`),
    /// using warm matte plaster (`#F5F3EE`) in Light and matte graphite (`#242529`) in Dark.
    pub fn glass_overlay_bg(&self) -> Hsla {
        self.backdrop_tints.glass_overlay
    }

    pub fn for_composer(&self) -> Self {
        Self {
            tokens: self.tokens.clone(),
            humorous_process_copy: self.humorous_process_copy,
            auto_check_updates: self.auto_check_updates,
            ink: self.brand,
            ink_fg: self.brand_fg,
        }
    }

    /// Maps a 5-level [`SignalPriority`] to consistent `(dot, ink, bg, border)` tokens (`V4-06`).
    pub fn signal(&self, priority: SignalPriority) -> SignalColors {
        let (soft_alpha, border_alpha) = match self.mode {
            ThemeMode::Light => (0.12, 0.42),
            ThemeMode::Dark => (0.16, 0.48),
        };
        match priority {
            SignalPriority::Error => SignalColors {
                dot: self.signal_error,
                ink: self.signal_error_ink,
                bg: self.signal_error.opacity(soft_alpha),
                border: self.signal_error.opacity(border_alpha),
            },
            SignalPriority::Pending => SignalColors {
                dot: self.signal_pending,
                ink: self.signal_pending_ink,
                bg: self.signal_pending.opacity(soft_alpha),
                border: self.signal_pending.opacity(border_alpha),
            },
            SignalPriority::Running => SignalColors {
                dot: self.signal_running,
                ink: self.signal_running_ink,
                bg: self.signal_running.opacity(soft_alpha),
                border: self.signal_running.opacity(border_alpha),
            },
            SignalPriority::Success => SignalColors {
                dot: self.signal_success,
                ink: self.signal_success_ink,
                bg: self.signal_success.opacity(soft_alpha),
                border: self.signal_success.opacity(border_alpha),
            },
            SignalPriority::Idle => SignalColors {
                dot: self.signal_idle,
                ink: self.text_muted,
                bg: self.inset,
                border: self.line,
            },
        }
    }

    pub fn category_color(&self, category: ToolCategory) -> Hsla {
        Hsla::from(rgb(self.palette.category_color(category)))
    }

    pub fn category_tile_bg(&self, category: ToolCategory) -> Hsla {
        let alpha = match self.mode {
            ThemeMode::Light => 0.12,
            ThemeMode::Dark => 0.16,
        };
        self.category_color(category).opacity(alpha)
    }

    /// Semantic `(background, border, foreground)` capsule colors for `agy` ACP execution modes
    /// (`V3-09`, `WO-002`) and Codex 3-tier permission modes (`WO-088` / `WO-091`).
    pub fn agy_mode_badge_colors(&self, mode_id: &str, open: bool) -> (Hsla, Hsla, Hsla) {
        let normalized = mode_id.trim().to_ascii_lowercase();
        let (soft_alpha, border_alpha) = match self.mode {
            ThemeMode::Light => (0.14, 0.45),
            ThemeMode::Dark => (0.18, 0.50),
        };
        if AgyModeOption::is_dangerously_skip_permissions_mode_id(&normalized)
            || is_codex_full_access_mode(&normalized)
        {
            return (
                self.signal_error
                    .opacity(if open { soft_alpha + 0.06 } else { soft_alpha }),
                self.signal_error
                    .opacity(if open { 0.72 } else { border_alpha }),
                self.signal_error_ink,
            );
        }
        if normalized == "auto"
            || normalize_codex_permission_mode(&normalized).as_deref() == Some(CODEX_MODE_AUTO)
        {
            return (
                self.signal_pending
                    .opacity(if open { soft_alpha + 0.06 } else { soft_alpha }),
                self.signal_pending
                    .opacity(if open { 0.72 } else { border_alpha }),
                self.signal_pending_ink,
            );
        }
        if open {
            (self.active, self.line_strong, self.text)
        } else {
            (self.inset, self.line, self.text_muted)
        }
    }

    pub fn close_hover_bg(&self) -> Hsla {
        self.bad.opacity(0.14)
    }

    pub fn focus_ring_color(&self) -> Hsla {
        self.brand
    }

    pub fn focus_ring_shadow(&self) -> BoxShadow {
        BoxShadow {
            offset_x: px(0.),
            offset_y: px(0.),
            blur: px(0.),
            spread: px(2.),
            color: Color::from(self.focus_ring_color()),
            inset: false,
        }
    }

    /// Derived role colors for user message Wish Slip cards (`WO-027`).
    pub fn wish_slip_colors(&self) -> WishSlipColors {
        let dark = self.mode == ThemeMode::Dark;
        let b = self.brand;
        WishSlipColors {
            bg: Hsla::from(rgb(if dark {
                WISH_SLIP_DARK_BG_RGB
            } else {
                WISH_SLIP_LIGHT_BG_RGB
            })),
            border: b.opacity(0.16),
            border_hover: b.opacity(0.28),
            border_focus: b.opacity(0.60),
            ribbon: b.opacity(if dark { 0.50 } else { 0.42 }),
            ribbon_lit: b,
            ribbon_ghost: self.text_ghost,
            divider: b.opacity(if dark { 0.10 } else { 0.12 }),
            chip_bg: b.opacity(if dark { 0.06 } else { 0.05 }),
            chip_border: b.opacity(0.14),
            chip_hover: b.opacity(if dark { 0.10 } else { 0.08 }),
        }
    }

    pub fn secondary_necessary_color(&self) -> Hsla {
        self.text_muted
    }

    pub fn disabled_text_color(&self) -> Hsla {
        self.text_ghost
    }

    pub fn press_bg(&self) -> Hsla {
        self.active
    }

    /// Immediate next-frame press background for primary `theme.ink` buttons (`V4-08`).
    pub fn press_ink_bg(&self) -> Hsla {
        if self.ink == self.brand {
            self.brand_press
        } else {
            self.ink.opacity(0.82)
        }
    }

    /// Immediate next-frame press background for danger/destructive buttons (`V4-08`).
    pub fn press_danger_bg(&self) -> Hsla {
        self.signal_error.opacity(0.24)
    }

    pub fn primary_button_metallic_shadow(&self) -> Vec<BoxShadow> {
        self.sh_xs.clone()
    }

    pub fn annotation_draft_highlight(&self) -> Hsla {
        match self.mode {
            ThemeMode::Light => self.caution.opacity(0.24),
            ThemeMode::Dark => self.caution.opacity(0.28),
        }
    }

    pub fn annotation_submitted_highlight(&self) -> Hsla {
        match self.mode {
            ThemeMode::Light => self.brand.opacity(0.15),
            ThemeMode::Dark => self.brand.opacity(0.22),
        }
    }

    pub fn annotation_focused_highlight(&self) -> Hsla {
        match self.mode {
            ThemeMode::Light => self.brand.opacity(0.32),
            ThemeMode::Dark => self.brand.opacity(0.40),
        }
    }

    pub fn annotation_amber(&self) -> Hsla {
        Hsla::from(rgb(0xF59E0B))
    }

    pub fn annotation_amber_ink(&self) -> Hsla {
        match self.mode {
            ThemeMode::Dark => Hsla::from(rgb(0xFBBF24)),
            ThemeMode::Light => Hsla::from(rgb(0xB45309)),
        }
    }

    pub fn annotation_amber_soft(&self) -> Hsla {
        self.annotation_amber().opacity(match self.mode {
            ThemeMode::Dark => 0.14,
            ThemeMode::Light => 0.11,
        })
    }

    pub fn annotation_amber_line(&self) -> Hsla {
        self.annotation_amber().opacity(0.38)
    }

    pub fn aside_accent(&self) -> Hsla {
        match self.mode {
            ThemeMode::Dark => Hsla::from(rgb(0xA78BFA)),
            ThemeMode::Light => Hsla::from(rgb(0x7C3AED)),
        }
    }

    pub fn aside_soft(&self) -> Hsla {
        self.aside_accent().opacity(match self.mode {
            ThemeMode::Dark => 0.13,
            ThemeMode::Light => 0.10,
        })
    }

    pub fn aside_border(&self) -> Hsla {
        self.aside_accent().opacity(0.38)
    }

    pub fn search_match_highlight(&self) -> Hsla {
        match self.mode {
            ThemeMode::Light => self.caution.opacity(0.34),
            ThemeMode::Dark => self.caution.opacity(0.42),
        }
    }

    pub fn search_match_border(&self) -> Hsla {
        match self.mode {
            ThemeMode::Light => self.caution.opacity(0.70),
            ThemeMode::Dark => self.caution.opacity(0.75),
        }
    }

    /// Projects our v7.2 Light + Dark palettes and font stacks into NSH's design [`Tokens`]
    /// so every `nsh-base` component (`Button`, `Input`, `TextView`, `Menu`, etc.) inherits
    /// SchrodingerBox's exact surface ladder, ring color, radii, and font stacks.
    pub fn to_nsh_tokens(&self) -> Tokens {
        let light = Self::with_preferences_and_backdrop(
            ThemeMode::Light,
            self.fonts.clone(),
            &current_ui_preferences(),
            self.reduce_motion,
            self.backdrop,
        );
        let dark = Self::with_preferences_and_backdrop(
            ThemeMode::Dark,
            self.fonts.clone(),
            &current_ui_preferences(),
            self.reduce_motion,
            self.backdrop,
        );

        let pair = |l: Hsla, d: Hsla| AdaptiveColor::new(l, d);
        let mut tokens = Tokens::default();
        tokens.set_color(
            "background",
            pair(
                light.backdrop_tints.window_root,
                dark.backdrop_tints.window_root,
            ),
        );
        tokens.set_color("foreground", pair(light.text, dark.text));
        tokens.set_color("card", pair(light.panel, dark.panel));
        tokens.set_color("card-foreground", pair(light.text, dark.text));
        tokens.set_color(
            "popover",
            pair(light.backdrop_tints.popover, dark.backdrop_tints.popover),
        );
        tokens.set_color("popover-foreground", pair(light.text, dark.text));
        tokens.set_color("primary", pair(light.ink, dark.ink));
        tokens.set_color("primary-foreground", pair(light.ink_fg, dark.ink_fg));
        tokens.set_color("secondary", pair(light.hover, dark.hover));
        tokens.set_color("secondary-foreground", pair(light.text, dark.text));
        tokens.set_color("muted", pair(light.inset, dark.inset));
        tokens.set_color("muted-foreground", pair(light.text_faint, dark.text_faint));
        tokens.set_color("accent", pair(light.accent, dark.accent));
        tokens.set_color("accent-foreground", pair(light.accent_fg, dark.accent_fg));
        tokens.set_color("destructive", pair(light.bad, dark.bad));
        tokens.set_color("border", pair(light.line, dark.line));
        tokens.set_color("input", pair(light.line, dark.line));
        tokens.set_color("ring", pair(light.brand, dark.brand));
        tokens.set_color(
            "selection",
            pair(light.brand.opacity(0.22), dark.brand.opacity(0.32)),
        );
        tokens.set_color(
            "sidebar",
            pair(light.backdrop_tints.sidebar, dark.backdrop_tints.sidebar),
        );
        tokens.set_color("sidebar-foreground", pair(light.text, dark.text));
        tokens.set_color("sidebar-primary", pair(light.brand, dark.brand));
        tokens.set_color(
            "sidebar-primary-foreground",
            pair(light.brand_fg, dark.brand_fg),
        );
        tokens.set_color("sidebar-accent", pair(light.hover, dark.hover));
        tokens.set_color("sidebar-accent-foreground", pair(light.text, dark.text));
        tokens.set_color("sidebar-border", pair(light.line, dark.line));
        tokens.set_color("sidebar-ring", pair(light.brand, dark.brand));
        tokens.set_number("radius", self.r_control.0);
        tokens.set_font(FONT_SANS, self.fonts.ui_stack.as_ref());
        tokens.set_font(FONT_MONO, self.fonts.mono_stack.as_ref());
        tokens
    }
}

/// Converts [`ThemeMode`] to NSH's [`Appearance`].
pub const fn theme_mode_to_nsh_appearance(mode: ThemeMode) -> Appearance {
    match mode {
        ThemeMode::Dark => Appearance::Dark,
        ThemeMode::Light => Appearance::Light,
    }
}

/// Returns whether reduced motion is currently effective, honoring [`MotionPreference`]
/// and NSH's OS `reduce_motion()` signal when running inside an NSH engine.
pub fn effective_reduce_motion() -> bool {
    let pref = current_ui_preferences().motion;
    let system_flag = if try_os().is_some() {
        nsh_core::element::reduce_motion()
    } else {
        false
    };
    pref.resolve(system_flag)
}

/// Returns the authoritative global [`ThemeMode`] shared across windows and startup.
pub fn current_theme_mode() -> ThemeMode {
    if let Some(rev) = try_global::<ThemeRevision>() {
        let _ = rev.get();
    }
    THEME_PREF_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|s| s.mode)
        .unwrap_or(ThemeMode::Dark)
}

/// Returns the live [`NshTheme`] without subscribing the caller to reactive theme changes.
pub fn current_theme_untracked() -> NshTheme {
    let mode = THEME_PREF_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|s| s.mode)
        .unwrap_or(ThemeMode::Dark);
    let prefs = current_ui_preferences();
    let reduce_motion = effective_reduce_motion();
    let backdrop = if mica_enabled() {
        active_backdrop()
    } else {
        Backdrop::Opaque
    };
    NshTheme::with_preferences_and_backdrop(
        mode,
        FontConfig::platform_default(),
        &prefs,
        reduce_motion,
        backdrop,
    )
}

/// Returns the live [`NshTheme`]; when called inside an NSH reactive binding, subscribes
/// automatically to polarity, preference, and backdrop updates.
pub fn current_theme() -> NshTheme {
    if let Some(rev) = try_global::<ThemeRevision>() {
        let _ = rev.get();
    }
    current_theme_untracked()
}

pub(crate) fn apply_theme_preference_update(
    state: &mut ThemePreferenceState,
    mode: ThemeMode,
    persist: bool,
) {
    state.mode = mode;
    if persist
        && (state.last_persisted != Some(mode) || state.last_persist_error.is_some())
        && let Some(path) = state.persistence_path.clone()
    {
        match persist_theme_mode_to_path(&path, mode) {
            Ok(()) => {
                state.last_persisted = Some(mode);
                state.last_persist_error = None;
            }
            Err(err) => {
                state.last_persist_error = Some(format!("写入主题偏好失败：{err}"));
            }
        }
    }
}

fn sync_shared_theme_preference(mode: ThemeMode, persist: bool) {
    let mut guard = THEME_PREF_STATE.lock().unwrap_or_else(|e| e.into_inner());
    match guard.as_mut() {
        Some(state) => apply_theme_preference_update(state, mode, persist),
        None => {
            *guard = Some(ThemePreferenceState {
                mode,
                persistence_path: None,
                last_persisted: None,
                last_persist_error: None,
            });
        }
    }
}

/// Pushes current `NshTheme` polarity and design [`Tokens`] into NSH's active runtime when
/// invoked on the NSH engine thread (safe no-op outside a live NSH engine).
pub fn sync_nsh_runtime_theme() {
    if try_os().is_none() {
        return;
    }
    let theme = current_theme_untracked();
    set_color_scheme(theme_mode_to_nsh_appearance(theme.mode));
    set_tokens(theme.to_nsh_tokens());
}

pub(crate) fn notify_theme_revision() {
    if let Some(rev) = try_global::<ThemeRevision>() {
        rev.update(|r| r.0 = r.0.wrapping_add(1));
    }
    sync_nsh_runtime_theme();
}

/// Applies `mode` in-memory without overwriting the persisted disk preference (used when `--theme`
/// is passed explicitly on the CLI so a one-off launch override never clobbers user preference).
pub fn apply_theme_mode_ephemeral(mode: ThemeMode) {
    sync_shared_theme_preference(mode, false);
    notify_theme_revision();
}

/// Applies `mode`, persists it synchronously when a persistence path is configured, and notifies
/// all reactive NSH subscribers and design tokens.
pub fn apply_theme_mode(mode: ThemeMode) {
    sync_shared_theme_preference(mode, true);
    notify_theme_revision();
}

/// Updates the shared theme preference, persists it synchronously, and refreshes reactive views.
pub fn set_theme_mode(mode: ThemeMode) {
    apply_theme_mode(mode);
}

/// Toggles the shared theme preference, persists it synchronously, and returns the new mode.
pub fn toggle_theme_mode() -> ThemeMode {
    let next = current_theme_mode().toggle();
    set_theme_mode(next);
    next
}

/// Toggles reduced motion explicitly from keyboard/command-palette actions (`V4-07`/`V4-09`).
/// Returns the new effective reduced-motion flag.
pub fn toggle_reduce_motion_preference() -> bool {
    let next = if effective_reduce_motion() {
        MotionPreference::Allow
    } else {
        MotionPreference::Reduce
    };
    set_motion_preference(next);
    effective_reduce_motion()
}

/// Synchronizes NSH runtime theme when `MotionPreference::System` is active.
pub fn sync_system_reduce_motion() -> bool {
    if current_ui_preferences().motion != MotionPreference::System {
        return false;
    }
    notify_theme_revision();
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::preferences::{
        THEME_PREFERENCE_FILE, init_theme_preference, load_persisted_theme_mode,
        persist_theme_mode_to_path,
    };

    #[test]
    fn nsh_theme_five_layer_light_dark_palettes_and_min_font_floor_hold() {
        assert_eq!(MIN_FONT_SIZE_PX, 15.0);
        assert_eq!(clamp_min_font_size(11.0), 15.0);
        assert_eq!(clamp_min_font_size(15.0), 15.0);
        assert_eq!(clamp_min_font_size(18.5), 18.5);

        let light = NshTheme::with_preferences_and_backdrop(
            ThemeMode::Light,
            FontConfig::platform_default(),
            &UiPreferences::default(),
            false,
            Backdrop::Opaque,
        );
        // v7.2 warm matte plaster light palette: zero pure #FFFFFF surfaces.
        for surface in [
            light.bg,
            light.panel,
            light.raised,
            light.floating,
            light.inset,
        ] {
            assert_ne!(Color::from(surface), Color(0xffff_ffff));
        }
        assert_eq!(Color::from(light.bg), Color(0xe3e0_d9ff));
        assert_eq!(Color::from(light.panel), Color(0xeeec_e6ff));
        assert_eq!(Color::from(light.raised), Color(0xf5f3_eeff));
        assert_eq!(Color::from(light.floating), Color(0xf5f3_eeff));
        assert_eq!(Color::from(light.inset), Color(0xe6e3_dcff));
        assert!(light.typo.ui_size >= MIN_FONT_SIZE_PX);
        assert!(light.typo.prose_size >= MIN_FONT_SIZE_PX);

        let dark = NshTheme::with_preferences_and_backdrop(
            ThemeMode::Dark,
            FontConfig::platform_default(),
            &UiPreferences::default(),
            false,
            Backdrop::Acrylic,
        );
        assert_eq!(Color::from(dark.bg), Color(0x191a_1dff));
        assert_eq!(Color::from(dark.panel), Color(0x1e1f_22ff));
        assert_eq!(Color::from(dark.raised), Color(0x2a2b_2fff));
        assert_eq!(Color::from(dark.floating), Color(0x2425_29ff));
        assert_eq!(Color::from(dark.inset), Color(0x1819_1cff));
        assert_eq!(dark.backdrop_tints.window_root, Hsla::transparent_black());
        assert!(dark.backdrop_tints.shell.a < 0.5);
        assert!(dark.backdrop_tints.glass_overlay.a < 0.95);

        let tokens = dark.to_nsh_tokens();
        assert_eq!(tokens.number("radius"), Some(6.0));
        assert!(tokens.font(FONT_SANS).is_some());
        assert!(tokens.font(FONT_MONO).is_some());
    }

    #[test]
    fn ephemeral_theme_override_never_clobbers_persisted_file() {
        let unique = format!(
            "sb-nsh-theme-ephemeral-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        let temp_dir = std::env::temp_dir().join(unique);
        let pref_path = temp_dir.join(THEME_PREFERENCE_FILE);
        persist_theme_mode_to_path(&pref_path, ThemeMode::Dark).expect("seed dark");

        init_theme_preference(ThemeMode::Light, Some(pref_path.clone()));
        apply_theme_mode_ephemeral(ThemeMode::Light);
        assert_eq!(current_theme_mode(), ThemeMode::Light);
        assert_eq!(
            load_persisted_theme_mode(Some(&pref_path)),
            Some(ThemeMode::Dark)
        );

        apply_theme_mode(ThemeMode::Light);
        assert_eq!(
            load_persisted_theme_mode(Some(&pref_path)),
            Some(ThemeMode::Light)
        );

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn font_config_resolves_preferred_order_and_formats_css_stack() {
        let installed = vec![
            "Consolas".to_string(),
            "Segoe UI".to_string(),
            "Microsoft YaHei UI".to_string(),
        ];
        let cfg = FontConfig::resolve_installed(&installed);
        assert!(cfg.ui_stack.contains("sans-serif"));
        assert!(cfg.mono_stack.contains("monospace"));
        assert_eq!(cfg.engine_badge(), px(10.0));
        assert_eq!(cfg.micro_label(), px(11.0));
    }

    #[test]
    fn wo_200_glass_roles_match_gpui_blur_linux_gtk4_and_opaque_tables() {
        let gpui_expected = [
            (GlassRole::Dock, 18.0, 0.74_f32, 0.78_f32, 16.0),
            (GlassRole::Palette, 22.0, 0.82, 0.86, 12.0),
            (GlassRole::Monitor, 24.0, 0.88, 0.90, 12.0),
            (GlassRole::Drawer, 16.0, 0.84, 0.86, 12.0),
        ];
        let linux_expected = [
            (GlassRole::Dock, 0.92_f32, 0.94_f32),
            (GlassRole::Palette, 0.94, 0.96),
            (GlassRole::Monitor, 0.94, 0.96),
            (GlassRole::Drawer, 0.93, 0.95),
        ];

        for ((role, blur_px, dark_a, light_a, radius_px), (_, linux_dark_a, linux_light_a)) in
            gpui_expected.into_iter().zip(linux_expected)
        {
            // Non-Linux translucent (Windows/macOS): exact GPUI blur & alpha table.
            let g_dark = glass_for_platform(role, true, false, false);
            let g_light = glass_for_platform(role, false, false, false);
            assert_eq!(g_dark.blur, Some(px(blur_px)));
            assert_eq!(g_light.blur, Some(px(blur_px)));
            assert!((g_dark.tint.a - dark_a).abs() < 1e-5);
            assert!((g_light.tint.a - light_a).abs() < 1e-5);
            assert_eq!(g_dark.radius, px(radius_px));
            assert_eq!(g_light.radius, px(radius_px));
            assert!(!g_dark.shadow.is_empty());
            assert!(!g_light.shadow.is_empty());

            // Linux GTK4 translucent: blur = None and approved higher opacity table.
            let l_dark = glass_for_platform(role, true, false, true);
            let l_light = glass_for_platform(role, false, false, true);
            assert_eq!(l_dark.blur, None);
            assert_eq!(l_light.blur, None);
            assert!((l_dark.tint.a - linux_dark_a).abs() < 1e-5);
            assert!((l_light.tint.a - linux_light_a).abs() < 1e-5);
            assert_eq!(l_dark.edge, g_dark.edge);
            assert_eq!(l_light.edge, g_light.edge);

            // Opaque mode: fully opaque (alpha = 1.0) and blur = None on every platform.
            for dark in [true, false] {
                for linux_gtk4 in [false, true] {
                    let op = glass_for_platform(role, dark, true, linux_gtk4);
                    assert_eq!(op.tint.a, 1.0);
                    assert_eq!(op.blur, None);
                    assert_eq!(op.radius, px(radius_px));
                }
                let target = glass(role, dark, true);
                assert_eq!(target.tint.a, 1.0);
                assert_eq!(target.blur, None);
            }
        }
    }
}
