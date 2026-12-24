//! Stage 2 Slot — `/btw` Side-Explain & Scratchpad (`WO-212`).
//!
//! Exclusive writable subtree for WO-212: `crates/app-nsh/src/features/auxiliary/**`.
//! Provides [`AuxSlotPort`] consumed by `211` (`features/workspace`).

use std::rc::Rc;

use nsh_core::prelude::*;

use crate::contracts::{AuxSlotPort, FeatureCtx};
use crate::theme::current_theme;

/// One-time root installation hook for WO-212.
pub fn install(_cx: &FeatureCtx) {}

struct PlaceholderAuxPort;

impl AuxSlotPort for PlaceholderAuxPort {
    fn render_btw_panel(&self, _cx: &FeatureCtx) -> AnyElement {
        let theme = current_theme();
        view()
            .test_id("slot-aux-btw-212")
            .flex_1()
            .p(px(12.))
            .child(
                text("/btw 旁白插槽 (WO-212)")
                    .text_size(px(15.))
                    .text_color(theme.text_muted),
            )
            .into_element()
    }

    fn render_scratchpad_panel(&self, _cx: &FeatureCtx) -> AnyElement {
        let theme = current_theme();
        view()
            .test_id("slot-aux-scratchpad-212")
            .flex_1()
            .p(px(12.))
            .child(
                text("草稿纸插槽 (WO-212)")
                    .text_size(px(15.))
                    .text_color(theme.text_muted),
            )
            .into_element()
    }
}

/// Returns WO-212's [`AuxSlotPort`] implementation (replaced in full by WO-212).
pub fn aux_slot_port() -> Rc<dyn AuxSlotPort> {
    Rc::new(PlaceholderAuxPort)
}
