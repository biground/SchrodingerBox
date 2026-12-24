//! Keyboard-accessible & misclick-proof splitters with pointer drag support for left sidebar,
//! right panel, and centered main-content reading width (`WO-063`, `A/layout/view.rs:4266-4400`).
//!
//! Features:
//! - 8 DIP hit strip positioned outward so the right splitter never overlaps the transcript
//!   scrollbar or Prompt Anchor Rail (`P2`).
//! - Pointer drag resizing (`on_press_down` + `on_mouse_move` + `on_mouse_up`).
//! - Keyboard focusable (`←` / `→` step by 16 DIP, `Home` resets to default).
//! - Double-click resets to default width.

use std::cell::Cell;
use std::rc::Rc;

use nsh_core::prelude::*;
use workbench_core::layout::{
    LayoutState, MAIN_CONTENT_DEFAULT_WIDTH, MAIN_CONTENT_MIN_WIDTH, RIGHT_PANEL_DEFAULT_WIDTH,
    RIGHT_PANEL_MIN_WIDTH, SIDEBAR_MIN_WIDTH,
};

use crate::theme::{NshTheme, with_neutral_focus};
use crate::window::TOPBAR_HEIGHT;

use super::layout::{MIN_CANVAS, RAIL_WIDTH, shell_sidebar_max_width};

/// Keyboard resize step in DIP (`A/layout/view.rs:4284,4376`).
pub const SPLITTER_KEYBOARD_STEP_DIP: f32 = 16.0;
/// Outer splitter hit strip width in DIP (`WO-200 §6.4`).
pub const SPLITTER_HIT_WIDTH_DIP: f32 = 8.0;
/// Outward safety buffer for centered main-content width drag rails (`WO-063`).
pub const MAIN_CONTENT_SPLITTER_OUTER_OFFSET_DIP: f32 = 10.0;

/// Keyboard key normalized for splitter stepping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitterKey {
    Left,
    Right,
    Home,
}

impl SplitterKey {
    pub fn parse(key: &str) -> Option<Self> {
        if key.eq_ignore_ascii_case("ArrowLeft") || key.eq_ignore_ascii_case("left") {
            Some(Self::Left)
        } else if key.eq_ignore_ascii_case("ArrowRight") || key.eq_ignore_ascii_case("right") {
            Some(Self::Right)
        } else if key.eq_ignore_ascii_case("Home") {
            Some(Self::Home)
        } else {
            None
        }
    }
}

/// Applies one keyboard step (`←`/`→` ±16 DIP, `Home` reset) to the docked right-panel width.
pub fn step_right_panel_width(layout: &mut LayoutState, vw: f32, key: SplitterKey) -> f32 {
    let max_w = (vw - RAIL_WIDTH - MIN_CANVAS).max(RIGHT_PANEL_MIN_WIDTH);
    match key {
        SplitterKey::Left => {
            layout.right_panel_desired_width = (layout.right_panel_desired_width
                + SPLITTER_KEYBOARD_STEP_DIP)
                .clamp(RIGHT_PANEL_MIN_WIDTH, max_w);
        }
        SplitterKey::Right => {
            layout.right_panel_desired_width = (layout.right_panel_desired_width
                - SPLITTER_KEYBOARD_STEP_DIP)
                .clamp(RIGHT_PANEL_MIN_WIDTH, max_w);
        }
        SplitterKey::Home => {
            layout.right_panel_desired_width = RIGHT_PANEL_DEFAULT_WIDTH.min(max_w);
        }
    }
    layout.right_panel_desired_width
}

/// Applies pointer drag delta (`dx` positive = right) to the docked right-panel width.
pub fn drag_right_panel_width(layout: &mut LayoutState, vw: f32, start_w: f32, dx: f32) -> f32 {
    let max_w = (vw - RAIL_WIDTH - MIN_CANVAS).max(RIGHT_PANEL_MIN_WIDTH);
    layout.right_panel_desired_width = (start_w - dx).clamp(RIGHT_PANEL_MIN_WIDTH, max_w).round();
    layout.right_panel_desired_width
}

/// Applies one keyboard step (`←`/`→` ±16 DIP, `Home` reset) to the expanded left sidebar width.
pub fn step_sidebar_width(
    layout: &mut LayoutState,
    vw: f32,
    docked_right_width: f32,
    current_sidebar_width: f32,
    key: SplitterKey,
) -> Option<f32> {
    let max_w = shell_sidebar_max_width(vw, docked_right_width);
    match key {
        SplitterKey::Right => {
            let next = (current_sidebar_width + SPLITTER_KEYBOARD_STEP_DIP)
                .clamp(SIDEBAR_MIN_WIDTH, max_w);
            layout.drag_sidebar_width(next, max_w);
            layout.sidebar_desired_width
        }
        SplitterKey::Left => {
            let next = (current_sidebar_width - SPLITTER_KEYBOARD_STEP_DIP)
                .clamp(SIDEBAR_MIN_WIDTH, max_w);
            layout.drag_sidebar_width(next, max_w);
            layout.sidebar_desired_width
        }
        SplitterKey::Home => {
            layout.sidebar_desired_width = None;
            None
        }
    }
}

/// Applies pointer drag delta (`dx` positive = right) to the expanded left sidebar width.
pub fn drag_sidebar_width_delta(
    layout: &mut LayoutState,
    vw: f32,
    docked_right_width: f32,
    start_w: f32,
    dx: f32,
) -> Option<f32> {
    let max_w = shell_sidebar_max_width(vw, docked_right_width);
    let next = (start_w + dx).clamp(SIDEBAR_MIN_WIDTH, max_w);
    layout.drag_sidebar_width(next, max_w);
    layout.sidebar_desired_width
}

/// Applies one keyboard step (`←`/`→` ±16 DIP, `Home` reset) to the centered prose reading width.
pub fn step_main_content_width(
    layout: &mut LayoutState,
    main_width: f32,
    current_content_width: f32,
    key: SplitterKey,
) -> Option<f32> {
    let max_avail = (main_width - 64.0).max(MAIN_CONTENT_MIN_WIDTH);
    match key {
        SplitterKey::Right => {
            let next = (current_content_width + SPLITTER_KEYBOARD_STEP_DIP)
                .clamp(MAIN_CONTENT_MIN_WIDTH, max_avail);
            layout.main_content_desired_width = Some(next.round());
            layout.main_content_desired_width
        }
        SplitterKey::Left => {
            let next = (current_content_width - SPLITTER_KEYBOARD_STEP_DIP)
                .clamp(MAIN_CONTENT_MIN_WIDTH, max_avail);
            layout.main_content_desired_width = Some(next.round());
            layout.main_content_desired_width
        }
        SplitterKey::Home => {
            layout.main_content_desired_width = Some(MAIN_CONTENT_DEFAULT_WIDTH.min(max_avail));
            layout.main_content_desired_width
        }
    }
}

/// Renders an outward-offset 8 DIP keyboard-accessible and pointer-draggable vertical splitter.
#[allow(clippy::too_many_arguments)]
pub fn render_vertical_splitter(
    test_id: &'static str,
    theme: &NshTheme,
    left_offset: Option<f32>,
    right_offset: Option<f32>,
    on_key: impl Fn(SplitterKey) + 'static,
    on_drag_delta: impl Fn(f32) + 'static,
    on_reset: impl Fn() + 'static,
) -> AnyElement {
    let brand_hover = theme.brand.opacity(0.75);
    let drag_origin_x: Rc<Cell<Option<f32>>> = Rc::new(Cell::new(None));
    let origin_down = Rc::clone(&drag_origin_x);
    let origin_move = Rc::clone(&drag_origin_x);
    let origin_up = Rc::clone(&drag_origin_x);
    let origin_press_up = Rc::clone(&drag_origin_x);

    let mut handle = view()
        .test_id(test_id)
        .absolute()
        .w(px(SPLITTER_HIT_WIDTH_DIP))
        .top(px(TOPBAR_HEIGHT))
        .bottom(px(0.))
        .flex()
        .items_center()
        .justify_center()
        .cursor(Cursor::EwResize)
        .on_press_down(move |ev: &PressEvent| {
            origin_down.set(Some(ev.page_position.x.0));
        })
        .on_mouse_move(move |ev: &MouseEvent| {
            if let Some(start_x) = origin_move.get() {
                let dx = ev.page_position.x.0 - start_x;
                if dx.abs() >= 1.0 {
                    on_drag_delta(dx);
                }
            }
        })
        .on_mouse_up(move |_: &MouseEvent| {
            origin_up.set(None);
        })
        .on_press_up(move |_: &PressEvent| {
            origin_press_up.set(None);
        })
        .on_key_down(move |ev: &KeyEvent| {
            if let Some(key) = SplitterKey::parse(ev.key.as_str()) {
                on_key(key);
            }
        })
        .on_press(move |ev: &PressEvent| {
            if ev.clicks >= 2 {
                on_reset();
            }
        })
        .child(
            view()
                .w(px(2.))
                .h(px(48.))
                .rounded(px(999.))
                .hover(move |s| s.bg(brand_hover)),
        );

    if let Some(left) = left_offset {
        handle = handle.left(px(left));
    }
    if let Some(right) = right_offset {
        handle = handle.right(px(right));
    }

    with_neutral_focus(handle, theme).into_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitter_keyboard_stepping_pointer_drag_and_home_reset_respect_bounds() {
        let mut layout = LayoutState::new(workbench_core::layout::WindowChromeMode::Custom);
        assert_eq!(layout.right_panel_desired_width, RIGHT_PANEL_DEFAULT_WIDTH);

        // Left expands right panel by +16 DIP; Right shrinks by -16 DIP; Home resets to default.
        let expanded = step_right_panel_width(&mut layout, 1600.0, SplitterKey::Left);
        assert_eq!(expanded, RIGHT_PANEL_DEFAULT_WIDTH + 16.0);
        let dragged = drag_right_panel_width(&mut layout, 1600.0, expanded, -20.0);
        assert_eq!(dragged, RIGHT_PANEL_DEFAULT_WIDTH + 36.0);
        let shrunk = step_right_panel_width(&mut layout, 1600.0, SplitterKey::Right);
        assert_eq!(shrunk, RIGHT_PANEL_DEFAULT_WIDTH + 20.0);
        let reset = step_right_panel_width(&mut layout, 1600.0, SplitterKey::Home);
        assert_eq!(reset, RIGHT_PANEL_DEFAULT_WIDTH);

        // Sidebar stepping respects minimum 220 DIP and Home clears custom override.
        let grown = step_sidebar_width(&mut layout, 1600.0, 0.0, 248.0, SplitterKey::Right);
        assert_eq!(grown, Some(264.0));
        let dragged_sb = drag_sidebar_width_delta(&mut layout, 1600.0, 0.0, 264.0, 16.0);
        assert_eq!(dragged_sb, Some(280.0));
        let shrunk_sb = step_sidebar_width(&mut layout, 1600.0, 0.0, 224.0, SplitterKey::Left);
        assert_eq!(shrunk_sb, Some(SIDEBAR_MIN_WIDTH));
        assert_eq!(
            step_sidebar_width(&mut layout, 1600.0, 0.0, 264.0, SplitterKey::Home),
            None
        );

        // Main content width stepping & Home reset.
        let wider = step_main_content_width(&mut layout, 1200.0, 720.0, SplitterKey::Right);
        assert_eq!(wider, Some(736.0));
        let reset_mc = step_main_content_width(&mut layout, 1200.0, 736.0, SplitterKey::Home);
        assert_eq!(reset_mc, Some(MAIN_CONTENT_DEFAULT_WIDTH));
    }
}
