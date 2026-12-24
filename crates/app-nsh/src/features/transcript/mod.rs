//! Stage 2 Slot — Main Transcript Stream (`WO-207`).
//!
//! Exclusive writable subtree for WO-207: `crates/app-nsh/src/features/transcript/**`.
//! Owns virtualized transcript list, streaming row hosts, Watch/Watchdog cards, rollback/rerun,
//! `thread://` links, and consumes `CardRenderPort` / `MessageExtrasPort` / `RailSlotPort`.

use nsh_core::prelude::*;

use crate::contracts::FeatureCtx;
use crate::theme::current_theme;

/// One-time root installation hook for WO-207.
pub fn install(_cx: &FeatureCtx) {}

/// Mounts the main transcript stream slot into `shell/layout.rs` (replaced in full by WO-207).
pub fn mount(cx: FeatureCtx) -> AnyElement {
    let active = cx.store.signals.active_thread.get();
    let theme = current_theme();
    let subtitle = if let Some(tid) = active.local_thread_id {
        format!("当前本地会话：{tid}")
    } else if let (Some(h), Some(t)) = (active.remote_host_id, active.remote_thread_id) {
        format!("当前远端会话：{h} / {t}")
    } else {
        "空态新会话视图".to_owned()
    };

    view()
        .test_id("slot-transcript-207")
        .flex_1()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .p(px(24.))
        .gap(px(8.))
        .child(
            text("对话流插槽 (WO-207)")
                .text_size(px(16.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text),
        )
        .child(
            text(SharedString::from(subtitle))
                .text_size(px(15.))
                .text_color(theme.text_muted),
        )
        .into_element()
}
