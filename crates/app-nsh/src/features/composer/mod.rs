//! Stage 2 Slot — Floating Composer Dock (`WO-208`).
//!
//! Exclusive writable subtree for WO-208: `crates/app-nsh/src/features/composer/**`.
//! Owns multiline ghost-text prediction, IME guards, `/` & `@` overlays, queue mode,
//! attachments/references drop target, and usage/quota bar.

use nsh_core::prelude::*;

use crate::contracts::FeatureCtx;
use crate::theme::current_theme;

/// One-time root installation hook for WO-208.
pub fn install(_cx: &FeatureCtx) {}

/// Mounts the bottom composer dock slot into `shell/layout.rs` (replaced in full by WO-208).
pub fn mount(_cx: FeatureCtx) -> AnyElement {
    let theme = current_theme();
    view()
        .test_id("slot-composer-208")
        .w_full()
        .px(px(16.))
        .py(px(12.))
        .border_t_1()
        .border_color(theme.line)
        .bg(theme.panel)
        .child(
            text("输入坞插槽 (WO-208)")
                .text_size(px(15.))
                .text_color(theme.text_muted),
        )
        .into_element()
}
