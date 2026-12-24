//! Stage 2 Slot — Settings Extra Pages: Peers, Usage & Monitor (`WO-215`).
//!
//! Exclusive writable subtree for WO-215: `crates/app-nsh/src/features/settings_extra/**`.
//! Provides [`SettingsExtraPagesPort`] consumed by `214` (`features/settings_shell`).

use std::rc::Rc;

use nsh_core::prelude::*;

use crate::contracts::{FeatureCtx, SettingsExtraPagesPort, SettingsExtraSection};
use crate::theme::current_theme;

/// One-time root installation hook for WO-215.
pub fn install(_cx: &FeatureCtx) {}

struct PlaceholderSettingsExtraPort;

impl SettingsExtraPagesPort for PlaceholderSettingsExtraPort {
    fn render_extra_section(&self, _cx: &FeatureCtx, section: SettingsExtraSection) -> AnyElement {
        let theme = current_theme();
        view()
            .test_id("slot-settings-extra-215")
            .flex_1()
            .p(px(20.))
            .child(
                text(SharedString::from(format!(
                    "高级设置页插槽 (WO-215) · {}",
                    section.to_section().label()
                )))
                .text_size(px(16.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text),
            )
            .into_element()
    }
}

/// Returns WO-215's [`SettingsExtraPagesPort`] implementation (replaced in full by WO-215).
pub fn settings_extra_pages_port() -> Rc<dyn SettingsExtraPagesPort> {
    Rc::new(PlaceholderSettingsExtraPort)
}
