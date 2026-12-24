//! Frozen Stage 2 parallel feature registry (`WO-200 §6.5`).
//!
//! Each submodule below is owned exclusively by one Stage 2 workorder (`206`..=`216`).
//! Stage 2 tickets only modify files inside their own `features/<domain>/` subtree and
//! NEVER edit this file, `shell/**`, `store/**`, `bridge/**`, `contracts/**`, or `lib.rs`.

pub mod auxiliary;
pub mod cards;
pub mod commands;
pub mod composer;
pub mod message_extras;
pub mod platform;
pub mod settings_extra;
pub mod settings_shell;
pub mod sidebar;
pub mod transcript;
pub mod workspace;

use std::cell::RefCell;
use std::rc::Rc;

use crate::contracts::{
    EventObserverRegistry, FeatureCtx, FeaturePorts, FocusRegionConsumerRegistry,
    IntentHandlerRegistry, PaletteCommandRegistry, PreflightReviewPort,
    SettingsCloseInterceptorRegistry,
};

/// Builds the frozen [`FeaturePorts`] wiring all cross-domain slot implementations and sharing
/// `UiStore`'s live registries.
pub fn build_feature_ports(
    event_observers: Rc<EventObserverRegistry>,
    intent_handlers: Rc<IntentHandlerRegistry>,
    preflight_review: Rc<dyn PreflightReviewPort>,
    settings_close_interceptors: Rc<SettingsCloseInterceptorRegistry>,
    focus_consumers: Rc<FocusRegionConsumerRegistry>,
) -> FeaturePorts {
    FeaturePorts {
        cards: cards::card_render_port(),
        message_extras: message_extras::message_extras_port(),
        rail: message_extras::rail_slot_port(),
        aux: auxiliary::aux_slot_port(),
        settings_extra: settings_extra::settings_extra_pages_port(),
        preflight_review: RefCell::new(preflight_review),
        palette_commands: Rc::new(PaletteCommandRegistry::new()),
        event_observers,
        intent_handlers,
        settings_close_interceptors,
        focus_consumers,
    }
}

/// Invokes each Stage 2 domain's one-time `install(cx)` hook at application root startup.
pub fn install_all(cx: &FeatureCtx) {
    platform::install(cx);
    sidebar::install(cx);
    transcript::install(cx);
    composer::install(cx);
    cards::install(cx);
    message_extras::install(cx);
    workspace::install(cx);
    auxiliary::install(cx);
    commands::install(cx);
    settings_shell::install(cx);
    settings_extra::install(cx);
}
