//! System tray state machine, dynamic tooltip, command channel, and NSH native `desktop::Tray`
//! builders (`nsh_core::desktop::Tray` & `nsh_core::element::desktop::Tray`).
//!
//! Uses NSH's built-in cross-platform system tray (`set_tray`) instead of maintaining a raw Win32
//! hidden HWND message loop, while preserving all menu IDs, tooltips, state transitions, and
//! primary-click restore semantics.

use std::sync::Arc;

use nsh_core::desktop::{MenuAction, MenuItem as DesktopMenuItem, Tray as DesktopTray};
use nsh_core::element::desktop::{
    MenuItem as ElementMenuItem, Tray as ElementTray, set_tray, tray as nsh_tray,
};
use nsh_core::element::try_os;
use nsh_core::keymap::When;
use workbench_core::process::LifecycleMode;

/// Bounded command channel capacity from system tray callbacks into the app state loop (`M5-05`).
pub const TRAY_COMMAND_CHANNEL_CAPACITY: usize = 16;

/// Menu command ID: restore/toggle main workbench window.
pub const MENU_ID_OPEN_WORKBENCH: u32 = 1001;
/// Menu command ID: toggle `background_host_mode`.
pub const MENU_ID_TOGGLE_BACKGROUND_MODE: u32 = 1002;
/// Menu command ID: open independent Settings window.
pub const MENU_ID_OPEN_SETTINGS: u32 = 1003;
/// Menu command ID: quit SchrodingerBox completely.
pub const MENU_ID_QUIT_COMPLETELY: u32 = 1004;
/// Primary tray icon click action ID (restores/focuses the main window).
pub const TRAY_CLICK_RESTORE_ID: u32 = 1099;

/// Logical commands emitted by the system tray back into the NSH shell (`M5-05`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    /// Restore / focus the main workbench window (primary click / double-click restore).
    OpenWorkbench,
    /// Toggle main window visibility (show when hidden, hide when visible).
    ToggleMainWindow,
    /// Open or focus the independent Settings window.
    OpenSettings,
    /// Toggle `background_host_mode`.
    ToggleBackgroundHostMode,
    /// Remove tray icon, shut down `CoreRuntime`, and quit completely.
    QuitCompletely,
}

/// Declarative menu item entry rendered inside the system tray context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayMenuItemSpec {
    pub id: u32,
    pub label: &'static str,
    pub separator_before: bool,
}

/// Pure tray registration state machine deriving exact Register / UpdateTooltip / Remove
/// transitions and preventing redundant platform calls or ghost icons.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrayIconState {
    registered: bool,
    lifecycle_mode: LifecycleMode,
    hidden_to_tray: bool,
    tooltip: String,
}

/// Action required to synchronize OS tray state with [`TrayIconState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TraySyncOp {
    NoOp,
    Register { tooltip: String },
    UpdateTooltip { tooltip: String },
    Remove,
}

impl TrayIconState {
    pub const fn is_registered(&self) -> bool {
        self.registered
    }

    pub fn tooltip(&self) -> &str {
        &self.tooltip
    }

    /// Reconciles desired `(lifecycle_mode, hidden_to_tray)` and returns the exact tray op.
    pub fn sync(&mut self, lifecycle_mode: LifecycleMode, hidden_to_tray: bool) -> TraySyncOp {
        self.lifecycle_mode = lifecycle_mode;
        self.hidden_to_tray = hidden_to_tray;

        if lifecycle_mode != LifecycleMode::BackgroundHost {
            if self.registered {
                self.registered = false;
                self.tooltip.clear();
                return TraySyncOp::Remove;
            }
            return TraySyncOp::NoOp;
        }

        let next_tooltip = build_tray_tooltip(lifecycle_mode, hidden_to_tray);
        if !self.registered {
            self.registered = true;
            self.tooltip = next_tooltip.clone();
            TraySyncOp::Register {
                tooltip: next_tooltip,
            }
        } else if self.tooltip != next_tooltip {
            self.tooltip = next_tooltip.clone();
            TraySyncOp::UpdateTooltip {
                tooltip: next_tooltip,
            }
        } else {
            TraySyncOp::NoOp
        }
    }

    /// Idempotent forced teardown used during explicit quit / app shutdown.
    pub fn force_remove(&mut self) -> TraySyncOp {
        self.lifecycle_mode = LifecycleMode::DesktopCoupled;
        if self.registered {
            self.registered = false;
            self.tooltip.clear();
            TraySyncOp::Remove
        } else {
            TraySyncOp::NoOp
        }
    }
}

/// Formats the dynamic system tray hover tooltip (`M5-05`).
pub fn build_tray_tooltip(lifecycle_mode: LifecycleMode, hidden_to_tray: bool) -> String {
    match (lifecycle_mode, hidden_to_tray) {
        (LifecycleMode::DesktopCoupled, _) => "薛定谔的魔盒".to_string(),
        (LifecycleMode::BackgroundHost, true) => {
            "薛定谔的魔盒 · 后台被控运行中（主窗已隐藏）".to_string()
        }
        (LifecycleMode::BackgroundHost, false) => "薛定谔的魔盒 · 后台被控运行中".to_string(),
    }
}

/// Builds the 3 standard system tray menu items:
/// 1. 显示/隐藏主窗 (`MENU_ID_OPEN_WORKBENCH`)
/// 2. 打开设置 (`MENU_ID_OPEN_SETTINGS`)
/// 3. 退出薛定谔的魔盒 (`MENU_ID_QUIT_COMPLETELY`, preceded by a separator)
pub fn build_tray_menu_items(hidden_to_tray: bool) -> [TrayMenuItemSpec; 3] {
    let toggle_window_label = if hidden_to_tray {
        "显示主窗口"
    } else {
        "隐藏主窗口"
    };
    [
        TrayMenuItemSpec {
            id: MENU_ID_OPEN_WORKBENCH,
            label: toggle_window_label,
            separator_before: false,
        },
        TrayMenuItemSpec {
            id: MENU_ID_OPEN_SETTINGS,
            label: "打开设置",
            separator_before: false,
        },
        TrayMenuItemSpec {
            id: MENU_ID_QUIT_COMPLETELY,
            label: "退出薛定谔的魔盒",
            separator_before: true,
        },
    ]
}

/// Maps a tray menu command ID to a [`TrayCommand`].
pub const fn map_menu_command_id(id: u32) -> Option<TrayCommand> {
    match id {
        MENU_ID_OPEN_WORKBENCH => Some(TrayCommand::ToggleMainWindow),
        MENU_ID_TOGGLE_BACKGROUND_MODE => Some(TrayCommand::ToggleBackgroundHostMode),
        MENU_ID_OPEN_SETTINGS => Some(TrayCommand::OpenSettings),
        MENU_ID_QUIT_COMPLETELY => Some(TrayCommand::QuitCompletely),
        TRAY_CLICK_RESTORE_ID => Some(TrayCommand::OpenWorkbench),
        _ => None,
    }
}

/// Pure function building NSH's native [`nsh_core::desktop::Tray`] descriptor with dynamic
/// tooltip, 3 standard menu items (plus separator), and primary-click restore ID.
pub fn build_nsh_tray_descriptor(
    lifecycle_mode: LifecycleMode,
    hidden_to_tray: bool,
) -> DesktopTray {
    let specs = build_tray_menu_items(hidden_to_tray);
    let mut items = Vec::with_capacity(4);
    for spec in specs {
        if spec.separator_before {
            items.push(DesktopMenuItem::Separator);
        }
        items.push(DesktopMenuItem::Action(MenuAction {
            id: spec.id,
            label: spec.label.to_owned(),
            shortcut: None,
            enabled: true,
            checked: None,
            role: None,
            when: When::Always,
            icon: None,
            symbol: None,
            destructive: false,
            subtitle: None,
        }));
    }

    let mut descriptor = DesktopTray::default();
    descriptor.tooltip = build_tray_tooltip(lifecycle_mode, hidden_to_tray);
    descriptor.menu = Arc::from(items);
    descriptor.click = TRAY_CLICK_RESTORE_ID;
    descriptor
}

/// Builds an NSH reactive [`nsh_core::element::desktop::Tray`] ready for [`set_tray`], wiring
/// primary-click restore and all 3 standard menu actions into `command_tx`.
pub fn build_nsh_tray(
    lifecycle_mode: LifecycleMode,
    hidden_to_tray: bool,
    command_tx: flume::Sender<TrayCommand>,
) -> ElementTray {
    let specs = build_tray_menu_items(hidden_to_tray);
    let mut menu_items = Vec::with_capacity(4);
    for spec in specs {
        if spec.separator_before {
            menu_items.push(ElementMenuItem::separator());
        }
        let tx = command_tx.clone();
        let cmd = map_menu_command_id(spec.id);
        let item = ElementMenuItem::new(spec.label).on_select(move || {
            if let Some(cmd) = cmd {
                let _ = tx.try_send(cmd);
            }
        });
        menu_items.push(item);
    }

    let click_tx = command_tx;
    nsh_tray()
        .tooltip(build_tray_tooltip(lifecycle_mode, hidden_to_tray))
        .menu(menu_items)
        .on_click(move |_| {
            let _ = click_tx.try_send(TrayCommand::OpenWorkbench);
        })
}

/// Synchronizes NSH's system tray icon (`set_tray`) when inside a live desktop NSH engine.
///
/// In `DesktopCoupled` mode, removes any active tray icon (`set_tray(None)`); in
/// `BackgroundHost` mode, registers or updates the tray icon with the current tooltip and menu.
pub fn sync_nsh_tray(
    lifecycle_mode: LifecycleMode,
    hidden_to_tray: bool,
    command_tx: flume::Sender<TrayCommand>,
) {
    if try_os().is_none() {
        return;
    }
    if lifecycle_mode == LifecycleMode::BackgroundHost {
        set_tray(build_nsh_tray(lifecycle_mode, hidden_to_tray, command_tx));
    } else {
        set_tray(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_tooltip_menu_items_and_nsh_descriptor_match_spec() {
        assert_eq!(
            build_tray_tooltip(LifecycleMode::DesktopCoupled, false),
            "薛定谔的魔盒"
        );
        assert_eq!(
            build_tray_tooltip(LifecycleMode::BackgroundHost, false),
            "薛定谔的魔盒 · 后台被控运行中"
        );
        assert_eq!(
            build_tray_tooltip(LifecycleMode::BackgroundHost, true),
            "薛定谔的魔盒 · 后台被控运行中（主窗已隐藏）"
        );

        let visible_items = build_tray_menu_items(false);
        assert_eq!(visible_items[0].id, MENU_ID_OPEN_WORKBENCH);
        assert_eq!(visible_items[0].label, "隐藏主窗口");
        assert_eq!(visible_items[1].id, MENU_ID_OPEN_SETTINGS);
        assert_eq!(visible_items[1].label, "打开设置");
        assert_eq!(visible_items[2].id, MENU_ID_QUIT_COMPLETELY);
        assert_eq!(visible_items[2].label, "退出薛定谔的魔盒");
        assert!(visible_items[2].separator_before);

        let hidden_items = build_tray_menu_items(true);
        assert_eq!(hidden_items[0].label, "显示主窗口");

        let descriptor = build_nsh_tray_descriptor(LifecycleMode::BackgroundHost, true);
        assert_eq!(
            descriptor.tooltip,
            "薛定谔的魔盒 · 后台被控运行中（主窗已隐藏）"
        );
        assert_eq!(descriptor.click, TRAY_CLICK_RESTORE_ID);
        // 3 actions + 1 separator before quit
        assert_eq!(descriptor.menu.len(), 4);
        assert!(matches!(descriptor.menu[2], DesktopMenuItem::Separator));
        assert_eq!(
            map_menu_command_id(TRAY_CLICK_RESTORE_ID),
            Some(TrayCommand::OpenWorkbench)
        );
        assert_eq!(
            map_menu_command_id(MENU_ID_OPEN_SETTINGS),
            Some(TrayCommand::OpenSettings)
        );
        assert_eq!(
            map_menu_command_id(MENU_ID_QUIT_COMPLETELY),
            Some(TrayCommand::QuitCompletely)
        );
    }

    #[test]
    fn tray_icon_state_machine_registers_updates_and_removes_idempotently() {
        let mut state = TrayIconState::default();
        assert!(!state.is_registered());
        assert_eq!(
            state.sync(LifecycleMode::DesktopCoupled, false),
            TraySyncOp::NoOp
        );

        assert_eq!(
            state.sync(LifecycleMode::BackgroundHost, false),
            TraySyncOp::Register {
                tooltip: "薛定谔的魔盒 · 后台被控运行中".into(),
            }
        );
        assert!(state.is_registered());
        assert_eq!(
            state.sync(LifecycleMode::BackgroundHost, false),
            TraySyncOp::NoOp
        );

        assert_eq!(
            state.sync(LifecycleMode::BackgroundHost, true),
            TraySyncOp::UpdateTooltip {
                tooltip: "薛定谔的魔盒 · 后台被控运行中（主窗已隐藏）".into(),
            }
        );

        assert_eq!(
            state.sync(LifecycleMode::DesktopCoupled, false),
            TraySyncOp::Remove
        );
        assert!(!state.is_registered());
        assert_eq!(state.force_remove(), TraySyncOp::NoOp);
    }
}
