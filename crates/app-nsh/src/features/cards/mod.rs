//! Stage 2 Slot — Shared Cards Factory (`WO-209`).
//!
//! Exclusive writable subtree for WO-209: `crates/app-nsh/src/features/cards/**`.
//! Provides [`CardRenderPort`] for approval/question/plan cards, Myers diff, and tool groups.

use std::rc::Rc;

use nsh_core::prelude::*;
use workbench_core::model::{InteractionCard, TranscriptItem};

use crate::contracts::{CardRenderPort, CardTargetContext, FeatureCtx};
use crate::theme::current_theme;

/// One-time root installation hook for WO-209.
pub fn install(_cx: &FeatureCtx) {}

struct PlaceholderCardPort;

impl CardRenderPort for PlaceholderCardPort {
    fn render_interaction_card(
        &self,
        _cx: &FeatureCtx,
        _target: &CardTargetContext,
        card: &InteractionCard,
    ) -> AnyElement {
        let theme = current_theme();
        view()
            .test_id("slot-card-209")
            .p(px(10.))
            .rounded(theme.r_control)
            .border_1()
            .border_color(theme.line)
            .bg(theme.panel)
            .child(
                text(SharedString::from(card.title.clone()))
                    .text_size(px(15.))
                    .text_color(theme.text),
            )
            .into_element()
    }

    fn render_transcript_card(
        &self,
        _cx: &FeatureCtx,
        _target: &CardTargetContext,
        _item: &TranscriptItem,
    ) -> Option<AnyElement> {
        None
    }
}

/// Returns WO-209's [`CardRenderPort`] implementation (replaced in full by WO-209).
pub fn card_render_port() -> Rc<dyn CardRenderPort> {
    Rc::new(PlaceholderCardPort)
}
