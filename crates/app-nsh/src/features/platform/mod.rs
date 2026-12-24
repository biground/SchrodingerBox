//! Stage 2 Slot — Cross-Platform Hooks: Linux GTK4, macOS & Wheel/Slop (`WO-216`).
//!
//! Exclusive writable subtree for WO-216: `crates/app-nsh/src/features/platform/**`.
//! Installs platform-specific [`crate::contracts::set_table_viewport_hook`] and
//! [`crate::contracts::set_thread_drag_slop_hook`] without editing `206`, `208`, or `210`.

use crate::contracts::FeatureCtx;

/// One-time platform hook installation entry point (replaced in full by WO-216).
pub fn install(_cx: &FeatureCtx) {}
