//! Linux GTK4 Wayland/X11 translucent tint material fallback, WCAG contrast guarantee,
//! CSD/SSD decoration resolution, and fractional scaling helpers (`WO-200 §4`, `WO-216`).
//!
//! Deliberately avoids multi-pass Kawase backdrop blur shaders on GTK4 (`blur == None`),
//! ensuring zero shader backdrop screenshots, zero GPU readbacks, and zero dedicated ticks
//! during scrolling or 60 tok/s streaming while keeping >= 4.5:1 normal-prose contrast.

use nsh_core::color::{Hsla, rgb};
use workbench_core::layout::WindowChromeMode;
use workbench_core::theme::{ColorPalette, ThemeMode};

use crate::theme::{GlassRole, GlassStyle, glass_for_platform};
use crate::window::{
    Backdrop, Tiling, WindowDecorations, effective_chrome_mode,
    secondary_window_needs_custom_titlebar,
};

/// WCAG 2.1 AA normal-prose minimum contrast ratio enforced by `WO-200 §4`.
pub const MIN_PROSE_CONTRAST_RATIO: f32 = 4.5;

/// Active Linux display protocol detected from Wayland/X11 session environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinuxDisplayServer {
    Wayland,
    X11,
    Headless,
}

/// GPU availability mode on Linux GTK4 (accelerated GSK vs software/no-GPU fallback).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinuxGpuMode {
    Accelerated,
    SoftwareFallback,
}

/// Resolved Linux GTK4 surface & scaling profile.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LinuxSurfaceProfile {
    pub display_server: LinuxDisplayServer,
    pub gpu_mode: LinuxGpuMode,
    pub scale_factor: f32,
    pub opaque_forced: bool,
    pub backdrop: Backdrop,
    pub decorations: WindowDecorations,
    pub chrome_mode: WindowChromeMode,
    pub secondary_custom_titlebar: bool,
    pub pipeline_label: &'static str,
}

fn non_empty(v: Option<&str>) -> Option<&str> {
    v.map(str::trim).filter(|s| !s.is_empty())
}

/// Detects the active Linux display server from explicit `WAYLAND_DISPLAY`, `DISPLAY`, and
/// `XDG_SESSION_TYPE` environment values (pure and deterministic for unit testing).
pub fn detect_display_server(
    wayland_display: Option<&str>,
    x11_display: Option<&str>,
    xdg_session_type: Option<&str>,
) -> LinuxDisplayServer {
    if non_empty(wayland_display).is_some()
        || non_empty(xdg_session_type).is_some_and(|s| s.eq_ignore_ascii_case("wayland"))
    {
        return LinuxDisplayServer::Wayland;
    }
    if non_empty(x11_display).is_some()
        || non_empty(xdg_session_type).is_some_and(|s| s.eq_ignore_ascii_case("x11"))
    {
        return LinuxDisplayServer::X11;
    }
    LinuxDisplayServer::Headless
}

/// Detects the active Linux display server from the live process environment.
pub fn detect_display_server_from_env() -> LinuxDisplayServer {
    let wayland = std::env::var("WAYLAND_DISPLAY").ok();
    let display = std::env::var("DISPLAY").ok();
    let session = std::env::var("XDG_SESSION_TYPE").ok();
    detect_display_server(wayland.as_deref(), display.as_deref(), session.as_deref())
}

/// Detects whether Linux GTK4 is running in software/no-GPU fallback mode (`GSK_RENDERER=cairo`
/// or `LIBGL_ALWAYS_SOFTWARE=1`).
pub fn detect_gpu_mode(gsk_renderer: Option<&str>, libgl_software: Option<&str>) -> LinuxGpuMode {
    if gsk_renderer.is_some_and(|r| r.trim().eq_ignore_ascii_case("cairo")) {
        return LinuxGpuMode::SoftwareFallback;
    }
    if libgl_software.is_some_and(|v| matches!(v.trim(), "1" | "true" | "yes" | "TRUE")) {
        return LinuxGpuMode::SoftwareFallback;
    }
    LinuxGpuMode::Accelerated
}

/// Normalizes a Linux GTK4 monitor scale factor (`1.0`, `1.25`, `1.5`, `1.75`, `2.0`, etc.):
/// - Wayland supports arbitrary fractional scales clamped to `[1.0, 4.0]`.
/// - X11 rounds fractional scales to the nearest integer `>= 1.0` (matching GTK4 X11 integer
///   scaling semantics).
/// - Non-finite or non-positive inputs safely fall back to `1.0`.
pub fn normalize_gtk_scale_factor(raw: f32, server: LinuxDisplayServer) -> f32 {
    if !raw.is_finite() || raw <= 0.0 {
        return 1.0;
    }
    let clamped = raw.clamp(1.0, 4.0);
    match server {
        LinuxDisplayServer::Wayland => (clamped * 100.0).round() / 100.0,
        LinuxDisplayServer::X11 => clamped.round().clamp(1.0, 4.0),
        LinuxDisplayServer::Headless => 1.0,
    }
}

/// Resolves compositor decoration mode for Linux Wayland (CSD required under GNOME/Mutter)
/// vs X11 (SSD by default unless custom chrome requested).
pub const fn linux_window_decorations(
    server: LinuxDisplayServer,
    tiling: Tiling,
) -> WindowDecorations {
    match server {
        LinuxDisplayServer::Wayland => WindowDecorations::Client { tiling },
        LinuxDisplayServer::X11 | LinuxDisplayServer::Headless => WindowDecorations::Server,
    }
}

/// Returns the accurate GTK4 material diagnostics label (`WO-200 §4` — NEVER reports
/// `"Dual Kawase"`).
pub const fn linux_pipeline_label(
    server: LinuxDisplayServer,
    gpu_mode: LinuxGpuMode,
    opaque: bool,
) -> &'static str {
    match (server, gpu_mode, opaque) {
        (LinuxDisplayServer::Wayland, LinuxGpuMode::Accelerated, false) => {
            "GTK4 Wayland · Translucent Tint"
        }
        (LinuxDisplayServer::Wayland, LinuxGpuMode::Accelerated, true) => "GTK4 Wayland · Opaque",
        (LinuxDisplayServer::Wayland, LinuxGpuMode::SoftwareFallback, _) => {
            "GTK4 Wayland · Software Opaque"
        }
        (LinuxDisplayServer::X11, LinuxGpuMode::Accelerated, false) => {
            "GTK4 X11 · Translucent Tint"
        }
        (LinuxDisplayServer::X11, LinuxGpuMode::Accelerated, true) => "GTK4 X11 · Opaque",
        (LinuxDisplayServer::X11, LinuxGpuMode::SoftwareFallback, _) => {
            "GTK4 X11 · Software Opaque"
        }
        (LinuxDisplayServer::Headless, _, _) => "GTK4 Headless · Opaque",
    }
}

/// Builds the complete Linux GTK4 surface profile for the given session, GPU, and scaling state.
pub fn resolve_linux_surface_profile(
    server: LinuxDisplayServer,
    gpu_mode: LinuxGpuMode,
    raw_scale: f32,
    configured_chrome: WindowChromeMode,
    opaque_requested: bool,
    tiling: Tiling,
) -> LinuxSurfaceProfile {
    let opaque_forced = opaque_requested
        || gpu_mode == LinuxGpuMode::SoftwareFallback
        || server == LinuxDisplayServer::Headless;
    let backdrop = if opaque_forced {
        Backdrop::Opaque
    } else {
        Backdrop::Acrylic
    };
    let decorations = linux_window_decorations(server, tiling);
    let chrome_mode = effective_chrome_mode(configured_chrome, decorations);
    let secondary_custom_titlebar = secondary_window_needs_custom_titlebar(decorations);
    let scale_factor = normalize_gtk_scale_factor(raw_scale, server);
    let pipeline_label = linux_pipeline_label(server, gpu_mode, opaque_forced);

    LinuxSurfaceProfile {
        display_server: server,
        gpu_mode,
        scale_factor,
        opaque_forced,
        backdrop,
        decorations,
        chrome_mode,
        secondary_custom_titlebar,
        pipeline_label,
    }
}

/// Resolves the approved Linux GTK4 [`GlassStyle`] (`blur == None`, elevated translucent alpha in
/// translucent mode or `1.0` in opaque mode) (`WO-200 §4`).
pub fn linux_glass_style(role: GlassRole, dark: bool, opaque: bool) -> GlassStyle {
    glass_for_platform(role, dark, opaque, true)
}

/// Computes the WCAG 2.1 contrast ratio of normal foreground prose (`ColorPalette::text`) over
/// `style.tint` composited onto an opaque background `behind`.
pub fn composite_prose_contrast(style: &GlassStyle, dark: bool, behind: Hsla) -> f32 {
    let mode = if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    let palette = ColorPalette::for_mode(mode);
    let fg = Hsla::from(rgb(palette.text));
    let composited_bg = behind.alpha(1.0).blend(style.tint);
    fg.contrast_ratio(composited_bg)
}

/// Resolves a Linux GTK4 [`GlassStyle`] and verifies WCAG >= 4.5:1 normal-prose contrast across
/// pure black (`#000000`) and pure white (`#FFFFFF`) worst-case backgrounds; automatically
/// upgrades to opaque (`alpha = 1.0`) if any background would drop below `4.5:1` (`WO-200 §4`).
pub fn linux_glass_with_contrast_guard(role: GlassRole, dark: bool, opaque: bool) -> GlassStyle {
    let style = linux_glass_style(role, dark, opaque);
    if opaque {
        return style;
    }
    let black = Hsla::from(rgb(0x000000));
    let white = Hsla::from(rgb(0xffffff));
    let min_contrast = composite_prose_contrast(&style, dark, black)
        .min(composite_prose_contrast(&style, dark, white));
    if min_contrast < MIN_PROSE_CONTRAST_RATIO {
        linux_glass_style(role, dark, true)
    } else {
        style
    }
}
