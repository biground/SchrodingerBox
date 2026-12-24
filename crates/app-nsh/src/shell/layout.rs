//! Responsive three-column optical shell layout & header budget engine
//! (`A/layout/view.rs:65-210`, `WO-200 §6.4`).
//!
//! Strictly aligns breakpoints with the GPUI baseline:
//! - `DRAWER_WIDTH = 440.0`, `TREE_WIDTH = 248.0`, `RAIL_WIDTH = 56.0`,
//!   `MIN_CANVAS = 784.0`, `DOCK_MIN_WIDTH = 1280.0`, `COLD_START_AUTO_OPEN_RIGHT_MIN_WIDTH = 1560.0`
//! - Right panel switches to overlay drawer when `vw < 1280.0` (`width = min(440, vw - 48)`).
//! - Right-panel splitter sits strictly inside the right panel's left edge (`right_panel_width - 8`)
//!   so it never overlaps the transcript scrollbar or Prompt Anchor Rail (`P2`).
//! - Drawer scrim uses a sibling backdrop so clicks inside the drawer never bubble to close it (`P2`).

use std::rc::Rc;

use nsh_core::prelude::*;
use workbench_core::layout::{
    LayoutMetrics, LayoutState, MAIN_CONTENT_DEFAULT_WIDTH, MAIN_CONTENT_MIN_WIDTH, MAIN_MIN_WIDTH,
    SIDEBAR_MAX_WIDTH, SIDEBAR_MIN_WIDTH, WindowChromeMode, WindowControlsSlot,
    effective_main_content_width, effective_sidebar_width, main_content_resizable,
};

use crate::contracts::{FeatureCtx, UiIntent};
use crate::features;
use crate::theme::{
    current_theme, set_main_content_width_preference, set_sidebar_width_preference,
};
use crate::window::{CAPTION_WIDTH, TOPBAR_HEIGHT};

use super::overlays::render_global_overlays;
use super::splitter::{
    MAIN_CONTENT_SPLITTER_OUTER_OFFSET_DIP, SPLITTER_HIT_WIDTH_DIP, drag_right_panel_width,
    drag_sidebar_width_delta, render_vertical_splitter, step_main_content_width,
    step_right_panel_width, step_sidebar_width,
};
use super::topbar::render_topbar;

pub const DRAWER_WIDTH: f32 = 440.0;
pub const TREE_WIDTH: f32 = 248.0;
pub const RAIL_WIDTH: f32 = 56.0;
pub const MIN_CANVAS: f32 = 720.0 + 2.0 * 32.0; // 784.0 DIP
pub const DOCK_MIN_WIDTH: f32 = RAIL_WIDTH + MIN_CANVAS + DRAWER_WIDTH; // 1280.0 DIP
pub const COLD_START_AUTO_OPEN_RIGHT_MIN_WIDTH: f32 = 1560.0;

/// Alias clarifying shell-level responsive metrics returned by [`compute_shell_metrics`].
pub type ShellMetrics = LayoutMetrics;

/// Maximum user-resizable left sidebar width given viewport `vw` and `docked_right_width`.
pub fn shell_sidebar_max_width(vw: f32, docked_right_width: f32) -> f32 {
    let min_main = if docked_right_width > 0.0 {
        MIN_CANVAS
    } else {
        MAIN_MIN_WIDTH
    };
    (vw - docked_right_width - min_main)
        .max(SIDEBAR_MIN_WIDTH)
        .min(SIDEBAR_MAX_WIDTH)
        .floor()
}

/// Computes exact three-column responsive shell geometry matching `A/layout/view.rs:90-135`.
pub fn compute_shell_metrics(layout: &LayoutState, vw: f32, vh: f32) -> ShellMetrics {
    let mut frame = layout.metrics(vw, vh);
    frame.controls_slot = WindowControlsSlot::SystemTitlebar;
    frame.outer_gap = 0.0;
    frame.right_panel_is_drawer = frame.right_panel_visible && vw < DOCK_MIN_WIDTH;
    frame.show_right_panel_close_x = frame.right_panel_visible;
    frame.right_panel_resizable = frame.right_panel_visible && !frame.right_panel_is_drawer;
    frame.right_panel_width = if !frame.right_panel_visible {
        0.0
    } else if frame.right_panel_is_drawer {
        DRAWER_WIDTH.min((vw - 48.0).max(300.0))
    } else {
        layout
            .right_panel_desired_width
            .clamp(360.0, (vw - RAIL_WIDTH - MIN_CANVAS).max(360.0))
    };
    let docked = if frame.right_panel_is_drawer {
        0.0
    } else {
        frame.right_panel_width
    };
    frame.sidebar_auto_collapsed =
        docked > 0.0 && vw < TREE_WIDTH + MIN_CANVAS + docked.max(DRAWER_WIDTH);
    frame.sidebar_visible = true;
    let sidebar_expanded =
        !frame.is_drawer_mode && layout.sidebar_user_open && !frame.sidebar_auto_collapsed;
    let max_sidebar = shell_sidebar_max_width(vw, docked);
    frame.sidebar_resizable = sidebar_expanded && max_sidebar > SIDEBAR_MIN_WIDTH;
    frame.sidebar_width = if sidebar_expanded {
        effective_sidebar_width(layout.sidebar_desired_width, TREE_WIDTH, max_sidebar)
    } else {
        RAIL_WIDTH
    };
    frame.main_width = (vw - docked - frame.sidebar_width).max(0.0);
    frame.main_content_width =
        effective_main_content_width(layout.main_content_desired_width, frame.main_width);
    frame.main_content_resizable = main_content_resizable(frame.main_width);
    frame
}

/// Returns `true` when cold-start should auto-open the right panel (`vw >= 1560` and pending
/// interactions exist, with no explicit CLI/user override; `A/layout/view.rs:3381-3390`).
pub const fn should_auto_open_right_on_cold_start(
    vw: f32,
    has_pending_interactions: bool,
    user_override: Option<bool>,
) -> bool {
    user_override.is_none()
        && vw >= COLD_START_AUTO_OPEN_RIGHT_MIN_WIDTH
        && has_pending_interactions
}

/// Pure topbar layout & density budget projection (`A/layout/view.rs:153-210`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HeaderPlan {
    pub compact: bool,
    pub show_workspace_label: bool,
    pub show_search_label: bool,
    pub show_memory: bool,
    pub hide_zero_signals: bool,
    pub collapse_non_pending_signals: bool,
    pub context_height: f32,
}

/// Computes progressive topbar budget degradation for viewport width `vw`.
pub fn compute_header_plan(
    vw: f32,
    chrome: WindowChromeMode,
    pending_count: usize,
    changes_count: usize,
    has_context_strip: bool,
) -> HeaderPlan {
    let chrome_right = match chrome {
        WindowChromeMode::Custom => 3.0 * CAPTION_WIDTH + 16.0,
        WindowChromeMode::Native => 16.0,
    };
    let available = (vw - chrome_right - 12.0).max(200.0);
    let base_fixed = 190.0_f32;
    let mut plan = HeaderPlan {
        compact: vw < 900.0,
        show_workspace_label: true,
        show_search_label: true,
        show_memory: true,
        hide_zero_signals: false,
        collapse_non_pending_signals: false,
        context_height: if has_context_strip { 34.0 } else { 0.0 },
    };

    let estimate = |p: &HeaderPlan| -> f32 {
        let ws_w = if p.show_workspace_label { 140.0 } else { 32.0 };
        let mem_w = if p.show_memory { 88.0 } else { 0.0 };
        let search_w = if p.show_search_label { 156.0 } else { 36.0 };
        let pending_visible = pending_count > 0 || !p.hide_zero_signals;
        let changes_visible =
            !p.collapse_non_pending_signals && (changes_count > 0 || !p.hide_zero_signals);
        let sig_count = usize::from(pending_visible) + usize::from(changes_visible);
        let sig_w = if sig_count == 0 {
            0.0
        } else {
            sig_count as f32 * if p.compact { 70.0 } else { 82.0 } + 10.0
        };
        base_fixed + ws_w + mem_w + search_w + sig_w
    };

    if estimate(&plan) > available {
        plan.show_memory = false;
    }
    if estimate(&plan) > available {
        plan.show_search_label = false;
    }
    if estimate(&plan) > available {
        plan.hide_zero_signals = true;
    }
    if estimate(&plan) > available {
        plan.show_workspace_label = false;
    }
    if estimate(&plan) > available {
        plan.collapse_non_pending_signals = true;
    }
    plan
}

/// Renders the primary three-column optical workbench shell inside the `workbench` window.
pub fn render_workbench_shell(cx: FeatureCtx) -> AnyElement {
    let store = Rc::clone(&cx.store);

    dynamic(move || {
        let _ = store.signals.theme_mode.get();
        let vw = store.signals.viewport_width.get();
        let vh = store.signals.viewport_height.get();
        let _ = store.signals.sidebar_collapsed.get();
        let _ = store.signals.sidebar_width.get();
        let _ = store.signals.right_panel_open.get();
        let _ = store.signals.right_panel_width.get();
        let _ = store.signals.main_content_width.get();
        let theme = current_theme();

        let metrics = {
            let layout = store.layout.borrow();
            compute_shell_metrics(&layout, vw, vh)
        };

        let topbar = render_topbar(cx.clone(), &theme, vw);
        let sidebar_slot = features::sidebar::mount(cx.clone());
        let transcript_slot = features::transcript::mount(cx.clone());
        let composer_slot = features::composer::mount(cx.clone());
        let rail_slot = features::message_extras::mount_rail(cx.clone());

        let (docked_right_panel, drawer_right_panel): (Option<AnyElement>, Option<AnyElement>) =
            if metrics.right_panel_visible {
                let panel = features::workspace::mount(cx.clone());
                if metrics.right_panel_is_drawer {
                    let close_cx = cx.clone();
                    // Sibling scrim backdrop + sibling foreground drawer so pressing inside the
                    // drawer body never bubbles onto the scrim to dismiss it (`P2`).
                    let drawer = view()
                        .test_id("shell-right-drawer-layer")
                        .absolute()
                        .top(px(TOPBAR_HEIGHT))
                        .bottom(px(0.))
                        .left(px(0.))
                        .right(px(0.))
                        .child(
                            view()
                                .test_id("shell-right-drawer-backdrop")
                                .absolute()
                                .top(px(0.))
                                .bottom(px(0.))
                                .left(px(0.))
                                .right(px(0.))
                                .bg(theme.scrim)
                                .on_press(move || close_cx.dispatch(UiIntent::CloseRightPanel)),
                        )
                        .child(
                            view()
                                .test_id("shell-right-drawer")
                                .absolute()
                                .top(px(0.))
                                .bottom(px(0.))
                                .right(px(0.))
                                .w(px(metrics.right_panel_width))
                                .bg(theme.panel)
                                .border_l_1()
                                .border_color(theme.line)
                                .shadow(theme.sh_drawer.clone())
                                .flex()
                                .flex_col()
                                .child(panel),
                        )
                        .into_element();
                    (None, Some(drawer))
                } else {
                    let docked = view()
                        .test_id("shell-right-docked")
                        .w(px(metrics.right_panel_width))
                        .h_full()
                        .flex_shrink_0()
                        .bg(theme.panel)
                        .border_l_1()
                        .border_color(theme.line)
                        .flex()
                        .flex_col()
                        .child(panel)
                        .into_element();
                    (Some(docked), None)
                }
            } else {
                (None, None)
            };

        let sidebar_splitter = metrics.sidebar_resizable.then(|| {
            let store_k = Rc::clone(&store);
            let store_d = Rc::clone(&store);
            let store_r = Rc::clone(&store);
            let docked = if metrics.right_panel_is_drawer {
                0.0
            } else {
                metrics.right_panel_width
            };
            let cur_w = metrics.sidebar_width;
            // Offset strictly into sidebar's outer right edge (never intruding on main canvas).
            render_vertical_splitter(
                "sidebar-resizer",
                &theme,
                Some((metrics.sidebar_width - SPLITTER_HIT_WIDTH_DIP).max(0.0)),
                None,
                move |key| {
                    let next = {
                        let mut layout = store_k.layout.borrow_mut();
                        step_sidebar_width(&mut layout, vw, docked, cur_w, key)
                    };
                    let _ = set_sidebar_width_preference(next);
                    let _ = store_k.sync_preferences_from_authoritative();
                    store_k
                        .signals
                        .sidebar_width
                        .set(next.unwrap_or(TREE_WIDTH));
                },
                move |dx| {
                    let next = {
                        let mut layout = store_d.layout.borrow_mut();
                        drag_sidebar_width_delta(&mut layout, vw, docked, cur_w, dx)
                    };
                    let _ = set_sidebar_width_preference(next);
                    let _ = store_d.sync_preferences_from_authoritative();
                    store_d
                        .signals
                        .sidebar_width
                        .set(next.unwrap_or(TREE_WIDTH));
                },
                move || {
                    store_r.layout.borrow_mut().sidebar_desired_width = None;
                    let _ = set_sidebar_width_preference(None);
                    let _ = store_r.sync_preferences_from_authoritative();
                    store_r.signals.sidebar_width.set(TREE_WIDTH);
                },
            )
        });

        let right_splitter = metrics.right_panel_resizable.then(|| {
            let store_k = Rc::clone(&store);
            let store_d = Rc::clone(&store);
            let store_r = Rc::clone(&store);
            let start_w = metrics.right_panel_width;
            // Outward-offset strictly into the right panel's left edge (`right_panel_width - 8`)
            // so it never overlaps the transcript scrollbar or Prompt Anchor Rail (`P2`).
            render_vertical_splitter(
                "right-panel-resizer",
                &theme,
                None,
                Some((metrics.right_panel_width - SPLITTER_HIT_WIDTH_DIP).max(0.0)),
                move |key| {
                    let next = {
                        let mut layout = store_k.layout.borrow_mut();
                        step_right_panel_width(&mut layout, vw, key)
                    };
                    store_k.signals.right_panel_width.set(next);
                },
                move |dx| {
                    let next = {
                        let mut layout = store_d.layout.borrow_mut();
                        drag_right_panel_width(&mut layout, vw, start_w, dx)
                    };
                    store_d.signals.right_panel_width.set(next);
                },
                move || {
                    let next = {
                        let mut layout = store_r.layout.borrow_mut();
                        step_right_panel_width(&mut layout, vw, super::splitter::SplitterKey::Home)
                    };
                    store_r.signals.right_panel_width.set(next);
                },
            )
        });

        let main_content_splitter = metrics.main_content_resizable.then(|| {
            let store_k = Rc::clone(&store);
            let store_d = Rc::clone(&store);
            let store_r = Rc::clone(&store);
            let main_w = metrics.main_width;
            let content_w = metrics.main_content_width;
            let gutter_x = metrics.sidebar_width + ((main_w - content_w) / 2.0).max(0.0)
                - MAIN_CONTENT_SPLITTER_OUTER_OFFSET_DIP;
            render_vertical_splitter(
                "main-content-resizer",
                &theme,
                Some(gutter_x.max(metrics.sidebar_width + 2.0)),
                None,
                move |key| {
                    let next = {
                        let mut layout = store_k.layout.borrow_mut();
                        step_main_content_width(&mut layout, main_w, content_w, key)
                    };
                    let _ = set_main_content_width_preference(next);
                    let _ = store_k.sync_preferences_from_authoritative();
                    if let Some(w) = next {
                        store_k.signals.main_content_width.set(w);
                    }
                },
                move |dx| {
                    let max_avail = (main_w - 64.0).max(MAIN_CONTENT_MIN_WIDTH);
                    let next = (content_w - dx * 2.0)
                        .clamp(MAIN_CONTENT_MIN_WIDTH, max_avail)
                        .round();
                    store_d.layout.borrow_mut().main_content_desired_width = Some(next);
                    let _ = set_main_content_width_preference(Some(next));
                    let _ = store_d.sync_preferences_from_authoritative();
                    store_d.signals.main_content_width.set(next);
                },
                move || {
                    store_r.layout.borrow_mut().main_content_desired_width = None;
                    let _ = set_main_content_width_preference(None);
                    let _ = store_r.sync_preferences_from_authoritative();
                    store_r
                        .signals
                        .main_content_width
                        .set(MAIN_CONTENT_DEFAULT_WIDTH);
                },
            )
        });

        let overlays = render_global_overlays(cx.clone());

        view()
            .test_id("workbench-shell-root")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.backdrop_tints.shell)
            .child(topbar)
            .child(
                view()
                    .test_id("workbench-shell-body")
                    .relative()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .flex_row()
                    .overflow_hidden()
                    .child(
                        view()
                            .test_id("shell-sidebar-slot")
                            .w(px(metrics.sidebar_width))
                            .h_full()
                            .flex_shrink_0()
                            .bg(theme.backdrop_tints.sidebar)
                            .border_r_1()
                            .border_color(theme.line)
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .child(sidebar_slot),
                    )
                    .child(
                        view()
                            .test_id("shell-main-column")
                            .relative()
                            .flex_1()
                            .min_w(px(0.))
                            .h_full()
                            .bg(theme.bg)
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .child(
                                view()
                                    .test_id("shell-transcript-host")
                                    .relative()
                                    .flex_1()
                                    .min_h(px(0.))
                                    .flex()
                                    .flex_row()
                                    .overflow_hidden()
                                    .child(transcript_slot)
                                    .when_some(rail_slot, |host, rail| host.child(rail)),
                            )
                            .child(
                                view()
                                    .test_id("shell-composer-host")
                                    .w_full()
                                    .flex_shrink_0()
                                    .child(composer_slot),
                            ),
                    )
                    .when_some(docked_right_panel, |body, panel| body.child(panel)),
            )
            .when_some(drawer_right_panel, |root, drawer| root.child(drawer))
            .when_some(sidebar_splitter, |root, sp| root.child(sp))
            .when_some(right_splitter, |root, sp| root.child(sp))
            .when_some(main_content_splitter, |root, sp| root.child(sp))
            .child(overlays)
            .into_element()
    })
    .into_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responsive_shell_metrics_and_header_plan_cover_all_breakpoints() {
        let mut layout = LayoutState::new(WindowChromeMode::Custom);
        layout.sidebar_user_open = true;
        layout.right_panel_user_open = Some(true);

        // 850 DIP: compact header, right panel becomes overlay drawer, sidebar collapses or fits.
        let m850 = compute_shell_metrics(&layout, 850.0, 720.0);
        assert!(m850.right_panel_is_drawer);
        assert_eq!(m850.right_panel_width, DRAWER_WIDTH.min(850.0 - 48.0));
        let h850 = compute_header_plan(850.0, WindowChromeMode::Custom, 1, 2, false);
        assert!(h850.compact);
        assert!(!h850.show_memory);

        // 1100 DIP: still < DOCK_MIN_WIDTH (1280) -> drawer mode.
        let m1100 = compute_shell_metrics(&layout, 1100.0, 800.0);
        assert!(m1100.right_panel_is_drawer);
        assert!(!m1100.right_panel_resizable);

        // 1300 DIP: >= 1280 -> docked right panel, sidebar auto-collapses to 56 DIP rail.
        let m1300 = compute_shell_metrics(&layout, 1300.0, 860.0);
        assert!(!m1300.right_panel_is_drawer);
        assert!(m1300.right_panel_resizable);
        assert!(m1300.sidebar_auto_collapsed);
        assert_eq!(m1300.sidebar_width, RAIL_WIDTH);

        // 1600 DIP: wide desktop -> docked right panel + expanded sidebar + cold-start auto-open.
        let m1600 = compute_shell_metrics(&layout, 1600.0, 900.0);
        assert!(!m1600.right_panel_is_drawer);
        assert!(!m1600.sidebar_auto_collapsed);
        assert!(m1600.sidebar_width >= 220.0);
        assert!(should_auto_open_right_on_cold_start(1600.0, true, None));
        assert!(!should_auto_open_right_on_cold_start(1440.0, true, None));
        assert!(!should_auto_open_right_on_cold_start(
            1600.0,
            true,
            Some(false)
        ));
    }
}
