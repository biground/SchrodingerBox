//! CLI option parsing, persistence paths, and host metadata for the NSH desktop shell.
//!
//! Preserves full CLI parity with `crates/app` (`--db-path`, `--scenario`, `--codex-path`,
//! `--pi-path`, `--agy-path`, stress/replay benchmark flags, window geometry/theme/lifecycle
//! flags) without any GPUI dependency.

use std::path::PathBuf;

use nsh_core::keymap::Modifiers;
use workbench_core::layout::{RightPanelTab, WindowChromeMode};
use workbench_core::process::LifecycleMode;
use workbench_core::replay::{
    DEFAULT_BENCH_TOKEN_COUNT, DEFAULT_REPLAY_TOKENS_PER_SEC, DEFAULT_STRESS_ITEMS_PER_THREAD,
    DEFAULT_STRESS_THREAD_COUNT, ReplayScenario,
};
use workbench_core::theme::ThemeMode;

/// Product display brand name.
pub const APP_DISPLAY_NAME: &str = "薛定谔的魔盒";
/// ASCII product name for packaging and system metadata.
pub const APP_ENGLISH_NAME: &str = "SchrodingerBox";
/// Product short brand abbreviation.
pub const APP_SHORT_NAME: &str = "SB";
/// Default window title for the NSH shell.
pub const APP_WINDOW_TITLE: &str = "薛定谔的魔盒 (SB)";
/// Desktop application identifier (Windows AppUserModelID / Linux desktop ID / macOS bundle ID).
pub const APP_ID: &str = "dev.schrodingerbox.workbench";
/// Product slogan displayed in shell status/empty surfaces.
pub const APP_SLOGAN: &str = "你永远不知道，你的下一个token会变成什么";

/// Window backdrop material preference resolved from `WORKBENCH_BACKDROP` / `WORKBENCH_MICA`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowBackdrop {
    Acrylic,
    Mica,
    Opaque,
}

/// Selects the window backdrop from `WORKBENCH_BACKDROP` and legacy `WORKBENCH_MICA`.
/// Explicit `WORKBENCH_BACKDROP` overrides the legacy `WORKBENCH_MICA` toggle.
pub fn select_backdrop(setting: &str, legacy_mica: &str) -> WindowBackdrop {
    match setting.trim().to_ascii_lowercase().as_str() {
        "blurred" | "acrylic" => WindowBackdrop::Acrylic,
        "mica" => WindowBackdrop::Mica,
        "opaque" => WindowBackdrop::Opaque,
        // Mutter without a blur extension exposes readable windows behind us.
        _ if cfg!(target_os = "linux") => WindowBackdrop::Opaque,
        _ => match legacy_mica.trim().to_ascii_lowercase().as_str() {
            "0" | "false" | "off" | "no" => WindowBackdrop::Opaque,
            _ => WindowBackdrop::Acrylic,
        },
    }
}

/// Resolves the window backdrop preference from `WORKBENCH_BACKDROP` and `WORKBENCH_MICA`.
pub fn backdrop_from_env() -> WindowBackdrop {
    if cfg!(any(windows, target_os = "linux")) {
        select_backdrop(
            &std::env::var("WORKBENCH_BACKDROP").unwrap_or_default(),
            &std::env::var("WORKBENCH_MICA").unwrap_or_default(),
        )
    } else {
        WindowBackdrop::Opaque
    }
}

/// Startup window, theme, and process lifecycle options parsed from CLI arguments and environment.
#[derive(Debug, Clone, PartialEq)]
pub struct LaunchConfig {
    pub theme: ThemeMode,
    pub theme_explicit: bool,
    pub width: f32,
    pub height: f32,
    pub chrome_mode: WindowChromeMode,
    pub backdrop: WindowBackdrop,
    pub initial_tab: RightPanelTab,
    pub sidebar_collapsed: bool,
    pub right_panel_override: Option<bool>,
    pub lifecycle_mode: LifecycleMode,
    pub lifecycle_mode_explicit: bool,
    pub watch_parent_pid: Option<u32>,
}

impl Default for LaunchConfig {
    fn default() -> Self {
        Self {
            theme: ThemeMode::Dark,
            theme_explicit: false,
            width: 1440.0,
            height: 860.0,
            chrome_mode: if cfg!(any(target_os = "linux", target_os = "macos")) {
                WindowChromeMode::Native
            } else {
                WindowChromeMode::Custom
            },
            backdrop: if cfg!(any(windows, target_os = "linux")) {
                select_backdrop("", "")
            } else {
                WindowBackdrop::Opaque
            },
            initial_tab: RightPanelTab::Info,
            sidebar_collapsed: false,
            right_panel_override: None,
            lifecycle_mode: LifecycleMode::DesktopCoupled,
            lifecycle_mode_explicit: false,
            watch_parent_pid: None,
        }
    }
}

impl LaunchConfig {
    /// Parses launch flags from process arguments and `WORKBENCH_NATIVE_TITLEBAR`,
    /// `WORKBENCH_BACKDROP`, and `WORKBENCH_MICA`.
    pub fn from_env_and_args() -> Self {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let native_env = std::env::var("WORKBENCH_NATIVE_TITLEBAR")
            .ok()
            .is_some_and(|v| {
                matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
            });
        let mut cfg = Self::parse_args(&args, native_env);
        cfg.backdrop = backdrop_from_env();
        cfg
    }

    /// Parses launch flags from an explicit argument slice.
    pub fn parse_args(args: &[String], native_env: bool) -> Self {
        let mut cfg = Self::default();
        if native_env {
            cfg.chrome_mode = WindowChromeMode::Native;
        }

        let mut i = 0;
        while i < args.len() {
            match args[i].as_str() {
                "--theme" => {
                    if let Some(val) = args.get(i + 1) {
                        if let Some(mode) = ThemeMode::from_cli_str(val) {
                            cfg.theme = mode;
                            cfg.theme_explicit = true;
                        }
                        i += 1;
                    }
                }
                "--width" => {
                    if let Some(val) = args.get(i + 1) {
                        if let Ok(w) = val.parse::<f32>()
                            && w.is_finite()
                            && (640.0..=3840.0).contains(&w)
                        {
                            cfg.width = w;
                        }
                        i += 1;
                    }
                }
                "--height" => {
                    if let Some(val) = args.get(i + 1) {
                        if let Ok(h) = val.parse::<f32>()
                            && h.is_finite()
                            && (480.0..=2160.0).contains(&h)
                        {
                            cfg.height = h;
                        }
                        i += 1;
                    }
                }
                "--native-titlebar" => {
                    cfg.chrome_mode = WindowChromeMode::Native;
                }
                "--custom-titlebar" => {
                    cfg.chrome_mode = WindowChromeMode::Custom;
                }
                "--tab" => {
                    if let Some(val) = args.get(i + 1) {
                        if let Some(tab) = RightPanelTab::from_cli_str(val) {
                            cfg.initial_tab = tab;
                        }
                        i += 1;
                    }
                }
                "--sidebar-collapsed" => {
                    cfg.sidebar_collapsed = true;
                }
                "--right-collapsed" => {
                    cfg.right_panel_override = Some(false);
                }
                "--right-open" => {
                    cfg.right_panel_override = Some(true);
                }
                "--lifecycle-mode" => {
                    if let Some(val) = args.get(i + 1) {
                        if let Some(mode) = LifecycleMode::from_cli_str(val) {
                            cfg.lifecycle_mode = mode;
                            cfg.lifecycle_mode_explicit = true;
                        }
                        i += 1;
                    }
                }
                "--watch-parent-pid" => {
                    if let Some(val) = args.get(i + 1) {
                        if let Ok(pid) = val.parse::<u32>()
                            && pid > 0
                        {
                            cfg.watch_parent_pid = Some(pid);
                        }
                        i += 1;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        cfg
    }
}

/// CLI options controlling SQLite persistence (`--db-path`), deterministic M0 replay scenarios
/// (`--scenario`), live streaming, harness binary overrides, and stress/benchmark telemetry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutomationConfig {
    pub scenario: ReplayScenario,
    pub scenario_explicit: bool,
    pub db_path: Option<PathBuf>,
    pub codex_path: Option<PathBuf>,
    pub pi_path: Option<PathBuf>,
    pub agy_path: Option<PathBuf>,
    pub replay_stream: bool,
    pub sample_memory_out: Option<PathBuf>,
    pub replay_bench_out: Option<PathBuf>,
    pub stress_m1_out: Option<PathBuf>,
    pub stress_generate: bool,
    pub stress_generate_only: bool,
    pub stress_threads: usize,
    pub stress_items_per_thread: usize,
    pub settle_ms: u64,
    pub settle_secs: u64,
    pub bench_tokens: usize,
    pub bench_tokens_per_sec: u32,
}

impl Default for AutomationConfig {
    fn default() -> Self {
        Self {
            scenario: ReplayScenario::DefaultWorkbench,
            scenario_explicit: false,
            db_path: None,
            codex_path: None,
            pi_path: None,
            agy_path: None,
            replay_stream: false,
            sample_memory_out: None,
            replay_bench_out: None,
            stress_m1_out: None,
            stress_generate: false,
            stress_generate_only: false,
            stress_threads: DEFAULT_STRESS_THREAD_COUNT,
            stress_items_per_thread: DEFAULT_STRESS_ITEMS_PER_THREAD,
            settle_ms: 1500,
            settle_secs: 120,
            bench_tokens: DEFAULT_BENCH_TOKEN_COUNT,
            bench_tokens_per_sec: DEFAULT_REPLAY_TOKENS_PER_SEC,
        }
    }
}

impl AutomationConfig {
    /// Parses automation and persistence flags from process arguments.
    pub fn from_args() -> Self {
        let args: Vec<String> = std::env::args().skip(1).collect();
        Self::parse_args(&args)
    }

    /// Returns the SQLite DB path when running in M1 persistence mode, or `None` when running in
    /// deterministic zero-process M0 replay mode (`--scenario`, `--replay-stream`,
    /// `--replay-bench-out`, or `--sample-memory-out` without an explicit `--db-path`).
    pub fn resolved_db_path(&self) -> Option<PathBuf> {
        if let Some(ref explicit) = self.db_path {
            return Some(explicit.clone());
        }
        if self.stress_m1_out.is_some() || self.stress_generate || self.stress_generate_only {
            return Some(default_sqlite_db_path());
        }
        if self.scenario_explicit
            || self.replay_stream
            || self.sample_memory_out.is_some()
            || self.replay_bench_out.is_some()
        {
            return None;
        }
        Some(default_sqlite_db_path())
    }

    /// Parses automation and persistence flags from an explicit argument slice.
    pub fn parse_args(args: &[String]) -> Self {
        let mut cfg = Self::default();
        let mut i = 0;
        while i < args.len() {
            match args[i].as_str() {
                "--scenario" => {
                    cfg.scenario_explicit = true;
                    if let Some(val) = args.get(i + 1) {
                        if let Some(scenario) = ReplayScenario::from_cli_str(val) {
                            cfg.scenario = scenario;
                        }
                        i += 1;
                    }
                }
                "--db-path" => {
                    if let Some(val) = args.get(i + 1) {
                        if !val.trim().is_empty() {
                            cfg.db_path = Some(PathBuf::from(val));
                        }
                        i += 1;
                    }
                }
                "--codex-path" => {
                    if let Some(val) = args.get(i + 1) {
                        if !val.trim().is_empty() {
                            cfg.codex_path = Some(PathBuf::from(val));
                        }
                        i += 1;
                    }
                }
                "--pi-path" => {
                    if let Some(val) = args.get(i + 1) {
                        if !val.trim().is_empty() {
                            cfg.pi_path = Some(PathBuf::from(val));
                        }
                        i += 1;
                    }
                }
                "--agy-path" => {
                    if let Some(val) = args.get(i + 1) {
                        if !val.trim().is_empty() {
                            cfg.agy_path = Some(PathBuf::from(val));
                        }
                        i += 1;
                    }
                }
                "--replay-stream" => {
                    cfg.replay_stream = true;
                }
                "--sample-memory-out" => {
                    if let Some(val) = args.get(i + 1) {
                        if !val.trim().is_empty() {
                            cfg.sample_memory_out = Some(PathBuf::from(val));
                        }
                        i += 1;
                    }
                }
                "--replay-bench-out" => {
                    if let Some(val) = args.get(i + 1) {
                        if !val.trim().is_empty() {
                            cfg.replay_bench_out = Some(PathBuf::from(val));
                        }
                        i += 1;
                    }
                }
                "--stress-m1-out" => {
                    if let Some(val) = args.get(i + 1) {
                        if !val.trim().is_empty() {
                            cfg.stress_m1_out = Some(PathBuf::from(val));
                        }
                        i += 1;
                    }
                }
                "--stress-generate" => {
                    cfg.stress_generate = true;
                }
                "--stress-generate-only" => {
                    cfg.stress_generate_only = true;
                }
                "--stress-threads" => {
                    if let Some(val) = args.get(i + 1) {
                        if let Ok(n) = val.parse::<usize>() {
                            cfg.stress_threads = n.clamp(1, 500);
                        }
                        i += 1;
                    }
                }
                "--stress-items" => {
                    if let Some(val) = args.get(i + 1) {
                        if let Ok(n) = val.parse::<usize>() {
                            cfg.stress_items_per_thread = n.clamp(1, 20_000);
                        }
                        i += 1;
                    }
                }
                "--settle-ms" => {
                    if let Some(val) = args.get(i + 1) {
                        if let Ok(ms) = val.parse::<u64>() {
                            cfg.settle_ms = ms.clamp(100, 30_000);
                        }
                        i += 1;
                    }
                }
                "--settle-secs" => {
                    if let Some(val) = args.get(i + 1) {
                        if let Ok(secs) = val.parse::<u64>() {
                            cfg.settle_secs = secs.clamp(1, 600);
                        }
                        i += 1;
                    }
                }
                "--bench-tokens" => {
                    if let Some(val) = args.get(i + 1) {
                        if let Ok(n) = val.parse::<usize>() {
                            cfg.bench_tokens = n.clamp(10, 2000);
                        }
                        i += 1;
                    }
                }
                "--bench-tps" => {
                    if let Some(val) = args.get(i + 1) {
                        if let Ok(tps) = val.parse::<u32>() {
                            cfg.bench_tokens_per_sec = tps.clamp(1, 240);
                        }
                        i += 1;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        cfg
    }
}

/// Keeps the database and its sibling preferences in the platform's per-user data directory.
pub fn default_sqlite_db_path() -> PathBuf {
    #[cfg(windows)]
    let root = std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    #[cfg(all(unix, not(target_os = "macos")))]
    let root = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::home_dir().map(|p| p.join(".local/share")));
    #[cfg(not(target_os = "macos"))]
    let data_dir = root.map(|p| p.join("gpui-harness-workbench"));
    #[cfg(target_os = "macos")]
    let data_dir = std::env::home_dir().as_deref().map(macos_data_dir);
    data_dir.unwrap_or_default().join("workbench.db")
}

/// Resolves macOS per-user data directory while preserving legacy `.local/share` installs.
pub fn macos_data_dir(home: &std::path::Path) -> PathBuf {
    let native = home.join("Library/Application Support/gpui-harness-workbench");
    let legacy = home.join(".local/share/gpui-harness-workbench");
    if !native.exists() && legacy.is_dir() {
        legacy
    } else {
        native
    }
}

/// Formats shortcut labels for the active platform (`Ctrl+` -> `⌘+` on macOS).
pub fn shortcut_label(text: &str) -> String {
    if cfg!(target_os = "macos") {
        text.replace("Ctrl+", "⌘+")
    } else {
        text.to_owned()
    }
}

/// Returns `true` when `(key, mods)` matches the platform fullscreen shortcut
/// (`Ctrl+Cmd+F` on macOS, bare `F11` on Windows/Linux).
pub fn is_fullscreen_shortcut(key: &str, mods: &Modifiers) -> bool {
    if mods.alt || mods.shift || mods.alt_graph {
        return false;
    }
    if cfg!(target_os = "macos") {
        mods.ctrl && mods.cmd && key.eq_ignore_ascii_case("f")
    } else {
        !mods.ctrl && !mods.cmd && key.eq_ignore_ascii_case("f11")
    }
}

/// Returns a display-friendly local host label derived from environment variables.
pub fn local_host_label() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            if cfg!(windows) {
                "Windows-Host".into()
            } else if cfg!(target_os = "macos") {
                "Mac-Host".into()
            } else {
                "Linux-Host".into()
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_data_dir_preserves_legacy_install_until_native_dir_exists() {
        let home = std::env::temp_dir().join(format!(
            "wo201-home-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let native = home.join("Library/Application Support/gpui-harness-workbench");
        let legacy = home.join(".local/share/gpui-harness-workbench");
        assert_eq!(macos_data_dir(&home), native);
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::create_dir_all(native.parent().unwrap()).unwrap();
        assert_eq!(macos_data_dir(&home), legacy);
        std::fs::create_dir(&native).unwrap();
        assert_eq!(macos_data_dir(&home), native);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn automation_cli_parser_handles_scenarios_memory_and_replay_bench_flags() {
        let args: Vec<String> = [
            "--scenario",
            "empty",
            "--sample-memory-out",
            "out/empty.json",
            "--settle-ms",
            "2000",
            "--bench-tokens",
            "240",
            "--bench-tps",
            "60",
            "--replay-stream",
        ]
        .into_iter()
        .map(String::from)
        .collect();

        let cfg = AutomationConfig::parse_args(&args);
        assert_eq!(cfg.scenario, ReplayScenario::EmptyState);
        assert!(cfg.scenario_explicit);
        assert_eq!(cfg.sample_memory_out, Some(PathBuf::from("out/empty.json")));
        assert_eq!(cfg.replay_bench_out, None);
        assert_eq!(cfg.settle_ms, 2000);
        assert_eq!(cfg.bench_tokens, 240);
        assert_eq!(cfg.bench_tokens_per_sec, 60);
        assert!(cfg.replay_stream);
        assert_eq!(cfg.resolved_db_path(), None);
    }

    #[test]
    fn cli_db_path_defaults_to_user_data_and_preserves_scenario_replay_mode() {
        let default_cfg = AutomationConfig::parse_args(&[]);
        let resolved = default_cfg
            .resolved_db_path()
            .expect("default mode uses SQLite persistence");
        assert_eq!(
            resolved.file_name().and_then(|n| n.to_str()),
            Some("workbench.db")
        );
        assert_eq!(
            resolved
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str()),
            Some("gpui-harness-workbench")
        );

        let custom_args: Vec<String> = [
            "--db-path",
            r"D:\Temp\custom-workbench.db",
            "--codex-path",
            r"D:\Tools\codex.exe",
            "--pi-path",
            r"D:\Tools\pi.cmd",
            "--agy-path",
            r"D:\Tools\agy.EXE",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let custom_cfg = AutomationConfig::parse_args(&custom_args);
        assert_eq!(
            custom_cfg.resolved_db_path(),
            Some(PathBuf::from(r"D:\Temp\custom-workbench.db"))
        );
        assert_eq!(
            custom_cfg.codex_path,
            Some(PathBuf::from(r"D:\Tools\codex.exe"))
        );
        assert_eq!(custom_cfg.pi_path, Some(PathBuf::from(r"D:\Tools\pi.cmd")));
        assert_eq!(
            custom_cfg.agy_path,
            Some(PathBuf::from(r"D:\Tools\agy.EXE"))
        );

        let replay_args: Vec<String> = ["--scenario", "default"]
            .into_iter()
            .map(String::from)
            .collect();
        let replay_cfg = AutomationConfig::parse_args(&replay_args);
        assert!(replay_cfg.scenario_explicit);
        assert_eq!(replay_cfg.resolved_db_path(), None);
    }

    #[test]
    fn cli_parses_m1_stress_flags_and_resolves_db_path() {
        let args: Vec<String> = [
            "--db-path",
            r"D:\Temp\stress-50x2000.db",
            "--stress-generate",
            "--stress-threads",
            "50",
            "--stress-items",
            "2000",
            "--settle-secs",
            "15",
            "--stress-m1-out",
            ".workorders/011/m1-memory-bench.json",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let cfg = AutomationConfig::parse_args(&args);
        assert!(cfg.stress_generate);
        assert!(!cfg.stress_generate_only);
        assert_eq!(cfg.stress_threads, 50);
        assert_eq!(cfg.stress_items_per_thread, 2000);
        assert_eq!(cfg.settle_secs, 15);
        assert_eq!(
            cfg.stress_m1_out,
            Some(PathBuf::from(".workorders/011/m1-memory-bench.json"))
        );
        assert_eq!(
            cfg.resolved_db_path(),
            Some(PathBuf::from(r"D:\Temp\stress-50x2000.db"))
        );
    }

    #[test]
    fn launch_config_parses_window_theme_and_lifecycle_flags() {
        let args: Vec<String> = [
            "--theme",
            "light",
            "--width",
            "1600",
            "--height",
            "960",
            "--native-titlebar",
            "--sidebar-collapsed",
            "--right-open",
            "--lifecycle-mode",
            "background_host",
            "--watch-parent-pid",
            "4242",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let cfg = LaunchConfig::parse_args(&args, false);
        assert_eq!(cfg.theme, ThemeMode::Light);
        assert!(cfg.theme_explicit);
        assert_eq!(cfg.width, 1600.0);
        assert_eq!(cfg.height, 960.0);
        assert_eq!(cfg.chrome_mode, WindowChromeMode::Native);
        assert!(cfg.sidebar_collapsed);
        assert_eq!(cfg.right_panel_override, Some(true));
        assert_eq!(cfg.lifecycle_mode, LifecycleMode::BackgroundHost);
        assert!(cfg.lifecycle_mode_explicit);
        assert_eq!(cfg.watch_parent_pid, Some(4242));

        let desktop_args: Vec<String> = ["--lifecycle-mode", "desktop_coupled"]
            .into_iter()
            .map(String::from)
            .collect();
        let desktop_cfg = LaunchConfig::parse_args(&desktop_args, true);
        assert_eq!(desktop_cfg.chrome_mode, WindowChromeMode::Native);
        assert_eq!(desktop_cfg.lifecycle_mode, LifecycleMode::DesktopCoupled);
        assert!(desktop_cfg.lifecycle_mode_explicit);

        let invalid_args: Vec<String> = ["--lifecycle-mode", "background-host"]
            .into_iter()
            .map(String::from)
            .collect();
        let invalid_cfg = LaunchConfig::parse_args(&invalid_args, false);
        assert_eq!(invalid_cfg.lifecycle_mode, LifecycleMode::DesktopCoupled);
        assert!(!invalid_cfg.lifecycle_mode_explicit);
    }

    #[test]
    fn backdrop_uses_platform_default_and_explicit_selection_overrides_legacy_switch() {
        let default = if cfg!(target_os = "linux") {
            WindowBackdrop::Opaque
        } else {
            WindowBackdrop::Acrylic
        };
        assert_eq!(select_backdrop("", ""), default);
        assert_eq!(select_backdrop("unknown", "1"), default);
        assert_eq!(select_backdrop(" Blurred ", "off"), WindowBackdrop::Acrylic);
        assert_eq!(select_backdrop("", "0"), WindowBackdrop::Opaque);
        assert_eq!(select_backdrop("mica", "0"), WindowBackdrop::Mica);
        assert_eq!(select_backdrop(" Acrylic ", "off"), WindowBackdrop::Acrylic);
        assert_eq!(select_backdrop("opaque", "1"), WindowBackdrop::Opaque);
    }

    #[test]
    fn fullscreen_shortcut_and_labels_follow_platform() {
        let plain = Modifiers::default();
        let ctrl_cmd = Modifiers {
            ctrl: true,
            cmd: true,
            ..Default::default()
        };
        assert_eq!(
            is_fullscreen_shortcut("F11", &plain),
            !cfg!(target_os = "macos")
        );
        assert_eq!(
            is_fullscreen_shortcut("f", &ctrl_cmd),
            cfg!(target_os = "macos")
        );
        assert!(!is_fullscreen_shortcut("f", &plain));
        assert!(!is_fullscreen_shortcut("f11", &ctrl_cmd));
        assert!(!is_fullscreen_shortcut(
            "f",
            &Modifiers {
                shift: true,
                ..ctrl_cmd
            }
        ));

        let expected = if cfg!(target_os = "macos") {
            "⌘+Shift+M"
        } else {
            "Ctrl+Shift+M"
        };
        assert_eq!(shortcut_label("Ctrl+Shift+M"), expected);
        assert_eq!(shortcut_label("Esc"), "Esc");
    }
}
