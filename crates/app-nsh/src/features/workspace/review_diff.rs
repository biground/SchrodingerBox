//! `审阅 -> 改动` sub-tab: Confirmed Session Changes + Worktree Git Status/Diff with line-level
//! [`DiffAnchor`] annotations, large-diff folding protection, stale rebind/remove controls,
//! and strict per-`(thread_id, dir)` Git & editor isolation (`WO-211`).

use std::rc::Rc;

use nsh_base::input;
use nsh_core::prelude::*;
use workbench_core::model::{DiffLineKind, UnifiedDiffFile};
use workbench_core::theme::{SignalPriority, ThemeMode};

use crate::contracts::{DraftMutation, FeatureCtx, UiIntent};
use crate::theme::{NshTheme, current_theme, with_neutral_focus};

use super::WorkspaceController;
use super::diff_preflight::{
    DEFAULT_DIFF_MAX_RENDER_LINES, DiffAnchor, GitGroup, GitRow, diff_full_expand_key,
    plan_diff_render_lines,
};

/// Mode toggle inside `RightPanelRoute::Review(ReviewSubTab::Diff)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiffSectionMode {
    #[default]
    ConfirmedChanges,
    WorktreeGit,
}

impl DiffSectionMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::ConfirmedChanges => "会话改动",
            Self::WorktreeGit => "工作区 Git",
        }
    }
}

/// Renders a read-only unified diff card with large-diff folding protection.
pub fn render_unified_diff_readonly(
    theme: &NshTheme,
    test_id: &str,
    file: &UnifiedDiffFile,
    show_all_lines: bool,
) -> AnyElement {
    render_unified_diff_card_inner(theme, test_id, file, false, show_all_lines, None, None)
}

fn render_unified_diff_card_inner(
    theme: &NshTheme,
    test_id: &str,
    file: &UnifiedDiffFile,
    collapsed: bool,
    show_all_lines: bool,
    on_toggle_collapse: Option<Rc<dyn Fn()>>,
    on_toggle_full_expand: Option<Rc<dyn Fn()>>,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let code_font = px(theme.typo.code_size.max(13.));
    let added_bg = match theme.mode {
        ThemeMode::Light => theme.good.opacity(0.11),
        ThemeMode::Dark => theme.good.opacity(0.16),
    };
    let removed_bg = match theme.mode {
        ThemeMode::Light => theme.bad.opacity(0.11),
        ThemeMode::Dark => theme.bad.opacity(0.16),
    };
    let hover_bg = theme.hover;

    let mut header = view()
        .w_full()
        .px(px(10.))
        .py(px(7.))
        .bg(theme.raised)
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            view().flex_1().min_w(px(0.)).child(
                text(SharedString::from(file.path.clone()))
                    .font_family(theme.fonts.mono_stack.clone())
                    .text_size(ui_font)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text)
                    .truncate(),
            ),
        )
        .child(
            view()
                .flex_shrink_0()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(
                    text(SharedString::from(format!("+{}", file.additions)))
                        .font_family(theme.fonts.mono_stack.clone())
                        .text_size(ui_font)
                        .text_color(theme.good_ink),
                )
                .child(
                    text(SharedString::from(format!("-{}", file.deletions)))
                        .font_family(theme.fonts.mono_stack.clone())
                        .text_size(ui_font)
                        .text_color(theme.bad),
                ),
        );

    if let Some(toggle) = on_toggle_collapse {
        header = header
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_press(move || toggle());
    }

    let mut card = view()
        .test_id(test_id)
        .w_full()
        .rounded(theme.r_control)
        .bg(theme.inset)
        .border_1()
        .border_color(theme.line)
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(header);

    if collapsed {
        return card.into_element();
    }

    let plan = plan_diff_render_lines(
        file,
        (!show_all_lines).then_some(DEFAULT_DIFF_MAX_RENDER_LINES),
    );

    let mut lines_box = view()
        .w_full()
        .border_t_1()
        .border_color(theme.line)
        .bg(theme.inset)
        .flex()
        .flex_col();

    for (vis_ix, (hunk_ix, line_limit)) in plan.visible_hunks.into_iter().enumerate() {
        let hunk = &file.hunks[hunk_ix];
        let mut hunk_el = view()
            .w_full()
            .flex()
            .flex_col()
            .when(vis_ix > 0, |el| el.border_t_1().border_color(theme.line))
            .child(
                view()
                    .w_full()
                    .px(px(10.))
                    .py(px(3.))
                    .bg(theme.raised.opacity(0.65))
                    .child(
                        text(SharedString::from(hunk.header.clone()))
                            .font_family(theme.fonts.mono_stack.clone())
                            .text_size(code_font)
                            .text_color(theme.text_faint)
                            .truncate(),
                    ),
            );

        for line in hunk.lines.iter().take(line_limit) {
            let (row_bg, marker, marker_color, text_color) = match line.kind {
                DiffLineKind::Added => (Some(added_bg), "+", theme.good_ink, theme.text),
                DiffLineKind::Removed => (Some(removed_bg), "-", theme.bad, theme.text),
                DiffLineKind::Context => (None, " ", theme.text_ghost, theme.text_muted),
            };
            let line_no = line
                .new_line
                .or(line.old_line)
                .map(|n| format!("{n:>4}"))
                .unwrap_or_else(|| "    ".to_owned());
            let code_text = if line.content.is_empty() {
                " ".to_owned()
            } else {
                line.content.clone()
            };
            hunk_el = hunk_el.child(
                view()
                    .w_full()
                    .px(px(8.))
                    .py(px(1.))
                    .when_some(row_bg, |el, bg| el.bg(bg))
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(6.))
                    .child(
                        view().w(px(36.)).flex_shrink_0().child(
                            text(SharedString::from(line_no))
                                .font_family(theme.fonts.mono_stack.clone())
                                .text_size(code_font)
                                .text_color(theme.text_ghost),
                        ),
                    )
                    .child(
                        view().w(px(12.)).flex_shrink_0().child(
                            text(marker)
                                .font_family(theme.fonts.mono_stack.clone())
                                .text_size(code_font)
                                .text_color(marker_color),
                        ),
                    )
                    .child(
                        view().flex_1().min_w(px(0.)).child(
                            text(SharedString::from(code_text))
                                .font_family(theme.fonts.mono_stack.clone())
                                .text_size(code_font)
                                .text_color(text_color)
                                .whitespace_normal(),
                        ),
                    ),
            );
        }
        lines_box = lines_box.child(hunk_el);
    }

    card = card.child(lines_box);

    if let Some(toggle_full) = on_toggle_full_expand
        && (plan.omitted_lines > 0
            || (show_all_lines && plan.total_lines > DEFAULT_DIFF_MAX_RENDER_LINES))
    {
        let btn_label = if plan.omitted_lines > 0 {
            format!("显示全部 {} 行", plan.total_lines)
        } else {
            format!("收起至前 {DEFAULT_DIFF_MAX_RENDER_LINES} 行")
        };
        card = card.child(
            view()
                .w_full()
                .px(px(10.))
                .py(px(6.))
                .border_t_1()
                .border_color(theme.line)
                .bg(theme.raised.opacity(0.75))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    text(SharedString::from(format!("共 {} 行", plan.total_lines)))
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                )
                .child(with_neutral_focus(
                    view()
                        .test_id(&format!("{test_id}-expand-toggle"))
                        .px(px(10.))
                        .py(px(4.))
                        .rounded(theme.r_control)
                        .bg(theme.panel)
                        .border_1()
                        .border_color(theme.line_strong)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_press(move || toggle_full())
                        .child(
                            text(SharedString::from(btn_label))
                                .text_size(ui_font)
                                .text_color(theme.text),
                        ),
                    theme,
                )),
        );
    }

    card.into_element()
}

/// Renders the `审阅 -> 改动` sub-tab (switching cleanly between Session Confirmed Changes and
/// Local Worktree Git Diff with interactive line-level annotations).
pub fn render_diff_subtab(cx: FeatureCtx, ctl: Rc<WorkspaceController>) -> AnyElement {
    let theme = current_theme();
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let code_font = px(theme.typo.code_size.max(13.));

    let (is_remote, active_tid, confirmed_files, remote_diff_denied) = {
        let model = cx.store.model.borrow();
        let is_remote = model.active_remote_thread().is_some();
        let thread = model.active_display_thread();
        let tid = thread.map(|t| t.id.clone());
        let files = thread
            .map(|t| t.confirmed_file_changes())
            .unwrap_or_default();
        let denied = model.active_remote_thread().is_some_and(|r| {
            ctl.remote_changes_denied
                .borrow()
                .as_ref()
                .is_some_and(|(h, t)| h == &r.host_id && t == &r.summary.thread_id)
                || model
                    .remote_capabilities_for(&r.host_id, Some(&r.shared_workspace_id))
                    .is_some_and(|caps| !caps.capabilities.allow_read_diff)
        });
        (is_remote, tid, files, denied)
    };

    let mode = {
        let raw = ctl.diff_section_mode.get();
        if is_remote && raw == DiffSectionMode::WorktreeGit {
            DiffSectionMode::ConfirmedChanges
        } else {
            raw
        }
    };

    let expected_scope = ctl.current_git_scope(&cx.store);
    let git_scope_matches = ctl.git_snapshot_scope.borrow().as_ref() == expected_scope.as_ref()
        && expected_scope.is_some();
    let git_count = if git_scope_matches {
        ctl.git_snapshot
            .borrow()
            .as_ref()
            .and_then(|res| res.as_ref().ok())
            .map_or(0, |snap| snap.rows.len())
    } else {
        0
    };

    let hover_bg = theme.hover;
    let mode_bar = view()
        .test_id("workspace-diff-mode-bar")
        .w_full()
        .px(px(12.))
        .py(px(8.))
        .border_b_1()
        .border_color(theme.line)
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.))
        .children(
            [
                (
                    DiffSectionMode::ConfirmedChanges,
                    confirmed_files.len(),
                    false,
                ),
                (DiffSectionMode::WorktreeGit, git_count, is_remote),
            ]
            .into_iter()
            .enumerate()
            .map(|(ix, (m, count, disabled))| {
                let on = m == mode;
                let ctl_sw = Rc::clone(&ctl);
                let cx_sw = cx.clone();
                let label = if count > 0 && !disabled {
                    format!("{} ({count})", m.label())
                } else {
                    m.label().to_owned()
                };
                with_neutral_focus(
                    view()
                        .test_id(&format!("btn-diff-mode-{ix}"))
                        .flex_1()
                        .px(px(10.))
                        .py(px(5.))
                        .rounded(theme.r_control)
                        .bg(if on {
                            theme.raised
                        } else {
                            theme.panel.opacity(0.0)
                        })
                        .border_1()
                        .border_color(if on {
                            theme.line_strong
                        } else {
                            theme.panel.opacity(0.0)
                        })
                        .when(!disabled, |el| {
                            el.cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_press(move || {
                                    ctl_sw.set_diff_section_mode(m, &cx_sw);
                                })
                        })
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            text(SharedString::from(label))
                                .text_size(ui_font)
                                .font_weight(if on {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if disabled {
                                    theme.text_faint
                                } else if on {
                                    theme.text
                                } else {
                                    theme.text_muted
                                })
                                .truncate(),
                        ),
                    &theme,
                )
            }),
        );

    let content: AnyElement = match mode {
        DiffSectionMode::ConfirmedChanges => render_confirmed_changes_body(
            cx,
            ctl,
            &theme,
            ui_font,
            is_remote,
            active_tid.as_deref(),
            confirmed_files,
            remote_diff_denied,
        ),
        DiffSectionMode::WorktreeGit => {
            render_worktree_git_body(cx, ctl, &theme, ui_font, code_font)
        }
    };

    view()
        .test_id("workspace-diff-subtab")
        .size_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(mode_bar)
        .child(content)
        .into_element()
}

#[allow(clippy::too_many_arguments)]
fn render_confirmed_changes_body(
    cx: FeatureCtx,
    ctl: Rc<WorkspaceController>,
    theme: &NshTheme,
    ui_font: Points,
    is_remote: bool,
    active_tid: Option<&str>,
    confirmed_files: Vec<UnifiedDiffFile>,
    remote_diff_denied: bool,
) -> AnyElement {
    let mut list = scroll()
        .test_id("workspace-confirmed-diff-scroll")
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .p(px(12.))
        .flex()
        .flex_col()
        .gap(px(10.));

    let focus_path = ctl.focus_change_path.borrow().clone();
    if let Some(ref fp) = focus_path
        && !confirmed_files.iter().any(|f| f.path == *fp)
    {
        list = list.child(
            view()
                .w_full()
                .p(px(10.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .child(
                    text(SharedString::from(format!(
                        "该文件不在本次已确认改动中：{fp}"
                    )))
                    .text_size(ui_font)
                    .text_color(theme.text_muted),
                ),
        );
    }

    if confirmed_files.is_empty() {
        let ctl_git = Rc::clone(&ctl);
        let cx_git = cx.clone();
        let hover_bg = theme.hover;
        return list
            .child(
                view()
                    .test_id("workspace-confirmed-diff-empty")
                    .w_full()
                    .py(px(24.))
                    .px(px(12.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        text(if is_remote && remote_diff_denied {
                            "当前远端授权未开放改动与 Diff 查看"
                        } else {
                            "当前会话暂无已确认改动"
                        })
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                    )
                    .when(!is_remote, |col| {
                        col.child(with_neutral_focus(
                            view()
                                .test_id("btn-empty-confirmed-to-git")
                                .px(px(12.))
                                .py(px(6.))
                                .rounded(theme.r_control)
                                .bg(theme.raised)
                                .border_1()
                                .border_color(theme.line_strong)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_press(move || {
                                    ctl_git.set_diff_section_mode(
                                        DiffSectionMode::WorktreeGit,
                                        &cx_git,
                                    );
                                })
                                .child(
                                    text("查看工作区 Git 状态")
                                        .text_size(ui_font)
                                        .text_color(theme.text),
                                ),
                            theme,
                        ))
                    }),
            )
            .into_element();
    }

    let scope_tid = active_tid.unwrap_or("draft");
    let collapsed_set = ctl.collapsed_diff_keys.borrow().clone();

    for (ix, file) in confirmed_files.iter().enumerate() {
        let path_key = file.path.clone();
        let collapsed = collapsed_set.contains(&path_key);
        let full_key = diff_full_expand_key(&format!("confirmed:{scope_tid}"), &file.path);
        let full_expanded = collapsed_set.contains(&full_key);
        let is_focused = focus_path.as_deref() == Some(file.path.as_str());

        let ctl_col = Rc::clone(&ctl);
        let key_col = path_key.clone();
        let ctl_full = Rc::clone(&ctl);
        let key_full = full_key.clone();

        let card_el = render_unified_diff_card_inner(
            theme,
            &format!("confirmed-change-{ix}"),
            file,
            collapsed,
            full_expanded,
            Some(Rc::new(move || ctl_col.toggle_diff_key(key_col.clone()))),
            Some(Rc::new(move || ctl_full.toggle_diff_key(key_full.clone()))),
        );

        list = list.child(
            view()
                .w_full()
                .when(is_focused, |w| {
                    w.rounded(theme.r_control)
                        .border_1()
                        .border_color(theme.brand)
                })
                .child(card_el),
        );
    }

    list.into_element()
}

fn render_worktree_git_body(
    cx: FeatureCtx,
    ctl: Rc<WorkspaceController>,
    theme: &NshTheme,
    ui_font: Points,
    code_font: Points,
) -> AnyElement {
    let hover_bg = theme.hover;
    let current_scope = ctl.current_git_scope(&cx.store);
    let dir_opt = current_scope.as_ref().map(|(_, dir)| dir.clone());
    // P1-5: NEVER display a cached snapshot belonging to a different `(thread_id, dir)`!
    let snapshot_opt = if ctl.git_snapshot_scope.borrow().as_ref() == current_scope.as_ref()
        && current_scope.is_some()
    {
        ctl.git_snapshot.borrow().clone()
    } else {
        None
    };
    let selected_row = if snapshot_opt.is_some() {
        ctl.selected_git_row.borrow().clone()
    } else {
        None
    };

    let ctl_refresh = Rc::clone(&ctl);
    let cx_refresh = cx.clone();

    let mut list = scroll()
        .test_id("workspace-git-diff-scroll")
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .p(px(12.))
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
                .gap(px(8.))
                .child(
                    view().flex_1().min_w(px(0.)).child(
                        text(SharedString::from(
                            dir_opt
                                .clone()
                                .unwrap_or_else(|| "未绑定本地目录".to_owned()),
                        ))
                        .text_size(ui_font)
                        .text_color(theme.text_muted)
                        .truncate(),
                    ),
                )
                .child(with_neutral_focus(
                    view()
                        .test_id("btn-git-refresh")
                        .px(px(10.))
                        .py(px(5.))
                        .rounded(theme.r_control)
                        .bg(theme.raised)
                        .border_1()
                        .border_color(theme.line_strong)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_press(move || ctl_refresh.refresh_git(&cx_refresh, None))
                        .child(text("刷新").text_size(ui_font).text_color(theme.text)),
                    theme,
                )),
        );

    match snapshot_opt {
        None => {
            list = list.child(
                view().w_full().py(px(16.)).child(
                    text(if dir_opt.is_none() {
                        "当前未绑定本地工作区目录"
                    } else {
                        "正在读取工作区 Git 状态…"
                    })
                    .text_size(ui_font)
                    .text_color(theme.text_muted),
                ),
            );
        }
        Some(Err(err)) => {
            let not_repo = err.to_ascii_lowercase().contains("not a git repository");
            let ctl_back = Rc::clone(&ctl);
            let cx_back = cx.clone();
            list = list.child(
                view()
                    .w_full()
                    .p(px(12.))
                    .rounded(theme.r_shell)
                    .bg(theme.raised)
                    .border_1()
                    .border_color(theme.line)
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        text(SharedString::from(if not_repo {
                            "此目录不是 Git 仓库".to_owned()
                        } else {
                            format!("读取 Git 失败：{err}")
                        }))
                        .text_size(ui_font)
                        .text_color(theme.text)
                        .whitespace_normal(),
                    )
                    .child(with_neutral_focus(
                        view()
                            .test_id("btn-git-err-to-confirmed")
                            .px(px(10.))
                            .py(px(5.))
                            .rounded(theme.r_control)
                            .bg(theme.inset)
                            .border_1()
                            .border_color(theme.line)
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_press(move || {
                                ctl_back.set_diff_section_mode(
                                    DiffSectionMode::ConfirmedChanges,
                                    &cx_back,
                                );
                            })
                            .child(text("看会话改动").text_size(ui_font).text_color(theme.text)),
                        theme,
                    )),
            );
        }
        Some(Ok(snapshot)) => {
            if snapshot.rows.is_empty() {
                list = list.child(
                    view().w_full().py(px(16.)).child(
                        text("工作区干净，暂无未提交改动")
                            .text_size(ui_font)
                            .text_color(theme.text_muted),
                    ),
                );
            } else {
                for group in GitGroup::ALL {
                    let group_rows: Vec<&GitRow> =
                        snapshot.rows.iter().filter(|r| r.group == group).collect();
                    if group_rows.is_empty() {
                        continue;
                    }
                    list = list.child(
                        text(SharedString::from(format!(
                            "{} ({})",
                            group.label(),
                            group_rows.len()
                        )))
                        .text_size(ui_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_muted),
                    );
                    for (ix, row) in group_rows.into_iter().enumerate() {
                        let is_sel = selected_row.as_ref() == Some(row);
                        let click_row = row.clone();
                        let ctl_sel = Rc::clone(&ctl);
                        let cx_sel = cx.clone();
                        list = list.child(with_neutral_focus(
                            view()
                                .test_id(&format!("git-row-{}-{ix}", group as usize))
                                .w_full()
                                .px(px(10.))
                                .py(px(6.))
                                .rounded(theme.r_control)
                                .bg(if is_sel { theme.raised } else { theme.panel })
                                .border_1()
                                .border_color(if is_sel { theme.brand } else { theme.line })
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_press(move || {
                                    ctl_sel.refresh_git(&cx_sel, Some(click_row.clone()));
                                })
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    view().w(px(20.)).flex_shrink_0().child(
                                        text(SharedString::from(row.status.to_string()))
                                            .font_family(theme.fonts.mono_stack.clone())
                                            .text_size(ui_font)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.brand),
                                    ),
                                )
                                .child(
                                    view().flex_1().min_w(px(0.)).child(
                                        text(SharedString::from(row.path.clone()))
                                            .text_size(ui_font)
                                            .text_color(theme.text)
                                            .truncate(),
                                    ),
                                ),
                            theme,
                        ));
                    }
                }

                if let Some(patch_res) = &snapshot.patch {
                    match patch_res {
                        Ok(diff_file) => {
                            let full_key = diff_full_expand_key("git-patch", &diff_file.path);
                            let full_expanded =
                                ctl.collapsed_diff_keys.borrow().contains(&full_key);
                            // Use the exact row group bound into `snapshot` rather than a racing UI selection (`P1-5`).
                            let selected_group = snapshot
                                .selected_row
                                .as_ref()
                                .map(|r| r.group)
                                .unwrap_or(GitGroup::Unstaged);
                            list = list.child(render_git_diff_with_annotations(
                                cx,
                                ctl,
                                theme,
                                ui_font,
                                code_font,
                                &snapshot.root,
                                &snapshot.base,
                                selected_group,
                                diff_file,
                                full_expanded,
                                full_key,
                            ));
                        }
                        Err(err) => {
                            list = list.child(
                                view()
                                    .w_full()
                                    .p(px(10.))
                                    .rounded(theme.r_control)
                                    .bg(theme.inset)
                                    .child(
                                        text(SharedString::from(err.clone()))
                                            .text_size(ui_font)
                                            .text_color(theme.text_muted)
                                            .whitespace_normal(),
                                    ),
                            );
                        }
                    }
                }
            }
        }
    }

    list.into_element()
}

#[allow(clippy::too_many_arguments)]
fn render_git_diff_with_annotations(
    cx: FeatureCtx,
    ctl: Rc<WorkspaceController>,
    theme: &NshTheme,
    ui_font: Points,
    code_font: Points,
    root: &str,
    base: &str,
    group: GitGroup,
    file: &UnifiedDiffFile,
    show_all_lines: bool,
    full_key: String,
) -> AnyElement {
    let (is_remote, is_archived, active_tid, file_annotations) = {
        let model = cx.store.model.borrow();
        let is_remote = model.active_remote_thread().is_some();
        let is_archived =
            model.is_viewing_archived_thread() || model.viewing_archived_thread.is_some();
        let active_tid = model.active_thread_id.clone();
        let anns: Vec<(String, DiffAnchor, String, bool, Option<DiffAnchor>)> = active_tid
            .as_deref()
            .filter(|_| !is_remote)
            .map(|tid| {
                model
                    .draft_annotations_for(Some(tid))
                    .iter()
                    .filter_map(|ann| {
                        let anchor = DiffAnchor::decode(ann)?;
                        if anchor.thread == tid && anchor.root == root && anchor.path == file.path {
                            let is_stale =
                                anchor.stale || ctl.preflight.is_observed_stale(tid, &ann.id);
                            let rebind = ctl.preflight.rebind_candidate(tid, &ann.id);
                            Some((ann.id.clone(), anchor, ann.note.clone(), is_stale, rebind))
                        } else {
                            None
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        (is_remote, is_archived, active_tid, anns)
    };

    let can_annotate = !is_remote && !is_archived && active_tid.is_some();
    // P1-6: editor is strictly scoped to `(active_tid, root, path)` and suppressed on remote/archived!
    let active_editor = if can_annotate {
        active_tid.as_deref().and_then(|tid| {
            ctl.diff_editor_for_thread(tid).filter(|(anchor, _)| {
                anchor.thread == tid && anchor.root == root && anchor.path == file.path
            })
        })
    } else {
        None
    };

    let added_bg = match theme.mode {
        ThemeMode::Light => theme.good.opacity(0.11),
        ThemeMode::Dark => theme.good.opacity(0.16),
    };
    let removed_bg = match theme.mode {
        ThemeMode::Light => theme.bad.opacity(0.11),
        ThemeMode::Dark => theme.bad.opacity(0.16),
    };
    let hover_bg = theme.hover;

    let mut wrapper = view()
        .test_id("git-selected-patch-wrap")
        .w_full()
        .flex()
        .flex_col()
        .gap(px(8.));

    if !file_annotations.is_empty() {
        let mut ann_list = view()
            .test_id("git-diff-annotations-list")
            .w_full()
            .flex()
            .flex_col()
            .gap(px(6.));
        for (ix, (ann_id, anchor, note, is_stale, rebind_target)) in
            file_annotations.into_iter().enumerate()
        {
            let sig = theme.signal(if is_stale {
                SignalPriority::Error
            } else {
                SignalPriority::Pending
            });
            let tid_for_rm = anchor.thread.clone();
            let id_for_rm = ann_id.clone();
            let cx_rm = cx.clone();
            let ctl_rm = Rc::clone(&ctl);

            let mut actions_row = view()
                .flex_shrink_0()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.));

            if is_stale && let Some(next_anchor) = rebind_target {
                let cx_rb = cx.clone();
                let ctl_rb = Rc::clone(&ctl);
                let id_rb = ann_id.clone();
                let note_rb = note.clone();
                let tid_rb = anchor.thread.clone();
                actions_row = actions_row.child(with_neutral_focus(
                    view()
                        .test_id(&format!("btn-rebind-diff-ann-{ix}"))
                        .px(px(8.))
                        .py(px(3.))
                        .rounded(theme.r_chip)
                        .bg(theme.brand.opacity(0.14))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_press(move || {
                            let mut fresh = next_anchor.clone();
                            fresh.stale = false;
                            let updated = fresh.annotation(id_rb.clone(), note_rb.clone());
                            cx_rb.dispatch(UiIntent::MutateDraft {
                                target_owner: Some(tid_rb.clone()),
                                expected_version: None,
                                mutation: DraftMutation::UpsertAnnotation(updated),
                            });
                            ctl_rb.preflight.clear_annotation_state(&tid_rb, &id_rb);
                            ctl_rb.preflight.invalidate_draft(&tid_rb);
                            ctl_rb.bump_local();
                        })
                        .child(text("重新绑定").text_size(ui_font).text_color(theme.brand)),
                    theme,
                ));
            }

            actions_row = actions_row.child(with_neutral_focus(
                view()
                    .test_id(&format!("btn-remove-diff-ann-{ix}"))
                    .px(px(8.))
                    .py(px(3.))
                    .rounded(theme.r_chip)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_press(move || {
                        cx_rm.dispatch(UiIntent::MutateDraft {
                            target_owner: Some(tid_for_rm.clone()),
                            expected_version: None,
                            mutation: DraftMutation::RemoveAnnotation(id_for_rm.clone()),
                        });
                        ctl_rm
                            .preflight
                            .clear_annotation_state(&tid_for_rm, &id_for_rm);
                        ctl_rm.preflight.invalidate_draft(&tid_for_rm);
                        ctl_rm.bump_local();
                    })
                    .child(text("移除").text_size(ui_font).text_color(theme.text_muted)),
                theme,
            ));

            ann_list = ann_list.child(
                view()
                    .test_id(&format!("git-diff-ann-card-{ix}"))
                    .w_full()
                    .p(px(10.))
                    .rounded(theme.r_control)
                    .bg(theme.raised)
                    .border_1()
                    .border_color(if is_stale { sig.border } else { theme.line })
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        view()
                            .w_full()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(6.))
                            .child(
                                view().flex_1().min_w(px(0.)).child(
                                    text(SharedString::from(if is_stale {
                                        format!("已过期 · {}", anchor.label())
                                    } else {
                                        anchor.label()
                                    }))
                                    .font_family(theme.fonts.mono_stack.clone())
                                    .text_size(ui_font)
                                    .text_color(if is_stale { sig.ink } else { theme.text_muted })
                                    .truncate(),
                                ),
                            )
                            .child(actions_row),
                    )
                    .child(
                        text(SharedString::from(note))
                            .text_size(ui_font)
                            .text_color(theme.text)
                            .whitespace_normal(),
                    ),
            );
        }
        wrapper = wrapper.child(ann_list);
    }

    if let Some((editing_anchor, draft_note)) = active_editor {
        let edit_tid = editing_anchor.thread.clone();
        let ctl_edit = Rc::clone(&ctl);
        let tid_edit = edit_tid.clone();
        let ctl_cancel = Rc::clone(&ctl);
        let tid_cancel = edit_tid.clone();
        let ctl_save = Rc::clone(&ctl);
        let cx_save = cx.clone();
        wrapper = wrapper.child(
            view()
                .test_id("git-diff-inline-editor")
                .w_full()
                .p(px(10.))
                .rounded(theme.r_control)
                .bg(theme.raised)
                .border_1()
                .border_color(theme.brand.opacity(0.45))
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    text(SharedString::from(format!(
                        "批注 {}",
                        editing_anchor.label()
                    )))
                    .font_family(theme.fonts.mono_stack.clone())
                    .text_size(ui_font)
                    .text_color(theme.text_muted)
                    .truncate(),
                )
                .child(
                    input()
                        .test_id("input-git-diff-annotation-note")
                        .w_full()
                        .min_h(px(68.))
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(theme.r_control)
                        .bg(theme.inset)
                        .border_1()
                        .border_color(theme.line)
                        .text_size(ui_font)
                        .text_color(theme.text)
                        .multiline(true)
                        .placeholder("写下针对这一行的批注…")
                        .value(draft_note)
                        .on_change(move |text: &str| {
                            ctl_edit.update_diff_editor_note(&tid_edit, text.to_owned());
                        }),
                )
                .child(
                    view()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_end()
                        .gap(px(8.))
                        .child(with_neutral_focus(
                            view()
                                .test_id("btn-cancel-diff-ann")
                                .px(px(10.))
                                .py(px(5.))
                                .rounded(theme.r_control)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_press(move || ctl_cancel.cancel_diff_editor(&tid_cancel))
                                .child(
                                    text("取消").text_size(ui_font).text_color(theme.text_muted),
                                ),
                            theme,
                        ))
                        .child(with_neutral_focus(
                            view()
                                .test_id("btn-save-diff-ann")
                                .px(px(12.))
                                .py(px(5.))
                                .rounded(theme.r_control)
                                .bg(theme.brand)
                                .cursor_pointer()
                                .on_press(move || {
                                    let _ = ctl_save.save_diff_editor(&cx_save, &edit_tid);
                                })
                                .child(
                                    text("保存批注")
                                        .text_size(ui_font)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.brand_fg),
                                ),
                            theme,
                        )),
                ),
        );
    }

    let plan = plan_diff_render_lines(
        file,
        (!show_all_lines).then_some(DEFAULT_DIFF_MAX_RENDER_LINES),
    );
    let mut patch_card = view()
        .test_id("git-selected-patch")
        .w_full()
        .rounded(theme.r_control)
        .bg(theme.inset)
        .border_1()
        .border_color(theme.line)
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(
            view()
                .w_full()
                .px(px(10.))
                .py(px(7.))
                .bg(theme.raised)
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    view().flex_1().min_w(px(0.)).child(
                        text(SharedString::from(file.path.clone()))
                            .font_family(theme.fonts.mono_stack.clone())
                            .text_size(ui_font)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .truncate(),
                    ),
                )
                .child(
                    view()
                        .flex_shrink_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .when(can_annotate, |row| {
                            row.child(
                                text("点击行批注")
                                    .text_size(ui_font)
                                    .text_color(theme.text_faint),
                            )
                        })
                        .child(
                            text(SharedString::from(format!("+{}", file.additions)))
                                .font_family(theme.fonts.mono_stack.clone())
                                .text_size(ui_font)
                                .text_color(theme.good_ink),
                        )
                        .child(
                            text(SharedString::from(format!("-{}", file.deletions)))
                                .font_family(theme.fonts.mono_stack.clone())
                                .text_size(ui_font)
                                .text_color(theme.bad),
                        ),
                ),
        );

    let mut lines_box = view()
        .w_full()
        .border_t_1()
        .border_color(theme.line)
        .bg(theme.inset)
        .flex()
        .flex_col();

    let mut global_row_ix = 0usize;
    for (vis_ix, (hunk_ix, line_limit)) in plan.visible_hunks.into_iter().enumerate() {
        let hunk = &file.hunks[hunk_ix];
        let mut hunk_el = view()
            .w_full()
            .flex()
            .flex_col()
            .when(vis_ix > 0, |el| el.border_t_1().border_color(theme.line))
            .child(
                view()
                    .w_full()
                    .px(px(10.))
                    .py(px(3.))
                    .bg(theme.raised.opacity(0.65))
                    .child(
                        text(SharedString::from(hunk.header.clone()))
                            .font_family(theme.fonts.mono_stack.clone())
                            .text_size(code_font)
                            .text_color(theme.text_faint)
                            .truncate(),
                    ),
            );

        for line in hunk.lines.iter().take(line_limit) {
            let row_ix = global_row_ix;
            global_row_ix += 1;
            let (row_bg, marker, marker_color, text_color) = match line.kind {
                DiffLineKind::Added => (Some(added_bg), "+", theme.good_ink, theme.text),
                DiffLineKind::Removed => (Some(removed_bg), "-", theme.bad, theme.text),
                DiffLineKind::Context => (None, " ", theme.text_ghost, theme.text_muted),
            };
            let (is_old, num_opt) = match line.kind {
                DiffLineKind::Removed => (true, line.old_line),
                DiffLineKind::Added | DiffLineKind::Context => {
                    if line.new_line.is_some() {
                        (false, line.new_line)
                    } else {
                        (true, line.old_line)
                    }
                }
            };
            let line_no_str = num_opt
                .map(|n| format!("{n:>4}"))
                .unwrap_or_else(|| "    ".to_owned());
            let code_text = if line.content.is_empty() {
                " ".to_owned()
            } else {
                line.content.clone()
            };
            let click_anchor = if can_annotate {
                active_tid
                    .as_deref()
                    .zip(num_opt)
                    .map(|(tid, number)| DiffAnchor {
                        thread: tid.to_owned(),
                        root: root.to_owned(),
                        path: file.path.clone(),
                        base: base.to_owned(),
                        group,
                        old: is_old,
                        number,
                        original: line.content.clone(),
                        stale: false,
                    })
            } else {
                None
            };
            let ctl_line = Rc::clone(&ctl);
            let row_el = view()
                .test_id(&format!("git-diff-line-{row_ix}"))
                .w_full()
                .px(px(8.))
                .py(px(1.))
                .when_some(row_bg, |r, bg| r.bg(bg))
                .when_some(click_anchor, |r, anchor| {
                    r.cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_press(move || ctl_line.open_diff_editor(anchor.clone()))
                })
                .flex()
                .flex_row()
                .items_start()
                .gap(px(6.))
                .child(
                    view().w(px(36.)).flex_shrink_0().child(
                        text(SharedString::from(line_no_str))
                            .font_family(theme.fonts.mono_stack.clone())
                            .text_size(code_font)
                            .text_color(theme.text_ghost),
                    ),
                )
                .child(
                    view().w(px(12.)).flex_shrink_0().child(
                        text(marker)
                            .font_family(theme.fonts.mono_stack.clone())
                            .text_size(code_font)
                            .text_color(marker_color),
                    ),
                )
                .child(
                    view().flex_1().min_w(px(0.)).child(
                        text(SharedString::from(code_text))
                            .font_family(theme.fonts.mono_stack.clone())
                            .text_size(code_font)
                            .text_color(text_color)
                            .whitespace_normal(),
                    ),
                );
            hunk_el = hunk_el.child(row_el);
        }
        lines_box = lines_box.child(hunk_el);
    }

    patch_card = patch_card.child(lines_box);

    if plan.omitted_lines > 0
        || (show_all_lines && plan.total_lines > DEFAULT_DIFF_MAX_RENDER_LINES)
    {
        let ctl_toggle = Rc::clone(&ctl);
        let btn_label = if plan.omitted_lines > 0 {
            format!("显示全部 {} 行", plan.total_lines)
        } else {
            format!("收起至前 {DEFAULT_DIFF_MAX_RENDER_LINES} 行")
        };
        patch_card = patch_card.child(
            view()
                .w_full()
                .px(px(10.))
                .py(px(6.))
                .border_t_1()
                .border_color(theme.line)
                .bg(theme.raised.opacity(0.75))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    text(SharedString::from(format!("共 {} 行", plan.total_lines)))
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                )
                .child(with_neutral_focus(
                    view()
                        .test_id("btn-git-diff-expand-all")
                        .px(px(10.))
                        .py(px(4.))
                        .rounded(theme.r_control)
                        .bg(theme.panel)
                        .border_1()
                        .border_color(theme.line_strong)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_press(move || ctl_toggle.toggle_diff_key(full_key.clone()))
                        .child(
                            text(SharedString::from(btn_label))
                                .text_size(ui_font)
                                .text_color(theme.text),
                        ),
                    theme,
                )),
        );
    }

    wrapper.child(patch_card).into_element()
}
