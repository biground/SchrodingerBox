//! Global modal, lightbox, command palette, and floating Toast overlay stack (`WO-200 §6.5`).

use std::rc::Rc;

use nsh_core::prelude::*;

use crate::contracts::{FeatureCtx, UiIntent};
use crate::features;
use crate::theme::{
    SessionNavMode, TOAST_TOP_OFFSET_BELOW_TABS_PX, TOAST_TOP_OFFSET_DEFAULT_PX, current_theme,
    render_toast_overlay_with_action_at_top,
};

/// Resolves the floating Toast top offset depending on whether the session tab strip is shown.
pub const fn main_shell_toast_top_offset_px(session_nav_mode: SessionNavMode) -> f32 {
    match session_nav_mode {
        SessionNavMode::Tabs => TOAST_TOP_OFFSET_BELOW_TABS_PX,
        SessionNavMode::Sidebar => TOAST_TOP_OFFSET_DEFAULT_PX,
    }
}

/// Renders all global overlays (command palette / import modal, image/table lightbox, Toast pill).
pub fn render_global_overlays(cx: FeatureCtx) -> AnyElement {
    let store = Rc::clone(&cx.store);

    dynamic(move || {
        let _ = store.signals.overlay_rev.get();
        let _ = store.signals.toast_rev.get();
        let _ = store.signals.theme_mode.get();
        let prefs = store.preferences.get();
        let theme = current_theme();

        let overlays = store.overlays.borrow().clone();
        let command_overlay = if overlays.palette_open || overlays.import_sessions_open {
            Some(features::commands::mount(cx.clone()))
        } else {
            None
        };
        let lightbox_overlay = features::message_extras::mount_lightbox(cx.clone());
        let toast_item = store.toast.borrow().current().cloned();
        let has_typed_action = store.signals.toast_action.get().is_some();

        let toast_el: Option<AnyElement> = toast_item.map(|item| {
            let cx_dismiss = cx.clone();
            let cx_action = cx.clone();
            let has_action = item.action.is_some() && has_typed_action;
            let top = main_shell_toast_top_offset_px(prefs.session_nav_mode);
            if has_action {
                render_toast_overlay_with_action_at_top(
                    &theme,
                    &item,
                    "main-shell",
                    move || cx_dismiss.dispatch(UiIntent::DismissToast),
                    Some(move || cx_action.dispatch(UiIntent::InvokeToastAction)),
                    top,
                )
                .into_element()
            } else {
                render_toast_overlay_with_action_at_top(
                    &theme,
                    &item,
                    "main-shell",
                    move || cx_dismiss.dispatch(UiIntent::DismissToast),
                    None::<fn()>,
                    top,
                )
                .into_element()
            }
        });

        view()
            .test_id("shell-global-overlays")
            .when_some(command_overlay, |layer, modal| layer.child(modal))
            .when_some(lightbox_overlay, |layer, lb| layer.child(lb))
            .when_some(toast_el, |layer, toast| layer.child(toast))
            .into_element()
    })
    .into_element()
}
