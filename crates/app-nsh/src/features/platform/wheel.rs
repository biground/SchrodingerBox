//! Markdown table horizontal wheel hook (`WO-200 §5.1`) and 6 DIP thread drag slop hook
//! (`WO-200 §5.3`) registered by `WO-216`.

use nsh_base::TableScrollContext;
use nsh_core::drag::DragValue;
use nsh_core::element::Scroll;
use nsh_core::geometry::px;
use nsh_core::input::{WheelDecision, horizontal_wheel};

use crate::contracts::THREAD_DRAG_SLOP_DIP;

/// Framework default pointer drag initiation slop in logical points (`nsh-core/src/core/drag.rs`).
pub const DEFAULT_FRAMEWORK_DRAG_SLOP_DIP: f32 = 4.0;

/// Customizer registered via [`crate::contracts::set_table_viewport_hook`].
///
/// Marks ONLY Markdown table horizontal [`Scroll`] viewports with `horizontal_wheel(true)` so:
/// - horizontal overflow `<= 0.5 DIP` passes vertical/Shift wheel cleanly to outer vertical scroll;
/// - overflowing tables perform a single `Shift + Wheel` axis swap (both discrete and precise);
/// - boundary deltas are cleanly consumed (`WheelDecision::ConsumeEdge`) with zero fallback leak
///   and zero double-swap.
pub fn configure_table_scroll(scroll: Scroll) -> Scroll {
    scroll.horizontal_wheel(true)
}

/// Context-preserving customizer registered via
/// [`crate::contracts::set_table_viewport_context_hook`] so `207 -> 210 -> 216` preserves
/// [`TableScrollContext`] while activating native `horizontal_wheel(true)`.
pub fn configure_table_scroll_with_context(scroll: Scroll, _ctx: TableScrollContext) -> Scroll {
    configure_table_scroll(scroll)
}

/// Pure axis-selection and boundary-consumption evaluator backed by
/// [`nsh_core::input::horizontal_wheel`].
pub fn evaluate_table_wheel(dx: f32, dy: f32, shift: bool, max_x: f32, x: f32) -> WheelDecision {
    horizontal_wheel(dx, dy, shift, max_x, x)
}

/// Customizer registered via [`crate::contracts::set_thread_drag_slop_hook`].
///
/// Applies the exact `6.0 DIP` (`THREAD_DRAG_SLOP_DIP`) drag-initiation slop strictly to
/// [`crate::contracts::DraggedThreadRef`] payloads constructed through
/// [`crate::contracts::thread_drag_value`], leaving every other [`DragValue`] on the framework's
/// default `4.0 DIP` slop.
pub fn apply_thread_drag_slop(value: DragValue, slop_dip: f32) -> DragValue {
    let effective = if slop_dip.is_finite() && slop_dip > 0.0 {
        slop_dip
    } else {
        THREAD_DRAG_SLOP_DIP
    };
    value.with_slop(px(effective))
}

/// Returns the effective drag-initiation slop in DIP for any [`DragValue`]
/// (`6.0 DIP` for hooked thread drags, `4.0 DIP` framework default for all other controls).
pub fn effective_drag_slop_dip(value: &DragValue) -> f32 {
    value
        .slop()
        .map_or(DEFAULT_FRAMEWORK_DRAG_SLOP_DIP, |points| points.0)
}

/// Evaluates whether Euclidean pointer movement `(dx, dy)` in DIP meets or exceeds the
/// drag-initiation threshold of `value`, matching `nsh-core/src/core/drag.rs`.
pub fn should_start_drag(value: &DragValue, dx: f32, dy: f32) -> bool {
    if !dx.is_finite() || !dy.is_finite() {
        return false;
    }
    dx.hypot(dy) >= effective_drag_slop_dip(value)
}
