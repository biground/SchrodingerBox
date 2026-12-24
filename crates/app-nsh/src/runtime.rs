//! `CoreRuntime` startup wrapper and thread-safe bootstrap handoff into the NSH root component.
//!
//! Guarantees `WO-200 §6.2` startup ordering: `CoreHandle::subscribe_events` is registered on
//! the spawned `CoreHandle` immediately upon creation (via [`CoreIngress::subscribe`]) before
//! any initial commands are sent, and handed off once into `shell::render_app_root()`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use workbench_core::command::{CoreHandle, CoreRuntime, CoreRuntimeConfig};
use workbench_core::layout::{RightPanelTab, WindowChromeMode};
use workbench_core::process::{
    LifecycleMode, ParentWatchTarget, arm_parent_exit_watchdog_from_env, spawn_parent_exit_watchdog,
};
use workbench_core::replay::{ReplayScenario, generate_stress_sqlite_db};

use crate::bridge::CoreIngress;
use crate::config::{AutomationConfig, LaunchConfig, local_host_label};
use crate::theme::UiPreferences;

/// Live bootstrap context installed before `platform::run_app` enters the native event loop.
pub struct BootstrapContext {
    pub launch: LaunchConfig,
    pub automation: AutomationConfig,
    pub host_label: String,
    pub db_path: Option<PathBuf>,
    pub core: Option<Arc<CoreHandle>>,
}

/// Lightweight, cloneable view of bootstrap and `CoreRuntime` connection state for UI rendering.
#[derive(Debug, Clone, PartialEq)]
pub struct BootstrapSnapshot {
    pub host_label: String,
    pub width: f32,
    pub height: f32,
    pub chrome_mode: WindowChromeMode,
    pub initial_tab: RightPanelTab,
    pub sidebar_collapsed: bool,
    pub right_panel_override: Option<bool>,
    pub db_path: Option<PathBuf>,
    pub scenario: ReplayScenario,
    pub automation_disable_polling: bool,
    pub lifecycle_mode_explicit: bool,
    pub core_connected: bool,
    pub control_pipe_name: Option<String>,
}

impl BootstrapSnapshot {
    /// Fallback snapshot used when `App` is mounted directly in isolated component tests.
    pub fn fallback() -> Self {
        let launch = LaunchConfig::default();
        let automation = AutomationConfig::default();
        Self {
            host_label: local_host_label(),
            width: launch.width,
            height: launch.height,
            chrome_mode: launch.chrome_mode,
            initial_tab: launch.initial_tab,
            sidebar_collapsed: launch.sidebar_collapsed,
            right_panel_override: launch.right_panel_override,
            db_path: None,
            scenario: automation.scenario,
            automation_disable_polling: false,
            lifecycle_mode_explicit: launch.lifecycle_mode_explicit,
            core_connected: false,
            control_pipe_name: None,
        }
    }

    /// Human-readable runtime mode label.
    pub fn mode_label(&self) -> String {
        if let Some(ref db_path) = self.db_path {
            format!("SQLite 持久化 · {}", db_path.display())
        } else {
            format!("M0 零进程回放 · {:?}", self.scenario)
        }
    }

    /// Human-readable `CoreRuntime` connection status.
    pub fn connection_label(&self) -> &'static str {
        if self.core_connected {
            "CoreRuntime 已连接"
        } else if self.db_path.is_some() {
            "CoreRuntime 未就绪"
        } else {
            "离线回放模式（无后台 CoreRuntime）"
        }
    }
}

static BOOTSTRAP: Mutex<Option<BootstrapContext>> = Mutex::new(None);
static INITIAL_CORE_HANDOFF: Mutex<Option<Arc<CoreHandle>>> = Mutex::new(None);
static INITIAL_INGRESS_HANDOFF: Mutex<Option<CoreIngress>> = Mutex::new(None);

/// Arms parent-process exit watchdog in default `DesktopCoupled` lifecycle mode.
pub fn arm_parent_exit_watchdog(launch: &LaunchConfig) {
    if launch.lifecycle_mode == LifecycleMode::DesktopCoupled {
        if let Some(parent_pid) = launch.watch_parent_pid {
            let _ = spawn_parent_exit_watchdog(ParentWatchTarget::Pid(parent_pid), 1);
        } else {
            let _ = arm_parent_exit_watchdog_from_env(1);
        }
    }
}

/// Runs the M1 SQLite stress DB generator when `--stress-generate` or `--stress-generate-only`
/// is set. Returns `true` when the caller should exit immediately (`--stress-generate-only`).
pub fn maybe_run_stress_generator(automation: &AutomationConfig) -> bool {
    if !(automation.stress_generate || automation.stress_generate_only) {
        return false;
    }
    let db_path = automation
        .resolved_db_path()
        .expect("M1 stress generator requires a SQLite DB path");
    let report = generate_stress_sqlite_db(
        &db_path,
        automation.stress_threads,
        automation.stress_items_per_thread,
    )
    .expect("failed to generate M1 stress SQLite database");
    if automation.stress_generate_only {
        if let Some(ref out_path) = automation.stress_m1_out {
            if let Some(parent) = out_path.parent()
                && !parent.as_os_str().is_empty()
            {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::write(out_path, report.to_json_pretty())
                .expect("failed to write stress DB generation report");
        }
        return true;
    }
    false
}

/// Spawns the background `CoreRuntime` worker thread when running in SQLite persistence mode
/// using default [`UiPreferences`].
pub fn spawn_core_runtime(
    automation: &AutomationConfig,
) -> (Option<PathBuf>, Option<Arc<CoreHandle>>) {
    spawn_core_runtime_with_prefs(automation, &UiPreferences::default())
}

/// Spawns the background `CoreRuntime` worker thread with persisted [`UiPreferences`] applied
/// (syncing `watchdog_config()` and custom harness binary overrides; resolves `R-201` P2-6).
pub fn spawn_core_runtime_with_prefs(
    automation: &AutomationConfig,
    prefs: &UiPreferences,
) -> (Option<PathBuf>, Option<Arc<CoreHandle>>) {
    let resolved_db_path = automation.resolved_db_path();
    let core_handle = resolved_db_path.clone().map(|db_path| {
        let codex_override = automation
            .codex_path
            .clone()
            .or_else(|| prefs.codex_path.as_ref().map(PathBuf::from));
        let pi_override = automation
            .pi_path
            .clone()
            .or_else(|| prefs.pi_path.as_ref().map(PathBuf::from));
        let agy_override = automation
            .agy_path
            .clone()
            .or_else(|| prefs.agy_path.as_ref().map(PathBuf::from));

        let mut runtime_cfg = CoreRuntimeConfig::default()
            .with_codex_auto(codex_override)
            .with_pi_auto(pi_override)
            .with_agy_auto(agy_override)
            .with_watchdog_config(prefs.watchdog_config());
        // NSH Signal Store (WO-205) owns its sole lag-aware subscription via `subscribe_events`.
        runtime_cfg.primary_subscription = false;
        Arc::new(CoreRuntime::spawn_file(db_path, runtime_cfg))
    });
    (resolved_db_path, core_handle)
}

/// Installs the process-wide bootstrap context and immediately establishes the single explicit
/// [`CoreIngress`] event subscription before any startup commands are dispatched (`WO-200 §6.2`).
pub fn install_bootstrap(ctx: BootstrapContext) {
    let handoff = ctx.core.clone();
    let ingress = ctx
        .core
        .as_ref()
        .map(|h| CoreIngress::subscribe(Arc::clone(h)));
    *INITIAL_CORE_HANDOFF
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = handoff;
    *INITIAL_INGRESS_HANDOFF
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = ingress;
    *BOOTSTRAP.lock().unwrap_or_else(|e| e.into_inner()) = Some(ctx);
}

/// Claims the initial `Arc<CoreHandle>` once on the NSH engine thread.
/// Subsequent calls return `None`.
pub fn take_initial_core() -> Option<Arc<CoreHandle>> {
    INITIAL_CORE_HANDOFF
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
}

/// Claims the single pre-subscribed [`CoreIngress`] (`handle` + `EventSubscription`) once on
/// the NSH engine thread for `bridge::install_core_pump`. Subsequent calls return `None`.
pub fn take_initial_core_ingress() -> Option<CoreIngress> {
    let _ = INITIAL_CORE_HANDOFF
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    INITIAL_INGRESS_HANDOFF
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
}

/// Returns a cloned handle to the shared `CoreHandle` while the runtime is alive.
pub fn shared_core() -> Option<Arc<CoreHandle>> {
    BOOTSTRAP
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|ctx| ctx.core.clone())
}

/// Marks that the user explicitly changed `background_host_mode` at runtime so any initial
/// `--lifecycle-mode` CLI override no longer supersedes subsequent window reopens.
pub fn clear_cli_lifecycle_override() {
    let mut guard = BOOTSTRAP.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(ctx) = guard.as_mut() {
        ctx.launch.lifecycle_mode_explicit = false;
    }
}

/// Reads a snapshot of the installed bootstrap metadata and live `CoreRuntime` status.
pub fn bootstrap_snapshot() -> Option<BootstrapSnapshot> {
    let guard = BOOTSTRAP.lock().unwrap_or_else(|e| e.into_inner());
    let ctx = guard.as_ref()?;
    let core_connected = ctx.core.as_ref().is_some_and(|core| core.is_running());
    let control_pipe_name = ctx
        .core
        .as_ref()
        .and_then(|core| core.control_pipe_name().map(str::to_owned));
    Some(BootstrapSnapshot {
        host_label: ctx.host_label.clone(),
        width: ctx.launch.width,
        height: ctx.launch.height,
        chrome_mode: ctx.launch.chrome_mode,
        initial_tab: ctx.launch.initial_tab,
        sidebar_collapsed: ctx.launch.sidebar_collapsed,
        right_panel_override: ctx.launch.right_panel_override,
        db_path: ctx.db_path.clone(),
        scenario: ctx.automation.scenario,
        automation_disable_polling: ctx.automation.scenario_explicit
            || ctx.automation.replay_stream
            || ctx.automation.sample_memory_out.is_some()
            || ctx.automation.replay_bench_out.is_some()
            || ctx.automation.stress_m1_out.is_some(),
        lifecycle_mode_explicit: ctx.launch.lifecycle_mode_explicit,
        core_connected,
        control_pipe_name,
    })
}

/// Synchronously shuts down the installed `CoreRuntime` (if any) and clears bootstrap state.
///
/// Idempotent (`R-201` P2-1 / F-Stage1 §5):
/// - Returns `true` **only** when this call claims an installed active [`CoreHandle`] and
///   completes [`CoreHandle::shutdown_sync`] (stopping the background CoreRuntime worker thread);
/// - Returns `false` when **no** [`CoreHandle`] was installed (for example, offline M0 replay
///   mode without a SQLite DB) **or** when a prior call has already drained and shut down the
///   installed CoreRuntime. Callers verifying worker teardown should distinguish offline/no-DB
///   runs from live DB runs rather than treating `false` as a shutdown failure.
pub fn shutdown_core() -> bool {
    let _ = INITIAL_CORE_HANDOFF
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    let _ = INITIAL_INGRESS_HANDOFF
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    let core = BOOTSTRAP
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .and_then(|ctx| ctx.core);
    if let Some(core) = core {
        core.shutdown_sync();
        true
    } else {
        false
    }
}

#[cfg(test)]
pub(crate) fn test_bootstrap_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Convenience helper constructing a [`BootstrapContext`] from parsed configs and spawned core.
pub fn build_bootstrap_context(
    launch: LaunchConfig,
    automation: AutomationConfig,
    db_path: Option<PathBuf>,
    core: Option<Arc<CoreHandle>>,
) -> BootstrapContext {
    BootstrapContext {
        launch,
        automation,
        host_label: local_host_label(),
        db_path,
        core,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutdown_core_is_idempotent_with_live_in_memory_runtime() {
        let _guard = test_bootstrap_lock();
        let _ = shutdown_core();

        let mut runtime_cfg = CoreRuntimeConfig::default();
        runtime_cfg.primary_subscription = false;
        runtime_cfg.enable_control_pipe = false;
        let core = Arc::new(CoreRuntime::spawn_in_memory(runtime_cfg));
        assert!(core.is_running());

        let launch = LaunchConfig::default();
        let automation = AutomationConfig::default();
        install_bootstrap(build_bootstrap_context(
            launch,
            automation,
            Some(PathBuf::from(":memory:")),
            Some(Arc::clone(&core)),
        ));

        let snap = bootstrap_snapshot().expect("bootstrap snapshot should be installed");
        assert!(snap.core_connected);
        let ingress = take_initial_core_ingress();
        assert!(ingress.is_some());
        assert!(take_initial_core_ingress().is_none());
        assert!(take_initial_core().is_none());
        drop(ingress);

        assert!(
            shutdown_core(),
            "first shutdown should tear down CoreRuntime"
        );
        assert!(!core.is_running());
        assert!(bootstrap_snapshot().is_none());
        assert!(shared_core().is_none());
        assert!(
            !shutdown_core(),
            "repeated shutdown_core() calls must be idempotent no-ops"
        );
    }
}
