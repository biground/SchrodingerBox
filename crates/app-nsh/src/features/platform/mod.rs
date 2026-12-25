//! Stage 2 — Cross-Platform Hooks, Wheel/Slop Routing, Input Alignment, Linux GTK4 & macOS
//! Adaptation (`WO-216`).
//!
//! Exclusive writable subtree for WO-216: `crates/app-nsh/src/features/platform/**`.
//! Installs [`crate::contracts::set_table_viewport_hook`],
//! [`crate::contracts::set_table_viewport_context_hook`],
//! [`crate::contracts::set_thread_drag_slop_hook`], and macOS Dock reopen handling without
//! editing `206`, `208`, `210`, or any frozen parent file.

pub mod input_sync;
pub mod linux;
pub mod macos;
pub mod wheel;

#[cfg(test)]
mod tests;

use crate::contracts::{
    FeatureCtx, set_table_viewport_context_hook, set_table_viewport_hook, set_thread_drag_slop_hook,
};

/// One-time platform hook installation entry point invoked at application root startup.
///
/// Registers:
/// - Markdown table horizontal wheel & single-swap `Shift+Wheel` viewport hooks (`WO-200 §5.1`);
/// - Sidebar session row exact `6 DIP` drag-initiation slop hook (`WO-200 §5.3`);
/// - macOS Dock / Finder reopen handler (`WO-216` macOS lifecycle parity).
pub fn install(cx: &FeatureCtx) {
    set_table_viewport_hook(Some(wheel::configure_table_scroll));
    set_table_viewport_context_hook(Some(wheel::configure_table_scroll_with_context));
    set_thread_drag_slop_hook(Some(wheel::apply_thread_drag_slop));
    macos::install_reopen_hook(cx);
}
