//! Right 440 DIP inspector shell (`WO-211`):
//! - Mounted ONCE by `shell/layout.rs` via `features::workspace::mount(cx)`.
//! - Subscribes strictly to fine-grained signals (`right_panel_route`, `workspace_rev`,
//!   `active_thread`, `theme_mode`, `transient_rev`, `right_panel_width`, and workspace-local
//!   `local_rev`); NEVER subscribes to per-token streaming row signals.
//! - Permanent 4-tab bar (`审阅` · `文件` · `会话` │ `草稿纸` + Close), adaptive width tier,
//!   orthogonal sub-segment bars, and clean port delegation to `AuxSlotPort` for `/btw` &
//!   `Scratchpad`.

use std::rc::Rc;

use nsh_core::prelude::*;
use workbench_core::layout::{RightPanelHeaderMode, RightPanelTab, right_panel_header_mode};
use workbench_core::theme::SignalPriority;

use crate::contracts::{
    FeatureCtx, FilesSubTab, ReviewSubTab, RightPanelRoute, SessionSubTab, UiIntent,
};
use crate::store::select_right_panel_badges;
use crate::theme::{NshTheme, current_theme, with_neutral_focus};

use super::WorkspaceController;
use super::files_library::render_library_subtab;
use super::files_tree::render_workspace_tree_subtab;
use super::review_diff::{DiffSectionMode, render_diff_subtab};
use super::review_pending::{collect_pending_requests, render_pending_subtab};
use super::session_background::render_background_subtab;
use super::session_context::{build_session_context, render_context_subtab};

/// Mounts the complete reactive right workspace panel tree under a single stable owner.
pub fn mount_workspace_shell(cx: FeatureCtx, ctl: Rc<WorkspaceController>) -> AnyElement {
    // P1-08: bind the stable long-lived app Owner on the controller so background tasks (Git
    // refresh, HTML snapshot/parse, Diff preflight) NEVER attach to inner `dynamic` Owners that
    // get disposed whenever `local_rev` or `diff_section_mode` re-renders.
    ctl.bind_task_owner(cx.store.app_owner);

    // Bind a real F6 focus target ElementRef when inside a live NSH engine, and always track
    // mount/unmount lifetime via `cleanup` so F6 returns `false` once unmounted.
    let focus_el_ref = nsh_core::element::try_os().map(|_| element_ref());
    ctl.attach_panel_mount(focus_el_ref);
    {
        let ctl_clean = Rc::clone(&ctl);
        cleanup(move || {
            ctl_clean.detach_panel_mount(focus_el_ref);
        });
    }

    // Reactive side-effect coordinator (runs outside render closures):
    // - Keeps remembered sub-tabs synced with external `right_panel_route` updates (`P2-2`);
    // - Invalidates stale Git snapshots / HTML detail / history locks on thread switch (`P1-5`);
    // - Triggers `LoadRemoteThreadChanges` when viewing remote Diff (`P1-4`);
    // - Executes foreground `MarkChangesRead` gate strictly outside render (`P2-5`, `P2-10`).
    {
        let cx_eff = cx.clone();
        let ctl_eff = Rc::clone(&ctl);
        effect(move || {
            let _active = cx_eff.store.signals.active_thread.get();
            let route = cx_eff.store.signals.right_panel_route.get();
            let open = cx_eff.store.signals.right_panel_open.get();
            let _win_active = cx_eff.store.signals.workbench_window_active.get();
            let _ws_rev = cx_eff.store.signals.workspace_rev.get();
            let _ov_rev = cx_eff.store.signals.overlay_rev.get();
            let diff_mode = ctl_eff.diff_section_mode.get();

            ctl_eff.sync_remembered_subtab_from_route(route);
            ctl_eff.sync_on_active_thread_change(&cx_eff);

            if open && route == RightPanelRoute::Review(ReviewSubTab::Diff) {
                if cx_eff.store.model.borrow().active_remote_thread().is_some() {
                    let _ = ctl_eff.request_remote_thread_changes_if_eligible(&cx_eff);
                } else if diff_mode == DiffSectionMode::ConfirmedChanges {
                    let _ = ctl_eff.maybe_mark_changes_read(&cx_eff);
                } else if diff_mode == DiffSectionMode::WorktreeGit {
                    let _ = ctl_eff.ensure_worktree_git_loaded_if_needed(&cx_eff);
                }
            } else {
                // Leaving `Review(Diff)` or closing the right panel clears the per-visit remote
                // changes dedup key so re-entering Diff refreshes cleanly without looping (`§3-3`).
                ctl_eff.clear_remote_changes_visit_key();
            }
        });
    }

    // 1. Permanent 4-tab header bar (reacts only to route, workspace_rev, active_thread,
    //    theme_mode, right_panel_width, and local_rev).
    let header_host = {
        let cx_hdr = cx.clone();
        let ctl_hdr = Rc::clone(&ctl);
        dynamic(move || {
            let _ = cx_hdr.store.signals.theme_mode.get();
            let _ = cx_hdr.store.signals.workspace_rev.get();
            let _ = cx_hdr.store.signals.active_thread.get();
            let _ = cx_hdr.store.signals.transient_rev.get();
            let _ = ctl_hdr.local_rev.get();
            let route = cx_hdr.store.signals.right_panel_route.get();
            let panel_width = cx_hdr.store.signals.right_panel_width.get();
            let theme = current_theme();
            render_permanent_tab_bar(&cx_hdr, &ctl_hdr, &theme, route, panel_width, focus_el_ref)
        })
    };

    // 2. Reactive route body (delegates `Session(Btw)` & `Scratchpad` directly to `AuxSlotPort`).
    let body_host = {
        let cx_body = cx.clone();
        let ctl_body = Rc::clone(&ctl);
        dynamic(move || {
            let _ = cx_body.store.signals.theme_mode.get();
            let _ = cx_body.store.signals.workspace_rev.get();
            let _ = cx_body.store.signals.active_thread.get();
            let _ = cx_body.store.signals.transient_rev.get();
            let _ = ctl_body.local_rev.get();
            let route = cx_body.store.signals.right_panel_route.get();
            let theme = current_theme();

            match route {
                RightPanelRoute::Review(sub) => {
                    render_review_section(cx_body.clone(), Rc::clone(&ctl_body), &theme, sub)
                }
                RightPanelRoute::Files(sub) => {
                    render_files_section(cx_body.clone(), Rc::clone(&ctl_body), &theme, sub)
                }
                RightPanelRoute::Session(sub) => {
                    render_session_section(cx_body.clone(), Rc::clone(&ctl_body), &theme, sub)
                }
                RightPanelRoute::Scratchpad => cx_body.ports.aux.render_scratchpad_panel(&cx_body),
            }
        })
    };

    view()
        .test_id("slot-workspace-211")
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(header_host)
        .child(
            view()
                .test_id("workspace-body-host")
                .flex_1()
                .min_h(px(0.))
                .w_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(body_host),
        )
        .into_element()
}

fn render_permanent_tab_bar(
    cx: &FeatureCtx,
    ctl: &Rc<WorkspaceController>,
    theme: &NshTheme,
    route: RightPanelRoute,
    panel_width: f32,
    focus_el_ref: Option<ElementRef>,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let active_tab = route.tab();
    let compact_mode = right_panel_header_mode(panel_width) != RightPanelHeaderMode::IconAndText;
    let hover_bg = theme.hover;
    let sig_pending = theme.signal(SignalPriority::Pending);

    // Cross-session pending count + active thread changes/background counts.
    let total_pending = {
        let model = cx.store.model.borrow();
        collect_pending_requests(&model).len()
    };
    let close_cx = cx.clone();

    let render_tab_btn = |ix: usize, tab: RightPanelTab| -> AnyElement {
        let is_active = tab == active_tab;
        let badge_count = match tab {
            RightPanelTab::Review if total_pending > 0 => Some((total_pending, true)),
            _ => None,
        };
        let cx_tab = cx.clone();
        let ctl_tab = Rc::clone(ctl);
        let label = tab.label().to_owned();

        let mut btn = view()
            .test_id(&format!("btn-right-tab-{ix}"))
            .relative()
            .flex_1()
            .min_w(px(0.))
            .h(px(36.))
            .px(px(if compact_mode { 4. } else { 8. }))
            .rounded(theme.r_control)
            .bg(if is_active {
                theme.raised
            } else {
                theme.panel.opacity(0.0)
            })
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_press(move || {
                ctl_tab.close_html_detail();
                let target_route = ctl_tab.route_for_tab(tab);
                cx_tab.dispatch(UiIntent::OpenRightRoute(target_route));
            })
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .gap(px(5.))
            .child(
                text(SharedString::from(label))
                    .text_size(ui_font)
                    .font_weight(if is_active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if is_active {
                        theme.text
                    } else {
                        theme.text_muted
                    })
                    .truncate(),
            )
            .when_some(badge_count, |el, (count, is_amber)| {
                el.child(
                    view()
                        .px(px(6.))
                        .py(px(1.))
                        .rounded_full()
                        .bg(if is_amber {
                            sig_pending.bg
                        } else {
                            theme.active
                        })
                        .flex_shrink_0()
                        .child(
                            text(SharedString::from(if count > 99 {
                                "99+".to_owned()
                            } else {
                                count.to_string()
                            }))
                            .text_size(ui_font)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if is_amber {
                                sig_pending.ink
                            } else {
                                theme.text_muted
                            }),
                        ),
                )
            })
            .when(is_active, |el| {
                el.child(
                    view()
                        .absolute()
                        .bottom(px(0.))
                        .left(px(8.))
                        .right(px(8.))
                        .h(px(2.))
                        .rounded_full()
                        .bg(theme.brand),
                )
            });

        if ix == 0
            && let Some(rf) = focus_el_ref
        {
            btn = btn.element_ref(&rf);
        }

        with_neutral_focus(btn, theme).into_element()
    };

    view()
        .test_id("right-panel-unified-tabs")
        .w_full()
        .h(px(48.))
        .px(px(8.))
        .flex_shrink_0()
        .bg(theme.panel)
        .border_b_1()
        .border_color(theme.line)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(3.))
        .child(render_tab_btn(0, RightPanelTab::Review))
        .child(render_tab_btn(1, RightPanelTab::Files))
        .child(render_tab_btn(2, RightPanelTab::Session))
        .child(
            view()
                .test_id("right-panel-scope-divider")
                .w(px(1.))
                .h(px(18.))
                .mx(px(2.))
                .flex_shrink_0()
                .bg(theme.line_strong),
        )
        .child(render_tab_btn(3, RightPanelTab::Scratchpad))
        .child(with_neutral_focus(
            view()
                .test_id("slot-workspace-close")
                .w(px(30.))
                .h(px(30.))
                .flex_shrink_0()
                .rounded(theme.r_control)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || close_cx.dispatch(UiIntent::CloseRightPanel))
                .flex()
                .items_center()
                .justify_center()
                .child(text("×").text_size(ui_font).text_color(theme.text_muted)),
            theme,
        ))
        .into_element()
}

fn render_review_section(
    cx: FeatureCtx,
    ctl: Rc<WorkspaceController>,
    theme: &NshTheme,
    active_sub: ReviewSubTab,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let hover_bg = theme.hover;
    let sig_pending = theme.signal(SignalPriority::Pending);
    let badges = select_right_panel_badges(&cx.store);
    let cross_pending = {
        let model = cx.store.model.borrow();
        collect_pending_requests(&model).len()
    };

    let seg = view()
        .test_id("review-sub-segmented")
        .w_full()
        .h(px(42.))
        .px(px(12.))
        .flex_shrink_0()
        .border_b_1()
        .border_color(theme.line)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.))
        .children(ReviewSubTab::ALL.into_iter().enumerate().map(|(ix, sub)| {
            let on = sub == active_sub;
            let badge: Option<(usize, bool)> = match sub {
                ReviewSubTab::Pending if cross_pending > 0 => Some((cross_pending, true)),
                ReviewSubTab::Diff if badges.changes_count > 0 => {
                    Some((badges.changes_count, false))
                }
                _ => None,
            };
            let cx_sub = cx.clone();
            let ctl_sub = Rc::clone(&ctl);
            with_neutral_focus(
                view()
                    .test_id(&format!("btn-review-sub-{ix}"))
                    .flex_1()
                    .h(px(32.))
                    .px(px(8.))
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
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_press(move || {
                        ctl_sub.remember_review_sub(sub);
                        cx_sub.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Review(sub)));
                    })
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .gap(px(5.))
                    .child(
                        text(sub.label())
                            .text_size(ui_font)
                            .font_weight(if on {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if on { theme.text } else { theme.text_muted })
                            .truncate(),
                    )
                    .when_some(badge, |el, (count, is_amber)| {
                        el.child(
                            view()
                                .px(px(6.))
                                .py(px(1.))
                                .rounded_full()
                                .bg(if is_amber {
                                    sig_pending.bg
                                } else {
                                    theme.active
                                })
                                .child(
                                    text(SharedString::from(count.to_string()))
                                        .text_size(ui_font)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(if is_amber {
                                            sig_pending.ink
                                        } else {
                                            theme.text_muted
                                        }),
                                ),
                        )
                    }),
                theme,
            )
        }));

    let body = match active_sub {
        ReviewSubTab::Pending => render_pending_subtab(cx, ctl),
        ReviewSubTab::Diff => render_diff_subtab(cx, ctl),
    };

    view()
        .test_id("right-panel-review-section")
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(seg)
        .child(body)
        .into_element()
}

fn render_files_section(
    cx: FeatureCtx,
    ctl: Rc<WorkspaceController>,
    theme: &NshTheme,
    active_sub: FilesSubTab,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let hover_bg = theme.hover;

    let seg = view()
        .test_id("files-sub-segmented")
        .w_full()
        .h(px(42.))
        .px(px(12.))
        .flex_shrink_0()
        .border_b_1()
        .border_color(theme.line)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.))
        .children(FilesSubTab::ALL.into_iter().enumerate().map(|(ix, sub)| {
            let on = sub == active_sub;
            let cx_sub = cx.clone();
            let ctl_sub = Rc::clone(&ctl);
            with_neutral_focus(
                view()
                    .test_id(&format!("btn-files-sub-{ix}"))
                    .flex_1()
                    .h(px(32.))
                    .px(px(8.))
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
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_press(move || {
                        ctl_sub.remember_files_sub(sub);
                        cx_sub.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Files(sub)));
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        text(sub.label())
                            .text_size(ui_font)
                            .font_weight(if on {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if on { theme.text } else { theme.text_muted })
                            .truncate(),
                    ),
                theme,
            )
        }));

    let body = match active_sub {
        FilesSubTab::Library => render_library_subtab(cx, ctl),
        FilesSubTab::WorkspaceTree => render_workspace_tree_subtab(cx, ctl),
    };

    view()
        .test_id("right-panel-files-section")
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(seg)
        .child(body)
        .into_element()
}

fn render_session_section(
    cx: FeatureCtx,
    ctl: Rc<WorkspaceController>,
    theme: &NshTheme,
    active_sub: SessionSubTab,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let hover_bg = theme.hover;
    let background_count = {
        let model = cx.store.model.borrow();
        let ctx_snap = build_session_context(&model);
        let agy_count = ctx_snap
            .agy_background
            .as_ref()
            .map_or(0, |bg| bg.detached_task_count + bg.running_subagent_count);
        agy_count + ctx_snap.running_tools.len()
    };

    let seg = view()
        .test_id("session-sub-segmented")
        .w_full()
        .h(px(42.))
        .px(px(12.))
        .flex_shrink_0()
        .border_b_1()
        .border_color(theme.line)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.))
        .children(SessionSubTab::ALL.into_iter().enumerate().map(|(ix, sub)| {
            let on = sub == active_sub;
            let badge_count = match sub {
                SessionSubTab::Background => background_count,
                _ => 0,
            };
            let cx_sub = cx.clone();
            let ctl_sub = Rc::clone(&ctl);
            with_neutral_focus(
                view()
                    .test_id(&format!("btn-session-sub-{ix}"))
                    .flex_1()
                    .h(px(32.))
                    .px(px(8.))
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
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_press(move || {
                        ctl_sub.remember_session_sub(sub);
                        cx_sub.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Session(sub)));
                    })
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .gap(px(5.))
                    .child(
                        text(sub.label())
                            .text_size(ui_font)
                            .font_weight(if on {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if on { theme.text } else { theme.text_muted })
                            .truncate(),
                    )
                    .when(badge_count > 0, |el| {
                        el.child(
                            view()
                                .px(px(6.))
                                .py(px(1.))
                                .rounded_full()
                                .bg(theme.active)
                                .child(
                                    text(SharedString::from(badge_count.to_string()))
                                        .text_size(ui_font)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.text_muted),
                                ),
                        )
                    }),
                theme,
            )
        }));

    let body = match active_sub {
        SessionSubTab::Context => render_context_subtab(cx, ctl),
        SessionSubTab::Btw => cx.ports.aux.render_btw_panel(&cx),
        SessionSubTab::Background => render_background_subtab(cx),
    };

    view()
        .test_id("right-panel-session-section")
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(seg)
        .child(body)
        .into_element()
}
