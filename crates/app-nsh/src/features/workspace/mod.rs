//! Stage 2 Slot — Right 440 DIP Workspace / Inspector Panel (`WO-211`).
//!
//! Exclusive writable subtree for WO-211: `crates/app-nsh/src/features/workspace/**`.
//! Owns Review/Files/Session(Context & Background) tabs, Git/Diff annotation review,
//! Library thumbnails, remote file browser, and consumes `AuxSlotPort`.

use nsh_core::prelude::*;

use crate::contracts::{FeatureCtx, RightPanelRoute, SessionSubTab, UiIntent};
use crate::store::select_right_panel_badges;
use crate::theme::current_theme;

/// One-time root installation hook for WO-211.
pub fn install(_cx: &FeatureCtx) {}

/// Mounts the right inspector panel slot into `shell/layout.rs` (replaced in full by WO-211).
pub fn mount(cx: FeatureCtx) -> AnyElement {
    let route = cx.store.signals.right_panel_route.get();
    let badges = select_right_panel_badges(&cx.store);
    let theme = current_theme();
    let close_cx = cx.clone();

    let body: AnyElement = match route {
        RightPanelRoute::Session(SessionSubTab::Btw) => cx.ports.aux.render_btw_panel(&cx),
        RightPanelRoute::Scratchpad => cx.ports.aux.render_scratchpad_panel(&cx),
        _ => view()
            .flex_1()
            .p(px(12.))
            .child(
                text(SharedString::from(format!(
                    "右栏工作区插槽 (WO-211) · 待处理 {} · 改动 {} · 后台 {}",
                    badges.pending_count, badges.changes_count, badges.background_running_count
                )))
                .text_size(px(15.))
                .text_color(theme.text_muted),
            )
            .into_element(),
    };

    view()
        .test_id("slot-workspace-211")
        .flex_1()
        .flex()
        .flex_col()
        .child(
            view()
                .w_full()
                .h(px(40.))
                .px(px(12.))
                .border_b_1()
                .border_color(theme.line)
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    text(route.tab().label())
                        .text_size(px(15.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text),
                )
                .child(
                    view()
                        .test_id("slot-workspace-close")
                        .px(px(6.))
                        .cursor_pointer()
                        .on_press(move || close_cx.dispatch(UiIntent::CloseRightPanel))
                        .child(text("×").text_size(px(15.)).text_color(theme.text_muted)),
                ),
        )
        .child(body)
        .into_element()
}
