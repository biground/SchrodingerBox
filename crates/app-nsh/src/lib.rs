//! Pure-Rust NSH desktop shell (`workbench-app-nsh`) for SchrodingerBox.
//!
//! Provides the modular foundation for Stage 1 & Stage 2 parallel development:
//! - [`config`]: CLI flags (`AutomationConfig` / `LaunchConfig`), SQLite paths, host metadata.
//! - [`runtime`]: `CoreRuntime` bootstrap, parent-exit watchdog, and thread-safe handle handoff.
//! - [`theme`]: v7.2 material tokens (`NshTheme`), `GlassRole`/`GlassStyle`, persisted
//!   `UiPreferences`, `ToastController`, `FocusRingRegistry`, and finite precision `motion`.
//! - [`platform_open`]: Unified shell-injection-safe OS folder/terminal/file/browser launchers.
//! - [`window`]: Backdrop materials, CSD chrome/resize helpers, dual-window rules, and NSH tray.
//! - [`App`]: Root NSH desktop component rendering the native window shell.

pub mod config;
pub mod platform_open;
pub mod runtime;
pub mod theme;
pub mod window;

use nsh_core::{
    element::desktop::{on_app_quit, window as app_window},
    prelude::*,
};
use workbench_core::layout::WindowChromeMode;

use crate::config::{APP_DISPLAY_NAME, APP_SLOGAN, APP_WINDOW_TITLE};
use crate::runtime::{BootstrapSnapshot, bootstrap_snapshot, shutdown_core};

/// Root NSH desktop component for SchrodingerBox (`sb-nsh`).
#[component]
pub fn App() -> impl IntoElement {
    // Register graceful CoreRuntime teardown on app quit before platform backends
    // (notably Windows `nsh-platform-windows::run_app`) call `std::process::exit`.
    on_app_quit(|| {
        let _ = shutdown_core();
        async {}
    });

    theme::sync_nsh_runtime_theme();

    let snapshot = bootstrap_snapshot().unwrap_or_else(BootstrapSnapshot::fallback);
    let width = snapshot.width;
    let height = snapshot.height;
    let backdrop = window::active_backdrop();
    let lifecycle_mode = window::initial_lifecycle_mode();

    // Per WO-200 §6.4: keep the NSH root alive in BackgroundHost mode via `QuitMode::Explicit`
    // so closing all visible windows still allows restoring from the system tray.
    window::sync_quit_mode_for_lifecycle(lifecycle_mode);

    // Wire NSH native system tray registration according to active lifecycle mode.
    let (tray_tx, _tray_rx) =
        flume::bounded::<window::TrayCommand>(window::TRAY_COMMAND_CHANNEL_CAPACITY);
    window::tray::sync_nsh_tray(lifecycle_mode, false, tray_tx);

    let content = move || {
        let status_line: SharedString = snapshot.connection_label().into();
        let host_line: SharedString = format!("主机: {}", snapshot.host_label).into();
        let mode_line: SharedString = snapshot.mode_label().into();
        let pipeline_line: SharedString =
            format!("渲染管线: {}", window::render_pipeline_label()).into();
        let pipe_line: SharedString = snapshot
            .control_pipe_name
            .as_deref()
            .map(|pipe| format!("控制管道: {pipe}"))
            .unwrap_or_else(|| "控制管道: 未启用".to_owned())
            .into();

        view()
            .flex_1()
            .flex_col()
            .items_center()
            .justify_center()
            .p_4()
            .bg(move || theme::current_theme().backdrop_tints.shell)
            .child(
                view()
                    .flex_col()
                    .gap_3()
                    .p_4()
                    .border_1()
                    .border_color(move || theme::current_theme().line)
                    .rounded(move || theme::current_theme().r_shell)
                    .bg(move || theme::current_theme().panel)
                    .child(
                        text(APP_DISPLAY_NAME)
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(move || theme::current_theme().text),
                    )
                    .child(
                        text(APP_SLOGAN)
                            .text_sm()
                            .text_color(move || theme::current_theme().text_muted),
                    )
                    .child(
                        text(status_line)
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(move || theme::current_theme().brand),
                    )
                    .child(
                        text(host_line)
                            .text_sm()
                            .text_color(move || theme::current_theme().text),
                    )
                    .child(
                        text(mode_line)
                            .text_sm()
                            .text_color(move || theme::current_theme().text_muted),
                    )
                    .child(
                        text(pipeline_line)
                            .text_sm()
                            .text_color(move || theme::current_theme().text_muted),
                    )
                    .child(
                        text(pipe_line)
                            .text_sm()
                            .text_color(move || theme::current_theme().text_faint),
                    ),
            )
    };

    app_window()
        .id("main")
        .attributes(window::build_main_window_attributes(
            WindowChromeMode::Native,
            backdrop,
        ))
        .title(APP_WINDOW_TITLE)
        .default_size(size(px(width), px(height)))
        .content(content)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use workbench_core::replay::ReplayScenario;

    use crate::config::{AutomationConfig, LaunchConfig};
    use crate::runtime::{
        bootstrap_snapshot, build_bootstrap_context, clear_cli_lifecycle_override,
        install_bootstrap, shutdown_core, take_initial_core, test_bootstrap_lock,
    };

    #[test]
    fn replay_flags_disable_sqlite_path_unless_db_path_is_explicit() {
        let replay_only = AutomationConfig::parse_args(&[
            "--scenario".to_owned(),
            "pending-approval".to_owned(),
            "--replay-bench-out".to_owned(),
            "out/bench.json".to_owned(),
        ]);
        assert_eq!(replay_only.scenario, ReplayScenario::PendingApproval);
        assert_eq!(replay_only.resolved_db_path(), None);

        let with_explicit_db = AutomationConfig::parse_args(&[
            "--scenario".to_owned(),
            "pending-approval".to_owned(),
            "--db-path".to_owned(),
            "tmp/override.db".to_owned(),
        ]);
        assert_eq!(
            with_explicit_db.resolved_db_path(),
            Some(PathBuf::from("tmp/override.db"))
        );
    }

    #[test]
    fn bootstrap_context_installs_snapshot_and_clears_on_shutdown() {
        let _guard = test_bootstrap_lock();
        let launch = LaunchConfig::parse_args(
            &[
                "--width".to_owned(),
                "1280".to_owned(),
                "--lifecycle-mode".to_owned(),
                "background_host".to_owned(),
            ],
            false,
        );
        let automation =
            AutomationConfig::parse_args(&["--scenario".to_owned(), "empty".to_owned()]);
        install_bootstrap(build_bootstrap_context(launch, automation, None, None));

        let snap = bootstrap_snapshot().expect("bootstrap snapshot should be installed");
        assert_eq!(snap.width, 1280.0);
        assert_eq!(snap.scenario, ReplayScenario::EmptyState);
        assert!(snap.lifecycle_mode_explicit);
        assert!(!snap.core_connected);
        assert!(snap.db_path.is_none());
        assert!(take_initial_core().is_none());

        clear_cli_lifecycle_override();
        let cleared = bootstrap_snapshot().expect("bootstrap snapshot should remain installed");
        assert!(!cleared.lifecycle_mode_explicit);

        assert!(!shutdown_core());
        assert!(bootstrap_snapshot().is_none());
        assert!(!shutdown_core());
    }
}
