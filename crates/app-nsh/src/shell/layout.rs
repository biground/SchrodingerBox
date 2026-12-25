//! Responsive three-column optical shell layout & header budget engine
//! (`A/layout/view.rs:65-210`, `WO-200 §6.4`, `F7`).
//!
//! Strictly aligns breakpoints with the GPUI baseline and isolates every major slot into its
//! own stable host so unrelated `sidebar_rev`, `workspace_rev`, memory telemetry, or resize
//! updates NEVER remount or dispose the `transcript` or `composer` reactive owners (`F7`).

use std::rc::Rc;

use nsh_core::prelude::*;
use workbench_core::layout::{
    DrawerSide, LayoutMetrics, LayoutState, MAIN_CONTENT_DEFAULT_WIDTH, MAIN_CONTENT_MIN_WIDTH,
    MAIN_MIN_WIDTH, SIDEBAR_MAX_WIDTH, SIDEBAR_MIN_WIDTH, WindowChromeMode, WindowControlsSlot,
    effective_main_content_width, effective_sidebar_width, main_content_resizable,
};
use workbench_core::theme::ThemeMode;

use crate::contracts::{CardTargetContext, FeatureCtx, PromptRailHostContext, UiIntent};
use crate::features;
use crate::theme::{
    GlassRole, current_theme, glass, set_main_content_width_preference,
    set_sidebar_width_preference,
};
use crate::window::{CAPTION_WIDTH, TOPBAR_HEIGHT, mica_enabled};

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
pub const NARROW_DRAWER_BREAKPOINT: f32 = 760.0;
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
    // Prep-C: preserve explicit user right-panel intent consistently across `< 760` drawer mode
    // and `>= 760` breakpoints so resizing `680 -> 760 -> 1280` (and reverse) never desynchronizes
    // visibility from `signals.right_panel_open`, while keeping `None` closed until cold-start
    // auto-open (`vw >= 1560 && has_pending`) triggers (`F7 / P1-1`).
    if frame.is_drawer_mode {
        frame.right_panel_visible = match layout.right_panel_user_open {
            Some(true) => layout.active_drawer != Some(DrawerSide::Left),
            Some(false) => false,
            None => layout.active_drawer == Some(DrawerSide::Right),
        };
    } else if layout.right_panel_user_open.is_none() {
        frame.right_panel_visible = false;
    }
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

/// Opens the right inspector panel while preserving explicit user open intent across ALL
/// viewport breakpoints (`680 <-> 760 <-> 1280`, `Prep-C`).
pub fn open_right_panel_with_intent(layout: &mut LayoutState, vw: f32, vh: f32) -> bool {
    layout.right_panel_narrow_suppressed = false;
    layout.right_panel_user_open = Some(true);
    layout.active_drawer = Some(DrawerSide::Right);
    compute_shell_metrics(layout, vw, vh).right_panel_visible
}

/// Closes the right inspector panel while preserving explicit user close intent across ALL
/// viewport breakpoints (`680 <-> 760 <-> 1280`, `Prep-C`).
pub fn close_right_panel_with_intent(layout: &mut LayoutState, vw: f32, vh: f32) -> bool {
    layout.right_panel_narrow_suppressed = false;
    layout.right_panel_user_open = Some(false);
    if layout.active_drawer == Some(DrawerSide::Right) {
        layout.active_drawer = None;
    }
    compute_shell_metrics(layout, vw, vh).right_panel_visible
}

/// Synchronizes viewport resize into `UiStore`, keeping `signals.right_panel_open` and
/// `signals.narrow_sidebar_drawer_open` strictly aligned with real [`compute_shell_metrics`]
/// so `F6` and `Esc` never read stale visibility flags (`Prep-C`).
pub fn sync_viewport_resize(ui: &crate::store::UiStore, vw: f32, vh: f32) {
    if vw <= 0.0 || vh <= 0.0 {
        return;
    }
    let right_visible = {
        let mut layout = ui.layout.borrow_mut();
        if vw < NARROW_DRAWER_BREAKPOINT {
            if layout.right_panel_user_open == Some(true)
                && layout.active_drawer != Some(DrawerSide::Left)
            {
                layout.active_drawer = Some(DrawerSide::Right);
            } else if layout.right_panel_user_open == Some(false)
                && layout.active_drawer == Some(DrawerSide::Right)
            {
                layout.active_drawer = None;
            }
        } else if layout.active_drawer == Some(DrawerSide::Right)
            && layout.right_panel_user_open.is_none()
        {
            layout.right_panel_user_open = Some(true);
        }
        compute_shell_metrics(&layout, vw, vh).right_panel_visible
    };
    let close_narrow_sidebar =
        vw >= NARROW_DRAWER_BREAKPOINT && ui.signals.narrow_sidebar_drawer_open.get_untracked();
    batch(|| {
        ui.signals.viewport_width.set(vw);
        ui.signals.viewport_height.set(vh);
        if ui.signals.right_panel_open.get_untracked() != right_visible {
            ui.signals.right_panel_open.set(right_visible);
        }
        if close_narrow_sidebar {
            ui.signals.narrow_sidebar_drawer_open.set(false);
        }
    });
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

/// Pure topbar layout & density budget projection (`A/layout/view.rs:153-210`, recalibrated for
/// `>= 15px` UI typography per `F7`).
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

/// Computes progressive topbar budget degradation for viewport width `vw` with `>= 15px` text widths.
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
    // Recalibrated for >= 15px controls (sidebar toggle + settings + paddings).
    let base_fixed = 216.0_f32;
    let mut plan = HeaderPlan {
        compact: vw < 920.0,
        show_workspace_label: true,
        show_search_label: true,
        show_memory: true,
        hide_zero_signals: false,
        collapse_non_pending_signals: false,
        context_height: if has_context_strip { 34.0 } else { 0.0 },
    };

    let estimate = |p: &HeaderPlan| -> f32 {
        let ws_w = if p.show_workspace_label { 164.0 } else { 32.0 };
        let mem_w = if p.show_memory { 104.0 } else { 0.0 };
        let search_w = if p.show_search_label { 184.0 } else { 68.0 };
        let pending_visible = pending_count > 0 || !p.hide_zero_signals;
        let changes_visible =
            !p.collapse_non_pending_signals && (changes_count > 0 || !p.hide_zero_signals);
        let sig_count = usize::from(pending_visible) + usize::from(changes_visible);
        let sig_w = if sig_count == 0 {
            0.0
        } else {
            sig_count as f32 * if p.compact { 84.0 } else { 96.0 } + 12.0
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

fn current_shell_metrics(store: &crate::store::UiStore) -> ShellMetrics {
    let vw = store.signals.viewport_width.get();
    let vh = store.signals.viewport_height.get();
    let _ = store.signals.sidebar_collapsed.get();
    let _ = store.signals.sidebar_width.get();
    let _ = store.signals.right_panel_open.get();
    let _ = store.signals.right_panel_width.get();
    let _ = store.signals.main_content_width.get();
    let layout = store.layout.borrow();
    compute_shell_metrics(&layout, vw, vh)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RightPanelPresentation {
    Hidden,
    Docked,
    Drawer,
}

/// Renders the primary three-column optical workbench shell inside the `workbench` window (`F7`).
///
/// Architecture invariant:
/// - `sidebar_slot`, `transcript_slot`, and `composer_slot` are mounted **once** inside stable
///   hosts whose widths and colors are bound reactively via local style closures.
/// - `topbar_host`, `rail_host`, `right_panel_host`, `splitters_host`, and `overlays_host` run
///   in their own isolated reactive scopes so `sidebar_rev`, `workspace_rev`, memory telemetry,
///   or viewport/splitter resizing NEVER remount or dispose `composer`/`transcript` owners.
pub fn render_workbench_shell(cx: FeatureCtx) -> AnyElement {
    let store = Rc::clone(&cx.store);

    // 1. Mount core stable feature trees ONCE (never inside a coarse layout `dynamic`).
    let sidebar_slot = features::sidebar::mount(cx.clone());
    let transcript_slot = features::transcript::mount(cx.clone());
    let composer_slot = features::composer::mount(cx.clone());

    // 2. Independent topbar host.
    let topbar_host = {
        let store_tb = Rc::clone(&store);
        let cx_tb = cx.clone();
        dynamic(move || {
            let _ = store_tb.signals.theme_mode.get();
            let vw = store_tb.signals.viewport_width.get();
            let theme = current_theme();
            render_topbar(cx_tb.clone(), &theme, vw)
        })
    };

    // 3. Independent Prompt Anchor Rail host (never remounts `transcript_slot`).
    let rail_host = {
        let store_rail = Rc::clone(&store);
        let cx_rail = cx.clone();
        dynamic(move || {
            let _ = store_rail.signals.prompt_rail_rev.get();
            let _ = store_rail.signals.active_target_rev.get();
            let metrics = current_shell_metrics(&store_rail);
            let vw = store_rail.signals.viewport_width.get();
            let cx_jump = cx_rail.clone();
            let host = PromptRailHostContext {
                viewport_width: vw,
                main_width: metrics.main_width,
                scroll_to_anchor: Rc::new(move |target: CardTargetContext, seq: Option<i64>| {
                    cx_jump.dispatch(UiIntent::SelectThread {
                        host_id: target.host_id,
                        shared_workspace_id: target.shared_workspace_id,
                        thread_id: target.thread_id,
                        target_seq: seq,
                    });
                }),
            };
            features::message_extras::mount_rail(cx_rail.clone(), &host)
                .unwrap_or_else(|| view().w(px(0.)).h(px(0.)).into_element())
        })
    };

    // 4. Memoized right-panel presentation mode so resizing width does NOT remount `workspace::mount`.
    let right_presentation = {
        let store_rp = Rc::clone(&store);
        computed(move || {
            let metrics = current_shell_metrics(&store_rp);
            if !metrics.right_panel_visible {
                RightPanelPresentation::Hidden
            } else if metrics.right_panel_is_drawer {
                RightPanelPresentation::Drawer
            } else {
                RightPanelPresentation::Docked
            }
        })
    };

    let docked_right_host = {
        let store_dk = Rc::clone(&store);
        let cx_dk = cx.clone();
        dynamic(move || {
            if right_presentation.get() != RightPanelPresentation::Docked {
                return view().w(px(0.)).h(px(0.)).into_element();
            }
            let panel = features::workspace::mount(cx_dk.clone());
            let store_w = Rc::clone(&store_dk);
            let store_bg = Rc::clone(&store_dk);
            let store_bc = Rc::clone(&store_dk);
            view()
                .test_id("shell-right-docked")
                .w(move || px(current_shell_metrics(&store_w).right_panel_width))
                .h_full()
                .flex_shrink_0()
                .bg(move || {
                    let _ = store_bg.signals.theme_mode.get();
                    current_theme().panel
                })
                .border_l_1()
                .border_color(move || {
                    let _ = store_bc.signals.theme_mode.get();
                    current_theme().line
                })
                .flex()
                .flex_col()
                .child(panel)
                .into_element()
        })
    };

    let drawer_right_host = {
        let store_dr = Rc::clone(&store);
        let cx_dr = cx.clone();
        dynamic(move || {
            if right_presentation.get() != RightPanelPresentation::Drawer {
                return view()
                    .test_id("shell-right-drawer-empty")
                    .w(px(0.))
                    .h(px(0.))
                    .into_element();
            }
            let panel = features::workspace::mount(cx_dr.clone());
            let close_cx = cx_dr.clone();
            let theme = current_theme();
            // §5 micro-tuning: drawer consumes frozen `GlassRole::Drawer` material token.
            let drawer_glass = glass(
                GlassRole::Drawer,
                theme.mode == ThemeMode::Dark,
                !mica_enabled(),
            );
            let store_w = Rc::clone(&store_dr);
            let store_bg = Rc::clone(&store_dr);
            let store_bc = Rc::clone(&store_dr);
            let store_scrim = Rc::clone(&store_dr);

            // Sibling scrim backdrop + sibling foreground drawer so pressing inside the
            // drawer body never bubbles onto the scrim to dismiss it (`P2`).
            view()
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
                        .bg(move || {
                            let _ = store_scrim.signals.theme_mode.get();
                            current_theme().scrim
                        })
                        .on_press(move || close_cx.dispatch(UiIntent::CloseRightPanel)),
                )
                .child(
                    view()
                        .test_id("shell-right-drawer")
                        .absolute()
                        .top(px(0.))
                        .bottom(px(0.))
                        .right(px(0.))
                        .w(move || px(current_shell_metrics(&store_w).right_panel_width))
                        .bg(move || {
                            let mode = store_bg.signals.theme_mode.get();
                            glass(GlassRole::Drawer, mode == ThemeMode::Dark, !mica_enabled()).tint
                        })
                        .border_l_1()
                        .border_color(move || {
                            let mode = store_bc.signals.theme_mode.get();
                            glass(GlassRole::Drawer, mode == ThemeMode::Dark, !mica_enabled()).edge
                        })
                        .shadow(drawer_glass.shadow)
                        .flex()
                        .flex_col()
                        .child(panel),
                )
                .into_element()
        })
    };

    // 5. Independent splitters host.
    let splitters_host = {
        let store_sp = Rc::clone(&store);
        dynamic(move || {
            let _ = store_sp.signals.theme_mode.get();
            let vw = store_sp.signals.viewport_width.get();
            let metrics = current_shell_metrics(&store_sp);
            let theme = current_theme();

            let sidebar_splitter = metrics.sidebar_resizable.then(|| {
                let store_k = Rc::clone(&store_sp);
                let store_d = Rc::clone(&store_sp);
                let store_r = Rc::clone(&store_sp);
                let docked = if metrics.right_panel_is_drawer {
                    0.0
                } else {
                    metrics.right_panel_width
                };
                let cur_w = metrics.sidebar_width;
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
                let store_k = Rc::clone(&store_sp);
                let store_d = Rc::clone(&store_sp);
                let store_r = Rc::clone(&store_sp);
                let start_w = metrics.right_panel_width;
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
                            step_right_panel_width(
                                &mut layout,
                                vw,
                                super::splitter::SplitterKey::Home,
                            )
                        };
                        store_r.signals.right_panel_width.set(next);
                    },
                )
            });

            let main_content_splitter = metrics.main_content_resizable.then(|| {
                let store_k = Rc::clone(&store_sp);
                let store_d = Rc::clone(&store_sp);
                let store_r = Rc::clone(&store_sp);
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

            view()
                .test_id("shell-splitters-host")
                .absolute()
                .top(px(0.))
                .bottom(px(0.))
                .left(px(0.))
                .right(px(0.))
                .pointer_events(PointerEvents::BoxNone)
                .when_some(sidebar_splitter, |host, sp| host.child(sp))
                .when_some(right_splitter, |host, sp| host.child(sp))
                .when_some(main_content_splitter, |host, sp| host.child(sp))
                .into_element()
        })
    };

    // 6. Full-window overlays host (command palette, lightbox, Toast).
    let overlays = render_global_overlays(cx);

    let store_root_bg = Rc::clone(&store);
    let store_sb_w = Rc::clone(&store);
    let store_sb_bg = Rc::clone(&store);
    let store_sb_bc = Rc::clone(&store);
    let store_main_bg = Rc::clone(&store);

    view()
        .test_id("workbench-shell-root")
        .relative()
        .size_full()
        .flex()
        .flex_col()
        .bg(move || {
            let _ = store_root_bg.signals.theme_mode.get();
            current_theme().backdrop_tints.shell
        })
        .child(topbar_host)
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
                        .w(move || px(current_shell_metrics(&store_sb_w).sidebar_width))
                        .h_full()
                        .flex_shrink_0()
                        .bg(move || {
                            let _ = store_sb_bg.signals.theme_mode.get();
                            current_theme().backdrop_tints.sidebar
                        })
                        .border_r_1()
                        .border_color(move || {
                            let _ = store_sb_bc.signals.theme_mode.get();
                            current_theme().line
                        })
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
                        .bg(move || {
                            let _ = store_main_bg.signals.theme_mode.get();
                            current_theme().bg
                        })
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
                                .child(rail_host),
                        )
                        .child(
                            view()
                                .test_id("shell-composer-host")
                                .w_full()
                                .flex_shrink_0()
                                .child(composer_slot),
                        ),
                )
                .child(docked_right_host),
        )
        .child(drawer_right_host)
        .child(splitters_host)
        .child(overlays)
        .into_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responsive_shell_metrics_and_header_plan_cover_all_breakpoints() {
        let mut layout = LayoutState::new(WindowChromeMode::Custom);
        layout.sidebar_user_open = true;
        layout.ensure_right_panel_visible(680.0);

        // 640-759 DIP: narrow drawer mode MUST make right panel reachable (`F7`).
        let m680 = compute_shell_metrics(&layout, 680.0, 600.0);
        assert!(
            m680.right_panel_visible,
            "right panel drawer must be reachable in 640-759 DIP"
        );
        assert!(m680.right_panel_is_drawer);
        assert_eq!(m680.right_panel_width, DRAWER_WIDTH.min(680.0 - 48.0));

        layout.close_right_panel(680.0);
        let m680_closed = compute_shell_metrics(&layout, 680.0, 600.0);
        assert!(!m680_closed.right_panel_visible);

        // 850 DIP: compact header, right panel becomes overlay drawer, sidebar collapses or fits.
        layout.ensure_right_panel_visible(850.0);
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

    #[test]
    fn right_drawer_preserves_explicit_intent_across_680_760_1280_and_reverse_resize() {
        let mut layout = LayoutState::new(WindowChromeMode::Custom);
        // Open explicitly in narrow 680 DIP drawer mode.
        assert!(open_right_panel_with_intent(&mut layout, 680.0, 600.0));
        let m680 = compute_shell_metrics(&layout, 680.0, 600.0);
        assert!(m680.right_panel_visible && m680.right_panel_is_drawer);

        // Widen 680 -> 760 -> 1280: stays visible and transitions cleanly to docked at 1280.
        let m760 = compute_shell_metrics(&layout, 760.0, 680.0);
        assert!(m760.right_panel_visible && m760.right_panel_is_drawer);
        let m1280 = compute_shell_metrics(&layout, 1280.0, 800.0);
        assert!(m1280.right_panel_visible && !m1280.right_panel_is_drawer);

        // Shrink 1280 -> 760 -> 680: stays visible as overlay drawer across every breakpoint.
        let m760_back = compute_shell_metrics(&layout, 760.0, 680.0);
        assert!(m760_back.right_panel_visible && m760_back.right_panel_is_drawer);
        let m680_back = compute_shell_metrics(&layout, 680.0, 600.0);
        assert!(m680_back.right_panel_visible && m680_back.right_panel_is_drawer);

        // Close explicitly at 680 -> stays closed at 760 and 1280.
        assert!(!close_right_panel_with_intent(&mut layout, 680.0, 600.0));
        assert!(!compute_shell_metrics(&layout, 760.0, 680.0).right_panel_visible);
        assert!(!compute_shell_metrics(&layout, 1280.0, 800.0).right_panel_visible);
    }
}
