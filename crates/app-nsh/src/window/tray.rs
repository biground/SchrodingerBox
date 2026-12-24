//! System tray state machine, dynamic tooltip, command channel, and NSH native `desktop::Tray`
//! builders (`nsh_core::desktop::Tray` & `nsh_core::element::desktop::Tray`).
//!
//! Strictly aligned with WO-200 §1.4 and `crates/app/src/window/tray.rs:21-27,135-182`:
//! - 1001: 打开薛定谔的魔盒 (`TrayCommand::OpenWorkbench`)
//! - 1002: 关闭后台被控模式 / 开启后台被控模式 (`TrayCommand::ToggleBackgroundHostMode`)
//! - 1003: 彻底退出 (`TrayCommand::QuitCompletely`, preceded by a separator)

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

/// Menu command ID: restore or reopen the main workbench window (`crates/app/src/window/tray.rs`).
pub const MENU_ID_OPEN_WORKBENCH: u32 = 1001;
/// Menu command ID: toggle `background_host_mode` (`crates/app/src/window/tray.rs`).
pub const MENU_ID_TOGGLE_BACKGROUND_MODE: u32 = 1002;
/// Menu command ID: remove tray icon, shut down `CoreRuntime`, and quit completely (`crates/app/src/window/tray.rs`).
pub const MENU_ID_QUIT_COMPLETELY: u32 = 1003;
/// Primary tray icon click action ID (restores/focuses the main window).
pub const TRAY_CLICK_RESTORE_ID: u32 = 1099;

/// Logical commands emitted by the system tray back into the NSH shell (`M5-05` / WO-200 §1.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    /// Restore or reopen the main workbench window (1001 / primary activation).
    OpenWorkbench,
    /// Toggle `background_host_mode` (1002).
    ToggleBackgroundHostMode,
    /// Remove tray icon, shut down `CoreRuntime`, and quit completely (1003).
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

/// Builds the fixed three-item system tray context menu specification (`M5-05` / WO-200 §1.4):
/// 1. `1001`: 「打开薛定谔的魔盒」
/// 2. `1002`: 「关闭后台被控模式」 / 「开启后台被控模式」
/// 3. `1003`: 「彻底退出」 (preceded by a separator)
pub fn build_tray_menu_items(background_host_mode: bool) -> [TrayMenuItemSpec; 3] {
    let toggle_label = if background_host_mode {
        "关闭后台被控模式"
    } else {
        "开启后台被控模式"
    };
    [
        TrayMenuItemSpec {
            id: MENU_ID_OPEN_WORKBENCH,
            label: "打开薛定谔的魔盒",
            separator_before: false,
        },
        TrayMenuItemSpec {
            id: MENU_ID_TOGGLE_BACKGROUND_MODE,
            label: toggle_label,
            separator_before: false,
        },
        TrayMenuItemSpec {
            id: MENU_ID_QUIT_COMPLETELY,
            label: "彻底退出",
            separator_before: true,
        },
    ]
}

/// Maps a tray menu command ID to a [`TrayCommand`].
pub const fn map_menu_command_id(id: u32) -> Option<TrayCommand> {
    match id {
        MENU_ID_OPEN_WORKBENCH | TRAY_CLICK_RESTORE_ID => Some(TrayCommand::OpenWorkbench),
        MENU_ID_TOGGLE_BACKGROUND_MODE => Some(TrayCommand::ToggleBackgroundHostMode),
        MENU_ID_QUIT_COMPLETELY => Some(TrayCommand::QuitCompletely),
        _ => None,
    }
}

/// Pure function building NSH's native [`nsh_core::desktop::Tray`] descriptor with dynamic
/// tooltip, 3 fixed business menu items (1001/1002/1003 + separator), and primary-click restore ID.
pub fn build_nsh_tray_descriptor(
    lifecycle_mode: LifecycleMode,
    hidden_to_tray: bool,
) -> DesktopTray {
    let background_host_mode = lifecycle_mode == LifecycleMode::BackgroundHost;
    let specs = build_tray_menu_items(background_host_mode);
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
/// primary-click restore and the 3 fixed business menu actions (1001/1002/1003) into `command_tx`.
pub fn build_nsh_tray(
    lifecycle_mode: LifecycleMode,
    hidden_to_tray: bool,
    command_tx: flume::Sender<TrayCommand>,
) -> ElementTray {
    let background_host_mode = lifecycle_mode == LifecycleMode::BackgroundHost;
    let specs = build_tray_menu_items(background_host_mode);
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

        let enabled_items = build_tray_menu_items(true);
        assert_eq!(enabled_items[0].id, MENU_ID_OPEN_WORKBENCH);
        assert_eq!(enabled_items[0].id, 1001);
        assert_eq!(enabled_items[0].label, "打开薛定谔的魔盒");
        assert!(!enabled_items[0].separator_before);
        assert_eq!(enabled_items[1].id, MENU_ID_TOGGLE_BACKGROUND_MODE);
        assert_eq!(enabled_items[1].id, 1002);
        assert_eq!(enabled_items[1].label, "关闭后台被控模式");
        assert!(!enabled_items[1].separator_before);
        assert_eq!(enabled_items[2].id, MENU_ID_QUIT_COMPLETELY);
        assert_eq!(enabled_items[2].id, 1003);
        assert_eq!(enabled_items[2].label, "彻底退出");
        assert!(enabled_items[2].separator_before);

        let disabled_items = build_tray_menu_items(false);
        assert_eq!(disabled_items[1].label, "开启后台被控模式");

        let descriptor = build_nsh_tray_descriptor(LifecycleMode::BackgroundHost, true);
        assert_eq!(
            descriptor.tooltip,
            "薛定谔的魔盒 · 后台被控运行中（主窗已隐藏）"
        );
        assert_eq!(descriptor.click, TRAY_CLICK_RESTORE_ID);
        // 3 fixed actions + 1 separator before quit
        assert_eq!(descriptor.menu.len(), 4);
        assert!(matches!(descriptor.menu[2], DesktopMenuItem::Separator));
        assert_eq!(
            map_menu_command_id(MENU_ID_OPEN_WORKBENCH),
            Some(TrayCommand::OpenWorkbench)
        );
        assert_eq!(
            map_menu_command_id(TRAY_CLICK_RESTORE_ID),
            Some(TrayCommand::OpenWorkbench)
        );
        assert_eq!(
            map_menu_command_id(MENU_ID_TOGGLE_BACKGROUND_MODE),
            Some(TrayCommand::ToggleBackgroundHostMode)
        );
        assert_eq!(
            map_menu_command_id(MENU_ID_QUIT_COMPLETELY),
            Some(TrayCommand::QuitCompletely)
        );
        assert_eq!(map_menu_command_id(1004), None);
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
