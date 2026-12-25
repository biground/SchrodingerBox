//! macOS AppKit shortcut adaptation (`Cmd` vs `Ctrl`), Dock reopen behavior, and last-window-closed
//! lifecycle policy (`WO-216`, `R2-01`).

use nsh_core::desktop::QuitMode;
use nsh_core::element::desktop::on_reopen;
use nsh_core::element::try_os;
use nsh_core::keymap::Modifiers;
use workbench_core::process::LifecycleMode;

use crate::contracts::FeatureCtx;
use crate::store::UiStore;
use crate::window::{DualWindowClosePlan, plan_dual_window_close, quit_mode_for_lifecycle};

/// Primary desktop command modifier polarity (`Cmd` on macOS, `Ctrl` on Windows/Linux).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PrimaryModifier {
    Cmd,
    Ctrl,
}

impl PrimaryModifier {
    pub const fn for_target(is_macos: bool) -> Self {
        if is_macos { Self::Cmd } else { Self::Ctrl }
    }

    pub const fn current() -> Self {
        Self::for_target(cfg!(target_os = "macos"))
    }
}

/// Builds a [`Modifiers`] value with ONLY the platform's primary shortcut modifier active
/// (`Cmd` on macOS, `Ctrl` on Windows/Linux).
pub const fn primary_shortcut_modifiers(is_macos: bool, shift: bool, alt: bool) -> Modifiers {
    Modifiers {
        ctrl: !is_macos,
        alt,
        shift,
        cmd: is_macos,
        alt_graph: false,
    }
}

/// Returns `true` when `mods` matches the platform's primary shortcut modifier (`Cmd` without
/// `Ctrl`/`Alt` on macOS; `Ctrl` without `Cmd`/`Alt` on Windows/Linux).
///
/// Prevents macOS `Ctrl+<key>` Unix/Emacs editing shortcuts (such as `Ctrl+K` kill-to-EOL,
/// `Ctrl+N` next-line, `Ctrl+A`/`Ctrl+E`) from colliding with `Cmd+K` / `Cmd+N` workbench
/// shortcuts when evaluated with strict platform polarity.
pub const fn is_primary_shortcut_modifier(mods: &Modifiers, is_macos: bool) -> bool {
    if mods.alt || mods.alt_graph {
        return false;
    }
    if is_macos {
        mods.cmd && !mods.ctrl
    } else {
        mods.ctrl && !mods.cmd
    }
}

/// Formats a user-facing shortcut keycap hint using native macOS symbols (`⌘`, `⇧`, `⌥`, `⌃`)
/// vs Windows/Linux labels (`Ctrl+`, `Shift+`, `Alt+`).
pub fn format_shortcut_hint(is_macos: bool, shift: bool, alt: bool, key: &str) -> String {
    if is_macos {
        let mut out = String::new();
        if alt {
            out.push('⌥');
        }
        if shift {
            out.push('⇧');
        }
        out.push('⌘');
        out.push_str(&key.to_ascii_uppercase());
        out
    } else {
        let mut parts = vec!["Ctrl"];
        if alt {
            parts.push("Alt");
        }
        if shift {
            parts.push("Shift");
        }
        let upper = key.to_ascii_uppercase();
        format!("{}+{}", parts.join("+"), upper)
    }
}

/// Pure decision for a macOS Dock icon click or Finder reopen event (`Application.on("reopen")`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacOsDockReopenPlan {
    /// Graceful shutdown is already in progress; ignore reopen so teardown completes once.
    IgnoreShuttingDown,
    /// Main workbench window is currently hidden (e.g. background mode); restore, show, and focus it
    /// without auto-reopening the secondary Settings window.
    RestoreHiddenMain { reopen_settings: bool },
    /// Main workbench window was closed while the app remained alive in the Dock; reopen and focus
    /// it without auto-reopening the secondary Settings window.
    ReopenClosedMain { reopen_settings: bool },
    /// Main workbench window is already open and visible; simply bring it to front/focus.
    FocusExistingMain,
}

/// Evaluates how macOS Dock / Finder reopen should act given current window & shutdown flags.
pub const fn plan_macos_dock_reopen(
    workbench_open: bool,
    main_window_hidden: bool,
    shutdown_closing: bool,
) -> MacOsDockReopenPlan {
    if shutdown_closing {
        return MacOsDockReopenPlan::IgnoreShuttingDown;
    }
    if !workbench_open {
        return MacOsDockReopenPlan::ReopenClosedMain {
            reopen_settings: false,
        };
    }
    if main_window_hidden {
        return MacOsDockReopenPlan::RestoreHiddenMain {
            reopen_settings: false,
        };
    }
    MacOsDockReopenPlan::FocusExistingMain
}

/// Evaluated macOS last-window-closed policy preserving `R2-01` (`QuitMode::Explicit`) so the
/// root always flushes drafts and shuts down `CoreRuntime` cleanly before any `Quit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MacOsLastWindowPolicy {
    pub quit_mode: QuitMode,
    pub stay_resident_in_dock: bool,
    pub close_plan: DualWindowClosePlan,
}

/// Computes macOS last-window-closed behavior for closing the main workbench window.
///
/// - Under `BackgroundHost` without explicit `Cmd+Q`: stays resident in the Dock & tray, flushes
///   drafts, closes any open Settings window, and does NOT quit.
/// - Under `DesktopCoupled` (or explicit `Cmd+Q`): stays under `QuitMode::Explicit` so NSH never
///   auto-quits ahead of async draft confirmation, then drives the root graceful-exit path.
pub const fn plan_macos_last_window_close(
    lifecycle_mode: LifecycleMode,
    has_settings_open: bool,
    explicit_cmd_q: bool,
) -> MacOsLastWindowPolicy {
    let background_host_mode = matches!(lifecycle_mode, LifecycleMode::BackgroundHost);
    let settings_id = if has_settings_open { Some(2) } else { None };
    let close_plan = plan_dual_window_close(
        Some(1),
        settings_id,
        1,
        background_host_mode,
        explicit_cmd_q,
    );
    MacOsLastWindowPolicy {
        quit_mode: quit_mode_for_lifecycle(lifecycle_mode),
        stay_resident_in_dock: background_host_mode && !explicit_cmd_q,
        close_plan,
    }
}

/// Applies a macOS Dock / Finder reopen directly against [`UiStore`], returning `true` when the
/// main workbench window was restored, reopened, or focused.
pub fn handle_dock_reopen(store: &UiStore) -> bool {
    let plan = plan_macos_dock_reopen(
        store.signals.workbench_open.get_untracked(),
        store.signals.main_window_hidden.get_untracked(),
        store.signals.shutdown_closing.get_untracked(),
    );
    match plan {
        MacOsDockReopenPlan::IgnoreShuttingDown => false,
        MacOsDockReopenPlan::ReopenClosedMain { .. }
        | MacOsDockReopenPlan::RestoreHiddenMain { .. } => {
            store.signals.main_window_hidden.set(false);
            store.signals.workbench_open.set(true);
            let restore = store.restore_workbench_hook.borrow().clone();
            if let Some(cb) = restore {
                cb();
            }
            true
        }
        MacOsDockReopenPlan::FocusExistingMain => {
            let restore = store.restore_workbench_hook.borrow().clone();
            if let Some(cb) = restore {
                cb();
            }
            true
        }
    }
}

/// Installs the live macOS `Application.on("reopen")` Dock reopen hook when running on macOS
/// inside a live NSH desktop engine.
pub fn install_reopen_hook(cx: &FeatureCtx) {
    if !cfg!(target_os = "macos") || try_os().is_none() {
        return;
    }
    let store = std::rc::Rc::downgrade(&cx.store);
    on_reopen(move || {
        if let Some(store) = store.upgrade() {
            let _ = handle_dock_reopen(&store);
        }
    });
}
