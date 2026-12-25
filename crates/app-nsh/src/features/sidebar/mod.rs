//! Stage 2 Slot — Left Sidebar (`WO-206`, full 1:1 migration).
//!
//! Exclusive writable subtree: `crates/app-nsh/src/features/sidebar/**`.
//! Owns:
//! - Pinned "Needs You" inbox (`NEEDS_YOU_PINNED_LIMIT = 3` + expand + truthful `UncertainRemoteHost`);
//! - Multi-active "进行中" section with Scheme B4 directional scan running indicators (`reduce_motion` aware);
//! - AC-1 four-level delegation tree (root -> child -> grandchild -> great-grandchild + `L{depth}` cap),
//!   workspace root lazy pagination (5 default + expand/collapse), and child list smart folding;
//! - Consumer-isolated sidebar search (`SearchConsumer::Sidebar`, positive `page_size`);
//! - Remote peer host tabs & Peer panel (host groups, status/errors, shared workspaces, remote new/select);
//! - Narrow-screen (`640–759 DIP`) compact 56 DIP rail + unclipped full-window `NarrowSidebarOverlayPort`;
//! - Four-source cross-pane `DraggedThreadRef` payloads via `contracts::thread_drag_value`;
//! - Context menus, Harness/workspace pickers, rename modal, and cascade archive confirmation modal.
//!
//! Zero per-token streaming row subscriptions: strictly reads coarse domain signals (`sidebar_rev`,
//! `peers_rev`, `active_thread`, `transient_rev`, `theme_mode`, `viewport_width`, `sidebar_collapsed`,
//! `narrow_sidebar_drawer_open`, `overlay_rev`, `preferences`).

pub mod menus;
pub mod modals;
pub mod narrow_drawer;
pub mod needs_you;
pub mod peer_panel;
pub mod state;
pub mod tree;

#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::time::Duration;

use nsh_core::prelude::*;
use workbench_core::command::CoreEvent;

use crate::contracts::{FeatureCtx, OverlayDismissTarget, PaletteCommandSpec, UiIntent};
use crate::shell::layout::{NARROW_DRAWER_BREAKPOINT, compute_shell_metrics};
use crate::shell::shortcuts::ShellFocusRegion;
use crate::store::UiStore;
use crate::theme::{NshTheme, current_theme};
use crate::window::SettingsSection;

thread_local! {
    /// Stores with a one-shot deferred `sidebar.focus_search` request waiting for the expanded
    /// sidebar or narrow drawer search input to mount on the next frame (`P2-5`).
    static PENDING_FOCUS_SEARCH: RefCell<Vec<Weak<UiStore>>> = const { RefCell::new(Vec::new()) };
}

/// Arms the one-shot deferred search-box focus request for `store` (`P2-5`).
pub fn mark_pending_focus_search(store: &Rc<UiStore>) {
    PENDING_FOCUS_SEARCH.with(|cell| {
        let mut list = cell.borrow_mut();
        list.retain(|w| w.strong_count() > 0);
        if !list.iter().any(|w| w.as_ptr() == Rc::as_ptr(store)) {
            list.push(Rc::downgrade(store));
        }
    });
}

/// Returns `true` when `store` has an unconsumed deferred `sidebar.focus_search` request (`P2-5`).
pub fn has_pending_focus_search(store: &Rc<UiStore>) -> bool {
    PENDING_FOCUS_SEARCH.with(|cell| {
        let mut list = cell.borrow_mut();
        list.retain(|w| w.strong_count() > 0);
        list.iter().any(|w| w.as_ptr() == Rc::as_ptr(store))
    })
}

/// Clears and returns whether `store` had a pending deferred `sidebar.focus_search` request (`P2-5`).
pub fn take_pending_focus_search(store: &Rc<UiStore>) -> bool {
    PENDING_FOCUS_SEARCH.with(|cell| {
        let mut list = cell.borrow_mut();
        list.retain(|w| w.strong_count() > 0);
        let before = list.len();
        list.retain(|w| w.as_ptr() != Rc::as_ptr(store));
        list.len() != before
    })
}

pub use menus::{open_workspace_menu_target_with, render_active_sidebar_menus};
pub use modals::{
    confirm_archive_modal, render_active_sidebar_modals, resolve_archive_descendant_count,
    submit_rename_modal,
};
pub use narrow_drawer::{NarrowSidebarOverlayImpl, render_compact_rail};
pub use needs_you::{
    NEEDS_YOU_PINNED_LIMIT, NeedsYouEntry, NeedsYouProjection, NeedsYouSource, RunningSessionEntry,
    RunningSessionSource, UncertainRemoteHost, build_needs_you_projection,
    build_running_sessions_projection, remote_host_pending_truth_label, render_needs_you_section,
    render_reactive_doing_glint, render_running_section,
};
pub use peer_panel::{
    PeerHostGroupState, REMOTE_HOST_PALETTE_LEN, SidebarHostFilter, SidebarHostTabItem,
    build_sidebar_host_tabs, filter_remote_threads, format_remote_peer_micro_label,
    format_short_host_tag, format_sidebar_footer_status, project_peer_panel_remote_sections,
    remote_host_accent_color, remote_host_color_index, remote_host_color_index_for_peers,
    remote_new_thread_intent, remote_select_thread_intent, render_host_tabs, render_peer_panel,
    resolve_sidebar_host_filter,
};
pub use state::{
    ArchiveThreadConfirmState, RenameThreadModalState, SidebarState, ThreadContextMenuState,
    WorkspaceContextMenuState, sidebar_state_for,
};
pub use tree::{
    ActiveSessionBadge, DESCENDANT_INDENT_STEP_PX, DescendantProgressBucket, DescendantRowGeometry,
    REMOTE_COLLAPSE_KEY_PREFIX, SIDEBAR_RECENT_CHILDREN_LIMIT, SidebarHarnessIcon,
    SidebarLocalFamilyEntry, SidebarLocalWorkspaceSection, SidebarPinnedEntry, SidebarProjection,
    SidebarRemotePendingEntry, SidebarRemoteThreadFamily, SidebarRemoteTreeNode,
    SidebarRemoteWorkspaceFamilyEntry, SidebarRemoteWorkspaceSection, SidebarRowStatus,
    SidebarThreadFamily, SidebarTreeNode, SidebarWorkspaceGroup, SidebarWorkspaceSection,
    TREE_MAX_FULL_DEPTH, VisibleChildSlice, WORKSPACE_DEFAULT_VISIBLE_ROOTS,
    WorkspaceVisibleRootsSlice, build_sidebar_projection_with_sqlite_search,
    build_sidebar_projection_with_unread, build_sidebar_remote_thread_tree_with_unread,
    build_sidebar_search_intent, build_sidebar_thread_tree_with_unread,
    classify_descendant_progress, classify_local_thread_activity,
    classify_remote_descendant_progress, classify_remote_thread_activity,
    compute_descendant_row_geometry, compute_unloaded_workspace_roots,
    group_sidebar_remote_thread_families, group_sidebar_thread_families, is_local_family_protected,
    is_local_thread_active_for_filter, is_remote_thread_active_for_filter,
    remote_parent_collapse_key, remote_workspace_collapse_key, render_local_workspace_section,
    render_pinned_section, render_remote_family_rows, render_search_bar,
    render_thread_drag_preview, resolve_row_status, row_title_needs_attention,
    select_visible_children, select_visible_workspace_roots, sidebar_workspace_groups,
    sidebar_workspace_groups_with_sqlite_mode, strip_sidebar_markdown_bold,
};

/// One-time root installation hook for WO-206 (`install_all`).
///
/// Wires:
/// 1. Real `ShellFocusRegion::Sidebar` F6 focus consumer (auto-invalidated on unmount);
/// 2. `NarrowSidebarOverlayPort` for unclipped 640–759 DIP narrow-screen reachability;
/// 3. `register_intent_handler("sidebar-206", ...)` for `DismissOverlay`, `OpenNewThreadMenu`,
///    `OpenWorkspacePicker`, and `sidebar` custom intents;
/// 4. `register_event_observer("sidebar-206", ...)` for authoritative archive/delete/snapshot
///    state reconciliation (`R-205d R2 N-04`);
/// 5. Sidebar shortcut commands in `cx.ports.palette_commands`.
pub fn install(cx: &FeatureCtx) {
    let state = sidebar_state_for(&cx.store);

    // 1. Register F6 focus consumer for `ShellFocusRegion::Sidebar`.
    {
        let focus_state = Rc::clone(&state);
        let focus_store = Rc::clone(&cx.store);
        cx.register_focus_region_consumer(ShellFocusRegion::Sidebar, move || {
            let narrow_open = focus_store
                .signals
                .narrow_sidebar_drawer_open
                .get_untracked();
            focus_state.focus_sidebar_landmark(narrow_open)
        });
    }

    // 2. Register unclipped narrow-screen sidebar overlay port.
    cx.set_narrow_sidebar_overlay(Some(Rc::new(NarrowSidebarOverlayImpl)));

    // 3. Register intent handler for sidebar menus, modals, and Esc dismissals.
    {
        let handler_state = Rc::clone(&state);
        let handler_store = Rc::downgrade(&cx.store);
        cx.register_intent_handler("sidebar-206", move |ui, intent| match intent {
            UiIntent::OpenNewThreadMenu => {
                handler_state.open_new_thread_menu(ui);
                true
            }
            UiIntent::OpenWorkspacePicker => {
                handler_state.open_add_workspace_menu(ui);
                true
            }
            UiIntent::DismissOverlay(target) => match target {
                OverlayDismissTarget::NewThreadMenu => {
                    if handler_state.new_thread_menu_open.get_untracked() {
                        handler_state.new_thread_menu_open.set(false);
                        handler_state.sync_overlay_flags(ui);
                        true
                    } else {
                        false
                    }
                }
                OverlayDismissTarget::AddWorkspaceMenu => {
                    if handler_state.add_workspace_menu_open.get_untracked() {
                        handler_state.add_workspace_menu_open.set(false);
                        handler_state.sync_overlay_flags(ui);
                        true
                    } else {
                        false
                    }
                }
                OverlayDismissTarget::WorkspaceContextMenu => {
                    if handler_state.workspace_menu.get_untracked().is_some() {
                        handler_state.workspace_menu.set(None);
                        handler_state.sync_overlay_flags(ui);
                        true
                    } else {
                        false
                    }
                }
                OverlayDismissTarget::ThreadContextMenu => {
                    if handler_state.thread_menu.get_untracked().is_some() {
                        handler_state.thread_menu.set(None);
                        handler_state.sync_overlay_flags(ui);
                        true
                    } else {
                        false
                    }
                }
                OverlayDismissTarget::DangerousConfirm => {
                    let mut closed = false;
                    if handler_state.archive_confirm.get_untracked().is_some() {
                        handler_state.archive_confirm.set(None);
                        closed = true;
                    }
                    if handler_state.rename_modal.get_untracked().is_some() {
                        handler_state.rename_modal.set(None);
                        closed = true;
                    }
                    if closed {
                        handler_state.sync_overlay_flags(ui);
                    }
                    closed
                }
                OverlayDismissTarget::NarrowSidebarDrawer => {
                    handler_state.close_all_menus(ui);
                    true
                }
                _ => false,
            },
            UiIntent::Custom {
                domain,
                action,
                payload: _,
            } if *domain == "sidebar" => match action.as_str() {
                "focus_search" | "focus_filter" => {
                    let narrow =
                        ui.signals.viewport_width.get_untracked() < NARROW_DRAWER_BREAKPOINT;
                    let was_hidden = if narrow {
                        !ui.signals.narrow_sidebar_drawer_open.get_untracked()
                    } else {
                        ui.signals.sidebar_collapsed.get_untracked()
                    };
                    if narrow {
                        ui.signals.narrow_sidebar_drawer_open.set(true);
                    } else if ui.signals.sidebar_collapsed.get_untracked() {
                        ui.layout.borrow_mut().sidebar_user_open = true;
                        ui.signals.sidebar_collapsed.set(false);
                    }
                    let narrow_open = ui.signals.narrow_sidebar_drawer_open.get_untracked();
                    if was_hidden || !handler_state.focus_sidebar_landmark(narrow_open) {
                        if let Some(store_rc) = handler_store.upgrade() {
                            mark_pending_focus_search(&store_rc);
                        }
                        handler_state.bump_local_rev();
                    }
                    true
                }
                "close_all_menus" => {
                    handler_state.close_all_menus(ui);
                    true
                }
                "toggle_active_filter" => {
                    let next = !handler_state.inbox_only.get_untracked();
                    handler_state.inbox_only.set(next);
                    true
                }
                _ => false,
            },
            UiIntent::Custom {
                domain,
                action,
                payload: _,
            } if *domain == "palette" && action.starts_with("sidebar.") => match action.as_str() {
                "sidebar.toggle" => {
                    let vw = ui.signals.viewport_width.get_untracked();
                    if vw < NARROW_DRAWER_BREAKPOINT {
                        let next_open = !ui.signals.narrow_sidebar_drawer_open.get_untracked();
                        ui.signals.narrow_sidebar_drawer_open.set(next_open);
                    } else {
                        let collapsed = !ui.signals.sidebar_collapsed.get_untracked();
                        ui.layout.borrow_mut().sidebar_user_open = !collapsed;
                        ui.signals.sidebar_collapsed.set(collapsed);
                    }
                    handler_state.bump_local_rev();
                    true
                }
                "sidebar.focus_search" => {
                    let narrow =
                        ui.signals.viewport_width.get_untracked() < NARROW_DRAWER_BREAKPOINT;
                    let was_hidden = if narrow {
                        !ui.signals.narrow_sidebar_drawer_open.get_untracked()
                    } else {
                        ui.signals.sidebar_collapsed.get_untracked()
                    };
                    if narrow {
                        ui.signals.narrow_sidebar_drawer_open.set(true);
                    } else if ui.signals.sidebar_collapsed.get_untracked() {
                        ui.layout.borrow_mut().sidebar_user_open = true;
                        ui.signals.sidebar_collapsed.set(false);
                    }
                    let narrow_open = ui.signals.narrow_sidebar_drawer_open.get_untracked();
                    if was_hidden || !handler_state.focus_sidebar_landmark(narrow_open) {
                        if let Some(store_rc) = handler_store.upgrade() {
                            mark_pending_focus_search(&store_rc);
                        }
                    }
                    handler_state.bump_local_rev();
                    true
                }
                "sidebar.new_thread_menu" => {
                    let narrow =
                        ui.signals.viewport_width.get_untracked() < NARROW_DRAWER_BREAKPOINT;
                    if narrow {
                        ui.signals.narrow_sidebar_drawer_open.set(true);
                    } else if ui.signals.sidebar_collapsed.get_untracked() {
                        ui.layout.borrow_mut().sidebar_user_open = true;
                        ui.signals.sidebar_collapsed.set(false);
                    }
                    handler_state.open_new_thread_menu(ui);
                    true
                }
                "sidebar.add_workspace" => {
                    let narrow =
                        ui.signals.viewport_width.get_untracked() < NARROW_DRAWER_BREAKPOINT;
                    if narrow {
                        ui.signals.narrow_sidebar_drawer_open.set(true);
                    } else if ui.signals.sidebar_collapsed.get_untracked() {
                        ui.layout.borrow_mut().sidebar_user_open = true;
                        ui.signals.sidebar_collapsed.set(false);
                    }
                    handler_state.open_add_workspace_menu(ui);
                    true
                }
                "sidebar.open_peers" => {
                    ui.signals.settings_section.set(SettingsSection::Peers);
                    ui.signals.settings_open.set(true);
                    true
                }
                _ => false,
            },
            _ => false,
        });
    }

    // 4. Register authoritative CoreEvent observer to purge deleted/archived UI references
    // (`R-205d R2 N-04`, `P1-2`, `P2-4`).
    {
        let obs_state = Rc::clone(&state);
        cx.register_event_observer("sidebar-206", move |ui, event| match event {
            CoreEvent::InitialStateLoaded(_) => {
                obs_state.clear_confirmed_sqlite_search();
                obs_state.reconcile_against_store(ui);
            }
            CoreEvent::WorkspaceRemoved { .. }
            | CoreEvent::PairedPeersLoaded(_)
            | CoreEvent::PairedPeerRemoved { .. }
            | CoreEvent::PairedPeerRevocationUpdated { .. }
            | CoreEvent::RemoteHostThreadsLoaded(_) => {
                obs_state.reconcile_against_store(ui);
            }
            CoreEvent::SearchResults(page) => {
                let landed_on_sidebar = {
                    let tr = ui.transient.borrow();
                    let matches_sidebar_slot =
                        tr.sidebar_search_results.as_ref().is_some_and(|s| {
                            s.query == page.query
                                && s.inbox_only == page.inbox_only
                                && s.page == page.page
                                && s.page_size == page.page_size
                                && s.total_matches == page.total_matches
                        });
                    if matches_sidebar_slot {
                        true
                    } else {
                        let model = ui.model.borrow();
                        let ids_match =
                            model.sqlite_search_result_ids.as_ref().is_some_and(|ids| {
                                page.threads
                                    .iter()
                                    .all(|t| ids.iter().any(|id| id == &t.id))
                            });
                        let meta_matches = model.search_page == page.page
                            && model.search_total_matches == page.total_matches
                            && model.search_has_more == page.has_more;
                        let is_sidebar_page_size = page.page_size
                            == workbench_core::model::DEFAULT_THREAD_SEARCH_PAGE_SIZE;
                        let matches_palette_slot =
                            tr.palette_search_results.as_ref().is_some_and(|p| {
                                p.query == page.query
                                    && p.inbox_only == page.inbox_only
                                    && p.page == page.page
                                    && p.page_size == page.page_size
                                    && p.total_matches == page.total_matches
                            });
                        ids_match && meta_matches && (is_sidebar_page_size || !matches_palette_slot)
                    }
                };
                if landed_on_sidebar {
                    obs_state.record_confirmed_sqlite_search(&page.query, page.inbox_only);
                }
            }
            CoreEvent::ThreadArchived {
                archived_thread_ids,
                ..
            } => {
                obs_state.prune_archived_threads(ui, archived_thread_ids);
            }
            CoreEvent::ThreadDescendantCount { .. }
            | CoreEvent::RemoteDelegationsReconciled { .. } => {
                obs_state.bump_local_rev();
            }
            _ => {}
        });
    }

    // 5. Register executable sidebar palette commands (`213` consumes, `P1-12`).
    for spec in sidebar_palette_commands() {
        let cmd_id = spec.id;
        cx.ports
            .palette_commands
            .register_with_handler(spec, move |exec_cx| {
                execute_sidebar_palette_command(exec_cx, cmd_id);
            });
    }
}

/// Executes one of the 5 registered `sidebar.*` command palette actions (`P1-12`).
pub fn execute_sidebar_palette_command(cx: &FeatureCtx, id: &str) -> bool {
    let state = sidebar_state_for(&cx.store);
    let narrow = cx.store.signals.viewport_width.get_untracked() < NARROW_DRAWER_BREAKPOINT;
    let ensure_sidebar_visible = || {
        if narrow {
            if !cx.store.signals.narrow_sidebar_drawer_open.get_untracked() {
                cx.dispatch(UiIntent::ToggleSidebar);
            }
        } else if cx.store.signals.sidebar_collapsed.get_untracked() {
            cx.dispatch(UiIntent::ToggleSidebar);
        }
    };
    match id {
        "sidebar.toggle" => {
            cx.dispatch(UiIntent::ToggleSidebar);
            true
        }
        "sidebar.focus_search" => {
            let was_hidden = if narrow {
                !cx.store.signals.narrow_sidebar_drawer_open.get_untracked()
            } else {
                cx.store.signals.sidebar_collapsed.get_untracked()
            };
            ensure_sidebar_visible();
            let narrow_open = cx.store.signals.narrow_sidebar_drawer_open.get_untracked();
            if was_hidden {
                // P2-5: search input mounts on the next frame after expanding collapsed rail or
                // opening the narrow drawer; arm a one-shot deferred focus flag and trigger refresh.
                mark_pending_focus_search(&cx.store);
                state.bump_local_rev();
                if try_os().is_none() {
                    let _ = cx
                        .ports
                        .focus_consumers
                        .focus_region(ShellFocusRegion::Sidebar);
                }
            } else if !state.focus_sidebar_landmark(narrow_open) {
                mark_pending_focus_search(&cx.store);
                let _ = cx
                    .ports
                    .focus_consumers
                    .focus_region(ShellFocusRegion::Sidebar);
            }
            true
        }
        "sidebar.new_thread_menu" => {
            ensure_sidebar_visible();
            cx.dispatch(UiIntent::OpenNewThreadMenu);
            true
        }
        "sidebar.add_workspace" => {
            ensure_sidebar_visible();
            cx.dispatch(UiIntent::OpenWorkspacePicker);
            true
        }
        "sidebar.open_peers" => {
            cx.dispatch(UiIntent::OpenSettings(SettingsSection::Peers));
            true
        }
        _ => false,
    }
}

/// Static sidebar commands registered into `FeaturePorts::palette_commands`.
pub fn sidebar_palette_commands() -> [PaletteCommandSpec; 5] {
    [
        PaletteCommandSpec {
            id: "sidebar.toggle",
            title: "切换左侧栏展开/折叠",
            subtitle: "展开完整会话树或收起为紧凑竖条（窄屏切换抽屉）",
            category: "侧栏",
            shortcut_hint: None,
            keywords: &["sidebar", "toggle", "rail", "drawer", "侧栏", "折叠"],
        },
        PaletteCommandSpec {
            id: "sidebar.focus_search",
            title: "聚焦侧栏会话搜索",
            subtitle: "在左侧栏实时按标题与活跃状态过滤本地及远端会话",
            category: "侧栏",
            shortcut_hint: None,
            keywords: &["sidebar", "search", "filter", "搜索", "侧栏"],
        },
        PaletteCommandSpec {
            id: "sidebar.new_thread_menu",
            title: "新建会话（选择引擎/远端工作区）",
            subtitle: "打开左侧栏新建会话菜单，选择 Codex / agy / Pi 或远端共享工作区",
            category: "侧栏",
            shortcut_hint: Some("Ctrl+Shift+N"),
            keywords: &["new", "thread", "codex", "agy", "pi", "新建", "会话"],
        },
        PaletteCommandSpec {
            id: "sidebar.add_workspace",
            title: "添加本地工作区",
            subtitle: "选择文件夹打开工作区或恢复已隐藏工作区",
            category: "侧栏",
            shortcut_hint: Some("Ctrl+O"),
            keywords: &["workspace", "folder", "project", "工作区", "目录"],
        },
        PaletteCommandSpec {
            id: "sidebar.open_peers",
            title: "管理多主机对等节点（Peers）",
            subtitle: "打开设置 → 对等节点，管理配对码与共享工作区白名单",
            category: "侧栏",
            shortcut_hint: None,
            keywords: &["peer", "remote", "host", "pair", "远端", "配对"],
        },
    ]
}

/// Renders the shared full sidebar body (search bar, Needs You, Running, host tabs, pinned,
/// local workspaces, remote Peer panel, footer, menus, and modals).
///
/// Reused 1:1 by both the expanded desktop sidebar and the 640–759 DIP [`NarrowSidebarOverlayImpl`].
pub fn render_sidebar_full_content(
    cx: &FeatureCtx,
    state: &Rc<SidebarState>,
    theme: &NshTheme,
    focus_ref: Option<ElementRef>,
    in_narrow_drawer: bool,
) -> AnyElement {
    let prefs = cx.store.preferences.get();
    let collapsed_parents = state.collapsed_parents.get();
    let host_filter = state.host_filter.get();
    let needs_you_expanded = state.needs_you_expanded.get();
    let query_str = state.search_query.get();
    let inbox_only = state.inbox_only.get();
    let use_sqlite_results = state.sqlite_search_matches(&query_str, inbox_only);
    let descendant_counts = cx.store.transient.borrow().thread_descendant_counts.clone();
    let search_error = cx
        .store
        .transient
        .borrow()
        .sidebar_search_error
        .as_ref()
        .map(|(_, msg)| msg.clone());

    let (
        search_bar,
        host_tabs_el,
        needs_you_el,
        running_el,
        pinned_el,
        local_ws_els,
        peer_panel_el,
        footer_status,
    ) = {
        let model = cx.store.model.borrow();
        let needs_you_proj = build_needs_you_projection(&model, needs_you_expanded);
        let running_entries = build_running_sessions_projection(&model);
        let host_tabs = build_sidebar_host_tabs(&model, &host_filter);
        let effective_filter = resolve_sidebar_host_filter(&host_filter, &model.paired_peers);
        let projection = build_sidebar_projection_with_sqlite_search(
            &model,
            &collapsed_parents,
            &host_filter,
            &prefs.pinned_threads,
            &prefs.detached_threads,
            &prefs.hidden_workspaces,
            &prefs.unread_threads,
            Some(query_str.as_str()),
            Some(inbox_only),
            use_sqlite_results,
        );

        let search_bar = render_search_bar(cx, state, theme, focus_ref, in_narrow_drawer);
        let host_tabs_el = render_host_tabs(cx, state, theme, &host_tabs);
        let needs_you_el =
            render_needs_you_section(cx, state, theme, &needs_you_proj, in_narrow_drawer);
        let running_el =
            render_running_section(cx, state, theme, &running_entries, in_narrow_drawer);
        let pinned_el = render_pinned_section(
            cx,
            state,
            theme,
            &model,
            &projection.pinned_entries,
            &prefs.unread_threads,
            &descendant_counts,
            in_narrow_drawer,
        );

        let mut local_ws_els = Vec::new();
        let mut projection_remote_refs = Vec::new();
        for sec in &projection.workspaces {
            match sec {
                SidebarWorkspaceSection::Local(local) => {
                    local_ws_els.push(render_local_workspace_section(
                        cx,
                        state,
                        theme,
                        &model,
                        local,
                        &prefs.unread_threads,
                        &descendant_counts,
                        in_narrow_drawer,
                    ));
                }
                SidebarWorkspaceSection::Remote(remote) => {
                    projection_remote_refs.push(remote);
                }
            }
        }

        // P1-4: under the default `Local` tab, project remote host sections separately for
        // `render_peer_panel` so expanding any paired peer card renders its loaded remote threads.
        let local_tab_remote_sections = if matches!(effective_filter, SidebarHostFilter::Local)
            && !model.paired_peers.is_empty()
        {
            project_peer_panel_remote_sections(
                &model,
                &collapsed_parents,
                &host_filter,
                &prefs.pinned_threads,
                &prefs.detached_threads,
                &prefs.hidden_workspaces,
                &prefs.unread_threads,
                Some(query_str.as_str()),
                Some(inbox_only),
            )
        } else {
            Vec::new()
        };
        let remote_sec_refs: Vec<&SidebarRemoteWorkspaceSection<'_>> =
            if matches!(effective_filter, SidebarHostFilter::Local) {
                local_tab_remote_sections.iter().collect()
            } else {
                projection_remote_refs
            };

        let peer_panel_el = render_peer_panel(
            cx,
            state,
            theme,
            &model,
            &remote_sec_refs,
            &prefs.unread_threads,
            in_narrow_drawer,
        );
        let footer_status = format_sidebar_footer_status(&model, true);
        (
            search_bar,
            host_tabs_el,
            needs_you_el,
            running_el,
            pinned_el,
            local_ws_els,
            peer_panel_el,
            footer_status,
        )
    };

    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let hover_bg = theme.hover;
    let cx_peers = cx.clone();

    // P2-5 / P2-2: in live OS sessions (`try_os().is_some()`), never consume `pending_focus_search`
    // synchronously during render construction (when `focus_target` may still reference the old
    // collapsed rail button); wait one frame until the newly mounted search input attaches, and
    // never fall back from narrow drawer to the main rail `focus_target`.
    if has_pending_focus_search(&cx.store) {
        if try_os().is_some() {
            let store_f = Rc::clone(&cx.store);
            let state_f = Rc::clone(state);
            let ports_f = Rc::clone(&cx.ports);
            cx.store.app_owner.run(move || {
                spawn(async move {
                    timer(Duration::from_millis(16)).await;
                    if !take_pending_focus_search(&store_f) {
                        return;
                    }
                    let focused = if in_narrow_drawer {
                        if let Some(narrow_ref) = *state_f.narrow_focus_target.borrow()
                            && narrow_ref.node().is_some()
                        {
                            narrow_ref.focus();
                            true
                        } else {
                            false
                        }
                    } else {
                        state_f.focus_sidebar_landmark(false)
                    };
                    if !focused && !in_narrow_drawer {
                        let _ = ports_f
                            .focus_consumers
                            .focus_region(ShellFocusRegion::Sidebar);
                    }
                });
            });
        } else if take_pending_focus_search(&cx.store) {
            let _ = cx
                .ports
                .focus_consumers
                .focus_region(ShellFocusRegion::Sidebar);
        }
    }

    let footer = view()
        .test_id("sidebar-footer")
        .w_full()
        .h(px(34.))
        .px(px(10.))
        .border_t_1()
        .border_color(theme.line)
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(6.))
        .child(
            text(SharedString::from(footer_status))
                .text_size(ui_font)
                .text_color(theme.text_faint)
                .truncate(),
        )
        .child(
            view()
                .test_id("sidebar-footer-peers-btn")
                .h(px(26.))
                .px(px(6.))
                .rounded(theme.r_chip)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || {
                    cx_peers.dispatch(UiIntent::OpenSettings(SettingsSection::Peers));
                    if in_narrow_drawer {
                        cx_peers.dispatch(UiIntent::DismissOverlay(
                            OverlayDismissTarget::NarrowSidebarDrawer,
                        ));
                    }
                })
                .flex()
                .items_center()
                .child(
                    text("Peers")
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                ),
        );

    let menus_overlay = render_active_sidebar_menus(cx, state, theme);
    let modals_overlay = render_active_sidebar_modals(cx, state, theme);

    let scroll_body = scroll()
        .test_id(if in_narrow_drawer {
            "sidebar-narrow-scroll"
        } else {
            "sidebar-scroll"
        })
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .child(
            view()
                .w_full()
                .flex()
                .flex_col()
                .when_some(search_error, |col, err| {
                    col.child(
                        view()
                            .test_id("sidebar-search-error")
                            .px(px(10.))
                            .py(px(6.))
                            .bg(theme.bad.opacity(0.12))
                            .child(
                                text(SharedString::from(err))
                                    .text_size(ui_font)
                                    .text_color(theme.bad_ink),
                            ),
                    )
                })
                .when_some(needs_you_el, |col, el| col.child(el))
                .when_some(running_el, |col, el| col.child(el))
                .when_some(pinned_el, |col, el| col.child(el))
                .children(local_ws_els)
                .child(peer_panel_el),
        );

    view()
        .relative()
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(search_bar)
        .when_some(host_tabs_el, |col, el| col.child(el))
        .child(scroll_body)
        .child(footer)
        .when_some(menus_overlay, |col, el| col.child(el))
        .when_some(modals_overlay, |col, el| col.child(el))
        .into_element()
}

/// Mounts the left sidebar slot into `shell/layout.rs` ONCE (`WO-206`).
///
/// Establishes fine-grained reactive `computed` / `dynamic` scopes internally so:
/// - 60 tok/s streaming text deltas NEVER trigger sidebar layout or rerender;
/// - Scheme B4 running indicator only ticks when at least one session is actively running,
///   the main window is visible, and `reduce_motion` is false;
/// - Narrow (`640–759 DIP`) or collapsed widths seamlessly switch to the 56 DIP compact rail
///   while full functionality stays reachable via `NarrowSidebarOverlayPort`.
pub fn mount(cx: FeatureCtx) -> AnyElement {
    let store = Rc::clone(&cx.store);
    let state = sidebar_state_for(&store);
    let focus_ref = try_os().map(|_| element_ref());
    if let Some(handle) = focus_ref {
        state.attach_focus_target(handle, false);
        let state_cleanup = Rc::clone(&state);
        cleanup(move || {
            state_cleanup.detach_focus_target(handle, false);
        });
    }

    // Track whether any session is currently running (coarse signals only — zero token subscription).
    let has_running = {
        let store_run = Rc::clone(&store);
        computed(move || {
            let _ = store_run.signals.sidebar_rev.get();
            let _ = store_run.signals.peers_rev.get();
            let model = store_run.model.borrow();
            !build_running_sessions_projection(&model).is_empty()
        })
    };

    // Bounded B4 indicator clock (`P2-1`): zero timers when idle, hidden, or `reduce_motion == true`.
    // Updated on `state.b4_elapsed_ms`, which is read ONLY inside leaf `render_reactive_doing_glint`
    // scopes — never inside the outer sidebar `dynamic`.
    let b4_elapsed_ms = state.b4_elapsed_ms;
    {
        let store_anim = Rc::clone(&store);
        let active_timer: Rc<RefCell<Option<Spawned<()>>>> = Rc::new(RefCell::new(None));
        let timer_cleanup = Rc::clone(&active_timer);
        cleanup(move || {
            if let Some(handle) = timer_cleanup.borrow_mut().take() {
                handle.cancel();
            }
        });
        effect(move || {
            let running = has_running.get();
            let hidden = store_anim.signals.main_window_hidden.get();
            let _ = store_anim.signals.theme_mode.get();
            let _ = store_anim.preferences.get();
            let reduce_motion = current_theme().reduce_motion;
            let should_tick = try_os().is_some() && running && !hidden && !reduce_motion;

            let mut slot = active_timer.borrow_mut();
            if should_tick {
                if slot.is_none() {
                    let handle = set_interval(Duration::from_millis(83), move || {
                        let next = b4_elapsed_ms.get_untracked().wrapping_add(83);
                        b4_elapsed_ms.set(next);
                    });
                    *slot = Some(handle);
                }
            } else if let Some(handle) = slot.take() {
                handle.cancel();
            }
        });
    }

    // Track compact rail vs full sidebar presentation.
    let is_compact_rail = {
        let store_mode = Rc::clone(&store);
        computed(move || {
            let vw = store_mode.signals.viewport_width.get();
            let vh = store_mode.signals.viewport_height.get();
            let collapsed = store_mode.signals.sidebar_collapsed.get();
            let _ = store_mode.signals.right_panel_open.get();
            let _ = store_mode.signals.right_panel_width.get();
            if vw < NARROW_DRAWER_BREAKPOINT || collapsed {
                return true;
            }
            let layout = store_mode.layout.borrow();
            let metrics = compute_shell_metrics(&layout, vw, vh);
            metrics.sidebar_auto_collapsed
        })
    };

    let cx_dyn = cx;
    let store_dyn = store;
    let state_dyn = state;

    let body = dynamic(move || {
        let _ = store_dyn.signals.theme_mode.get();
        let _ = store_dyn.signals.sidebar_rev.get();
        let _ = store_dyn.signals.peers_rev.get();
        let _ = store_dyn.signals.active_thread.get();
        let _ = store_dyn.signals.transient_rev.get();
        let _ = store_dyn.signals.overlay_rev.get();
        let _ = state_dyn.local_rev.get();
        let compact = is_compact_rail.get();
        let theme = current_theme();

        if compact {
            let (needs_you_count, running_count, peer_count) = {
                let model = store_dyn.model.borrow();
                let ny = build_needs_you_projection(&model, false).total_count;
                let run = build_running_sessions_projection(&model).len();
                let peers = model.paired_peers.iter().filter(|p| !p.revoked).count();
                (ny, run, peers)
            };
            return render_compact_rail(
                &cx_dyn,
                &theme,
                focus_ref,
                needs_you_count,
                running_count,
                peer_count,
            );
        }

        render_sidebar_full_content(&cx_dyn, &state_dyn, &theme, focus_ref, false)
    });

    view()
        .test_id("slot-sidebar-206")
        .relative()
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(body)
        .into_element()
}
