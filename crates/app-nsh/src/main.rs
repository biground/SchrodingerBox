//! Pure-Rust NSH desktop entry point (`sb-nsh`) for SchrodingerBox.
//!
//! Runs directly on the native platform backend (`nsh-platform-windows` / `nsh-platform-linux` /
//! `nsh-platform-macos`) with zero GPUI and zero QuickJS dependencies.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(target_os = "linux")]
use nsh_platform_linux as platform;
#[cfg(target_os = "macos")]
use nsh_platform_macos as platform;
#[cfg(target_os = "windows")]
use nsh_platform_windows as platform;

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn main() -> std::process::ExitCode {
    use workbench_app_nsh::config::{APP_ID, APP_WINDOW_TITLE, AutomationConfig, LaunchConfig};
    use workbench_app_nsh::runtime::{
        arm_parent_exit_watchdog, build_bootstrap_context, install_bootstrap,
        maybe_run_stress_generator, shutdown_core, spawn_core_runtime,
    };
    use workbench_core::theme::ThemeMode;

    let launch = LaunchConfig::from_env_and_args();
    let automation = AutomationConfig::from_args();

    // Obey explicit `--watch-parent-pid` or `SB_PARENT_PID` / `WORKBENCH_PARENT_PID`
    // coupling in default DesktopCoupled mode.
    arm_parent_exit_watchdog(&launch);

    if maybe_run_stress_generator(&automation) {
        return std::process::ExitCode::SUCCESS;
    }

    let (resolved_db_path, core_handle) = spawn_core_runtime(&automation);
    let initial_size = (launch.width.round() as i32, launch.height.round() as i32);
    let appearance = if launch.theme_explicit {
        match launch.theme {
            ThemeMode::Dark => platform::Appearance::Dark,
            ThemeMode::Light => platform::Appearance::Light,
        }
    } else {
        platform::Appearance::Dark
    };

    install_bootstrap(build_bootstrap_context(
        launch,
        automation,
        resolved_db_path,
        core_handle,
    ));

    let exit_code = std::process::Termination::report(platform::run_app(
        platform::AppSource::Rust(platform::Root::of::<workbench_app_nsh::App>()),
        platform::AppOptions {
            title: APP_WINDOW_TITLE.to_owned(),
            app_id: APP_ID.to_owned(),
            size: initial_size,
            appearance,
            ..Default::default()
        },
    ));

    // Idempotent fallback for Unix platforms or early exits before `App` mounts
    // (`on_app_quit` in `App` handles normal quit teardown before Windows calls `std::process::exit`).
    let _ = shutdown_core();
    exit_code
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
compile_error!("sb-nsh targets Windows, Linux, and macOS desktop platforms.");
