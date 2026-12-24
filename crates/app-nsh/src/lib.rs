//! Pure-Rust NSH desktop shell (`workbench-app-nsh`) for SchrodingerBox.
//!
//! Provides the frozen Stage 1 & Stage 2 parallel architecture (`WO-200 §6`):
//! - [`config`]: CLI flags (`AutomationConfig` / `LaunchConfig`), SQLite paths, host metadata.
//! - [`runtime`]: `CoreRuntime` bootstrap, pre-subscribed `CoreIngress`, and parent-exit watchdog.
//! - [`theme`]: v7.2 material tokens (`NshTheme`), `GlassRole`/`GlassStyle`, persisted
//!   `UiPreferences`, `ToastController`, `FocusRingRegistry`, and finite precision `motion`.
//! - [`platform_open`]: Unified shell-injection-safe OS folder/terminal/file/browser launchers.
//! - [`window`]: Backdrop materials, CSD chrome/resize helpers, dual-window rules, and NSH tray.
//! - [`contracts`]: Frozen cross-domain intents, drag payloads, viewport hooks, and 11-slot ports.
//! - [`store`]: Fine-grained per-domain `DomainSignals`, dynamic `RowSlot` lifecycle, and selectors.
//! - [`bridge`]: Single-consumer 60 tok/s 16 ms coalescer, `Lagged` recovery, and tray pump.
//! - [`shell`]: Three-column optical layout, 44 DIP topbar, 18-layer Esc stack, and dual-window root.
//! - [`features`]: 11 isolated Stage 2 parallel feature slots (`206`..=`216`).
//! - [`App`]: Root NSH desktop component rendering the native dual-window shell.

pub mod bridge;
pub mod config;
pub mod contracts;
pub mod features;
pub mod platform_open;
pub mod runtime;
pub mod shell;
pub mod store;
pub mod theme;
pub mod window;

use nsh_core::prelude::*;

/// Root NSH desktop component for SchrodingerBox (`sb-nsh`).
#[component]
pub fn App() -> impl IntoElement {
    shell::render_app_root()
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
