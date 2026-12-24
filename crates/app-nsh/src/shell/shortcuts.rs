//! Capture-phase single-point global shortcut guard, session tab shortcuts, `F6` landmark
//! cycling, and unfocused selection single-key commands (`A/layout/view.rs:213-301,421-450,1115-1185`,
//! `A/layout/compose.rs:4745-4790`).

use nsh_core::keymap::Modifiers;

use crate::theme::SessionNavMode;

use super::esc_stack::{BlockingModalState, has_blocking_modal_overlay};

/// 14-flag guard controlling global main-window shortcuts (`R-073 N1`, extended in `005` / F7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ShellShortcutGuard {
    pub is_composing: bool,
    pub slash_template_modal_open: bool,
    pub peer_manager_open: bool,
    pub dangerous_confirm_open: bool,
    pub palette_open: bool,
    pub annotation_popover_open: bool,
    pub rename_modal_open: bool,
    pub archive_confirm_open: bool,
    pub runtime_monitor_open: bool,
    pub import_sessions_open: bool,
    pub editing_user_message: bool,
    pub diff_editor_open: bool,
    pub scratchpad_conflict_open: bool,
    pub lightbox_open: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlobalShellShortcut {
    OpenSettings,
    ToggleCommandPalette,
    NewThread,
    OpenNewThreadMenu,
    OpenLocalWorkspace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlobalShortcutDecision {
    Trigger(GlobalShellShortcut),
    Blocked,
    Ignore,
}

/// Single authoritative capture-phase global shortcut resolver (`Ctrl+,`, `Ctrl+K`, `Ctrl+N`,
/// `Ctrl+Shift+N`, `Ctrl+O`; `Cmd` on macOS).
pub fn decide_global_shell_shortcut(
    key: &str,
    mods: &Modifiers,
    guard: ShellShortcutGuard,
) -> GlobalShortcutDecision {
    if guard.is_composing || mods.alt_graph {
        return GlobalShortcutDecision::Ignore;
    }
    let ctrl_only = (mods.ctrl || mods.cmd) && !mods.alt;
    if !ctrl_only {
        return GlobalShortcutDecision::Ignore;
    }

    let candidate = if !mods.shift && (key == "," || key.eq_ignore_ascii_case("comma")) {
        Some(GlobalShellShortcut::OpenSettings)
    } else if !mods.shift && key.eq_ignore_ascii_case("k") {
        Some(GlobalShellShortcut::ToggleCommandPalette)
    } else if !mods.shift && key.eq_ignore_ascii_case("n") {
        Some(GlobalShellShortcut::NewThread)
    } else if mods.shift && key.eq_ignore_ascii_case("n") {
        Some(GlobalShellShortcut::OpenNewThreadMenu)
    } else if !mods.shift && key.eq_ignore_ascii_case("o") {
        Some(GlobalShellShortcut::OpenLocalWorkspace)
    } else {
        None
    };

    let Some(shortcut) = candidate else {
        return GlobalShortcutDecision::Ignore;
    };

    let modal_or_overlay_blocked = guard.slash_template_modal_open
        || guard.peer_manager_open
        || guard.dangerous_confirm_open
        || guard.annotation_popover_open
        || guard.rename_modal_open
        || guard.archive_confirm_open
        || guard.runtime_monitor_open
        || guard.import_sessions_open
        || guard.editing_user_message
        || guard.diff_editor_open
        || guard.scratchpad_conflict_open
        || guard.lightbox_open;

    if modal_or_overlay_blocked {
        return GlobalShortcutDecision::Blocked;
    }

    if guard.palette_open
        && !matches!(
            shortcut,
            GlobalShellShortcut::ToggleCommandPalette | GlobalShellShortcut::OpenSettings
        )
    {
        return GlobalShortcutDecision::Blocked;
    }

    GlobalShortcutDecision::Trigger(shortcut)
}

/// Top session tab mode shortcuts (`WO-026`, `A/layout/compose.rs:4745-4790`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionTabShortcut {
    CycleNext,
    CyclePrev,
    JumpToIndex(usize),
    ReopenLastClosed,
}

/// Evaluates `Ctrl+Tab`, `Ctrl+Shift+Tab`, `Ctrl+1..9`, and `Ctrl+Shift+T` (the last requires
/// composer unfocused + non-empty closed-tabs stack so composer's Thinking picker stays intact).
#[allow(clippy::too_many_arguments)]
pub fn decide_session_tab_shortcut(
    key: &str,
    mods: &Modifiers,
    nav_mode: SessionNavMode,
    is_composing: bool,
    blocking_modal: BlockingModalState,
    editing_user_message: bool,
    diff_editor_open: bool,
    composer_focused: bool,
    has_closed_tabs: bool,
) -> Option<SessionTabShortcut> {
    if nav_mode != SessionNavMode::Tabs
        || is_composing
        || mods.alt_graph
        || has_blocking_modal_overlay(blocking_modal)
        || editing_user_message
        || diff_editor_open
        || !(mods.ctrl || mods.cmd)
        || mods.alt
    {
        return None;
    }

    if key.eq_ignore_ascii_case("tab") {
        return Some(if mods.shift {
            SessionTabShortcut::CyclePrev
        } else {
            SessionTabShortcut::CycleNext
        });
    }

    if !mods.shift && key.len() == 1 {
        let b = key.as_bytes()[0];
        if (b'1'..=b'9').contains(&b) {
            return Some(SessionTabShortcut::JumpToIndex((b - b'0') as usize));
        }
    }

    if mods.shift && key.eq_ignore_ascii_case("t") && has_closed_tabs && !composer_focused {
        return Some(SessionTabShortcut::ReopenLastClosed);
    }

    None
}

/// Shell focus landmarks cycled by `F6` / `Shift+F6` (`005` / F1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellFocusRegion {
    Topbar,
    Sidebar,
    Transcript,
    Composer,
    RightPanel,
}

/// Collects visible shell landmarks; omits `Transcript` in empty state because no transcript list
/// is mounted when `has_active_thread == false`.
pub fn collect_visible_f6_regions(
    sidebar_visible: bool,
    has_active_thread: bool,
    right_panel_visible: bool,
) -> Vec<ShellFocusRegion> {
    let mut regions = Vec::with_capacity(5);
    regions.push(ShellFocusRegion::Topbar);
    if sidebar_visible {
        regions.push(ShellFocusRegion::Sidebar);
    }
    if has_active_thread {
        regions.push(ShellFocusRegion::Transcript);
    }
    regions.push(ShellFocusRegion::Composer);
    if right_panel_visible {
        regions.push(ShellFocusRegion::RightPanel);
    }
    regions
}

/// Cycles to the next (or previous when `reverse == true`) visible [`ShellFocusRegion`].
pub fn cycle_f6_region(
    visible: &[ShellFocusRegion],
    current: Option<ShellFocusRegion>,
    reverse: bool,
) -> Option<ShellFocusRegion> {
    if visible.is_empty() {
        return None;
    }
    let idx = current
        .and_then(|c| visible.iter().position(|r| *r == c))
        .map(|pos| {
            if reverse {
                (pos + visible.len() - 1) % visible.len()
            } else {
                (pos + 1) % visible.len()
            }
        })
        .unwrap_or(if reverse { visible.len() - 1 } else { 0 });
    visible.get(idx).copied()
}

/// Unfocused selection quick actions (`A/layout/view.rs:1115-1185`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnfocusedSelectionKey {
    CopySelection,
    QuoteSelection,
    AnnotateSelection,
    SendSelectionToBtw,
}

/// Resolves `Ctrl+C` and bare `Q` / `A` / `B` when no text input is focused and a transcript
/// selection is active.
pub fn decide_unfocused_selection_key(
    key: &str,
    mods: &Modifiers,
    is_composing: bool,
    text_input_focused: bool,
    has_selection: bool,
    blocking_modal: BlockingModalState,
) -> Option<UnfocusedSelectionKey> {
    if is_composing
        || text_input_focused
        || !has_selection
        || mods.alt_graph
        || has_blocking_modal_overlay(blocking_modal)
    {
        return None;
    }
    if (mods.ctrl || mods.cmd) && !mods.alt && !mods.shift && key.eq_ignore_ascii_case("c") {
        return Some(UnfocusedSelectionKey::CopySelection);
    }
    if !mods.ctrl && !mods.cmd && !mods.alt && !mods.shift {
        if key.eq_ignore_ascii_case("q") {
            return Some(UnfocusedSelectionKey::QuoteSelection);
        }
        if key.eq_ignore_ascii_case("a") {
            return Some(UnfocusedSelectionKey::AnnotateSelection);
        }
        if key.eq_ignore_ascii_case("b") {
            return Some(UnfocusedSelectionKey::SendSelectionToBtw);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctrl() -> Modifiers {
        Modifiers {
            ctrl: true,
            ..Default::default()
        }
    }

    fn ctrl_shift() -> Modifiers {
        Modifiers {
            ctrl: true,
            shift: true,
            ..Default::default()
        }
    }

    #[test]
    fn twelve_item_shortcut_guard_blocks_and_allows_accurately() {
        let clear = ShellShortcutGuard::default();
        assert_eq!(
            decide_global_shell_shortcut(",", &ctrl(), clear),
            GlobalShortcutDecision::Trigger(GlobalShellShortcut::OpenSettings)
        );
        assert_eq!(
            decide_global_shell_shortcut("k", &ctrl(), clear),
            GlobalShortcutDecision::Trigger(GlobalShellShortcut::ToggleCommandPalette)
        );
        assert_eq!(
            decide_global_shell_shortcut("n", &ctrl(), clear),
            GlobalShortcutDecision::Trigger(GlobalShellShortcut::NewThread)
        );
        assert_eq!(
            decide_global_shell_shortcut("n", &ctrl_shift(), clear),
            GlobalShortcutDecision::Trigger(GlobalShellShortcut::OpenNewThreadMenu)
        );
        assert_eq!(
            decide_global_shell_shortcut("o", &ctrl(), clear),
            GlobalShortcutDecision::Trigger(GlobalShellShortcut::OpenLocalWorkspace)
        );

        // IME composing ignores completely.
        assert_eq!(
            decide_global_shell_shortcut(
                "k",
                &ctrl(),
                ShellShortcutGuard {
                    is_composing: true,
                    ..Default::default()
                }
            ),
            GlobalShortcutDecision::Ignore
        );

        // Palette open allows Ctrl+K and Ctrl+, while blocking Ctrl+N/Ctrl+O.
        let palette = ShellShortcutGuard {
            palette_open: true,
            ..Default::default()
        };
        assert_eq!(
            decide_global_shell_shortcut("k", &ctrl(), palette),
            GlobalShortcutDecision::Trigger(GlobalShellShortcut::ToggleCommandPalette)
        );
        assert_eq!(
            decide_global_shell_shortcut(",", &ctrl(), palette),
            GlobalShortcutDecision::Trigger(GlobalShellShortcut::OpenSettings)
        );
        assert_eq!(
            decide_global_shell_shortcut("n", &ctrl(), palette),
            GlobalShortcutDecision::Blocked
        );

        // All 10 modal/editor guards block every global shortcut.
        let blocking_guards = [
            ShellShortcutGuard {
                slash_template_modal_open: true,
                ..Default::default()
            },
            ShellShortcutGuard {
                peer_manager_open: true,
                ..Default::default()
            },
            ShellShortcutGuard {
                dangerous_confirm_open: true,
                ..Default::default()
            },
            ShellShortcutGuard {
                annotation_popover_open: true,
                ..Default::default()
            },
            ShellShortcutGuard {
                rename_modal_open: true,
                ..Default::default()
            },
            ShellShortcutGuard {
                archive_confirm_open: true,
                ..Default::default()
            },
            ShellShortcutGuard {
                runtime_monitor_open: true,
                ..Default::default()
            },
            ShellShortcutGuard {
                import_sessions_open: true,
                ..Default::default()
            },
            ShellShortcutGuard {
                editing_user_message: true,
                ..Default::default()
            },
            ShellShortcutGuard {
                diff_editor_open: true,
                ..Default::default()
            },
            ShellShortcutGuard {
                scratchpad_conflict_open: true,
                ..Default::default()
            },
            ShellShortcutGuard {
                lightbox_open: true,
                ..Default::default()
            },
        ];
        for (i, g) in blocking_guards.into_iter().enumerate() {
            assert_eq!(
                decide_global_shell_shortcut("k", &ctrl(), g),
                GlobalShortcutDecision::Blocked,
                "guard {i} must block Ctrl+K"
            );
        }
    }

    #[test]
    fn f6_region_cycle_excludes_transcript_in_empty_state() {
        let empty = collect_visible_f6_regions(true, false, false);
        assert_eq!(
            empty,
            vec![
                ShellFocusRegion::Topbar,
                ShellFocusRegion::Sidebar,
                ShellFocusRegion::Composer,
            ]
        );
        assert_eq!(
            cycle_f6_region(&empty, Some(ShellFocusRegion::Sidebar), false),
            Some(ShellFocusRegion::Composer)
        );
        assert_eq!(
            cycle_f6_region(&empty, Some(ShellFocusRegion::Topbar), true),
            Some(ShellFocusRegion::Composer)
        );

        let full = collect_visible_f6_regions(true, true, true);
        assert_eq!(full.len(), 5);
        assert_eq!(
            cycle_f6_region(&full, Some(ShellFocusRegion::Sidebar), false),
            Some(ShellFocusRegion::Transcript)
        );
    }

    #[test]
    fn session_tab_shortcuts_cover_tab_1_to_9_and_ctrl_shift_t_composer_guard() {
        let no_modal = BlockingModalState::default();
        assert_eq!(
            decide_session_tab_shortcut(
                "Tab",
                &ctrl(),
                SessionNavMode::Tabs,
                false,
                no_modal,
                false,
                false,
                false,
                true
            ),
            Some(SessionTabShortcut::CycleNext)
        );
        assert_eq!(
            decide_session_tab_shortcut(
                "Tab",
                &ctrl_shift(),
                SessionNavMode::Tabs,
                false,
                no_modal,
                false,
                false,
                false,
                true
            ),
            Some(SessionTabShortcut::CyclePrev)
        );
        for n in 1..=9usize {
            let k = n.to_string();
            assert_eq!(
                decide_session_tab_shortcut(
                    &k,
                    &ctrl(),
                    SessionNavMode::Tabs,
                    false,
                    no_modal,
                    false,
                    false,
                    false,
                    true
                ),
                Some(SessionTabShortcut::JumpToIndex(n))
            );
        }
        // Ctrl+Shift+T works when composer is unfocused and closed stack is non-empty.
        assert_eq!(
            decide_session_tab_shortcut(
                "t",
                &ctrl_shift(),
                SessionNavMode::Tabs,
                false,
                no_modal,
                false,
                false,
                false,
                true
            ),
            Some(SessionTabShortcut::ReopenLastClosed)
        );
        // Blocked when composer is focused (preserves composer's Thinking picker).
        assert_eq!(
            decide_session_tab_shortcut(
                "t",
                &ctrl_shift(),
                SessionNavMode::Tabs,
                false,
                no_modal,
                false,
                false,
                true,
                true
            ),
            None
        );
        // Disabled in Sidebar mode.
        assert_eq!(
            decide_session_tab_shortcut(
                "1",
                &ctrl(),
                SessionNavMode::Sidebar,
                false,
                no_modal,
                false,
                false,
                false,
                true
            ),
            None
        );
    }
}
