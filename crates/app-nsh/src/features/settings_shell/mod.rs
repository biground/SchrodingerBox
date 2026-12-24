//! Stage 2 Slot — Independent Settings Window Shell & Core Pages (`WO-214`).
//!
//! Exclusive writable subtree for WO-214: `crates/app-nsh/src/features/settings_shell/**`.
//! Owns 3-group / 8-section navigation, Appearance, Engines, Background, Workspaces, Archived,
//! and delegates Peers / Usage / Monitor to `cx.ports.settings_extra`.

use nsh_core::prelude::*;

use crate::contracts::{FeatureCtx, SettingsExtraSection, UiIntent};
use crate::theme::current_theme;
use crate::window::SettingsSection;

/// One-time root installation hook for WO-214.
pub fn install(_cx: &FeatureCtx) {}

/// Mounts the independent Settings window body (replaced in full by WO-214).
pub fn mount(cx: FeatureCtx) -> AnyElement {
    let store = cx.store.clone();
    dynamic(move || {
        let section = store.signals.settings_section.get();
        let _ = store.signals.settings_rev.get();
        let _ = store.signals.theme_mode.get();
        let theme = current_theme();

        let page_body: AnyElement = match SettingsExtraSection::from_section(section) {
            Some(extra) => cx.ports.settings_extra.render_extra_section(&cx, extra),
            None => view()
                .test_id("slot-settings-page-214")
                .flex_1()
                .p(px(20.))
                .child(
                    text(SharedString::from(format!(
                        "设置页插槽 (WO-214) · {}",
                        section.label()
                    )))
                    .text_size(px(16.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text),
                )
                .into_element(),
        };

        let mut nav = view()
            .w(px(220.))
            .h_full()
            .flex_shrink_0()
            .p(px(12.))
            .border_r_1()
            .border_color(theme.line)
            .bg(theme.inset)
            .flex()
            .flex_col()
            .gap(px(4.));

        for sec in SettingsSection::ALL {
            let active = sec == section;
            let cx_nav = cx.clone();
            let hover_bg = theme.hover;
            nav = nav.child(
                view()
                    .test_id(sec.nav_element_id())
                    .h(px(32.))
                    .px(px(10.))
                    .rounded(theme.r_control)
                    .bg(if active {
                        theme.accent_soft
                    } else {
                        Hsla::transparent_black()
                    })
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_press(move || cx_nav.dispatch(UiIntent::OpenSettings(sec)))
                    .child(text(sec.label()).text_size(px(15.)).text_color(if active {
                        theme.accent_ink
                    } else {
                        theme.text
                    })),
            );
        }

        view()
            .test_id("slot-settings-shell-214")
            .size_full()
            .bg(theme.bg)
            .flex()
            .flex_row()
            .child(nav)
            .child(page_body)
            .into_element()
    })
    .into_element()
}
