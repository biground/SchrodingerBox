//! Stage 2 Domain — Main Transcript Stream (`WO-207`).
//!
//! Exclusive writable subtree for WO-207: `crates/app-nsh/src/features/transcript/**`.
//! Owns:
//! - Empty-state new session view (`empty_state`)
//! - Virtualized transcript stream & single-mount reactive controller (`stream`)
//! - Fine-grained per-row `RowSlot` host, turn process auto-folding, tool grouping, inline
//!   rollback edit, assistant-only fork, and `207 -> 209 / 210` slot integration (`row`)
//! - Frozen coordinate projection, line-break-preserving user Markdown, outer selection &
//!   cancellable reveal handles exported for `210` (`coords`)
//! - Bidirectional automatic history pagination, reading anchor snapshots, and strict non-empty
//!   visibility latency signing (`pagination`)
//! - WO-024 v2 Scheme A Watch collaboration deck & child stall checks (`watch_notice`)
//! - WO-121 Scheme C Watchdog inline timeline & floating tail bubble (`watchdog`)
//! - `thread://` / `sb://` / `workbench://` deep-link routing (`links`)

pub mod coords;
pub mod empty_state;
pub mod links;
pub mod pagination;
pub mod row;
pub mod stream;
pub mod watch_notice;
pub mod watchdog;

#[cfg(test)]
mod tests;

use nsh_core::prelude::AnyElement;

use crate::contracts::FeatureCtx;
use crate::theme::NshTheme;

/// Canonical UI prose/label/button font floor for `features/transcript/**` (`>= 15.0px` iron rule).
pub fn transcript_ui_font_px(theme: &NshTheme) -> f32 {
    theme.typo.ui_sm_size.max(15.0)
}

/// Canonical body prose font floor for `features/transcript/**` (`>= 15.0px` iron rule).
pub fn transcript_prose_font_px(theme: &NshTheme) -> f32 {
    theme.typo.prose_size.max(15.0)
}

/// Canonical inline/block code font floor for `features/transcript/**` (`>= 13.0px` iron rule).
pub fn transcript_code_font_px(theme: &NshTheme) -> f32 {
    theme.typo.code_size.max(13.0)
}

/// One-time root installation hook for WO-207 (`features::install_all`).
pub fn install(cx: &FeatureCtx) {
    stream::install_transcript_hooks(cx);
}

/// Mounts the main transcript stream slot ONCE inside `shell/layout.rs`.
pub fn mount(cx: FeatureCtx) -> AnyElement {
    stream::mount_transcript_stream(cx)
}
