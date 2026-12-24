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
        maybe_run_stress_generator, shutdown_core, spawn_core_runtime_with_prefs,
    };
    use workbench_app_nsh::theme::{
        apply_theme_mode, apply_theme_mode_ephemeral, current_ui_preferences,
        init_theme_preference, load_persisted_theme_mode, theme_preference_path_for_db,
    };
    use workbench_app_nsh::window::{set_active_backdrop, set_initial_lifecycle_mode};
    use workbench_core::theme::ThemeMode;

    let mut launch = LaunchConfig::from_env_and_args();
    let automation = AutomationConfig::from_args();

    // Load persisted theme & UI preferences before spawning CoreRuntime so saved custom harness
    // paths and watchdog preferences apply cleanly; an explicit `--theme` CLI flag uses ephemeral
    // override without clobbering disk.
    let planned_db_path = automation.resolved_db_path();
    let theme_pref_path = planned_db_path.as_deref().map(theme_preference_path_for_db);
    let effective_theme = if launch.theme_explicit {
        launch.theme
    } else {
        load_persisted_theme_mode(theme_pref_path.as_deref()).unwrap_or(launch.theme)
    };
    launch.theme = effective_theme;

    set_active_backdrop(launch.backdrop);
    set_initial_lifecycle_mode(launch.lifecycle_mode);
    init_theme_preference(effective_theme, theme_pref_path);
    if launch.theme_explicit {
        apply_theme_mode_ephemeral(effective_theme);
    } else {
        apply_theme_mode(effective_theme);
    }

    // Obey explicit `--watch-parent-pid` or `SB_PARENT_PID` / `WORKBENCH_PARENT_PID`
    // coupling in default DesktopCoupled mode.
    arm_parent_exit_watchdog(&launch);

    if maybe_run_stress_generator(&automation) {
        return std::process::ExitCode::SUCCESS;
    }

    let persisted_prefs = current_ui_preferences();
    let (resolved_db_path, core_handle) =
        spawn_core_runtime_with_prefs(&automation, &persisted_prefs);
    let initial_size = (launch.width.round() as i32, launch.height.round() as i32);
    let appearance = match effective_theme {
        ThemeMode::Dark => platform::Appearance::Dark,
        ThemeMode::Light => platform::Appearance::Light,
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
            #[cfg(target_os = "windows")]
            tray_double_click: true,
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
