//! Sidebar menus: thread context menu, workspace context menu, add-workspace menu,
//! and new-thread Harness picker menu (`WO-206`).
//!
//! Every menu open/close synchronizes `store.overlays` and bumps `signals.overlay_rev`
//! so parent shell `Esc` stack and conditional bare-key (`q/a/b`) guards stay consistent.

use std::rc::Rc;

use nsh_core::prelude::*;
use workbench_core::command::UiCommand;
use workbench_core::model::{HarnessKind, is_uncategorized_workspace_id};

use crate::contracts::{FeatureCtx, UiIntent, UiPreferencePatch};
use crate::platform_open::{open_workspace_folder, open_workspace_terminal};
use crate::store::{DirtyFlags, UiStore};
use crate::theme::{
    NshTheme, TOAST_DEFAULT_DURATION, ToastTone, TurnOutcome, clear_thread_unread_preference,
    clear_threads_unread_preference, set_thread_unread_preference, thread_reference_pref_key,
    with_neutral_focus,
};

use super::peer_panel::{format_short_host_tag, remote_new_thread_intent};
use super::state::SidebarState;

/// Opens an explicit right-clicked workspace directory path in the OS file manager or terminal
/// (never reading global `active_thread_workspace` / `active_workspace` pointers, `P1-1`),
/// reporting any launch error to `store.toast` + `signals.toast_rev`.
pub fn open_workspace_menu_target_with<F>(
    store: &UiStore,
    workspace_path: &str,
    opener: F,
) -> Result<&'static str, String>
where
    F: FnOnce(&str) -> Result<&'static str, String>,
{
    let res = opener(workspace_path);
    if let Err(ref err) = res {
        let id = store.toast.borrow_mut().show(ToastTone::Error, err.clone());
        store.signals.toast_action.set(None);
        store.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
        let mut dirty = DirtyFlags::default();
        dirty.toast = true;
        store.commit_dirty(&dirty);
    }
    res
}

fn menu_item_button(
    test_id: &str,
    label: String,
    danger: bool,
    theme: &NshTheme,
    on_click: impl Fn() + 'static,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let hover_bg = if danger {
        theme.close_hover_bg()
    } else {
        theme.hover
    };
    let fg = if danger { theme.bad_ink } else { theme.text };

    with_neutral_focus(
        view()
            .test_id(test_id)
            .w_full()
            .min_h(px(32.))
            .px(px(10.))
            .py(px(5.))
            .rounded(theme.r_control)
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_press(on_click)
            .flex()
            .flex_row()
            .items_center()
            .child(
                text(SharedString::from(label))
                    .text_size(ui_font)
                    .text_color(fg)
                    .truncate(),
            ),
        theme,
    )
    .into_element()
}

fn menu_card(test_id: &str, theme: &NshTheme, items: Vec<AnyElement>) -> AnyElement {
    view()
        .test_id(test_id)
        .w(px(228.))
        .p(px(6.))
        .rounded(theme.r_shell)
        .bg(theme.backdrop_tints.popover)
        .border_1()
        .border_color(theme.line_strong)
        .shadow(theme.sh_floating.clone())
        .flex()
        .flex_col()
        .gap(px(2.))
        .children(items)
        .into_element()
}

/// Renders whichever sidebar menu (thread context, workspace context, add-workspace,
/// or new-thread Harness picker) is currently open, anchored cleanly inside the sidebar overlay.
pub fn render_active_sidebar_menus(
    cx: &FeatureCtx,
    state: &Rc<SidebarState>,
    theme: &NshTheme,
) -> Option<AnyElement> {
    let thread_menu = state.thread_menu.get();
    let workspace_menu = state.workspace_menu.get();
    let new_thread_open = state.new_thread_menu_open.get();
    let add_workspace_open = state.add_workspace_menu_open.get();

    if thread_menu.is_none() && workspace_menu.is_none() && !new_thread_open && !add_workspace_open
    {
        return None;
    }

    let menu_content: AnyElement = if let Some(menu) = thread_menu {
        render_thread_context_menu(cx, state, theme, menu)
    } else if let Some(menu) = workspace_menu {
        render_workspace_context_menu(cx, state, theme, menu)
    } else if new_thread_open {
        render_new_thread_menu(cx, state, theme)
    } else {
        render_add_workspace_menu(cx, state, theme)
    };

    let state_dismiss = Rc::clone(state);
    let store_dismiss = Rc::clone(&cx.store);

    Some(
        view()
            .test_id("sidebar-menu-backdrop-layer")
            .absolute()
            .top(px(0.))
            .bottom(px(0.))
            .left(px(0.))
            .right(px(0.))
            .child(
                view()
                    .test_id("sidebar-menu-backdrop")
                    .absolute()
                    .top(px(0.))
                    .bottom(px(0.))
                    .left(px(0.))
                    .right(px(0.))
                    .on_press(move || {
                        state_dismiss.close_all_menus(&store_dismiss);
                    }),
            )
            .child(
                view()
                    .absolute()
                    .top(px(46.))
                    .left(px(8.))
                    .child(menu_content),
            )
            .into_element(),
    )
}

fn render_thread_context_menu(
    cx: &FeatureCtx,
    state: &Rc<SidebarState>,
    theme: &NshTheme,
    menu: super::state::ThreadContextMenuState,
) -> AnyElement {
    let prefs = cx.store.preferences.get();
    let pref_key = thread_reference_pref_key(&menu.reference);
    let is_local = !menu.reference.is_remote();
    let is_pinned = prefs.pinned_threads.contains(&pref_key);
    let is_unread = prefs.unread_threads.contains_key(&pref_key);
    let is_detached = prefs.detached_threads.contains(&pref_key);

    let mut items: Vec<AnyElement> = Vec::new();

    // 1. Rename (local only)
    if is_local {
        let state_ren = Rc::clone(state);
        let store_ren = Rc::clone(&cx.store);
        let tid = menu.reference.thread_id.clone();
        let title = menu.reference.title.clone();
        items.push(menu_item_button(
            "sidebar-ctx-rename",
            "重命名会话".to_owned(),
            false,
            theme,
            move || {
                state_ren.open_rename_modal(&store_ren, tid.clone(), title.clone());
            },
        ));
    }

    // 2. Pin / Unpin
    {
        let cx_pin = cx.clone();
        let state_pin = Rc::clone(state);
        let store_pin = Rc::clone(&cx.store);
        let key_pin = pref_key.clone();
        items.push(menu_item_button(
            "sidebar-ctx-toggle-pin",
            if is_pinned {
                "取消置顶".to_owned()
            } else {
                "置顶会话".to_owned()
            },
            false,
            theme,
            move || {
                cx_pin.dispatch(UiIntent::UpdatePreferencePatch(
                    UiPreferencePatch::TogglePinnedThread(key_pin.clone()),
                ));
                state_pin.close_all_menus(&store_pin);
            },
        ));
    }

    // 3. Mark read / unread
    {
        let state_u = Rc::clone(state);
        let store_u = Rc::clone(&cx.store);
        let key_u = pref_key.clone();
        items.push(menu_item_button(
            "sidebar-ctx-toggle-unread",
            if is_unread {
                "标为已读".to_owned()
            } else {
                "标为未读".to_owned()
            },
            false,
            theme,
            move || {
                if is_unread {
                    let _ = clear_thread_unread_preference(&key_u);
                } else {
                    let _ = set_thread_unread_preference(key_u.clone(), TurnOutcome::Done);
                }
                let _ = store_u.sync_preferences_from_authoritative();
                let mut dirty = DirtyFlags::default();
                dirty.sidebar = true;
                store_u.commit_dirty(&dirty);
                state_u.close_all_menus(&store_u);
            },
        ));
    }

    // 4. Mark all unread descendants read
    if !menu.unread_descendant_keys.is_empty() {
        let state_du = Rc::clone(state);
        let store_du = Rc::clone(&cx.store);
        let keys = menu.unread_descendant_keys.clone();
        items.push(menu_item_button(
            "sidebar-ctx-mark-children-read",
            format!("子会话全部标为已读 ({})", keys.len()),
            false,
            theme,
            move || {
                let _ = clear_threads_unread_preference(&keys);
                let _ = store_du.sync_preferences_from_authoritative();
                let mut dirty = DirtyFlags::default();
                dirty.sidebar = true;
                store_du.commit_dirty(&dirty);
                state_du.close_all_menus(&store_du);
            },
        ));
    }

    // 5. Detach / Reattach parent-child link
    if menu.has_parent_thread {
        let cx_det = cx.clone();
        let state_det = Rc::clone(state);
        let store_det = Rc::clone(&cx.store);
        let key_det = pref_key;
        items.push(menu_item_button(
            "sidebar-ctx-toggle-detach",
            if is_detached {
                "重新归入父会话".to_owned()
            } else {
                "脱离父子关系".to_owned()
            },
            false,
            theme,
            move || {
                cx_det.dispatch(UiIntent::UpdatePreferencePatch(
                    UiPreferencePatch::ToggleDetachedThread(key_det.clone()),
                ));
                state_det.close_all_menus(&store_det);
            },
        ));
    }

    // 6. Attach reference to active composer draft
    {
        let cx_ref = cx.clone();
        let state_ref = Rc::clone(state);
        let store_ref = Rc::clone(&cx.store);
        let reference = menu.reference.clone();
        items.push(menu_item_button(
            "sidebar-ctx-attach-reference",
            "引用到草稿".to_owned(),
            false,
            theme,
            move || {
                cx_ref.dispatch(UiIntent::AttachReference {
                    target_thread_id: None,
                    reference: reference.clone(),
                });
                state_ref.close_all_menus(&store_ref);
            },
        ));
    }

    // 7. Cascade archive (local only) -> CountThreadDescendants + secondary confirmation modal
    if is_local {
        let cx_arch = cx.clone();
        let state_arch = Rc::clone(state);
        let store_arch = Rc::clone(&cx.store);
        let tid = menu.reference.thread_id.clone();
        let title = menu.reference.title.clone();
        items.push(menu_item_button(
            "sidebar-ctx-archive",
            "归档会话…".to_owned(),
            true,
            theme,
            move || {
                let fallback_desc = count_loaded_descendants(&store_arch, &tid);
                cx_arch.dispatch(UiIntent::DispatchCore(Box::new(
                    UiCommand::CountThreadDescendants {
                        thread_id: tid.clone(),
                    },
                )));
                state_arch.open_archive_confirm(
                    &store_arch,
                    tid.clone(),
                    title.clone(),
                    fallback_desc,
                );
            },
        ));
    }

    menu_card("sidebar-thread-context-menu", theme, items)
}

fn count_loaded_descendants(store: &crate::store::UiStore, root_id: &str) -> usize {
    let model = store.model.borrow();
    let mut stack = vec![root_id];
    let mut visited = std::collections::BTreeSet::new();
    visited.insert(root_id);
    let mut count = 0usize;
    while let Some(pid) = stack.pop() {
        for t in &model.threads {
            if t.parent_thread_id.as_deref().map(str::trim) == Some(pid)
                && visited.insert(t.id.as_str())
            {
                count += 1;
                stack.push(t.id.as_str());
            }
        }
    }
    count
}

fn render_workspace_context_menu(
    cx: &FeatureCtx,
    state: &Rc<SidebarState>,
    theme: &NshTheme,
    menu: super::state::WorkspaceContextMenuState,
) -> AnyElement {
    let mut items: Vec<AnyElement> = Vec::new();
    let is_uncategorized = is_uncategorized_workspace_id(&menu.workspace_id);

    // 1. New thread in this workspace
    {
        let cx_new = cx.clone();
        let state_new = Rc::clone(state);
        let store_new = Rc::clone(&cx.store);
        let ws_id = menu.workspace_id.clone();
        items.push(menu_item_button(
            "sidebar-ws-ctx-new-thread",
            "在此工作区新建会话".to_owned(),
            false,
            theme,
            move || {
                cx_new.dispatch(UiIntent::NewThread {
                    workspace_id: Some(ws_id.clone()),
                    harness: None,
                    host_id: None,
                    shared_workspace_id: None,
                });
                state_new.close_all_menus(&store_new);
            },
        ));
    }

    // 2. Open workspace in OS file manager (explicit right-clicked `menu.workspace_path`, `P1-1`)
    {
        let state_fm = Rc::clone(state);
        let store_fm = Rc::clone(&cx.store);
        let ws_path = menu.workspace_path.clone();
        items.push(menu_item_button(
            "sidebar-ws-ctx-open-folder",
            "在文件管理器中打开".to_owned(),
            false,
            theme,
            move || {
                let _ = open_workspace_menu_target_with(&store_fm, &ws_path, open_workspace_folder);
                state_fm.close_all_menus(&store_fm);
            },
        ));
    }

    // 3. Open workspace in OS terminal (explicit right-clicked `menu.workspace_path`, `P1-1`)
    {
        let state_term = Rc::clone(state);
        let store_term = Rc::clone(&cx.store);
        let ws_path = menu.workspace_path.clone();
        items.push(menu_item_button(
            "sidebar-ws-ctx-open-terminal",
            "在终端中打开".to_owned(),
            false,
            theme,
            move || {
                let _ =
                    open_workspace_menu_target_with(&store_term, &ws_path, open_workspace_terminal);
                state_term.close_all_menus(&store_term);
            },
        ));
    }

    // 4. Hide workspace from sidebar (preserving SQLite history)
    if !is_uncategorized {
        let cx_hide = cx.clone();
        let state_hide = Rc::clone(state);
        let store_hide = Rc::clone(&cx.store);
        let ws_id = menu.workspace_id.clone();
        items.push(menu_item_button(
            "sidebar-ws-ctx-hide",
            "从侧栏隐藏工作区".to_owned(),
            false,
            theme,
            move || {
                cx_hide.dispatch(UiIntent::UpdatePreferencePatch(
                    UiPreferencePatch::SetHiddenWorkspace {
                        workspace_id: ws_id.clone(),
                        hidden: true,
                    },
                ));
                state_hide.close_all_menus(&store_hide);
            },
        ));
    }

    // 5. Remove workspace (migrate sessions to uncategorized)
    if !is_uncategorized {
        let cx_rm = cx.clone();
        let state_rm = Rc::clone(state);
        let store_rm = Rc::clone(&cx.store);
        let ws_id = menu.workspace_id;
        items.push(menu_item_button(
            "sidebar-ws-ctx-remove",
            "移除工作区（迁移会话至未分类）".to_owned(),
            true,
            theme,
            move || {
                cx_rm.dispatch(UiIntent::DispatchCore(Box::new(
                    UiCommand::RemoveWorkspaceMigrateToUncategorized {
                        project_id: ws_id.clone(),
                    },
                )));
                state_rm.close_all_menus(&store_rm);
            },
        ));
    }

    menu_card("sidebar-workspace-context-menu", theme, items)
}

fn render_new_thread_menu(
    cx: &FeatureCtx,
    state: &Rc<SidebarState>,
    theme: &NshTheme,
) -> AnyElement {
    let active_ws_id = {
        let model = cx.store.model.borrow();
        if !model.active_workspace_id.trim().is_empty() {
            Some(model.active_workspace_id.clone())
        } else {
            model.workspaces.first().map(|w| w.id.clone())
        }
    };
    let remote_targets: Vec<(String, String, String, String)> = {
        let model = cx.store.model.borrow();
        let mut out = Vec::new();
        for peer in &model.paired_peers {
            if peer.revoked {
                continue;
            }
            if let Some(st) = model.remote_host_states.get(&peer.host_id) {
                for sw in &st.shared_workspaces {
                    out.push((
                        peer.host_id.clone(),
                        peer.display_name.clone(),
                        sw.shared_workspace_id.clone(),
                        sw.name.clone(),
                    ));
                }
            }
        }
        out
    };

    let mut items: Vec<AnyElement> = Vec::new();
    for (harness, tid) in [
        (HarnessKind::Codex, "sidebar-new-harness-codex"),
        (HarnessKind::Agy, "sidebar-new-harness-agy"),
        (HarnessKind::Pi, "sidebar-new-harness-pi"),
    ] {
        let cx_h = cx.clone();
        let state_h = Rc::clone(state);
        let store_h = Rc::clone(&cx.store);
        let ws = active_ws_id.clone();
        items.push(menu_item_button(
            tid,
            format!("新建 {} 会话", harness.label()),
            false,
            theme,
            move || {
                cx_h.dispatch(UiIntent::NewThread {
                    workspace_id: ws.clone(),
                    harness: Some(harness),
                    host_id: None,
                    shared_workspace_id: None,
                });
                state_h.close_all_menus(&store_h);
            },
        ));
    }

    for (host_id, host_name, sw_id, sw_name) in remote_targets {
        let cx_r = cx.clone();
        let state_r = Rc::clone(state);
        let store_r = Rc::clone(&cx.store);
        let label = format!("远端 {} / {}", format_short_host_tag(&host_name), sw_name);
        items.push(menu_item_button(
            &format!("sidebar-new-remote-{host_id}-{sw_id}"),
            label,
            false,
            theme,
            move || {
                cx_r.dispatch(remote_new_thread_intent(host_id.clone(), sw_id.clone()));
                state_r.close_all_menus(&store_r);
            },
        ));
    }

    menu_card("sidebar-new-thread-menu", theme, items)
}

fn render_add_workspace_menu(
    cx: &FeatureCtx,
    state: &Rc<SidebarState>,
    theme: &NshTheme,
) -> AnyElement {
    let mut items: Vec<AnyElement> = Vec::new();

    // 1. Pick local folder via native NSH file dialog
    {
        let cx_pick = cx.clone();
        let state_pick = Rc::clone(state);
        let store_pick = Rc::clone(&cx.store);
        items.push(menu_item_button(
            "sidebar-add-ws-pick-folder",
            "选择本地文件夹…".to_owned(),
            false,
            theme,
            move || {
                state_pick.close_all_menus(&store_pick);
                if try_os().is_some() {
                    let cx_async = cx_pick.clone();
                    spawn(async move {
                        if let Ok(Some(path)) =
                            file_dialog().title("选择工作区目录").open_folder().await
                        {
                            let path_str = path.to_string_lossy().into_owned();
                            if !path_str.trim().is_empty() {
                                cx_async.dispatch(UiIntent::DispatchCore(Box::new(
                                    UiCommand::OpenWorkspace { path: path_str },
                                )));
                            }
                        }
                    });
                }
            },
        ));
    }

    // 2. Open built-in uncategorized workspace
    {
        let cx_unc = cx.clone();
        let state_unc = Rc::clone(state);
        let store_unc = Rc::clone(&cx.store);
        items.push(menu_item_button(
            "sidebar-add-ws-uncategorized",
            "打开「未分类」工作区".to_owned(),
            false,
            theme,
            move || {
                cx_unc.dispatch(UiIntent::DispatchCore(Box::new(
                    UiCommand::OpenUncategorizedWorkspace,
                )));
                state_unc.close_all_menus(&store_unc);
            },
        ));
    }

    // 3. Restore hidden workspaces if any
    let hidden_list: Vec<(String, String)> = {
        let prefs = cx.store.preferences.get();
        let model = cx.store.model.borrow();
        model
            .workspaces
            .iter()
            .filter(|ws| prefs.hidden_workspaces.contains(&ws.id))
            .map(|ws| (ws.id.clone(), ws.name.clone()))
            .collect()
    };
    for (ws_id, ws_name) in hidden_list {
        let cx_res = cx.clone();
        let state_res = Rc::clone(state);
        let store_res = Rc::clone(&cx.store);
        items.push(menu_item_button(
            &format!("sidebar-restore-ws-{ws_id}"),
            format!("恢复已隐藏：{ws_name}"),
            false,
            theme,
            move || {
                cx_res.dispatch(UiIntent::UpdatePreferencePatch(
                    UiPreferencePatch::SetHiddenWorkspace {
                        workspace_id: ws_id.clone(),
                        hidden: false,
                    },
                ));
                state_res.close_all_menus(&store_res);
            },
        ));
    }

    menu_card("sidebar-add-workspace-menu", theme, items)
}
