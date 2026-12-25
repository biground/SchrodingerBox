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
use std::collections::{HashMap, VecDeque};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use nsh_base::{SourceMap, TextViewAnnotations, TextViewRange};
use nsh_core::prelude::*;
use workbench_core::command::CoreEvent;
use workbench_core::model::TranscriptItem;
use workbench_core::peer::remote_view::RemoteResyncReason;

use crate::contracts::ports::{PageOutcomeKind, PageOutcomeNotice};
use crate::contracts::{
    FeatureCtx, LightboxOpenRequest, LightboxTargetKind, MessageExtrasPort, MessageHostContext,
    OverlayDismissTarget, PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS, PageConsumer, PromptRailHostContext,
    RailSlotPort, UiIntent,
};
use crate::features::transcript::pagination::is_accepted_local_transcript_page;
use crate::store::{DirtyFlags, Origin, PageCoordinatorState, PageDirection, RowKey, UiStore};
use crate::theme::NshTheme;

use self::annotations::{
    AnnotationPopoverState, close_annotation_popover,
    close_annotation_popover_without_focus_restore, open_popover_from_selection_payload,
    render_message_annotation_extras, sync_message_annotations_host,
};
use self::lightbox::{LightboxContent, close_lightbox, open_lightbox, render_lightbox_overlay};
use self::preflight::{
    MessageAnnotationPreflightReviewer, PendingMessagePreflight, PreflightBudgetKey,
    PreflightPageEventKind, PreflightPaginationBudget, notify_preflight_page_error,
    notify_preflight_page_error_for_target, notify_preflight_page_loaded,
    notify_preflight_page_loaded_with_outcome, upsert_bounded_preflight_budget,
};
use self::prompt_rail::{
    PromptRailState, clear_pending_rail_jump_for_core_error, clear_pending_rail_jump_for_target,
    reconcile_pending_rail_jump, render_prompt_rail,
};
use self::table_scroll::{
    ParsedTableBlock, TableBlockKeyCache, extract_markdown_tables, install_table_viewport_hook,
    markdown_content_hash,
};

/// Same-frame deduplication window for `recent_failed_page_outcomes` so stale failure entries
/// expire promptly and never swallow a later independent `CoreEvent::Error` with the same text (`D07`).
pub(crate) const RECENT_FAILED_PAGE_OUTCOME_TTL: Duration = Duration::from_millis(50);

/// Target-scoped, time-bounded record of a `PageOutcomeKind::Failed` already attributed via
/// `ui.page_outcomes` (`D07`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentFailedPageOutcome {
    pub host_id: Option<String>,
    pub thread_id: String,
    pub direction: PageDirection,
    pub reason: String,
    pub recorded_at: Instant,
}

/// Returns `true` when `PageCoordinatorState` still tracks ANY valid active, pending-dispatch, or
/// queued `PageConsumer::Transcript` older-page request for `(host_id, thread_id)`
/// (`D06`, `D13`, `F07`).
pub(crate) fn coord_has_active_transcript_older(
    coord: &PageCoordinatorState,
    host_id: Option<&str>,
    thread_id: &str,
) -> bool {
    if let Some(hid) = host_id {
        let matches_remote = |req: &crate::store::ActivePageRequest| {
            req.consumer == PageConsumer::Transcript
                && req.host_id.as_deref() == Some(hid)
                && req.thread_id == thread_id
                && req.direction == PageDirection::Older
                && !coord.invalidated_generations.contains(&(
                    req.consumer,
                    req.direction,
                    req.generation,
                ))
        };
        return coord
            .remote_in_flight_pages
            .iter()
            .any(|(req, _)| matches_remote(req))
            || coord
                .remote_pending_dispatch_pages
                .iter()
                .any(|(req, _)| matches_remote(req))
            || coord
                .remote_queued_pages
                .iter()
                .any(|(req, _)| matches_remote(req));
    }
    let matches_local = |req: &crate::store::ActivePageRequest| {
        req.consumer == PageConsumer::Transcript
            && req.host_id.is_none()
            && req.thread_id == thread_id
            && req.direction == PageDirection::Older
            && coord.is_generation_valid(req.consumer, req.direction, req.generation)
    };
    coord.older_in_flight.as_ref().is_some_and(matches_local)
        || coord
            .older_pending_dispatch
            .as_ref()
            .is_some_and(matches_local)
        || coord
            .queued_older_transcript
            .as_ref()
            .is_some_and(matches_local)
        || coord
            .extra_queued_older_transcript
            .iter()
            .any(matches_local)
}

/// Returns `true` when `PageCoordinatorState` still tracks a valid active, pending-dispatch, or
/// queued `PageConsumer::Transcript` older-page request matching `(host_id, thread_id, cursor_seq)`
/// (`E03`, `F07`).
pub(crate) fn coord_has_active_transcript_older_cursor(
    coord: &PageCoordinatorState,
    host_id: Option<&str>,
    thread_id: &str,
    cursor_seq: i64,
) -> bool {
    if let Some(hid) = host_id {
        let matches_remote = |req: &crate::store::ActivePageRequest| {
            req.consumer == PageConsumer::Transcript
                && req.host_id.as_deref() == Some(hid)
                && req.thread_id == thread_id
                && req.direction == PageDirection::Older
                && req.cursor_seq == cursor_seq
                && !coord.invalidated_generations.contains(&(
                    req.consumer,
                    req.direction,
                    req.generation,
                ))
        };
        return coord
            .remote_in_flight_pages
            .iter()
            .any(|(req, _)| matches_remote(req))
            || coord
                .remote_pending_dispatch_pages
                .iter()
                .any(|(req, _)| matches_remote(req))
            || coord
                .remote_queued_pages
                .iter()
                .any(|(req, _)| matches_remote(req));
    }
    let matches_local = |req: &crate::store::ActivePageRequest| {
        req.consumer == PageConsumer::Transcript
            && req.host_id.is_none()
            && req.thread_id == thread_id
            && req.direction == PageDirection::Older
            && req.cursor_seq == cursor_seq
            && coord.is_generation_valid(req.consumer, req.direction, req.generation)
    };
    coord.older_in_flight.as_ref().is_some_and(matches_local)
        || coord
            .older_pending_dispatch
            .as_ref()
            .is_some_and(matches_local)
        || coord
            .queued_older_transcript
            .as_ref()
            .is_some_and(matches_local)
        || coord
            .extra_queued_older_transcript
            .iter()
            .any(matches_local)
}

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
    pub emit_intent: RefCell<Option<Rc<dyn Fn(UiIntent)>>>,
    pub lightbox: RefCell<Option<LightboxContent>>,
    pub lightbox_restore_focus: RefCell<Option<Rc<dyn Fn()>>>,
    pub row_restore_focus: RefCell<HashMap<RowKey, Rc<dyn Fn()>>>,
    pub row_annotations: RefCell<HashMap<RowKey, TextViewAnnotations>>,
    #[cfg(test)]
    pub test_source_maps: RefCell<HashMap<RowKey, Rc<SourceMap>>>,
    pub last_restore_focus: RefCell<Option<Rc<dyn Fn()>>>,
    pub pending_table_lightbox: RefCell<Option<ParsedTableBlock>>,
    pub annotation_popover: RefCell<Option<AnnotationPopoverState>>,
    pub popover_restore_focus: RefCell<Option<Rc<dyn Fn()>>>,
    pub focused_annotation_id: RefCell<Option<String>>,
    pub hovered_annotation_id: RefCell<Option<String>>,
    pub sourcemap_resync_attempts: RefCell<HashMap<RowKey, u8>>,
    pub last_precise_reveal: RefCell<HashMap<RowKey, (u64, TextViewRange)>>,
    pub table_key_caches: RefCell<HashMap<RowKey, Rc<RefCell<TableBlockKeyCache>>>>,
    pub pending_preflights: RefCell<Vec<PendingMessagePreflight>>,
    pub preflight_budgets: RefCell<HashMap<PreflightBudgetKey, PreflightPaginationBudget>>,
    pub last_dispatched_local_older_thread: RefCell<Option<String>>,
    pub last_dispatched_remote_older_target: RefCell<Option<(String, String)>>,
    /// Tracks recent `PageOutcomeKind::Landed` older-page keys already consumed via
    /// `ui.page_outcomes` so the immediately following `NotifyObservers` `CoreEvent` in the same
    /// reducer frame never double-advances pagination budgets (`B01`).
    pub recent_landed_older_outcomes:
        RefCell<VecDeque<(Option<String>, String, Option<i64>, Option<i64>, usize)>>,
    /// Tracks recent `PageOutcomeKind::Failed` notices (scoped by `(host_id, thread_id)` with
    /// same-frame TTL aging) already handled via `ui.page_outcomes` so the immediately following
    /// `CoreEvent::Error` observer never double-handles them while cross-frame errors are never
    /// mistakenly swallowed (`B01`, `D07`).
    pub recent_failed_page_outcomes: RefCell<VecDeque<RecentFailedPageOutcome>>,
    pub prompt_rail: RefCell<PromptRailState>,
    pub lightbox_rev: Signal<u64>,
    pub annotations_rev: Signal<u64>,
    pub rail_rev: Signal<u64>,
}

impl MessageExtrasController {
    pub fn new_in_owner(app_owner: Owner) -> Self {
        app_owner.run(|| Self {
            emit_intent: RefCell::new(None),
            lightbox: RefCell::new(None),
            lightbox_restore_focus: RefCell::new(None),
            row_restore_focus: RefCell::new(HashMap::new()),
            row_annotations: RefCell::new(HashMap::new()),
            #[cfg(test)]
            test_source_maps: RefCell::new(HashMap::new()),
            last_restore_focus: RefCell::new(None),
            pending_table_lightbox: RefCell::new(None),
            annotation_popover: RefCell::new(None),
            popover_restore_focus: RefCell::new(None),
            focused_annotation_id: RefCell::new(None),
            hovered_annotation_id: RefCell::new(None),
            sourcemap_resync_attempts: RefCell::new(HashMap::new()),
            last_precise_reveal: RefCell::new(HashMap::new()),
            table_key_caches: RefCell::new(HashMap::new()),
            pending_preflights: RefCell::new(Vec::new()),
            preflight_budgets: RefCell::new(HashMap::new()),
            last_dispatched_local_older_thread: RefCell::new(None),
            last_dispatched_remote_older_target: RefCell::new(None),
            recent_landed_older_outcomes: RefCell::new(VecDeque::new()),
            recent_failed_page_outcomes: RefCell::new(VecDeque::new()),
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

    pub fn dispatch_intent(&self, ui: &UiStore, intent: UiIntent) {
        let emitter = self.emit_intent.borrow().clone();
        if let Some(emit) = emitter {
            emit(intent);
        } else {
            crate::bridge::dispatch::handle_intent(ui, intent);
        }
    }

    pub fn register_row_restore_focus(&self, row_key: RowKey, restore_focus: Rc<dyn Fn()>) {
        *self.last_restore_focus.borrow_mut() = Some(Rc::clone(&restore_focus));
        self.row_restore_focus
            .borrow_mut()
            .insert(row_key, restore_focus);
    }

    pub fn lookup_row_restore_focus(&self, row_key: &RowKey) -> Option<Rc<dyn Fn()>> {
        self.row_restore_focus
            .borrow()
            .get(row_key)
            .cloned()
            .or_else(|| self.last_restore_focus.borrow().clone())
    }

    pub fn register_row_annotations(&self, row_key: RowKey, annotations: TextViewAnnotations) {
        self.row_annotations
            .borrow_mut()
            .insert(row_key, annotations);
    }

    pub fn lookup_row_source_map(&self, row_key: &RowKey) -> Option<Rc<SourceMap>> {
        if let Some(sm) = self
            .row_annotations
            .borrow()
            .get(row_key)
            .and_then(TextViewAnnotations::source_map)
        {
            return Some(sm);
        }
        #[cfg(test)]
        if let Some(sm) = self.test_source_maps.borrow().get(row_key).cloned() {
            return Some(sm);
        }
        None
    }

    #[cfg(test)]
    pub fn register_test_source_map(&self, row_key: RowKey, source_map: Rc<SourceMap>) {
        self.test_source_maps
            .borrow_mut()
            .insert(row_key, source_map);
    }

    pub fn record_preflight_budget(
        &self,
        key: PreflightBudgetKey,
        budget: PreflightPaginationBudget,
    ) {
        let mut map = self.preflight_budgets.borrow_mut();
        upsert_bounded_preflight_budget(&mut map, key, budget);
    }

    pub fn clear_preflight_tracking(&self, key: &PreflightBudgetKey) {
        self.pending_preflights.borrow_mut().retain(|p| {
            !(p.request_id == key.request_id
                && p.draft_key == key.draft_key
                && p.draft_version == key.draft_version)
        });
        self.preflight_budgets.borrow_mut().remove(key);
    }

    /// Explicit cancellation hook for `208` when a queued/in-flight submission is aborted or
    /// removed while waiting on `NeedPage` (`P1-2`).
    pub fn cancel_preflight_request(&self, request_id: u64, draft_key: &str, draft_version: u64) {
        let key = PreflightBudgetKey {
            request_id,
            draft_key: draft_key.to_owned(),
            draft_version,
        };
        self.clear_preflight_tracking(&key);
    }

    /// Reclaims all pending pagination waits and budgets owned by `request_id` when `UiStore`
    /// removes or evicts that preflight context (`N01`).
    pub fn cancel_preflight_request_by_id(&self, request_id: u64) {
        self.pending_preflights
            .borrow_mut()
            .retain(|p| p.request_id != request_id);
        self.preflight_budgets
            .borrow_mut()
            .retain(|k, _| k.request_id != request_id);
    }

    pub(crate) fn record_landed_older_outcome(
        &self,
        host_id: Option<String>,
        thread_id: String,
        earliest_seq: Option<i64>,
        latest_seq: Option<i64>,
        items_count: usize,
    ) {
        let mut q = self.recent_landed_older_outcomes.borrow_mut();
        if q.len() >= 32 {
            let _ = q.pop_front();
        }
        q.push_back((host_id, thread_id, earliest_seq, latest_seq, items_count));
    }

    pub(crate) fn consume_landed_older_outcome(
        &self,
        host_id: Option<&str>,
        thread_id: &str,
        earliest_seq: Option<i64>,
        latest_seq: Option<i64>,
        items_count: usize,
    ) -> bool {
        let mut q = self.recent_landed_older_outcomes.borrow_mut();
        if let Some(pos) = q.iter().position(|(h, t, es, ls, cnt)| {
            h.as_deref() == host_id
                && t == thread_id
                && *es == earliest_seq
                && *ls == latest_seq
                && *cnt == items_count
        }) {
            let _ = q.remove(pos);
            true
        } else {
            false
        }
    }

    pub(crate) fn record_failed_page_outcome(
        &self,
        host_id: Option<String>,
        thread_id: String,
        direction: PageDirection,
        reason: String,
    ) {
        let now = Instant::now();
        let mut q = self.recent_failed_page_outcomes.borrow_mut();
        q.retain(|entry| {
            now.saturating_duration_since(entry.recorded_at) <= RECENT_FAILED_PAGE_OUTCOME_TTL
        });
        if q.len() >= 32 {
            let _ = q.pop_front();
        }
        q.push_back(RecentFailedPageOutcome {
            host_id,
            thread_id,
            direction,
            reason,
            recorded_at: now,
        });
    }

    pub(crate) fn prune_expired_failed_page_outcomes(&self) {
        let now = Instant::now();
        self.recent_failed_page_outcomes.borrow_mut().retain(|e| {
            now.saturating_duration_since(e.recorded_at) <= RECENT_FAILED_PAGE_OUTCOME_TTL
        });
    }

    pub(crate) fn consume_failed_page_outcome_for_core_error(
        &self,
        operation: &str,
        message: &str,
    ) -> bool {
        let trimmed = operation.trim();
        let (base_op, target_arg) = if let Some((prefix, rest)) = trimmed.split_once('(')
            && let Some(inner) = rest.strip_suffix(')')
        {
            (prefix.trim(), Some(inner.trim()).filter(|s| !s.is_empty()))
        } else {
            (trimmed, None)
        };
        let (is_remote, expected_dir) = match base_op {
            "LoadOlderTranscriptPage" | "LoadTranscriptUntilSeq" => {
                (false, Some(PageDirection::Older))
            }
            "LoadNewerTranscriptPage" => (false, Some(PageDirection::Newer)),
            "LoadRemoteTranscriptPage" => (true, None),
            _ => return false,
        };
        let now = Instant::now();
        let mut q = self.recent_failed_page_outcomes.borrow_mut();
        q.retain(|entry| {
            now.saturating_duration_since(entry.recorded_at) <= RECENT_FAILED_PAGE_OUTCOME_TTL
        });
        let target_matches = |entry: &RecentFailedPageOutcome| -> bool {
            if entry.host_id.is_some() != is_remote {
                return false;
            }
            match (is_remote, target_arg) {
                (true, Some(arg)) => {
                    if let Some((h, t)) = arg.split_once('/') {
                        entry.host_id.as_deref() == Some(h) && entry.thread_id == t
                    } else {
                        entry.thread_id == arg
                    }
                }
                (false, Some(tid)) => entry.thread_id == tid,
                (_, None) => true,
            }
        };
        if let Some(pos) = q.iter().position(|entry| {
            target_matches(entry)
                && expected_dir.is_none_or(|d| entry.direction == d)
                && entry.reason == message
        }) {
            let _ = q.remove(pos);
            true
        } else {
            false
        }
    }

    pub fn table_key_cache_for(
        &self,
        row_key: &RowKey,
        markdown_hash: u64,
    ) -> Rc<RefCell<TableBlockKeyCache>> {
        let mut map = self.table_key_caches.borrow_mut();
        let entry = map
            .entry(row_key.clone())
            .or_insert_with(|| Rc::new(RefCell::new(TableBlockKeyCache::new(markdown_hash))));
        entry.borrow_mut().reset_if_hash_changed(markdown_hash);
        Rc::clone(entry)
    }

    pub fn clear_annotation_transient_for_thread_switch(
        &self,
        ui: &UiStore,
        next_origin: &Origin,
        next_thread_id: &str,
    ) {
        let should_close = self.annotation_popover.borrow().as_ref().is_some_and(|p| {
            &p.row_key.origin != next_origin || p.row_key.thread != next_thread_id
        });
        if should_close {
            // P2-8: never invoke stale row's `restore_focus` during a thread switch so focus on
            // the newly selected thread / sidebar is not stolen back.
            let _ = close_annotation_popover_without_focus_restore(ui, self);
        }
        let had_focus = self.focused_annotation_id.borrow_mut().take().is_some();
        let _ = self.hovered_annotation_id.borrow_mut().take();
        *self.last_restore_focus.borrow_mut() = None;
        self.row_restore_focus
            .borrow_mut()
            .retain(|k, _| &k.origin == next_origin && k.thread == next_thread_id);
        self.row_annotations
            .borrow_mut()
            .retain(|k, _| &k.origin == next_origin && k.thread == next_thread_id);
        self.sourcemap_resync_attempts
            .borrow_mut()
            .retain(|k, _| &k.origin == next_origin && k.thread == next_thread_id);
        self.last_precise_reveal
            .borrow_mut()
            .retain(|k, _| &k.origin == next_origin && k.thread == next_thread_id);
        self.table_key_caches
            .borrow_mut()
            .retain(|k, _| &k.origin == next_origin && k.thread == next_thread_id);
        if had_focus {
            self.bump_annotations();
        }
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

/// Looks up a row's authoritative [`SourceMap`] registered on `210` (`MessageExtrasController`).
pub fn lookup_row_source_map(ui: &UiStore, row_key: &RowKey) -> Option<Rc<SourceMap>> {
    lookup_controller(ui).and_then(|ctrl| ctrl.lookup_row_source_map(row_key))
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
/// - Registers `CoreEvent` observer for preflight `NeedPage` multi-page continuation notices,
///   Prompt Anchor Rail loading-state reconciliation, and thread-switch popover cleanup.
/// - Registers `UiIntent` handler for lightbox open/close, annotation popover open/close,
///   and `RevealAnnotation` focus tracking.
pub fn install(cx: &FeatureCtx) {
    let ctrl = ensure_controller(&cx.store);
    *ctrl.emit_intent.borrow_mut() = Some(Rc::clone(&cx.emit));

    // 1. Register independent message-annotation preflight review slot (`DISPATCH.md §4`).
    cx.register_preflight_reviewer(
        PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS,
        Rc::new(MessageAnnotationPreflightReviewer::new(Rc::clone(&ctrl))),
    );

    // 1b. Subscribe to authoritative `ui.page_outcomes` (`B01` / `B02`).
    //     Strictly isolates `PageConsumer::Transcript` from `PageConsumer::LibraryInspector`
    //     and attributes failures to the exact `(host_id, thread_id)` carried by `notice`.
    {
        let ctrl_po = Rc::clone(&ctrl);
        cx.store
            .page_outcomes
            .subscribe(move |ui: &UiStore, notice: &PageOutcomeNotice| {
                match &notice.outcome {
                    PageOutcomeKind::Landed {
                        items_count,
                        earliest_seq,
                        latest_seq,
                        ..
                    } => {
                        if notice.consumer != PageConsumer::Transcript
                            || notice.direction != PageDirection::Older
                        {
                            return;
                        }
                        ctrl_po.record_landed_older_outcome(
                            notice.host_id.clone(),
                            notice.thread_id.clone(),
                            *earliest_seq,
                            *latest_seq,
                            *items_count,
                        );
                        let _ = notify_preflight_page_loaded_with_outcome(
                            ui,
                            &ctrl_po,
                            notice.host_id.as_deref(),
                            &notice.thread_id,
                            PreflightPageEventKind::OlderPageReply,
                            Some((notice.generation, notice.cursor_seq)),
                        );
                        let _ = reconcile_pending_rail_jump(ui, &ctrl_po);
                    }
                    PageOutcomeKind::Failed { reason } => {
                        // Record every failed page outcome (including `LibraryInspector`) with
                        // exact `(host_id, thread_id)` and same-frame TTL so the trailing
                        // `CoreEvent::Error` observer in the same reducer frame never misattributes
                        // it while cross-frame errors are never swallowed (`B01`, `D07`).
                        ctrl_po.record_failed_page_outcome(
                            notice.host_id.clone(),
                            notice.thread_id.clone(),
                            notice.direction,
                            reason.clone(),
                        );
                        if notice.consumer != PageConsumer::Transcript
                            || notice.direction != PageDirection::Older
                        {
                            return;
                        }
                        let _ = notify_preflight_page_error_for_target(
                            ui,
                            &ctrl_po,
                            notice.host_id.as_deref(),
                            &notice.thread_id,
                            reason,
                        );
                        // D13 + D06: exit Prompt Rail `LoadingTarget` immediately when this
                        // target's older-history pagination fails and no superseding active older
                        // page request remains in `PageCoordinatorState` for the same target.
                        if !coord_has_active_transcript_older(
                            &ui.page_coordinator.borrow(),
                            notice.host_id.as_deref(),
                            &notice.thread_id,
                        ) {
                            let _ = clear_pending_rail_jump_for_target(
                                &ctrl_po,
                                notice.host_id.as_deref(),
                                &notice.thread_id,
                            );
                        }
                    }
                }
            });
    }

    // 1c. Subscribe to `ui.preflight_cancelled` so cancelled/evicted preflight contexts stop
    //     continuing pagination immediately (`N01`).
    {
        let ctrl_cancel = Rc::clone(&ctrl);
        cx.store
            .preflight_cancelled
            .subscribe(move |_ui: &UiStore, request_id: u64| {
                ctrl_cancel.cancel_preflight_request_by_id(request_id);
            });
    }

    // 2. Register read-only CoreEvent observer for NeedPage continuation, rail reconciliation,
    //    and thread-switch annotation popover cleanup (`P1-2`, `P2-8`).
    let ctrl_ev = Rc::clone(&ctrl);
    cx.register_event_observer("message_extras", move |ui: &UiStore, event: &CoreEvent| {
        ctrl_ev.prune_expired_failed_page_outcomes();
        match event {
            CoreEvent::OlderTranscriptPageLoaded(page) => {
                // B01: if `ui.page_outcomes` already processed this exact landed page in the same
                // reducer frame, do NOT consume budget a second time!
                if ctrl_ev.consume_landed_older_outcome(
                    None,
                    &page.thread_id,
                    page.earliest_seq,
                    page.latest_seq,
                    page.items.len(),
                ) {
                    return;
                }
                // Fallback path for direct event-observer unit tests without `PageOutcomeBus`.
                if !is_accepted_local_transcript_page(ui, page, PageDirection::Older) {
                    return;
                }
                let _ = notify_preflight_page_loaded(
                    ui,
                    &ctrl_ev,
                    None,
                    &page.thread_id,
                    PreflightPageEventKind::OlderPageReply,
                );
                let _ = reconcile_pending_rail_jump(ui, &ctrl_ev);
            }
            CoreEvent::NewerTranscriptPageLoaded(page) => {
                // P2-1 / P2-2: newer pages are strictly read-only residency checks and NEVER
                // advance older-page budgets or latch `CursorStalled`.
                if !is_accepted_local_transcript_page(ui, page, PageDirection::Newer) {
                    return;
                }
                let _ = notify_preflight_page_loaded(
                    ui,
                    &ctrl_ev,
                    None,
                    &page.thread_id,
                    PreflightPageEventKind::PassiveRefresh,
                );
                let _ = reconcile_pending_rail_jump(ui, &ctrl_ev);
            }
            CoreEvent::ThreadSelected { thread, .. } => {
                ctrl_ev.clear_annotation_transient_for_thread_switch(
                    ui,
                    &Origin::Local,
                    &thread.id,
                );
                let _ = notify_preflight_page_loaded(
                    ui,
                    &ctrl_ev,
                    None,
                    &thread.id,
                    PreflightPageEventKind::PassiveRefresh,
                );
                let _ = reconcile_pending_rail_jump(ui, &ctrl_ev);
                ctrl_ev.bump_rail();
            }
            CoreEvent::ThreadTailPageLoaded { thread, .. } => {
                let _ = notify_preflight_page_loaded(
                    ui,
                    &ctrl_ev,
                    None,
                    &thread.id,
                    PreflightPageEventKind::PassiveRefresh,
                );
                let _ = reconcile_pending_rail_jump(ui, &ctrl_ev);
                ctrl_ev.bump_rail();
            }
            CoreEvent::RemoteThreadOpened {
                host_id, thread, ..
            } => {
                ctrl_ev.clear_annotation_transient_for_thread_switch(
                    ui,
                    &Origin::Remote {
                        host: host_id.clone(),
                    },
                    &thread.thread_id,
                );
                let _ = notify_preflight_page_loaded(
                    ui,
                    &ctrl_ev,
                    Some(host_id.as_str()),
                    &thread.thread_id,
                    PreflightPageEventKind::PassiveRefresh,
                );
                let _ = reconcile_pending_rail_jump(ui, &ctrl_ev);
                ctrl_ev.bump_rail();
            }
            CoreEvent::RemoteThreadResynced {
                host_id,
                thread_id,
                items,
                reason,
                ..
            } => {
                let is_older = matches!(reason, RemoteResyncReason::OlderHistoryPage { .. });
                if is_older
                    && ctrl_ev.consume_landed_older_outcome(
                        Some(host_id.as_str()),
                        thread_id,
                        items.first().map(|i| i.item_seq),
                        items.last().map(|i| i.item_seq),
                        items.len(),
                    )
                {
                    ctrl_ev.bump_rail();
                    return;
                }
                // P2-1: ONLY an explicit `OlderHistoryPage` resync counts as an older-page reply;
                // `NewerHistoryPage` / `Lagged` / `Reconnected` perform read-only residency checks
                // so unrelated resyncs never falsely lock a draft into `CursorStalled -> Blocked`.
                let event_kind = if is_older {
                    PreflightPageEventKind::OlderPageReply
                } else {
                    PreflightPageEventKind::PassiveRefresh
                };
                let _ = notify_preflight_page_loaded(
                    ui,
                    &ctrl_ev,
                    Some(host_id.as_str()),
                    thread_id,
                    event_kind,
                );
                let _ = reconcile_pending_rail_jump(ui, &ctrl_ev);
                ctrl_ev.bump_rail();
            }
            CoreEvent::RemoteThreadClosed { host_id, thread_id } => {
                let closing_origin = Origin::Remote {
                    host: host_id.clone(),
                };
                let popover_on_closed =
                    ctrl_ev
                        .annotation_popover
                        .borrow()
                        .as_ref()
                        .is_some_and(|p| {
                            p.row_key.origin == closing_origin && p.row_key.thread == *thread_id
                        });
                if popover_on_closed {
                    let _ = close_annotation_popover_without_focus_restore(ui, &ctrl_ev);
                }
                ctrl_ev
                    .row_annotations
                    .borrow_mut()
                    .retain(|k, _| !(k.origin == closing_origin && k.thread == *thread_id));
                ctrl_ev
                    .last_precise_reveal
                    .borrow_mut()
                    .retain(|k, _| !(k.origin == closing_origin && k.thread == *thread_id));
                let _ = notify_preflight_page_loaded(
                    ui,
                    &ctrl_ev,
                    Some(host_id.as_str()),
                    thread_id,
                    PreflightPageEventKind::ThreadClosed,
                );
                let _ = reconcile_pending_rail_jump(ui, &ctrl_ev);
                ctrl_ev.bump_rail();
            }
            CoreEvent::Error { operation, message } => {
                // B01 / D07: if `ui.page_outcomes` already attributed (or ignored for
                // LibraryInspector) this exact target's pagination error within the same frame,
                // skip the legacy fallback!
                if ctrl_ev.consume_failed_page_outcome_for_core_error(operation, message) {
                    return;
                }
                // Legacy fallback strictly for direct event-observer unit tests without reducer.
                let _ = notify_preflight_page_error(ui, &ctrl_ev, operation, message);
                let _ = clear_pending_rail_jump_for_core_error(ui, &ctrl_ev, operation);
            }
            CoreEvent::ThreadPromptAnchorsLoaded { .. } => {
                ctrl_ev.bump_rail();
            }
            _ => {}
        }
    });

    // 3. Register custom & overlay intent handler.
    let ctrl_intent = Rc::clone(&ctrl);
    cx.register_intent_handler("message_extras", move |ui: &UiStore, intent: &UiIntent| {
        match intent {
            UiIntent::DismissOverlay(OverlayDismissTarget::Lightbox) => {
                close_lightbox(ui, &ctrl_intent)
            }
            UiIntent::DismissOverlay(OverlayDismissTarget::AnnotationPopover) => {
                close_annotation_popover(ui, &ctrl_intent)
            }
            UiIntent::RevealAnnotation { annotation_id, .. } => {
                if !annotation_id.starts_with("prompt-anchor:")
                    && !annotation_id.starts_with("tool-jump:")
                    && !annotation_id.starts_with("focus-locate:")
                {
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
                    // P1-5: restore focus for BOTH image and table lightboxes via registered row handle.
                    let restore_focus = ctrl_intent.lookup_row_restore_focus(&row_key);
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
                        restore_focus,
                    );
                    true
                }
                "open_annotation_popover" => {
                    open_popover_from_selection_payload(ui, &ctrl_intent, payload.as_deref())
                }
                "close_unpersisted_selection_popover" => {
                    // D11: synchronize `207`'s stale-selection / TurnProcess-collapse cleanup with
                    // `210`'s controller popover object. Strictly closes ONLY unpersisted new-
                    // selection popovers (`annotation_id.is_none()`); editing popovers for already-
                    // saved annotations remain untouched.
                    let should_close = {
                        let pop_guard = ctrl_intent.annotation_popover.borrow();
                        match pop_guard.as_ref() {
                            Some(pop) if pop.annotation_id.is_none() => {
                                popover_matches_unpersisted_close_filter(pop, payload.as_deref())
                            }
                            _ => false,
                        }
                    };
                    if should_close {
                        let _ = close_annotation_popover_without_focus_restore(ui, &ctrl_intent);
                    } else if ctrl_intent.annotation_popover.borrow().is_none() {
                        // Also reconcile any orphaned `overlays.annotation_popover_open` flag
                        // while never touching the flag when a saved-annotation edit popover is
                        // legitimately open.
                        let was_flag = {
                            let mut overlays = ui.overlays.borrow_mut();
                            let prev = overlays.annotation_popover_open;
                            overlays.annotation_popover_open = false;
                            prev
                        };
                        if was_flag {
                            let mut dirty = DirtyFlags::default();
                            dirty.overlay = true;
                            ui.commit_dirty(&dirty);
                        }
                    }
                    true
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
        }
    });
}

fn popover_matches_unpersisted_close_filter(
    pop: &AnnotationPopoverState,
    payload: Option<&str>,
) -> bool {
    let Some(raw) = payload.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let mut parts = raw.splitn(3, '|');
    let origin_tag = parts.next().unwrap_or("").trim();
    let thread_filter = parts.next().map(str::trim).filter(|s| !s.is_empty());
    let Some(items_csv_raw) = parts.next() else {
        // F10: require explicit item-level scope (`origin|thread|items_csv`); never degrade to
        // wildcard-closing unrelated unpersisted popovers on other messages in the same thread.
        return false;
    };
    let items_csv = items_csv_raw.trim();
    if items_csv.is_empty() {
        return false;
    }

    let origin_ok = if origin_tag.is_empty() {
        true
    } else if origin_tag == "local" {
        pop.row_key.origin == Origin::Local
    } else if let Some(host) = origin_tag.strip_prefix("remote:") {
        matches!(&pop.row_key.origin, Origin::Remote { host: h } if h == host)
    } else {
        false
    };
    if !origin_ok {
        return false;
    }
    if let Some(tid) = thread_filter
        && pop.row_key.thread != tid
        && pop.primary_row_key.thread != tid
    {
        return false;
    }
    let mut any_non_empty = false;
    let mut matched_item = false;
    for item_id in items_csv
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        any_non_empty = true;
        if pop.row_key.item == item_id
            || pop.primary_row_key.item == item_id
            || pop
                .extra_ranges
                .iter()
                .any(|span| span.target_item_id == item_id)
        {
            matched_item = true;
            break;
        }
    }
    any_non_empty && matched_item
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

        // P1-5: always register this row's `restore_focus` handle and live `TextViewAnnotations`
        // so image & table lightboxes, annotation popovers, and Q/A SourceMap reverse mapping
        // share the exact mounted row handles.
        ctrl.register_row_restore_focus(host.row_key.clone(), Rc::clone(&host.restore_focus));
        ctrl.register_row_annotations(host.row_key.clone(), host.annotations.clone());

        // P2-8: streaming messages skip full table scanning and highlight overlays to keep
        // 60 tok/s streaming hot paths O(1).
        if matches!(
            item,
            TranscriptItem::AssistantMessage {
                is_streaming: true,
                ..
            }
        ) {
            host.annotations
                .set_highlights(host.content_rev, Vec::new());
            return None;
        }

        // 1. Configure inline table horizontal scroll hook on `207`'s exact `TextViewAnnotations`
        //    preserving `TableScrollContext` (`host.table_viewport_wrap`) & fullscreen trigger.
        let markdown_body = match item {
            TranscriptItem::AssistantMessage { content, .. }
            | TranscriptItem::UserMessage { content, .. } => content.as_str(),
            _ => "",
        };
        let tables = Rc::new(extract_markdown_tables(markdown_body));
        let key_cache =
            ctrl.table_key_cache_for(&host.row_key, markdown_content_hash(markdown_body));
        let ctrl_tbl = Rc::clone(&ctrl);
        let rf_tbl = Rc::clone(&host.restore_focus);
        install_table_viewport_hook(
            host,
            tables,
            key_cache,
            Rc::new(move |parsed_table: ParsedTableBlock| {
                *ctrl_tbl.pending_table_lightbox.borrow_mut() = Some(parsed_table);
                *ctrl_tbl.lightbox_restore_focus.borrow_mut() = Some(Rc::clone(&rf_tbl));
            }),
        );

        // 2. P0-1: Wrap highlight synchronization + in-place annotation chips/popover in a
        //    fine-grained reactive `dynamic` subscribing to `annotations_rev`, `composer_rev`,
        //    `theme_mode`, and `pending_reveal_annotation` so highlight clicks, chip clicks,
        //    unfocused Annotate actions, RevealAnnotation focus, and composer draft mutations
        //    all update live without modifying `207`.
        let cx_dyn = cx.clone();
        let ctrl_dyn = Rc::clone(&ctrl);
        let host_dyn = host.clone();
        let item_dyn = item.clone();

        Some(
            dynamic(move || {
                let ann_rev = ctrl_dyn.annotations_rev.get();
                let comp_rev = cx_dyn.store.signals.composer_rev.get();
                let _theme = cx_dyn.store.signals.theme_mode.get();
                let _reveal = cx_dyn.store.signals.pending_reveal_annotation.get();
                let _cancelled = host_dyn.reveal_cancelled.get();

                sync_message_annotations_host(
                    &cx_dyn, &ctrl_dyn, &host_dyn, &item_dyn, ann_rev, comp_rev,
                );

                render_message_annotation_extras(&cx_dyn, &ctrl_dyn, &host_dyn, &item_dyn)
                    .unwrap_or_else(|| view().w(px(0.)).h(px(0.)).into_element())
            })
            .into_element(),
        )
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
