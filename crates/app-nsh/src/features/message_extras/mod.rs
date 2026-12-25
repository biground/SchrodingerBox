//! Stage 2 Domain — Tables, Lightboxes, In-Place Annotations & Prompt Anchor Rail (`WO-210`).
//!
//! Exclusive writable subtree for WO-210: `crates/app-nsh/src/features/message_extras/**`.
//! Provides:
//! - [`MessageExtrasPort`] (`render_message_extras`, `render_lightbox_overlay`)
//! - [`RailSlotPort`] (`render_prompt_rail`)
//! - Independent message annotation preflight reviewer registered under
//!   [`crate::contracts::PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS`]
//! - `mount_rail` and `mount_lightbox` shell entry points.

pub mod annotations;
pub mod lightbox;
pub mod preflight;
pub mod prompt_rail;
pub mod table_scroll;

#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use nsh_core::prelude::*;
use workbench_core::command::CoreEvent;
use workbench_core::model::TranscriptItem;

use crate::contracts::{
    FeatureCtx, LightboxOpenRequest, LightboxTargetKind, MessageExtrasPort, MessageHostContext,
    OverlayDismissTarget, PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS, PromptRailHostContext, RailSlotPort,
    UiIntent,
};
use crate::store::{Origin, RowKey, UiStore};
use crate::theme::NshTheme;

use self::annotations::{
    AnnotationPopoverState, close_annotation_popover, open_popover_from_selection_payload,
    render_message_annotation_extras, sync_message_annotations_host,
};
use self::lightbox::{LightboxContent, close_lightbox, open_lightbox, render_lightbox_overlay};
use self::preflight::{
    MessageAnnotationPreflightReviewer, PendingMessagePreflight, notify_preflight_page_loaded,
};
use self::prompt_rail::{PromptRailState, reconcile_pending_rail_jump, render_prompt_rail};
use self::table_scroll::{ParsedTableBlock, extract_markdown_tables, install_table_viewport_hook};

/// Canonical UI prose/label/button font floor for `features/message_extras/**` (`>= 15.0px`).
pub fn extras_ui_font_px(theme: &NshTheme) -> f32 {
    theme.typo.ui_sm_size.max(15.0)
}

/// Canonical body prose font floor for `features/message_extras/**` (`>= 15.0px`).
pub fn extras_prose_font_px(theme: &NshTheme) -> f32 {
    theme.typo.prose_size.max(15.0)
}

/// Canonical code/monospace font floor for `features/message_extras/**` (`>= 13.0px`).
pub fn extras_code_font_px(theme: &NshTheme) -> f32 {
    theme.typo.code_size.max(13.0)
}

thread_local! {
    static EXTRAS_CONTROLLERS: RefCell<HashMap<usize, Weak<MessageExtrasController>>> =
        RefCell::new(HashMap::new());
}

fn store_key(ui: &UiStore) -> usize {
    ui as *const UiStore as usize
}

fn lookup_controller(ui: &UiStore) -> Option<Rc<MessageExtrasController>> {
    let key = store_key(ui);
    EXTRAS_CONTROLLERS.with(|map| {
        let mut guard = map.borrow_mut();
        if let Some(weak) = guard.get(&key) {
            if let Some(strong) = weak.upgrade() {
                return Some(strong);
            }
            guard.remove(&key);
        }
        None
    })
}

fn register_controller(ui: &UiStore, ctrl: &Rc<MessageExtrasController>) {
    let key = store_key(ui);
    EXTRAS_CONTROLLERS.with(|map| {
        map.borrow_mut().insert(key, Rc::downgrade(ctrl));
    });
}

fn unregister_controller(key: usize) {
    EXTRAS_CONTROLLERS.with(|map| {
        map.borrow_mut().remove(&key);
    });
}

/// Per-`UiStore` controller owned by WO-210 (`features/message_extras`).
pub struct MessageExtrasController {
    pub lightbox: RefCell<Option<LightboxContent>>,
    pub lightbox_restore_focus: RefCell<Option<Rc<dyn Fn()>>>,
    pub pending_table_lightbox: RefCell<Option<ParsedTableBlock>>,
    pub annotation_popover: RefCell<Option<AnnotationPopoverState>>,
    pub popover_restore_focus: RefCell<Option<Rc<dyn Fn()>>>,
    pub focused_annotation_id: RefCell<Option<String>>,
    pub hovered_annotation_id: RefCell<Option<String>>,
    pub pending_preflights: RefCell<Vec<PendingMessagePreflight>>,
    pub prompt_rail: RefCell<PromptRailState>,
    pub lightbox_rev: Signal<u64>,
    pub annotations_rev: Signal<u64>,
    pub rail_rev: Signal<u64>,
}

impl MessageExtrasController {
    pub fn new_in_owner(app_owner: Owner) -> Self {
        app_owner.run(|| Self {
            lightbox: RefCell::new(None),
            lightbox_restore_focus: RefCell::new(None),
            pending_table_lightbox: RefCell::new(None),
            annotation_popover: RefCell::new(None),
            popover_restore_focus: RefCell::new(None),
            focused_annotation_id: RefCell::new(None),
            hovered_annotation_id: RefCell::new(None),
            pending_preflights: RefCell::new(Vec::new()),
            prompt_rail: RefCell::new(PromptRailState::default()),
            lightbox_rev: signal(0),
            annotations_rev: signal(0),
            rail_rev: signal(0),
        })
    }

    fn bump(sig: Signal<u64>) {
        if let Some(cur) = untracked(|| sig.try_get()) {
            sig.set(cur.saturating_add(1));
        }
    }

    pub fn bump_lightbox(&self) {
        Self::bump(self.lightbox_rev);
    }

    pub fn bump_annotations(&self) {
        Self::bump(self.annotations_rev);
    }

    pub fn bump_rail(&self) {
        Self::bump(self.rail_rev);
    }

    pub fn record_pending_preflight(&self, entry: PendingMessagePreflight) {
        let mut list = self.pending_preflights.borrow_mut();
        if let Some(existing) = list
            .iter_mut()
            .find(|p| p.request_id == entry.request_id && p.draft_key == entry.draft_key)
        {
            *existing = entry;
        } else {
            list.push(entry);
        }
    }
}

/// Ensures one [`MessageExtrasController`] exists for `ui`, bound to `ui.app_owner` cleanup.
pub fn ensure_controller(ui: &UiStore) -> Rc<MessageExtrasController> {
    if let Some(existing) = lookup_controller(ui) {
        return existing;
    }
    let ctrl = Rc::new(MessageExtrasController::new_in_owner(ui.app_owner));
    register_controller(ui, &ctrl);
    let key = store_key(ui);
    let cleanup_ctrl = Rc::clone(&ctrl);
    ui.app_owner.run(move || {
        cleanup(move || {
            cleanup_ctrl.prompt_rail.borrow_mut().stop_all_animations();
            unregister_controller(key);
        });
    });
    ctrl
}

/// One-time root installation hook for WO-210 (`features::install_all`).
///
/// - Registers [`PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS`] on `CompositePreflightReviewPort`
///   without touching `211`'s sibling Diff annotation preflight slot.
/// - Registers `CoreEvent` observer for preflight `NeedPage` continuation notices and
///   Prompt Anchor Rail loading-state reconciliation.
/// - Registers `UiIntent` handler for lightbox open/close, annotation popover open/close,
///   and `RevealAnnotation` focus tracking.
pub fn install(cx: &FeatureCtx) {
    let ctrl = ensure_controller(&cx.store);

    // 1. Register independent message-annotation preflight review slot (`DISPATCH.md §4`).
    cx.register_preflight_reviewer(
        PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS,
        Rc::new(MessageAnnotationPreflightReviewer::new(Rc::clone(&ctrl))),
    );

    // 2. Register read-only CoreEvent observer for NeedPage continuation & rail reconciliation.
    let ctrl_ev = Rc::clone(&ctrl);
    cx.register_event_observer(
        "message_extras",
        move |ui: &UiStore, event: &CoreEvent| match event {
            CoreEvent::OlderTranscriptPageLoaded(page)
            | CoreEvent::NewerTranscriptPageLoaded(page) => {
                let _ = notify_preflight_page_loaded(ui, &ctrl_ev, None, &page.thread_id);
                let _ = reconcile_pending_rail_jump(ui, &ctrl_ev);
            }
            CoreEvent::ThreadSelected { thread, .. } => {
                let _ = notify_preflight_page_loaded(ui, &ctrl_ev, None, &thread.id);
                let _ = reconcile_pending_rail_jump(ui, &ctrl_ev);
            }
            CoreEvent::ThreadTailPageLoaded { thread, .. } => {
                let _ = notify_preflight_page_loaded(ui, &ctrl_ev, None, &thread.id);
                let _ = reconcile_pending_rail_jump(ui, &ctrl_ev);
            }
            CoreEvent::RemoteThreadOpened {
                host_id, thread, ..
            } => {
                let _ = notify_preflight_page_loaded(
                    ui,
                    &ctrl_ev,
                    Some(host_id.as_str()),
                    &thread.thread_id,
                );
                let _ = reconcile_pending_rail_jump(ui, &ctrl_ev);
            }
            CoreEvent::RemoteThreadResynced {
                host_id, thread_id, ..
            } => {
                let _ =
                    notify_preflight_page_loaded(ui, &ctrl_ev, Some(host_id.as_str()), thread_id);
                let _ = reconcile_pending_rail_jump(ui, &ctrl_ev);
            }
            CoreEvent::ThreadPromptAnchorsLoaded { .. } => {
                ctrl_ev.bump_rail();
            }
            _ => {}
        },
    );

    // 3. Register custom & overlay intent handler.
    let ctrl_intent = Rc::clone(&ctrl);
    cx.register_intent_handler(
        "message_extras",
        move |ui: &UiStore, intent: &UiIntent| match intent {
            UiIntent::DismissOverlay(OverlayDismissTarget::Lightbox) => {
                close_lightbox(ui, &ctrl_intent)
            }
            UiIntent::DismissOverlay(OverlayDismissTarget::AnnotationPopover) => {
                close_annotation_popover(ui, &ctrl_intent)
            }
            UiIntent::RevealAnnotation { annotation_id, .. } => {
                if !annotation_id.starts_with("prompt-anchor:") {
                    *ctrl_intent.focused_annotation_id.borrow_mut() = Some(annotation_id.clone());
                    ctrl_intent.bump_annotations();
                }
                false
            }
            UiIntent::Custom {
                domain,
                action,
                payload,
            } if *domain == "message_extras" => match action.as_str() {
                "open_lightbox" => {
                    let Some(raw) = payload.as_deref() else {
                        return false;
                    };
                    let (item_id, source_id) = match raw.split_once('|') {
                        Some((i, s)) => (i.to_owned(), s.to_owned()),
                        None => (String::new(), raw.to_owned()),
                    };
                    let is_table = ctrl_intent.pending_table_lightbox.borrow().is_some();
                    let row_key = resolve_active_row_key(ui, item_id);
                    open_lightbox(
                        ui,
                        &ctrl_intent,
                        LightboxOpenRequest {
                            row_key,
                            kind: if is_table {
                                LightboxTargetKind::Table
                            } else {
                                LightboxTargetKind::Image
                            },
                            source_id,
                            title: None,
                        },
                        None,
                    );
                    true
                }
                "open_annotation_popover" => {
                    open_popover_from_selection_payload(ui, &ctrl_intent, payload.as_deref())
                }
                "focus_annotation" => {
                    *ctrl_intent.focused_annotation_id.borrow_mut() = payload.clone();
                    ctrl_intent.bump_annotations();
                    true
                }
                "clear_focus_annotation" => {
                    *ctrl_intent.focused_annotation_id.borrow_mut() = None;
                    ctrl_intent.bump_annotations();
                    true
                }
                _ => false,
            },
            _ => false,
        },
    );
}

fn resolve_active_row_key(ui: &UiStore, item_id: String) -> RowKey {
    let model = ui.model.borrow();
    if let Some(remote) = model.active_remote_thread.as_ref() {
        RowKey::remote(
            remote.host_id.clone(),
            remote.summary.thread_id.clone(),
            item_id,
        )
    } else if let Some(tid) = model.active_thread_id.clone() {
        RowKey::local(tid, item_id)
    } else {
        RowKey {
            origin: Origin::Local,
            thread: String::new(),
            item: item_id,
        }
    }
}

struct NshMessageExtrasPort;

impl MessageExtrasPort for NshMessageExtrasPort {
    fn render_message_extras(
        &self,
        cx: &FeatureCtx,
        host: &MessageHostContext,
        item: &TranscriptItem,
    ) -> Option<AnyElement> {
        let ctrl = ensure_controller(&cx.store);

        // 1. Configure inline table horizontal scroll hook on `207`'s exact `TextViewAnnotations`
        //    preserving `TableScrollContext` (`host.table_viewport_wrap`) & fullscreen trigger.
        let markdown_body = match item {
            TranscriptItem::AssistantMessage { content, .. }
            | TranscriptItem::UserMessage { content, .. } => content.as_str(),
            _ => "",
        };
        let tables = Rc::new(extract_markdown_tables(markdown_body));
        let ctrl_tbl = Rc::clone(&ctrl);
        let rf_tbl = Rc::clone(&host.restore_focus);
        install_table_viewport_hook(
            host,
            tables,
            Rc::new(move |parsed_table: ParsedTableBlock| {
                *ctrl_tbl.pending_table_lightbox.borrow_mut() = Some(parsed_table);
                *ctrl_tbl.lightbox_restore_focus.borrow_mut() = Some(Rc::clone(&rf_tbl));
            }),
        );

        // 2. Sync persistent multi-color `RangeHighlight`s, active focus, hover/press callbacks,
        //    and cancellable `reveal_precise` onto the exact same `host.annotations`.
        sync_message_annotations_host(cx, &ctrl, host, item);

        // 3. Render inline annotation chips + in-place popover when active for this row.
        render_message_annotation_extras(cx, &ctrl, host, item)
    }

    fn render_lightbox_overlay(&self, cx: &FeatureCtx) -> Option<AnyElement> {
        let ctrl = ensure_controller(&cx.store);
        render_lightbox_overlay(cx, &ctrl)
    }
}

struct NshRailSlotPort;

impl RailSlotPort for NshRailSlotPort {
    fn render_prompt_rail(
        &self,
        cx: &FeatureCtx,
        host: &PromptRailHostContext,
    ) -> Option<AnyElement> {
        let ctrl = ensure_controller(&cx.store);
        render_prompt_rail(cx, &ctrl, host)
    }
}

/// Returns WO-210's [`MessageExtrasPort`] implementation.
pub fn message_extras_port() -> Rc<dyn MessageExtrasPort> {
    Rc::new(NshMessageExtrasPort)
}

/// Returns WO-210's [`RailSlotPort`] implementation.
pub fn rail_slot_port() -> Rc<dyn RailSlotPort> {
    Rc::new(NshRailSlotPort)
}

/// Mounts the Prompt Anchor Rail slot into `shell/layout.rs` via [`RailSlotPort`].
pub fn mount_rail(cx: FeatureCtx, host: &PromptRailHostContext) -> Option<AnyElement> {
    cx.ports.rail.render_prompt_rail(&cx, host)
}

/// Mounts the global image/table lightbox overlay into `shell/overlays.rs` via [`MessageExtrasPort`].
pub fn mount_lightbox(cx: FeatureCtx) -> Option<AnyElement> {
    cx.ports.message_extras.render_lightbox_overlay(&cx)
}
