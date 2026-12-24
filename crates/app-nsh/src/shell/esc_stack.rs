//! Strict unified `Esc` priority stack and 11-layer blocking modal overlay resolver
//! (`A/layout/view.rs:308-412,574-586`, `F7`).

/// Strict Apple HIG `Esc` priority layers in the main workbench window (`V4-07`, `F7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MainWindowEscAction {
    PassThroughIme,
    CloseLightbox,
    CloseScratchpadConflict,
    CloseImportSessionsModal,
    CloseCommandPalette,
    DismissMentionMenu,
    DismissSlashMenu,
    DismissHeaderMoreMenu,
    DismissWorkspaceQuickMenu,
    DismissNewThreadMenu,
    DismissAddWorkspaceMenu,
    DismissWorkspaceContextMenu,
    DismissThreadContextMenu,
    DismissComposerMenu,
    CancelDangerousConfirm,
    CloseSlashTemplateModal,
    ClosePeerManagerModal,
    DismissAnnotationPopover,
    CloseResponsiveDrawer,
    CloseNarrowSidebarDrawer,
    DismissToast,
    ClearTextSelection,
    None,
}

/// Consolidated boolean flags governing [`decide_main_window_esc_from_state`] (`F7`: includes
/// `lightbox_open`, `scratchpad_conflict_open`, and `import_sessions_open` in unified priority).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EscStackState {
    pub is_composing: bool,
    pub lightbox_open: bool,
    pub scratchpad_conflict_open: bool,
    pub import_sessions_open: bool,
    pub palette_open: bool,
    pub mention_menu_open: bool,
    pub slash_menu_open: bool,
    pub header_more_menu_open: bool,
    pub workspace_quick_menu_open: bool,
    pub new_thread_menu_open: bool,
    pub add_workspace_menu_open: bool,
    pub workspace_context_menu_open: bool,
    pub thread_context_menu_open: bool,
    pub composer_menu_open: bool,
    pub dangerous_confirm_open: bool,
    pub slash_template_modal_open: bool,
    pub peer_manager_open: bool,
    pub annotation_popover_open: bool,
    pub drawer_open: bool,
    pub narrow_sidebar_drawer_open: bool,
    pub toast_visible: bool,
    pub has_clearable_selection: bool,
}

/// Evaluates the unified `Esc` priority stack from an [`EscStackState`] (`F7`: closes strictly
/// the topmost active overlay layer per Esc press).
pub const fn decide_main_window_esc_from_state(state: EscStackState) -> MainWindowEscAction {
    if state.is_composing {
        return MainWindowEscAction::PassThroughIme;
    }
    if state.lightbox_open {
        return MainWindowEscAction::CloseLightbox;
    }
    if state.scratchpad_conflict_open {
        return MainWindowEscAction::CloseScratchpadConflict;
    }
    if state.import_sessions_open {
        return MainWindowEscAction::CloseImportSessionsModal;
    }
    let base = decide_main_window_esc_action(
        false,
        state.palette_open,
        state.mention_menu_open,
        state.slash_menu_open,
        state.header_more_menu_open,
        state.workspace_quick_menu_open,
        state.new_thread_menu_open,
        state.add_workspace_menu_open,
        state.workspace_context_menu_open,
        state.thread_context_menu_open,
        state.composer_menu_open,
        state.dangerous_confirm_open,
        state.slash_template_modal_open,
        state.peer_manager_open,
        state.annotation_popover_open,
        state.drawer_open,
        state.toast_visible,
        state.has_clearable_selection,
    );
    if state.narrow_sidebar_drawer_open
        && matches!(
            base,
            MainWindowEscAction::DismissToast
                | MainWindowEscAction::ClearTextSelection
                | MainWindowEscAction::None
        )
    {
        return MainWindowEscAction::CloseNarrowSidebarDrawer;
    }
    base
}

/// Exact 1:1 port of the 18-layer `decide_main_window_esc_action` priority stack.
#[allow(clippy::too_many_arguments, clippy::fn_params_excessive_bools)]
pub const fn decide_main_window_esc_action(
    is_composing: bool,
    palette_open: bool,
    mention_menu_open: bool,
    slash_menu_open: bool,
    header_more_menu_open: bool,
    workspace_quick_menu_open: bool,
    new_thread_menu_open: bool,
    add_workspace_menu_open: bool,
    workspace_context_menu_open: bool,
    thread_context_menu_open: bool,
    composer_menu_open: bool,
    dangerous_confirm_open: bool,
    slash_template_modal_open: bool,
    peer_manager_open: bool,
    annotation_popover_open: bool,
    drawer_open: bool,
    toast_visible: bool,
    has_clearable_selection: bool,
) -> MainWindowEscAction {
    if is_composing {
        return MainWindowEscAction::PassThroughIme;
    }
    if palette_open {
        return MainWindowEscAction::CloseCommandPalette;
    }
    if mention_menu_open {
        return MainWindowEscAction::DismissMentionMenu;
    }
    if slash_menu_open {
        return MainWindowEscAction::DismissSlashMenu;
    }
    if header_more_menu_open {
        return MainWindowEscAction::DismissHeaderMoreMenu;
    }
    if workspace_quick_menu_open {
        return MainWindowEscAction::DismissWorkspaceQuickMenu;
    }
    if new_thread_menu_open {
        return MainWindowEscAction::DismissNewThreadMenu;
    }
    if add_workspace_menu_open {
        return MainWindowEscAction::DismissAddWorkspaceMenu;
    }
    if workspace_context_menu_open {
        return MainWindowEscAction::DismissWorkspaceContextMenu;
    }
    if thread_context_menu_open {
        return MainWindowEscAction::DismissThreadContextMenu;
    }
    if composer_menu_open {
        return MainWindowEscAction::DismissComposerMenu;
    }
    if dangerous_confirm_open {
        return MainWindowEscAction::CancelDangerousConfirm;
    }
    if slash_template_modal_open {
        return MainWindowEscAction::CloseSlashTemplateModal;
    }
    if peer_manager_open {
        return MainWindowEscAction::ClosePeerManagerModal;
    }
    if annotation_popover_open {
        return MainWindowEscAction::DismissAnnotationPopover;
    }
    if drawer_open {
        return MainWindowEscAction::CloseResponsiveDrawer;
    }
    if toast_visible {
        return MainWindowEscAction::DismissToast;
    }
    if has_clearable_selection {
        return MainWindowEscAction::ClearTextSelection;
    }
    MainWindowEscAction::None
}

/// All 11 blocking modal overlay layers (`A/layout/view.rs:574-586`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BlockingModalState {
    pub palette_open: bool,
    pub runtime_monitor_open: bool,
    pub import_sessions_open: bool,
    pub peer_manager_open: bool,
    pub slash_template_modal_open: bool,
    pub rename_modal_open: bool,
    pub archive_confirm_open: bool,
    pub dangerous_confirm_open: bool,
    pub scratchpad_conflict_open: bool,
    pub annotation_popover_open: bool,
    pub lightbox_open: bool,
}

/// Returns `true` if any of the 11 blocking modal overlays is active.
pub const fn has_blocking_modal_overlay(state: BlockingModalState) -> bool {
    state.palette_open
        || state.runtime_monitor_open
        || state.import_sessions_open
        || state.peer_manager_open
        || state.slash_template_modal_open
        || state.rename_modal_open
        || state.archive_confirm_open
        || state.dangerous_confirm_open
        || state.scratchpad_conflict_open
        || state.annotation_popover_open
        || state.lightbox_open
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unified_esc_stack_honors_strict_priority_order_including_lightbox_and_modals() {
        let mut s = EscStackState {
            is_composing: true,
            lightbox_open: true,
            scratchpad_conflict_open: true,
            import_sessions_open: true,
            palette_open: true,
            mention_menu_open: true,
            slash_menu_open: true,
            header_more_menu_open: true,
            workspace_quick_menu_open: true,
            new_thread_menu_open: true,
            add_workspace_menu_open: true,
            workspace_context_menu_open: true,
            thread_context_menu_open: true,
            composer_menu_open: true,
            dangerous_confirm_open: true,
            slash_template_modal_open: true,
            peer_manager_open: true,
            annotation_popover_open: true,
            drawer_open: true,
            narrow_sidebar_drawer_open: true,
            toast_visible: true,
            has_clearable_selection: true,
        };

        let expected = [
            MainWindowEscAction::PassThroughIme,
            MainWindowEscAction::CloseLightbox,
            MainWindowEscAction::CloseScratchpadConflict,
            MainWindowEscAction::CloseImportSessionsModal,
            MainWindowEscAction::CloseCommandPalette,
            MainWindowEscAction::DismissMentionMenu,
            MainWindowEscAction::DismissSlashMenu,
            MainWindowEscAction::DismissHeaderMoreMenu,
            MainWindowEscAction::DismissWorkspaceQuickMenu,
            MainWindowEscAction::DismissNewThreadMenu,
            MainWindowEscAction::DismissAddWorkspaceMenu,
            MainWindowEscAction::DismissWorkspaceContextMenu,
            MainWindowEscAction::DismissThreadContextMenu,
            MainWindowEscAction::DismissComposerMenu,
            MainWindowEscAction::CancelDangerousConfirm,
            MainWindowEscAction::CloseSlashTemplateModal,
            MainWindowEscAction::ClosePeerManagerModal,
            MainWindowEscAction::DismissAnnotationPopover,
            MainWindowEscAction::CloseResponsiveDrawer,
            MainWindowEscAction::CloseNarrowSidebarDrawer,
            MainWindowEscAction::DismissToast,
            MainWindowEscAction::ClearTextSelection,
        ];

        for (layer, action) in expected.into_iter().enumerate() {
            assert_eq!(
                decide_main_window_esc_from_state(s),
                action,
                "layer {layer}"
            );
            match layer {
                0 => s.is_composing = false,
                1 => s.lightbox_open = false,
                2 => s.scratchpad_conflict_open = false,
                3 => s.import_sessions_open = false,
                4 => s.palette_open = false,
                5 => s.mention_menu_open = false,
                6 => s.slash_menu_open = false,
                7 => s.header_more_menu_open = false,
                8 => s.workspace_quick_menu_open = false,
                9 => s.new_thread_menu_open = false,
                10 => s.add_workspace_menu_open = false,
                11 => s.workspace_context_menu_open = false,
                12 => s.thread_context_menu_open = false,
                13 => s.composer_menu_open = false,
                14 => s.dangerous_confirm_open = false,
                15 => s.slash_template_modal_open = false,
                16 => s.peer_manager_open = false,
                17 => s.annotation_popover_open = false,
                18 => s.drawer_open = false,
                19 => s.narrow_sidebar_drawer_open = false,
                20 => s.toast_visible = false,
                21 => s.has_clearable_selection = false,
                _ => unreachable!(),
            }
        }
        assert_eq!(
            decide_main_window_esc_from_state(s),
            MainWindowEscAction::None
        );
    }

    #[test]
    fn blocking_modal_overlay_covers_all_eleven_layers() {
        assert!(!has_blocking_modal_overlay(BlockingModalState::default()));
        let cases = [
            BlockingModalState {
                palette_open: true,
                ..Default::default()
            },
            BlockingModalState {
                runtime_monitor_open: true,
                ..Default::default()
            },
            BlockingModalState {
                import_sessions_open: true,
                ..Default::default()
            },
            BlockingModalState {
                peer_manager_open: true,
                ..Default::default()
            },
            BlockingModalState {
                slash_template_modal_open: true,
                ..Default::default()
            },
            BlockingModalState {
                rename_modal_open: true,
                ..Default::default()
            },
            BlockingModalState {
                archive_confirm_open: true,
                ..Default::default()
            },
            BlockingModalState {
                dangerous_confirm_open: true,
                ..Default::default()
            },
            BlockingModalState {
                scratchpad_conflict_open: true,
                ..Default::default()
            },
            BlockingModalState {
                annotation_popover_open: true,
                ..Default::default()
            },
            BlockingModalState {
                lightbox_open: true,
                ..Default::default()
            },
        ];
        for (idx, state) in cases.into_iter().enumerate() {
            assert!(has_blocking_modal_overlay(state), "blocking layer {idx}");
        }
    }
}
