//! Stage 2 Slot — `Ctrl+K` Five-Domain Command Palette & Session Importer (`WO-213`).
//!
//! Exclusive writable subtree for WO-213: `crates/app-nsh/src/features/commands/**`.
//! Consumes [`crate::contracts::PaletteCommandRegistry`] and renders modal overlays.

use nsh_core::prelude::*;

use crate::contracts::{FeatureCtx, UiIntent};
use crate::theme::current_theme;

/// One-time root installation hook for WO-213.
pub fn install(_cx: &FeatureCtx) {}

/// Mounts the command palette / import modal overlay into `shell/overlays.rs` (replaced in full by WO-213).
pub fn mount(cx: FeatureCtx) -> AnyElement {
    let theme = current_theme();
    let overlays = cx.store.overlays.borrow().clone();
    let title = if overlays.import_sessions_open {
        "导入本地会话插槽 (WO-213)"
    } else {
        "命令面板插槽 (WO-213)"
    };
    let cx_close = cx.clone();

    // Sibling scrim backdrop + centered foreground dialog so pressing inside the card never
    // bubbles onto the backdrop to dismiss it (`P2`).
    view()
        .test_id("slot-commands-213")
        .absolute()
        .top(px(0.))
        .bottom(px(0.))
        .left(px(0.))
        .right(px(0.))
        .flex()
        .items_center()
        .justify_center()
        .child(
            view()
                .test_id("slot-commands-backdrop-213")
                .absolute()
                .top(px(0.))
                .bottom(px(0.))
                .left(px(0.))
                .right(px(0.))
                .bg(theme.scrim)
                .on_press(move || {
                    if overlays.import_sessions_open {
                        cx_close.dispatch(UiIntent::CloseImportModal);
                    } else {
                        cx_close.dispatch(UiIntent::ClosePalette);
                    }
                }),
        )
        .child(
            view()
                .test_id("slot-commands-card-213")
                .relative()
                .w(px(520.))
                .p(px(16.))
                .rounded(theme.r_shell)
                .bg(theme.floating)
                .border_1()
                .border_color(theme.line_strong)
                .shadow(theme.sh_overlay.clone())
                .child(
                    text(title)
                        .text_size(px(15.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text),
                ),
        )
        .into_element()
}
