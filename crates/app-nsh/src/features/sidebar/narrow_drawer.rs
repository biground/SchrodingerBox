//! Narrow-screen (`640–759 DIP`) compact 56 DIP rail & full-window unclipped drawer overlay
//! implementing [`NarrowSidebarOverlayPort`] (`R2 §四`, `Prep-C`, `WO-206`).
//!
//! Guarantees that on 640–759 DIP viewports:
//! - The clipped 56 DIP rail exposes compact expand / search / new-thread / Peer triggers;
//! - Opening the drawer invokes `UiIntent::ToggleSidebar`, which `shell/overlays.rs` hosts above
//!   the 56 DIP rail without clipping;
//! - Inside the overlay drawer, the exact same session tree, `SearchConsumer::Sidebar` search bar,
//!   Needs You inbox, running indicators, and Peer panel are 100% reachable;
//! - Selecting a thread, pressing `Esc` (`OverlayDismissTarget::NarrowSidebarDrawer`), or
//!   widening the viewport to `>= 760 DIP` closes the drawer cleanly.

use std::rc::Rc;
use std::time::Duration;

use nsh_core::prelude::*;

use crate::contracts::{FeatureCtx, NarrowSidebarOverlayPort, OverlayDismissTarget, UiIntent};
use crate::theme::{NshTheme, current_theme, with_neutral_focus};
use crate::window::SettingsSection;

use super::peer_panel::SidebarHostFilter;
use super::render_sidebar_full_content;
use super::state::sidebar_state_for;

/// Narrow-screen overlay port registered by `features::sidebar::install(cx)`.
pub struct NarrowSidebarOverlayImpl;

impl NarrowSidebarOverlayPort for NarrowSidebarOverlayImpl {
    fn render_narrow_sidebar_overlay(&self, cx: &FeatureCtx) -> Option<AnyElement> {
        let store = Rc::clone(&cx.store);
        let state = sidebar_state_for(&store);
        let cx_dyn = cx.clone();
        let focus_ref = try_os().map(|_| element_ref());
        if let Some(handle) = focus_ref {
            state.attach_focus_target(handle, true);
            let state_cleanup = Rc::clone(&state);
            cleanup(move || {
                state_cleanup.detach_focus_target(handle, true);
            });
        }

        let body = dynamic(move || {
            let _ = store.signals.theme_mode.get();
            let _ = store.signals.sidebar_rev.get();
            let _ = store.signals.peers_rev.get();
            let _ = store.signals.active_thread.get();
            let _ = store.signals.transient_rev.get();
            let _ = store.signals.overlay_rev.get();
            let _ = state.local_rev.get();
            let theme = current_theme();
            let ui_font = px(theme.typo.ui_sm_size.max(15.));
            let hover_bg = theme.hover;
            let cx_close = cx_dyn.clone();

            let header = view()
                .test_id("sidebar-narrow-drawer-header")
                .w_full()
                .h(px(38.))
                .px(px(10.))
                .border_b_1()
                .border_color(theme.line)
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    text("会话与工作区")
                        .text_size(ui_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text),
                )
                .child(with_neutral_focus(
                    view()
                        .test_id("sidebar-narrow-drawer-close")
                        .w(px(28.))
                        .h(px(28.))
                        .rounded(theme.r_control)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_press(move || {
                            cx_close.dispatch(UiIntent::DismissOverlay(
                                OverlayDismissTarget::NarrowSidebarDrawer,
                            ));
                        })
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(text("×").text_size(ui_font).text_color(theme.text_muted)),
                    &theme,
                ));

            view()
                .test_id("sidebar-narrow-drawer-content")
                .relative()
                .size_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(header)
                .child(render_sidebar_full_content(
                    &cx_dyn,
                    &state,
                    &theme,
                    focus_ref,
                    Duration::ZERO,
                    true,
                ))
                .into_element()
        });

        Some(body.into_element())
    }
}

/// Renders the compact 56 DIP vertical rail displayed when the sidebar is collapsed or in
/// narrow-screen (`640–759 DIP`) mode.
pub fn render_compact_rail(
    cx: &FeatureCtx,
    theme: &NshTheme,
    focus_ref: Option<ElementRef>,
    needs_you_count: usize,
    running_count: usize,
    peer_count: usize,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let hover_bg = theme.hover;
    let r_control = theme.r_control;
    let state = sidebar_state_for(&cx.store);

    let cx_expand = cx.clone();
    let cx_search = cx.clone();
    let state_search = Rc::clone(&state);
    let cx_new = cx.clone();
    let cx_peers = cx.clone();
    let state_peers = Rc::clone(&state);

    let rail_btn = |id: &str,
                    glyph: &'static str,
                    badge: Option<String>,
                    accent: Hsla,
                    ref_opt: Option<ElementRef>,
                    on_click: Box<dyn Fn()>| {
        let mut btn = view()
            .test_id(id)
            .w(px(40.))
            .h(px(38.))
            .rounded(r_control)
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_press(move || on_click())
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .child(
                text(SharedString::from(glyph))
                    .text_size(ui_font)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(accent),
            );
        if let Some(r) = ref_opt {
            btn = btn.element_ref(&r);
        }
        if let Some(b) = badge {
            btn = btn.child(
                text(SharedString::from(b))
                    .text_size(ui_font)
                    .text_color(accent),
            );
        }
        with_neutral_focus(btn, theme)
    };

    let expand_btn = rail_btn(
        "sidebar-rail-expand",
        "☰",
        None,
        theme.text,
        focus_ref,
        Box::new(move || {
            cx_expand.dispatch(UiIntent::ToggleSidebar);
        }),
    );

    let search_btn = rail_btn(
        "sidebar-rail-search",
        "⌕",
        None,
        theme.text_muted,
        None,
        Box::new(move || {
            cx_search.dispatch(UiIntent::ToggleSidebar);
            let _ = state_search.focus_sidebar_landmark(true);
        }),
    );

    let new_btn = rail_btn(
        "sidebar-rail-new-thread",
        "+",
        None,
        theme.text,
        None,
        Box::new(move || {
            cx_new.dispatch(UiIntent::NewThread {
                workspace_id: None,
                harness: None,
                host_id: None,
                shared_workspace_id: None,
            });
        }),
    );

    let peer_btn = rail_btn(
        "sidebar-rail-peers",
        "◎",
        None,
        if peer_count > 0 {
            theme.accent_ink
        } else {
            theme.text_muted
        },
        None,
        Box::new(move || {
            if peer_count > 0 {
                state_peers.host_filter.set(SidebarHostFilter::All);
                cx_peers.dispatch(UiIntent::ToggleSidebar);
            } else {
                cx_peers.dispatch(UiIntent::OpenSettings(SettingsSection::Peers));
            }
        }),
    );

    let status_indicator: Option<AnyElement> = if needs_you_count > 0 {
        let cx_ny = cx.clone();
        Some(
            with_neutral_focus(
                view()
                    .test_id("sidebar-rail-needs-you-badge")
                    .w(px(40.))
                    .h(px(32.))
                    .rounded(r_control)
                    .bg(theme.signal_pending.opacity(0.18))
                    .cursor_pointer()
                    .on_press(move || cx_ny.dispatch(UiIntent::ToggleSidebar))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        text(SharedString::from(format!("!{needs_you_count}")))
                            .text_size(ui_font)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.signal_pending_ink),
                    ),
                theme,
            )
            .into_element(),
        )
    } else if running_count > 0 {
        let cx_run = cx.clone();
        Some(
            with_neutral_focus(
                view()
                    .test_id("sidebar-rail-running-badge")
                    .w(px(40.))
                    .h(px(32.))
                    .rounded(r_control)
                    .bg(theme.signal_running.opacity(0.18))
                    .cursor_pointer()
                    .on_press(move || cx_run.dispatch(UiIntent::ToggleSidebar))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        text(SharedString::from(format!("●{running_count}")))
                            .text_size(ui_font)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.signal_running_ink),
                    ),
                theme,
            )
            .into_element(),
        )
    } else {
        None
    };

    view()
        .test_id("sidebar-compact-rail")
        .w_full()
        .h_full()
        .py(px(8.))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(6.))
        .child(expand_btn)
        .child(search_btn)
        .child(new_btn)
        .child(peer_btn)
        .when_some(status_indicator, |col, el| col.child(el))
        .into_element()
}
