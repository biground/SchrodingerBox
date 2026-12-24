//! Full-window global modal, lightbox, command palette, and non-blocking Toast overlay stack
//! (`WO-200 §6.5`, `F7`).
//!
//! Each overlay layer sits in its own full-window absolute host (`top/bottom/left/right = 0`):
//! - Empty command/lightbox hosts use `PointerEvents::None` so pointer & scroll pass cleanly through.
//! - Active command/lightbox hosts switch to `PointerEvents::Auto` to block background scrolling and
//!   accidental clicks beneath the modal.
//! - The floating Toast host uses `PointerEvents::BoxNone` so the non-blocking pill stays clickable
//!   while surrounding area passes through.

use std::rc::Rc;

use nsh_core::prelude::*;
use workbench_core::theme::ThemeMode;

use crate::contracts::{FeatureCtx, OverlayDismissTarget, UiIntent};
use crate::features;
use crate::theme::{
    GlassRole, SessionNavMode, TOAST_TOP_OFFSET_BELOW_TABS_PX, TOAST_TOP_OFFSET_DEFAULT_PX,
    current_theme, glass, render_toast_overlay_with_action_at_top,
};
use crate::window::{TOPBAR_HEIGHT, mica_enabled};

use super::layout::{NARROW_DRAWER_BREAKPOINT, TREE_WIDTH};

/// Resolves the floating Toast top offset depending on whether the session tab strip is shown.
pub const fn main_shell_toast_top_offset_px(session_nav_mode: SessionNavMode) -> f32 {
    match session_nav_mode {
        SessionNavMode::Tabs => TOAST_TOP_OFFSET_BELOW_TABS_PX,
        SessionNavMode::Sidebar => TOAST_TOP_OFFSET_DEFAULT_PX,
    }
}

/// Renders isolated full-window overlay hosts for `213` (command palette / import modal),
/// `210` (image/table lightbox), and the floating Toast pill (`F7`).
pub fn render_global_overlays(cx: FeatureCtx) -> AnyElement {
    let store_narrow_sb = Rc::clone(&cx.store);
    let cx_narrow_sb = cx.clone();
    let narrow_sidebar_drawer_host = dynamic(move || {
        let open = store_narrow_sb.signals.narrow_sidebar_drawer_open.get();
        let vw = store_narrow_sb.signals.viewport_width.get();
        let _ = store_narrow_sb.signals.overlay_rev.get();
        let mode = store_narrow_sb.signals.theme_mode.get();
        if !open || vw >= NARROW_DRAWER_BREAKPOINT {
            return view()
                .test_id("shell-narrow-sidebar-drawer-host")
                .absolute()
                .top(px(0.))
                .bottom(px(0.))
                .left(px(0.))
                .right(px(0.))
                .pointer_events(PointerEvents::None)
                .into_element();
        }
        let port = store_narrow_sb.narrow_sidebar_overlay.borrow().clone();
        let content = port.and_then(|p| p.render_narrow_sidebar_overlay(&cx_narrow_sb));
        let theme = current_theme();
        let drawer_glass = glass(GlassRole::Drawer, mode == ThemeMode::Dark, !mica_enabled());
        let drawer_w = TREE_WIDTH.max(264.0).min((vw - 48.0).max(240.0));
        let cx_dismiss = cx_narrow_sb.clone();

        // Full-window unclipped narrow-screen sidebar drawer sitting above the 56 DIP rail
        // so `206` can expose sessions, search, and Peer panels at 640-759 DIP (`Prep-C`).
        view()
            .test_id("shell-narrow-sidebar-drawer-host")
            .absolute()
            .top(px(TOPBAR_HEIGHT))
            .bottom(px(0.))
            .left(px(0.))
            .right(px(0.))
            .pointer_events(PointerEvents::Auto)
            .child(
                view()
                    .test_id("shell-narrow-sidebar-drawer-backdrop")
                    .absolute()
                    .top(px(0.))
                    .bottom(px(0.))
                    .left(px(0.))
                    .right(px(0.))
                    .bg(theme.scrim)
                    .on_press(move || {
                        cx_dismiss.dispatch(UiIntent::DismissOverlay(
                            OverlayDismissTarget::NarrowSidebarDrawer,
                        ))
                    }),
            )
            .child(
                view()
                    .test_id("shell-narrow-sidebar-drawer")
                    .absolute()
                    .top(px(0.))
                    .bottom(px(0.))
                    .left(px(0.))
                    .w(px(drawer_w))
                    .bg(drawer_glass.tint)
                    .border_r_1()
                    .border_color(drawer_glass.edge)
                    .shadow(drawer_glass.shadow)
                    .flex()
                    .flex_col()
                    .when_some(content, |panel, el| panel.child(el)),
            )
            .into_element()
    });

    let store_cmd = Rc::clone(&cx.store);
    let cx_cmd = cx.clone();
    let command_modal_host = dynamic(move || {
        let _ = store_cmd.signals.overlay_rev.get();
        let _ = store_cmd.signals.theme_mode.get();
        let overlays = store_cmd.overlays.borrow().clone();
        let active = overlays.palette_open || overlays.import_sessions_open;
        if !active {
            return view()
                .test_id("shell-command-modal-host")
                .absolute()
                .top(px(0.))
                .bottom(px(0.))
                .left(px(0.))
                .right(px(0.))
                .pointer_events(PointerEvents::None)
                .into_element();
        }
        view()
            .test_id("shell-command-modal-host")
            .absolute()
            .top(px(0.))
            .bottom(px(0.))
            .left(px(0.))
            .right(px(0.))
            .pointer_events(PointerEvents::Auto)
            .child(features::commands::mount(cx_cmd.clone()))
            .into_element()
    });

    let store_lb = Rc::clone(&cx.store);
    let cx_lb = cx.clone();
    let lightbox_modal_host = dynamic(move || {
        let _ = store_lb.signals.overlay_rev.get();
        let _ = store_lb.signals.theme_mode.get();
        let lightbox = features::message_extras::mount_lightbox(cx_lb.clone());
        let active = lightbox.is_some() || store_lb.overlays.borrow().lightbox_open;
        if !active {
            return view()
                .test_id("shell-lightbox-modal-host")
                .absolute()
                .top(px(0.))
                .bottom(px(0.))
                .left(px(0.))
                .right(px(0.))
                .pointer_events(PointerEvents::None)
                .into_element();
        }
        view()
            .test_id("shell-lightbox-modal-host")
            .absolute()
            .top(px(0.))
            .bottom(px(0.))
            .left(px(0.))
            .right(px(0.))
            .pointer_events(PointerEvents::Auto)
            .when_some(lightbox, |host, lb| host.child(lb))
            .into_element()
    });

    let store_toast = Rc::clone(&cx.store);
    let cx_toast = cx;
    let toast_host = dynamic(move || {
        let _ = store_toast.signals.toast_rev.get();
        let _ = store_toast.signals.theme_mode.get();
        let prefs = store_toast.preferences.get();
        let theme = current_theme();
        let toast_item = store_toast.toast.borrow().current().cloned();
        let has_typed_action = store_toast.signals.toast_action.get().is_some();

        let toast_el: Option<AnyElement> = toast_item.map(|item| {
            let cx_dismiss = cx_toast.clone();
            let cx_action = cx_toast.clone();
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
            .test_id("shell-toast-layer")
            .absolute()
            .top(px(0.))
            .bottom(px(0.))
            .left(px(0.))
            .right(px(0.))
            .pointer_events(PointerEvents::BoxNone)
            .when_some(toast_el, |layer, toast| layer.child(toast))
            .into_element()
    });

    view()
        .test_id("shell-global-overlays")
        .absolute()
        .top(px(0.))
        .bottom(px(0.))
        .left(px(0.))
        .right(px(0.))
        .pointer_events(PointerEvents::BoxNone)
        .child(narrow_sidebar_drawer_host)
        .child(command_modal_host)
        .child(lightbox_modal_host)
        .child(toast_host)
        .into_element()
}
