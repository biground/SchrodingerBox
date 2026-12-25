//! Workspaces management Settings page (`SettingsSection::Workspaces`, `WO-214`).
//!
//! Covers adding local workspaces (path input + native folder picker), search & sort, hiding/showing
//! workspaces via `UiPreferencePatch::SetHiddenWorkspace`, removing workspaces with confirmation,
//! default workspace / quick new-thread launch, per-workspace default engine preference, shared
//! workspace whitelist toggle + ID copy, and canonical 3-tier Worktree isolation policy
//! (`Allow` / `Prefer` / `Forbid`).

use std::rc::Rc;

use nsh_core::element::try_os;
use nsh_core::prelude::*;
use workbench_core::command::UiCommand;
use workbench_core::model::{
    HarnessKind, WorkspaceProject, WorktreePolicy, is_uncategorized_workspace_id,
};
use workbench_core::peer::SharedWorkspaceRecord;
use workbench_core::theme::SignalPriority;

use crate::contracts::{FeatureCtx, UiIntent, UiPreferencePatch};
use crate::platform_open::{open_workspace_folder, open_workspace_terminal};
use crate::theme::{MIN_DANGEROUS_HIT_SIZE, NshTheme, ToastTone};

use super::shell::{
    code_font_px, render_choice_pill, render_inspector_section, render_segmented_tray,
    render_text_input, ui_font_px,
};
use super::state::{
    SettingsConfirmModal, SettingsShellState, WorkspaceSortMode, filter_and_sort_workspaces,
};

/// Canonical 3-tier Worktree policy options exposed inline on every ordinary workspace row.
pub const WORKSPACE_WORKTREE_POLICY_OPTIONS: [(WorktreePolicy, &str); 3] = [
    (WorktreePolicy::Allow, "允许"),
    (WorktreePolicy::Prefer, "优先"),
    (WorktreePolicy::Forbid, "禁用"),
];

const HARNESS_PREF_OPTIONS: [(Option<HarnessKind>, &str); 4] = [
    (None, "跟随全局"),
    (Some(HarnessKind::Codex), "Codex"),
    (Some(HarnessKind::Pi), "Pi"),
    (Some(HarnessKind::Agy), "agy"),
];

pub fn render_page(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    theme: &NshTheme,
) -> AnyElement {
    let prefs = cx.store.preferences.get();
    let (workspaces, active_workspace_id, shared_workspaces) = {
        let model = cx.store.model.borrow();
        (
            model.workspaces.clone(),
            (!model.active_workspace_id.is_empty()).then(|| model.active_workspace_id.clone()),
            model.shared_workspaces.clone(),
        )
    };
    let (path_input, search_query, show_hidden, sort_mode, marked_ws_id) = {
        let d = state.drafts.borrow();
        (
            d.workspace_path_input.clone(),
            d.workspace_search_query.clone(),
            d.workspace_show_hidden,
            d.workspace_sort_mode,
            d.marked_workspace_id
                .clone()
                .or_else(|| active_workspace_id.clone()),
        )
    };
    let default_harnesses = state.project_default_harnesses.borrow().clone();
    let copied_key = state.copied_key.borrow().clone();

    let visible_workspaces =
        filter_and_sort_workspaces(&workspaces, &prefs, &search_query, show_hidden, sort_mode);

    view()
        .test_id("settings-page-workspaces")
        .w_full()
        .flex()
        .flex_col()
        .gap(px(22.))
        .child(render_add_workspace_section(
            cx,
            state,
            theme,
            path_input,
            workspaces.len(),
        ))
        .child(render_workspaces_list_section(
            cx,
            state,
            theme,
            &visible_workspaces,
            workspaces.len(),
            &prefs,
            active_workspace_id.as_deref(),
            marked_ws_id.as_deref(),
            &default_harnesses,
            &shared_workspaces,
            copied_key.as_deref(),
            search_query,
            show_hidden,
            sort_mode,
        ))
        .into_element()
}

fn render_add_workspace_section(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    theme: &NshTheme,
    path_input: String,
    total_count: usize,
) -> View {
    let ui_font = ui_font_px(theme);
    let has_path_input = !path_input.trim().is_empty();
    let hover_bg = theme.hover;
    let press_bg = theme.press_bg();
    let brand_press = theme.brand_press;
    let desc = format!("共 {total_count} 个已登记目录 · 在此调整策略不打断主窗口当前会话");

    let st_change = Rc::clone(state);
    let cx_sub = cx.clone();
    let st_sub = Rc::clone(state);
    let cx_add = cx.clone();
    let st_add = Rc::clone(state);
    let cx_browse = cx.clone();
    let st_browse = Rc::clone(state);

    render_inspector_section(theme, "添加本地工作区", Some(&desc)).child(
        view()
            .pt(px(12.))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .child(render_text_input(
                "settings-workspace-path-input",
                path_input,
                r"输入本地路径，如 D:\Projects\demo",
                theme,
                state,
                false,
                move |v: &str| {
                    st_change.drafts.borrow_mut().workspace_path_input = v.to_owned();
                    st_change.bump();
                },
                Some(Rc::new(move |_v: &str| {
                    submit_workspace_path(&cx_sub, &st_sub);
                })),
            ))
            .child(
                view()
                    .test_id("settings-btn-submit-workspace-path")
                    .h(px(34.))
                    .px(px(14.))
                    .rounded(theme.r_control)
                    .bg(if has_path_input {
                        theme.panel
                    } else {
                        theme.inset
                    })
                    .border_1()
                    .border_color(if has_path_input {
                        theme.line_strong
                    } else {
                        theme.line
                    })
                    .when(has_path_input, |btn| {
                        btn.cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .active(move |s| s.bg(press_bg))
                            .on_press(move || {
                                submit_workspace_path(&cx_add, &st_add);
                            })
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .child(
                        text("添加")
                            .text_size(ui_font)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if has_path_input {
                                theme.text
                            } else {
                                theme.text_ghost
                            }),
                    ),
            )
            .child(
                view()
                    .test_id("settings-btn-browse-workspace")
                    .h(px(34.))
                    .px(px(14.))
                    .rounded(theme.r_control)
                    .bg(theme.brand)
                    .cursor_pointer()
                    .hover(|s| s.opacity(0.9))
                    .active(move |s| s.bg(brand_press))
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .on_press(move || {
                        prompt_add_local_workspace(&cx_browse, &st_browse);
                    })
                    .child(
                        text("添加本地目录…")
                            .text_size(ui_font)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.brand_fg),
                    ),
            ),
    )
}

#[allow(clippy::too_many_arguments)]
fn render_workspaces_list_section(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    theme: &NshTheme,
    workspaces: &[WorkspaceProject],
    total_count: usize,
    prefs: &crate::theme::UiPreferences,
    main_active_id: Option<&str>,
    marked_ws_id: Option<&str>,
    default_harnesses: &std::collections::BTreeMap<String, HarnessKind>,
    shared_workspaces: &[SharedWorkspaceRecord],
    copied_key: Option<&str>,
    search_query: String,
    show_hidden: bool,
    sort_mode: WorkspaceSortMode,
) -> View {
    let ui_font = ui_font_px(theme);
    let st_search = Rc::clone(state);
    let st_toggle_hidden = Rc::clone(state);

    let toolbar = view()
        .pt(px(12.))
        .pb(px(8.))
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(10.))
        .child(view().w(px(260.)).child(render_text_input(
            "settings-workspaces-search-input",
            search_query,
            "搜索工作区名称或路径…",
            theme,
            state,
            false,
            move |q: &str| {
                st_search.drafts.borrow_mut().workspace_search_query = q.to_owned();
                st_search.bump();
            },
            None,
        )))
        .child(
            view()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .child(
                    render_segmented_tray(theme).children(
                        WorkspaceSortMode::ALL
                            .into_iter()
                            .enumerate()
                            .map(|(i, mode)| {
                                let st_s = Rc::clone(state);
                                render_choice_pill(
                                    &format!("settings-ws-sort-{i}"),
                                    mode.label(),
                                    sort_mode == mode,
                                    theme,
                                    move || {
                                        st_s.drafts.borrow_mut().workspace_sort_mode = mode;
                                        st_s.bump();
                                    },
                                )
                            }),
                    ),
                )
                .child(render_choice_pill(
                    "settings-ws-show-hidden-toggle",
                    if show_hidden {
                        "包含已隐藏"
                    } else {
                        "仅看显示中"
                    },
                    show_hidden,
                    theme,
                    move || {
                        let mut d = st_toggle_hidden.drafts.borrow_mut();
                        d.workspace_show_hidden = !d.workspace_show_hidden;
                        drop(d);
                        st_toggle_hidden.bump();
                    },
                )),
        );

    let mut section = render_inspector_section(
        theme,
        "已登记工作区与独立 Worktree 策略",
        Some("大型项目建议设为禁用 · 移除工作区时历史会话自动迁移到「未分类」"),
    )
    .child(toolbar);

    if workspaces.is_empty() {
        let empty_msg = if total_count == 0 {
            "暂无已登记工作区。点击上方「添加本地目录…」或输入本地路径即可打开新项目。"
        } else {
            "当前筛选条件下无匹配工作区。"
        };
        return section.child(
            view().py(px(20.)).child(
                text(empty_msg)
                    .text_size(ui_font)
                    .text_color(theme.text_faint),
            ),
        );
    }

    let len = workspaces.len();
    for (idx, ws) in workspaces.iter().enumerate() {
        let is_last = idx + 1 == len;
        let is_main_active = main_active_id == Some(ws.id.as_str());
        let is_marked = marked_ws_id == Some(ws.id.as_str());
        let is_hidden = prefs.is_workspace_hidden(&ws.id);
        let default_harness = default_harnesses.get(&ws.id).copied();
        let shared_record = shared_workspaces.iter().find(|sw| sw.project_id == ws.id);
        section = section.child(render_workspace_row(
            cx,
            state,
            theme,
            idx,
            ws,
            is_main_active,
            is_marked,
            is_hidden,
            default_harness,
            shared_record,
            copied_key,
            is_last,
        ));
    }

    section
}

#[allow(clippy::too_many_arguments)]
fn render_workspace_row(
    cx: &FeatureCtx,
    state: &Rc<SettingsShellState>,
    theme: &NshTheme,
    idx: usize,
    ws: &WorkspaceProject,
    is_main_active: bool,
    is_marked: bool,
    is_hidden: bool,
    default_harness: Option<HarnessKind>,
    shared_record: Option<&SharedWorkspaceRecord>,
    copied_key: Option<&str>,
    is_last: bool,
) -> View {
    let ui_font = ui_font_px(theme);
    let hover_bg = theme.hover;
    let press_bg = theme.press_bg();
    let press_danger_bg = theme.press_danger_bg();
    let err_sig = theme.signal(SignalPriority::Error);
    let warn_sig = theme.signal(SignalPriority::Pending);

    let is_uncategorized = is_uncategorized_workspace_id(&ws.id);
    let is_shared = shared_record.is_some_and(|r| r.enabled);
    let existing_shared_id = shared_record.map(|r| r.shared_workspace_id.clone());
    let copy_key = format!("settings-ws-shared-id-{}", ws.id);
    let is_copied = copied_key == Some(copy_key.as_str());

    let ws_id_new = ws.id.clone();
    let ws_id_mark = ws.id.clone();
    let ws_name_mark = ws.name.clone();
    let ws_path_dir = ws.path.clone();
    let ws_path_term = ws.path.clone();
    let ws_id_hide = ws.id.clone();
    let ws_name_hide = ws.name.clone();
    let ws_id_share = ws.id.clone();
    let toggle_shared_id = existing_shared_id.clone();
    let ws_id_remove = ws.id.clone();
    let ws_name_remove = ws.name.clone();

    let cx_new = cx.clone();
    let st_new = Rc::clone(state);
    let st_def = Rc::clone(state);
    let st_dir = Rc::clone(state);
    let st_term = Rc::clone(state);
    let cx_hide = cx.clone();
    let st_hide = Rc::clone(state);
    let cx_share = cx.clone();
    let st_share = Rc::clone(state);
    let st_remove = Rc::clone(state);

    let top_right: AnyElement = if is_uncategorized {
        text("内置默认区 · 承接已移除工作区的历史会话")
            .text_size(ui_font)
            .text_color(theme.text_faint)
            .into_element()
    } else {
        view()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(10.))
            .flex_shrink_0()
            .child(
                view()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        text("Worktree")
                            .font_family(theme.fonts.mono_stack.clone())
                            .text_size(code_font_px(theme))
                            .text_color(theme.text_faint),
                    )
                    .child(
                        render_segmented_tray(theme).children(
                            WORKSPACE_WORKTREE_POLICY_OPTIONS
                                .into_iter()
                                .map(|(policy, label)| {
                                    let selected = ws.worktree_policy == policy;
                                    let pid = ws.id.clone();
                                    let cx_wt = cx.clone();
                                    let st_wt = Rc::clone(state);
                                    let pill_id = format!("settings-ws-wt-{idx}-{}", policy.code());
                                    let on_pick = move || {
                                        cx_wt.dispatch(UiIntent::DispatchCore(Box::new(
                                            UiCommand::SetProjectWorktreePolicy {
                                                project_id: pid.clone(),
                                                policy,
                                            },
                                        )));
                                        st_wt.show_toast(
                                            ToastTone::Success,
                                            format!(
                                                "已更新 Worktree 隔离策略为「{}」",
                                                policy.label()
                                            ),
                                        );
                                    };
                                    if selected && policy == WorktreePolicy::Forbid {
                                        view()
                                            .test_id(&pill_id)
                                            .h(px(32.))
                                            .px(px(10.))
                                            .rounded(theme.r_chip)
                                            .cursor_pointer()
                                            .bg(err_sig.bg)
                                            .border_1()
                                            .border_color(err_sig.border)
                                            .hover(|s| s.opacity(0.9))
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(6.))
                                            .on_press(on_pick)
                                            .child(
                                                view()
                                                    .w(px(6.))
                                                    .h(px(6.))
                                                    .rounded_full()
                                                    .bg(err_sig.dot),
                                            )
                                            .child(
                                                text(label)
                                                    .text_size(ui_font)
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(err_sig.ink),
                                            )
                                    } else {
                                        render_choice_pill(
                                            &pill_id, label, selected, theme, on_pick,
                                        )
                                    }
                                }),
                        ),
                    ),
            )
            .child(
                view()
                    .test_id(&format!("settings-ws-remove-{idx}"))
                    .min_w(px(MIN_DANGEROUS_HIT_SIZE))
                    .h(px(34.))
                    .px(px(12.))
                    .rounded(theme.r_control)
                    .bg(Hsla::transparent_black())
                    .border_1()
                    .border_color(err_sig.border)
                    .cursor_pointer()
                    .hover(move |s| s.bg(err_sig.bg))
                    .active(move |s| s.bg(press_danger_bg))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_press(move || {
                        st_remove.set_confirm_modal(Some(SettingsConfirmModal::RemoveWorkspace {
                            project_id: ws_id_remove.clone(),
                            name: ws_name_remove.clone(),
                        }));
                    })
                    .child(
                        text("移除")
                            .text_size(ui_font)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(err_sig.ink),
                    ),
            )
            .into_element()
    };

    view()
        .test_id(&format!("settings-ws-row-{idx}"))
        .w_full()
        .py(px(14.))
        .when(!is_last, |row| row.border_b_1().border_color(theme.line))
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(
            view()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(12.))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(220.))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            view()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    text(SharedString::from(ws.name.clone()))
                                        .text_size(ui_font)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.text)
                                        .truncate(),
                                )
                                .when(is_uncategorized, |row| {
                                    row.child(badge_chip(
                                        theme,
                                        "内置",
                                        theme.inset,
                                        theme.line,
                                        theme.text_faint,
                                    ))
                                })
                                .when(is_main_active, |row| {
                                    row.child(badge_chip(
                                        theme,
                                        "主窗当前",
                                        theme.accent_soft,
                                        theme.brand.opacity(0.35),
                                        theme.brand,
                                    ))
                                })
                                .when(is_marked && !is_main_active, |row| {
                                    row.child(badge_chip(
                                        theme,
                                        "当前标记",
                                        theme.panel,
                                        theme.line_strong,
                                        theme.text,
                                    ))
                                })
                                .when(is_hidden, |row| {
                                    row.child(badge_chip(
                                        theme,
                                        "已在侧栏隐藏",
                                        theme.inset,
                                        theme.line_strong,
                                        theme.text_faint,
                                    ))
                                })
                                .when(ws.is_unity_project, |row| {
                                    row.child(badge_chip(
                                        theme,
                                        "Unity · 建议禁用",
                                        warn_sig.bg,
                                        warn_sig.border,
                                        warn_sig.ink,
                                    ))
                                })
                                .when(is_shared, |row| {
                                    row.child(badge_chip(
                                        theme,
                                        "已共享",
                                        theme.panel,
                                        theme.line_strong,
                                        theme.text_muted,
                                    ))
                                }),
                        )
                        .child(
                            text(SharedString::from(ws.path.clone()))
                                .font_family(theme.fonts.mono_stack.clone())
                                .text_size(code_font_px(theme))
                                .text_color(theme.text_faint)
                                .truncate(),
                        ),
                )
                .child(top_right),
        )
        .child(
            view()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.))
                        .child(action_chip(
                            &format!("settings-ws-new-thread-{idx}"),
                            "新建会话",
                            theme,
                            hover_bg,
                            press_bg,
                            move || {
                                cx_new.dispatch(UiIntent::NewThread {
                                    workspace_id: Some(ws_id_new.clone()),
                                    harness: None,
                                    host_id: None,
                                    shared_workspace_id: None,
                                });
                                st_new.show_toast(
                                    ToastTone::Success,
                                    "已通知主窗口在该工作区新建会话",
                                );
                            },
                        ))
                        .when(!is_marked, |row| {
                            row.child(action_chip(
                                &format!("settings-ws-mark-current-{idx}"),
                                "标记关注",
                                theme,
                                hover_bg,
                                press_bg,
                                move || {
                                    st_def.drafts.borrow_mut().marked_workspace_id =
                                        Some(ws_id_mark.clone());
                                    st_def.show_toast(
                                        ToastTone::Info,
                                        format!(
                                            "已在当前设置窗标记「{ws_name_mark}」（仅本次展示，不影响全局默认持久化）"
                                        ),
                                    );
                                },
                            ))
                        })
                        .child(action_chip(
                            &format!("settings-ws-open-dir-{idx}"),
                            "打开目录",
                            theme,
                            hover_bg,
                            press_bg,
                            move || match open_workspace_folder(&ws_path_dir) {
                                Ok(_) => {
                                    st_dir.show_toast(
                                        ToastTone::Info,
                                        format!("已在资源管理器中打开：{ws_path_dir}"),
                                    );
                                }
                                Err(err) => {
                                    st_dir.show_toast(ToastTone::Error, err);
                                }
                            },
                        ))
                        .child(action_chip(
                            &format!("settings-ws-open-term-{idx}"),
                            "打开终端",
                            theme,
                            hover_bg,
                            press_bg,
                            move || match open_workspace_terminal(&ws_path_term) {
                                Ok(_) => {
                                    st_term.show_toast(
                                        ToastTone::Info,
                                        format!("已在终端中打开：{ws_path_term}"),
                                    );
                                }
                                Err(err) => {
                                    st_term.show_toast(ToastTone::Error, err);
                                }
                            },
                        ))
                        .when(!is_uncategorized, |row| {
                            row.child(action_chip(
                                &format!("settings-ws-toggle-hidden-{idx}"),
                                if is_hidden {
                                    "在侧栏显示"
                                } else {
                                    "从侧栏隐藏"
                                },
                                theme,
                                hover_bg,
                                press_bg,
                                move || {
                                    cx_hide.dispatch(UiIntent::UpdatePreferencePatch(
                                        UiPreferencePatch::SetHiddenWorkspace {
                                            workspace_id: ws_id_hide.clone(),
                                            hidden: !is_hidden,
                                        },
                                    ));
                                    st_hide.show_toast(
                                        ToastTone::Info,
                                        if is_hidden {
                                            format!("已恢复工作区「{ws_name_hide}」在侧栏显示")
                                        } else {
                                            format!(
                                                "已在侧栏隐藏工作区「{ws_name_hide}」（历史保留）"
                                            )
                                        },
                                    );
                                },
                            ))
                        })
                        .when(!is_uncategorized, |row| {
                            row.child(
                                view()
                                    .test_id(&format!("settings-ws-toggle-shared-{idx}"))
                                    .h(px(32.))
                                    .px(px(10.))
                                    .rounded(theme.r_chip)
                                    .bg(if is_shared {
                                        theme.accent_soft
                                    } else {
                                        theme.inset
                                    })
                                    .border_1()
                                    .border_color(if is_shared {
                                        theme.brand.opacity(0.4)
                                    } else {
                                        theme.line
                                    })
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .flex()
                                    .items_center()
                                    .on_press(move || {
                                        cx_share.dispatch(UiIntent::DispatchCore(Box::new(
                                            UiCommand::SetSharedWorkspaceEnabled {
                                                project_id: ws_id_share.clone(),
                                                shared_workspace_id: toggle_shared_id.clone(),
                                                enabled: !is_shared,
                                            },
                                        )));
                                        st_share.show_toast(
                                            ToastTone::Info,
                                            if !is_shared {
                                                "已请求开放共享工作区白名单"
                                            } else {
                                                "已请求停用共享工作区白名单"
                                            },
                                        );
                                    })
                                    .child(
                                        text(if is_shared {
                                            "停用共享"
                                        } else {
                                            "开放共享"
                                        })
                                        .text_size(ui_font)
                                        .text_color(
                                            if is_shared {
                                                theme.brand
                                            } else {
                                                theme.text_muted
                                            },
                                        ),
                                    ),
                            )
                        })
                        .when_some(existing_shared_id.filter(|_| is_shared), |row, sw_id| {
                            let sw_copy = sw_id.clone();
                            let st_copy = Rc::clone(state);
                            let key_copy = copy_key.clone();
                            row.child(
                                view()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        text(SharedString::from(sw_id))
                                            .font_family(theme.fonts.mono_stack.clone())
                                            .text_size(code_font_px(theme))
                                            .text_color(theme.text_faint),
                                    )
                                    .child(action_chip(
                                        &format!("settings-ws-copy-shared-{idx}"),
                                        if is_copied {
                                            "✓ 已复制"
                                        } else {
                                            "复制 ID"
                                        },
                                        theme,
                                        hover_bg,
                                        press_bg,
                                        move || {
                                            if try_os().is_some() {
                                                let _ = set_clipboard_text(sw_copy.clone());
                                            }
                                            st_copy.mark_copied(key_copy.clone());
                                        },
                                    )),
                            )
                        }),
                )
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            text("默认引擎：")
                                .text_size(ui_font)
                                .text_color(theme.text_faint),
                        )
                        .children(HARNESS_PREF_OPTIONS.into_iter().enumerate().map(
                            |(h_idx, (target_kind, label))| {
                                let selected = default_harness == target_kind;
                                let pid = ws.id.clone();
                                let st_h = Rc::clone(state);
                                render_choice_pill(
                                    &format!("settings-ws-harness-{idx}-{h_idx}"),
                                    label,
                                    selected,
                                    theme,
                                    move || match st_h
                                        .set_project_default_harness(pid.clone(), target_kind)
                                    {
                                        Ok(()) => {
                                            st_h.show_toast(
                                                ToastTone::Success,
                                                match target_kind {
                                                    Some(kind) => format!(
                                                        "已将该项目的默认引擎设为 {}",
                                                        kind.label()
                                                    ),
                                                    None => "已将该项目的默认引擎恢复为跟随全局"
                                                        .to_string(),
                                                },
                                            );
                                        }
                                        Err(err) => {
                                            st_h.show_toast(ToastTone::Error, err);
                                        }
                                    },
                                )
                            },
                        )),
                ),
        )
}

fn action_chip(
    test_id: &str,
    label: &str,
    theme: &NshTheme,
    hover_bg: Hsla,
    press_bg: Hsla,
    on_press: impl Fn() + 'static,
) -> View {
    view()
        .test_id(test_id)
        .h(px(32.))
        .px(px(10.))
        .rounded(theme.r_chip)
        .bg(theme.inset)
        .border_1()
        .border_color(theme.line)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(press_bg))
        .flex()
        .items_center()
        .on_press(on_press)
        .child(
            text(SharedString::from(label.to_owned()))
                .text_size(ui_font_px(theme))
                .text_color(theme.text),
        )
}

fn badge_chip(theme: &NshTheme, label: &'static str, bg: Hsla, border: Hsla, fg: Hsla) -> View {
    view()
        .px(px(8.))
        .py(px(2.))
        .rounded(theme.r_chip)
        .bg(bg)
        .border_1()
        .border_color(border)
        .flex()
        .items_center()
        .child(
            text(label)
                .text_size(ui_font_px(theme))
                .font_weight(FontWeight::MEDIUM)
                .text_color(fg),
        )
}

pub(crate) fn submit_workspace_path(cx: &FeatureCtx, state: &Rc<SettingsShellState>) {
    let path = state
        .drafts
        .borrow()
        .workspace_path_input
        .trim()
        .to_string();
    if path.is_empty() {
        return;
    }
    cx.dispatch(UiIntent::DispatchCore(Box::new(UiCommand::OpenWorkspace {
        path: path.clone(),
    })));
    state.drafts.borrow_mut().workspace_path_input.clear();
    state.show_toast(ToastTone::Success, format!("已添加本地工作区：{path}"));
}

fn prompt_add_local_workspace(cx: &FeatureCtx, state: &Rc<SettingsShellState>) {
    if try_os().is_none() {
        return;
    }
    let cx_pick = cx.clone();
    let st_pick = Rc::clone(state);
    spawn(async move {
        let answer = file_dialog()
            .title("选择本地工作区目录")
            .button_label("选择")
            .open_folder()
            .await;
        match answer {
            Ok(Some(dir)) => {
                let path = dir.to_string_lossy().into_owned();
                cx_pick.dispatch(UiIntent::DispatchCore(Box::new(UiCommand::OpenWorkspace {
                    path: path.clone(),
                })));
                st_pick.show_toast(ToastTone::Success, format!("已添加本地工作区：{path}"));
            }
            Ok(None) => {}
            Err(err) => {
                st_pick.show_toast(ToastTone::Error, format!("打开目录选择框失败：{err}"));
            }
        }
    });
}
