//! Stage 2 Slot — Left Sidebar (`WO-206`).
//!
//! Exclusive writable subtree for WO-206: `crates/app-nsh/src/features/sidebar/**`.
//! Owns four-level delegation tree, Needs You pinned inbox, running indicators, Peer panel,
//! `DraggedThreadRef` sources, and sidebar context menus.

use nsh_core::prelude::*;

use crate::contracts::FeatureCtx;
use crate::store::select_sidebar_summary;
use crate::theme::current_theme;

/// One-time root installation hook for WO-206.
pub fn install(_cx: &FeatureCtx) {}

/// Mounts the left sidebar slot into `shell/layout.rs` (replaced in full by WO-206).
pub fn mount(cx: FeatureCtx) -> AnyElement {
    let summary = select_sidebar_summary(&cx.store);
    let theme = current_theme();
    view()
        .test_id("slot-sidebar-206")
        .flex_1()
        .flex()
        .flex_col()
        .p(px(12.))
        .gap(px(6.))
        .child(
            text("侧栏插槽 (WO-206)")
                .text_size(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text),
        )
        .child(
            text(SharedString::from(format!(
                "工作区 {} · 会话 {} · 节点 {}",
                summary.workspace_count, summary.local_thread_count, summary.paired_peer_count
            )))
            .text_size(px(13.))
            .text_color(theme.text_muted),
        )
        .into_element()
}
