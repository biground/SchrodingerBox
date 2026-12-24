//! Stage 2 Slot — Tables, Lightboxes, Annotations & Prompt Anchor Rail (`WO-210`).
//!
//! Exclusive writable subtree for WO-210: `crates/app-nsh/src/features/message_extras/**`.
//! Provides [`MessageExtrasPort`], [`RailSlotPort`], and lightbox overlay mount.

use std::rc::Rc;

use nsh_core::prelude::*;
use workbench_core::model::TranscriptItem;

use crate::contracts::{
    FeatureCtx, MessageExtrasPort, MessageHostContext, PromptRailHostContext, RailSlotPort,
};

/// One-time root installation hook for WO-210.
pub fn install(_cx: &FeatureCtx) {}

struct PlaceholderMessageExtrasPort;

impl MessageExtrasPort for PlaceholderMessageExtrasPort {
    fn render_message_extras(
        &self,
        _cx: &FeatureCtx,
        _host: &MessageHostContext,
        _item: &TranscriptItem,
    ) -> Option<AnyElement> {
        None
    }

    fn render_lightbox_overlay(&self, _cx: &FeatureCtx) -> Option<AnyElement> {
        None
    }
}

struct PlaceholderRailSlotPort;

impl RailSlotPort for PlaceholderRailSlotPort {
    fn render_prompt_rail(
        &self,
        _cx: &FeatureCtx,
        _host: &PromptRailHostContext,
    ) -> Option<AnyElement> {
        None
    }
}

/// Returns WO-210's [`MessageExtrasPort`] implementation (replaced in full by WO-210).
pub fn message_extras_port() -> Rc<dyn MessageExtrasPort> {
    Rc::new(PlaceholderMessageExtrasPort)
}

/// Returns WO-210's [`RailSlotPort`] implementation (replaced in full by WO-210).
pub fn rail_slot_port() -> Rc<dyn RailSlotPort> {
    Rc::new(PlaceholderRailSlotPort)
}

/// Mounts the Prompt Anchor Rail slot into `shell/layout.rs` via [`RailSlotPort`].
pub fn mount_rail(cx: FeatureCtx, host: &PromptRailHostContext) -> Option<AnyElement> {
    cx.ports.rail.render_prompt_rail(&cx, host)
}

/// Mounts the global image/table lightbox overlay into `shell/overlays.rs` via [`MessageExtrasPort`].
pub fn mount_lightbox(cx: FeatureCtx) -> Option<AnyElement> {
    cx.ports.message_extras.render_lightbox_overlay(&cx)
}
