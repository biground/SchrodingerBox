//! Main transcript stream controller, single-mount virtualized list host, F6 focus consumer,
//! unfocused selection actions, disconnect banner, running footer, and Watchdog / Watch deck
//! orchestration (`WO-207`, `R2 §四`).

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::mem::Discriminant;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use nsh_base::{SourceMap, TextViewAnnotations, TextViewRange};
use nsh_core::prelude::*;
use workbench_core::command::{CoreEvent, UiCommand};
use workbench_core::lifecycle::DisconnectBannerState;
use workbench_core::model::{
    DraftAnnotation, ThreadSummary, TranscriptItem, WorkbenchStore,
    is_child_stall_check_user_message, is_watch_wake_user_message,
};
use workbench_core::peer::RemoteThreadViewUpdate;
use workbench_core::peer::remote_view::RemoteResyncReason;
use workbench_core::watch::{WatchdogAlertEntry, WatchdogEntryPhase};

use crate::contracts::ports::{
    ACTION_DOMAIN_AUXILIARY, ACTION_ENQUEUE_BTW_SELECTION, PageOutcomeKind, PageOutcomeNotice,
};
use crate::contracts::{
    DraftMutation, FeatureCtx, LightboxOpenRequest, PageConsumer, RevealAnnotationRequest,
    UiIntent, UnfocusedSelectionAction,
};
use crate::features::message_extras::annotations::{
    build_btw_selection_payload_for_row, parse_focus_locate_raw_range,
    resolve_precise_reveal_range_for_row, resolve_selection_payload_to_raw_spans,
};
use crate::shell::shortcuts::ShellFocusRegion;
use crate::store::{
    ActivePageRequest, DirtyFlags, Origin, PageCoordinatorState, PageDirection, RowKey, UiStore,
};
use crate::theme::{NshTheme, TOAST_DEFAULT_DURATION, ToastTone, current_theme};

use super::coords::{
    FrozenSelectionSpan, OuterTranscriptSelection, RevealHandle, SelectionPlainSpan,
    StructuredAnnotationSelectionPayload,
};
use super::empty_state::render_empty_state;
use super::pagination::{
    PaginationState, TranscriptPageKind, cancel_and_release_reveal,
    is_accepted_local_transcript_page, maybe_reload_needed_active_page,
    prepare_load_newer_for_active_thread, prepare_load_older_for_active_thread,
    prepare_reveal_request, should_auto_load_earlier_on_scroll, should_auto_load_newer_on_scroll,
    sign_visible_transcript_latency,
};
use super::row::{
    DisplayListPatch, InlineEditSession, ProcessDisplayItem, RowCallbacks, RowHostMeta,
    TranscriptDisplayProjection, TranscriptDisplayRow, build_transcript_display_projection,
    can_show_user_message_edit_button, compute_display_list_patch, copy_text_safe,
    estimate_intra_row_offset_for_display_row, format_running_footer_text, make_row_key,
    migrate_expanded_tool_groups_for_prepend, migrate_expanded_turn_processes_for_prepend,
    render_display_row_host, resolve_running_footer_state, snapshot_volatile_thread_meta,
    submit_inline_edit_intent, tool_group_state_key, turn_process_state_key,
};
use super::watch_notice::{
    append_live_branches, current_wake_item_id, effective_entries_collapsed,
    parse_watch_wake_notice, render_live_watch_deck,
};
use super::watchdog::{
    FloatingTailBubble, WATCHDOG_RECOVERED_NOTICE_TTL, WatchdogRecoveredNotice,
    detect_watchdog_recovered_notice, render_watchdog_inline_timeline,
    resolve_floating_tail_bubble,
};

thread_local! {
    static CONTROLLERS: RefCell<HashMap<usize, Weak<TranscriptController>>> =
        RefCell::new(HashMap::new());
}

fn store_key(ui: &UiStore) -> usize {
    ui as *const UiStore as usize
}

fn lookup_controller(ui: &UiStore) -> Option<Rc<TranscriptController>> {
    let key = store_key(ui);
    CONTROLLERS.with(|map| {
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

fn register_controller(ui: &UiStore, ctrl: &Rc<TranscriptController>) {
    let key = store_key(ui);
    CONTROLLERS.with(|map| {
        map.borrow_mut().insert(key, Rc::downgrade(ctrl));
    });
}

fn unregister_controller(key: usize) {
    CONTROLLERS.with(|map| {
        map.borrow_mut().remove(&key);
    });
}

const MAX_FOCUS_LOCATE_PAGE_STEPS: u16 = 32;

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
/// queued `PageConsumer::Transcript` request matching `(host_id, thread_id, direction)`
/// (`D06`, `F07`).
fn coord_has_active_transcript_page(
    coord: &PageCoordinatorState,
    host_id: Option<&str>,
    thread_id: &str,
    direction: PageDirection,
) -> bool {
    if let Some(hid) = host_id {
        let matches_remote = |req: &ActivePageRequest| {
            req.consumer == PageConsumer::Transcript
                && req.host_id.as_deref() == Some(hid)
                && req.thread_id == thread_id
                && req.direction == direction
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
    let matches_local = |req: &ActivePageRequest| {
        req.consumer == PageConsumer::Transcript
            && req.host_id.is_none()
            && req.thread_id == thread_id
            && req.direction == direction
            && coord.is_generation_valid(req.consumer, req.direction, req.generation)
    };
    match direction {
        PageDirection::Older => {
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
        PageDirection::Newer => {
            coord.newer_in_flight.as_ref().is_some_and(matches_local)
                || coord
                    .newer_pending_dispatch
                    .as_ref()
                    .is_some_and(matches_local)
                || coord
                    .queued_newer_transcript
                    .as_ref()
                    .is_some_and(matches_local)
                || coord
                    .extra_queued_newer_transcript
                    .iter()
                    .any(matches_local)
        }
    }
}

/// Returns `true` when `PageCoordinatorState` still tracks a valid active, pending-dispatch, or
/// queued `PageConsumer::Transcript` request matching `(host_id, thread_id, direction, cursor_seq)`
/// (`E03`, `F07`).
fn coord_has_active_transcript_cursor(
    coord: &PageCoordinatorState,
    host_id: Option<&str>,
    thread_id: &str,
    direction: PageDirection,
    cursor_seq: i64,
) -> bool {
    if let Some(hid) = host_id {
        let matches_remote = |req: &ActivePageRequest| {
            req.consumer == PageConsumer::Transcript
                && req.host_id.as_deref() == Some(hid)
                && req.thread_id == thread_id
                && req.direction == direction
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
    let matches_local = |req: &ActivePageRequest| {
        req.consumer == PageConsumer::Transcript
            && req.host_id.is_none()
            && req.thread_id == thread_id
            && req.direction == direction
            && req.cursor_seq == cursor_seq
            && coord.is_generation_valid(req.consumer, req.direction, req.generation)
    };
    match direction {
        PageDirection::Older => {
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
        PageDirection::Newer => {
            coord.newer_in_flight.as_ref().is_some_and(matches_local)
                || coord
                    .newer_pending_dispatch
                    .as_ref()
                    .is_some_and(matches_local)
                || coord
                    .queued_newer_transcript
                    .as_ref()
                    .is_some_and(matches_local)
                || coord
                    .extra_queued_newer_transcript
                    .iter()
                    .any(matches_local)
        }
    }
}

fn format_unpersisted_popover_close_payload(
    origin: Option<&Origin>,
    thread_id: Option<&str>,
    item_ids: &[String],
) -> Option<String> {
    let origin_tag = match origin {
        Some(Origin::Local) => "local".to_owned(),
        Some(Origin::Remote { host }) => format!("remote:{host}"),
        None => String::new(),
    };
    let tid = thread_id.unwrap_or("").trim();
    let non_empty_items: Vec<&str> = item_ids
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    // F10: never emit an empty-items wildcard payload that could close an unrelated unpersisted
    // selection popover on another message in the same thread!
    if non_empty_items.is_empty() {
        return None;
    }
    Some(format!("{origin_tag}|{tid}|{}", non_empty_items.join(",")))
}

/// UTF-16 separator length (`"\n\n"`) inserted by NSH `copied_utf16_len_up_to`
/// (`nsh-core/src/selection.rs:1032-1055`, `BLOCK_BREAK = 8.0pt`) between two consecutive
/// selectable message `TextView` cards rendered vertically inside one expanded `TurnProcess` cell.
pub const TURN_PROCESS_BLOCK_SEPARATOR_UTF16: u32 = 2;

/// Pending cross-page keyword search triggered by `composer|transcript / focus_locate` when the
/// needle is absent from resident pages & draft while earlier transcript history exists (`P2-3`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingFocusLocate {
    pub origin: Origin,
    pub thread_id: String,
    pub needle: String,
    pub pages_loaded: u16,
    pub last_cursor: Option<i64>,
}

/// Centralized per-`UiStore` controller owned by WO-207 (`features/transcript`).
///
/// Strictly isolates transcript-local signals (`projection_rev`, `watchdog_rev`, `banner_rev`,
/// `running_footer_rev`, `pagination_rev`, `edit_rev`, `expand_rev`) so unrelated `sidebar_rev`
/// or `workspace_rev` bumps NEVER disturb reading scroll, selection, or focus.
pub struct TranscriptController {
    pub list_ref: RefCell<Option<ElementRef>>,
    pub container_ref: RefCell<Option<ElementRef>>,
    pub mounted_active: Cell<bool>,
    pub pagination: RefCell<PaginationState>,
    pub outer_selection: RefCell<OuterTranscriptSelection>,
    pub active_reveal: Rc<RefCell<Option<RevealHandle>>>,
    pub pending_focus_locate: RefCell<Option<PendingFocusLocate>>,
    pub reveal_cancelled: Signal<bool>,
    pub last_seen_reveal_req_id: Cell<u64>,
    pub reveal_mount_trigger_count: Cell<u64>,
    pub structural_patch_count: Cell<u64>,
    pub edit_session: Rc<RefCell<Option<InlineEditSession>>>,
    pub expanded_tool_groups: Rc<RefCell<BTreeSet<String>>>,
    pub expanded_turn_processes: Rc<RefCell<BTreeSet<String>>>,
    pub expanded_user_messages: Rc<RefCell<BTreeSet<String>>>,
    pub toggled_watch_entries: Rc<RefCell<BTreeSet<String>>>,
    pub expanded_watch_raw: Rc<RefCell<BTreeSet<String>>>,
    pub expanded_watchdog_alerts: RefCell<HashSet<String>>,
    pub ignored_watchdog_alerts: RefCell<HashSet<(String, Discriminant<WatchdogEntryPhase>)>>,
    pub prev_watchdog_alerts: RefCell<Vec<WatchdogAlertEntry>>,
    pub watchdog_recovered_notice: RefCell<Option<WatchdogRecoveredNotice>>,
    pub watchdog_notice_timer: RefCell<Option<Spawned<()>>>,
    pub copied_reset_timer: RefCell<Option<Spawned<()>>>,
    pub mounted_annotations: RefCell<HashMap<RowKey, TextViewAnnotations>>,
    #[cfg(test)]
    pub test_source_maps: RefCell<HashMap<RowKey, Rc<SourceMap>>>,
    pub last_projection: RefCell<TranscriptDisplayProjection>,
    pub last_active_origin_thread: RefCell<Option<(Origin, String)>>,
    /// Authoritative `PageOutcomeKind::Landed` records observed via `ui.page_outcomes` for
    /// `PageConsumer::Transcript` so `OlderTranscriptPageLoaded` / `NewerTranscriptPageLoaded`
    /// never get rejected by concurrent queued sibling promotions (`B01`).
    pub recent_landed_page_outcomes: RefCell<
        VecDeque<(
            Option<String>,
            String,
            PageDirection,
            Option<i64>,
            Option<i64>,
            usize,
        )>,
    >,
    /// Authoritative `PageOutcomeKind::Failed` records observed via `ui.page_outcomes` (scoped by
    /// `(host_id, thread_id)` with same-frame TTL aging) so trailing untargeted `CoreEvent::Error`
    /// frames never misattribute background or inspector failures while cross-frame errors are
    /// never mistakenly swallowed (`B01`, `D07`).
    pub recent_failed_page_outcomes: RefCell<VecDeque<RecentFailedPageOutcome>>,
    pub copied_key: Signal<Option<String>>,
    pub projection_rev: Signal<u64>,
    pub thread_meta_rev: Signal<u64>,
    pub watchdog_rev: Signal<u64>,
    pub banner_rev: Signal<u64>,
    pub running_footer_rev: Signal<u64>,
    pub pagination_rev: Signal<u64>,
    pub viewport_rev: Signal<u64>,
    pub edit_rev: Signal<u64>,
    pub expand_rev: Signal<u64>,
}

impl TranscriptController {
    pub fn new_in_owner(app_owner: Owner) -> Self {
        app_owner.run(|| Self {
            list_ref: RefCell::new(None),
            container_ref: RefCell::new(None),
            mounted_active: Cell::new(false),
            pagination: RefCell::new(PaginationState::default()),
            outer_selection: RefCell::new(OuterTranscriptSelection::default()),
            active_reveal: Rc::new(RefCell::new(None)),
            pending_focus_locate: RefCell::new(None),
            reveal_cancelled: signal(false),
            last_seen_reveal_req_id: Cell::new(0),
            reveal_mount_trigger_count: Cell::new(0),
            structural_patch_count: Cell::new(0),
            edit_session: Rc::new(RefCell::new(None)),
            expanded_tool_groups: Rc::new(RefCell::new(BTreeSet::new())),
            expanded_turn_processes: Rc::new(RefCell::new(BTreeSet::new())),
            expanded_user_messages: Rc::new(RefCell::new(BTreeSet::new())),
            toggled_watch_entries: Rc::new(RefCell::new(BTreeSet::new())),
            expanded_watch_raw: Rc::new(RefCell::new(BTreeSet::new())),
            expanded_watchdog_alerts: RefCell::new(HashSet::new()),
            ignored_watchdog_alerts: RefCell::new(HashSet::new()),
            prev_watchdog_alerts: RefCell::new(Vec::new()),
            watchdog_recovered_notice: RefCell::new(None),
            watchdog_notice_timer: RefCell::new(None),
            copied_reset_timer: RefCell::new(None),
            mounted_annotations: RefCell::new(HashMap::new()),
            #[cfg(test)]
            test_source_maps: RefCell::new(HashMap::new()),
            last_projection: RefCell::new(TranscriptDisplayProjection::default()),
            last_active_origin_thread: RefCell::new(None),
            recent_landed_page_outcomes: RefCell::new(VecDeque::new()),
            recent_failed_page_outcomes: RefCell::new(VecDeque::new()),
            copied_key: signal(None),
            projection_rev: signal(0),
            thread_meta_rev: signal(0),
            watchdog_rev: signal(0),
            banner_rev: signal(0),
            running_footer_rev: signal(0),
            pagination_rev: signal(0),
            viewport_rev: signal(0),
            edit_rev: signal(0),
            expand_rev: signal(0),
        })
    }

    pub fn lookup_own_source_map(&self, row_key: &RowKey) -> Option<Rc<SourceMap>> {
        if let Some(sm) = self
            .mounted_annotations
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

    pub fn lookup_source_map(&self, ui: &UiStore, row_key: &RowKey) -> Option<Rc<SourceMap>> {
        self.lookup_own_source_map(row_key)
            .or_else(|| crate::features::message_extras::lookup_row_source_map(ui, row_key))
    }

    #[cfg(test)]
    pub fn register_test_source_map(&self, row_key: RowKey, source_map: Rc<SourceMap>) {
        self.test_source_maps
            .borrow_mut()
            .insert(row_key, source_map);
    }

    /// Updates visible viewport rows/items & bottom-lock flag and bumps `viewport_rev` whenever
    /// Prompt Rail's active-anchor inputs change (`P2-02`).
    pub fn set_viewport_snapshot(
        &self,
        visible_display_rows: Option<(usize, usize)>,
        visible_item_ids: Vec<String>,
        is_at_bottom: bool,
    ) {
        let changed = {
            let mut pag = self.pagination.borrow_mut();
            let prev_top = pag.viewport.visible_item_ids.first().cloned();
            let prev_bottom = pag.viewport.is_at_bottom;
            let next_top = visible_item_ids.first().cloned();
            pag.viewport.visible_display_rows = visible_display_rows;
            pag.viewport.visible_item_ids = visible_item_ids;
            pag.viewport.is_at_bottom = is_at_bottom;
            prev_top != next_top || prev_bottom != is_at_bottom
        };
        if changed {
            Self::bump(self.viewport_rev);
        }
    }

    fn bump(sig: Signal<u64>) {
        if let Some(cur) = untracked(|| sig.try_get()) {
            sig.set(cur.saturating_add(1));
        }
    }

    pub fn focus_transcript(&self, ui: &UiStore) -> bool {
        if ui.signals.active_thread.get_untracked().is_empty_state() {
            return false;
        }
        if let Some(el) = *self.list_ref.borrow() {
            if try_os().is_some() {
                el.focus();
            }
            return true;
        }
        if let Some(el) = *self.container_ref.borrow() {
            if try_os().is_some() {
                el.focus();
            }
            return true;
        }
        self.mounted_active.get()
    }

    fn can_edit_local_user_message(ui: &UiStore, thread_id: &str, item_id: &str) -> bool {
        let volatile = snapshot_volatile_thread_meta(ui, &Origin::Local, thread_id);
        let model = ui.model.borrow();
        if model.active_remote_thread.is_some() || model.is_viewing_archived_thread() {
            return false;
        }
        let Some(thread) = model.threads.iter().find(|t| t.id == thread_id) else {
            return false;
        };
        let Some(TranscriptItem::UserMessage { content, .. }) =
            thread.transcript.iter().find(|it| it.id() == item_id)
        else {
            return false;
        };
        can_show_user_message_edit_button(
            thread_id,
            volatile.harness,
            volatile.is_remote,
            volatile.is_archived,
            volatile.is_idle,
            content,
        )
    }

    pub fn begin_inline_edit(
        &self,
        ui: &UiStore,
        thread_id: String,
        item_id: String,
        original_content: String,
    ) -> bool {
        // Re-validate full edit guard live against `UiStore::model` (`P1-2`): refuse edits on
        // running, archived, remote, non-Agy, optimistic, or watch-wake messages.
        if !Self::can_edit_local_user_message(ui, &thread_id, &item_id) {
            return false;
        }
        let session = ui.app_owner.run(|| InlineEditSession {
            thread_id,
            item_id,
            draft_text: signal(original_content.clone()),
            original_content,
            submitting: signal(false),
        });
        *self.edit_session.borrow_mut() = Some(session);
        ui.overlays.borrow_mut().editing_user_message = true;
        let mut dirty = DirtyFlags::default();
        dirty.overlay = true;
        ui.commit_dirty(&dirty);
        Self::bump(self.edit_rev);
        true
    }

    pub fn cancel_inline_edit(&self, ui: &UiStore) -> bool {
        let had_edit = self.edit_session.borrow_mut().take().is_some();
        let was_flag = {
            let mut overlays = ui.overlays.borrow_mut();
            let prev = overlays.editing_user_message;
            overlays.editing_user_message = false;
            prev
        };
        if had_edit || was_flag {
            let mut dirty = DirtyFlags::default();
            dirty.overlay = true;
            ui.commit_dirty(&dirty);
            Self::bump(self.edit_rev);
            true
        } else {
            false
        }
    }

    /// Cancels an active local inline edit ONLY when the committed authoritative active target
    /// (`ui.signals.active_thread`) is genuinely no longer that local thread (`WO-209c`, `R2-P1-03`).
    ///
    /// Late/background `RemoteThreadOpened` (e.g. `released_switched_create` where reducer sets
    /// `accept_active = false`), stale `ThreadSelected`, and same-thread refreshes all leave
    /// `active_thread` on `editing.thread_id`, so this method preserves the edit session untouched.
    fn cancel_inline_edit_if_active_target_left(&self, ui: &UiStore) -> bool {
        let editing_tid = self
            .edit_session
            .borrow()
            .as_ref()
            .map(|s| s.thread_id.clone());
        let Some(editing_tid) = editing_tid else {
            return false;
        };
        let active = ui.signals.active_thread.get_untracked();
        let still_on_editing_local = active.remote_host_id.is_none()
            && active.remote_thread_id.is_none()
            && active.local_thread_id.as_deref() == Some(editing_tid.as_str());
        if still_on_editing_local {
            false
        } else {
            self.cancel_inline_edit(ui)
        }
    }

    pub fn submit_inline_edit(&self, cx: &FeatureCtx) -> bool {
        let session = self.edit_session.borrow().clone();
        let Some(session) = session else {
            return false;
        };
        // Re-validate full edit guard at submit time (`P1-2`): if the thread started running,
        // became archived, or switched to remote while the edit box was open, cancel cleanly
        // without dispatching an illegal `SubmitRollbackEdit`.
        if !Self::can_edit_local_user_message(&cx.store, &session.thread_id, &session.item_id) {
            let _ = self.cancel_inline_edit(&cx.store);
            return false;
        }
        if submit_inline_edit_intent(cx, &session) {
            let _ = self.cancel_inline_edit(&cx.store);
            true
        } else {
            false
        }
    }

    /// Parses a live NSH [`TextSelectionEvent`] (whose `anchor.key` / `focus.key` may be a
    /// 0-based virtual-list numeric row index such as `"0"`, `"1"` from
    /// `Core::name_selection_ends`, a structural key `"S:..."` / `"T:..."`, or a raw item key)
    /// into a normalized [`OuterTranscriptSelection`] (`P1-1`).
    ///
    /// When the anchor hits an expanded `TurnProcess` aggregate row, resolves the exact child
    /// message `RowKey` at `anchor.offset` instead of collapsing onto `first_transcript_index()`
    /// (which is typically a preceding `ToolCall`).
    pub fn parse_selection_event(
        &self,
        ui: &UiStore,
        origin: &Origin,
        thread_id: &str,
        ev: &TextSelectionEvent,
    ) -> OuterTranscriptSelection {
        let items = snapshot_thread_items(ui, origin, thread_id);
        let cached = self.last_projection.borrow().clone();
        let proj = if cached.rows.is_empty() && !items.is_empty() {
            build_transcript_display_projection(&items)
        } else {
            cached
        };
        let mut parsed = OuterTranscriptSelection::from_selection_event(ev, |ep_key| {
            resolve_selection_endpoint_row(&proj, &items, origin, thread_id, ep_key)
        });
        if let Some(disp_idx) = parsed.display_row_index
            && let Some(TranscriptDisplayRow::TurnProcess {
                turn_key,
                items: sub_items,
                ..
            }) = proj.rows.get(disp_idx)
            && let Some(ep) = ev.anchor.as_ref().or(ev.focus.as_ref())
            && let Some(segments) = self.collect_expanded_turn_process_segments(
                ui, origin, thread_id, turn_key, sub_items, &items,
            )
        {
            if let Some((rk, _, _, _)) = segments
                .iter()
                .find(|(_, _, seg_start, seg_end)| ep.offset >= *seg_start && ep.offset <= *seg_end)
                .or_else(|| {
                    segments
                        .iter()
                        .find(|(_, _, _, seg_end)| ep.offset < *seg_end)
                })
            {
                parsed.row_key = Some(rk.clone());
            }
        }
        // B07: freeze stable `(row_key, start_utf16, end_utf16, content_version,
        // raw_content_fingerprint, turn_process_state_key)` at capture time so subsequent
        // older-page prepends, row index shifts, message edits, or TurnProcess fold/unfold
        // toggles can NEVER rebind Q/A/B to another row!
        parsed.frozen_from_live_event = true;
        parsed.frozen_origin = Some(origin.clone());
        parsed.frozen_thread_id = Some(thread_id.to_owned());
        parsed.frozen_spans =
            self.capture_frozen_selection_spans(ui, origin, thread_id, &proj, &items, &parsed);
        parsed
    }

    fn capture_frozen_selection_spans(
        &self,
        ui: &UiStore,
        origin: &Origin,
        thread_id: &str,
        proj: &TranscriptDisplayProjection,
        items: &[TranscriptItem],
        sel: &OuterTranscriptSelection,
    ) -> Vec<FrozenSelectionSpan> {
        if sel.text.trim().is_empty() {
            return Vec::new();
        }
        let turn_key_for_row = |display_row: &TranscriptDisplayRow| -> Option<String> {
            match display_row {
                TranscriptDisplayRow::TurnProcess { turn_key, .. } => {
                    Some(turn_process_state_key(thread_id, turn_key))
                }
                _ => None,
            }
        };
        let freeze_plain_spans = |plain_spans: Vec<SelectionPlainSpan>,
                                  tp_key: Option<String>|
         -> Option<Vec<FrozenSelectionSpan>> {
            let mut out = Vec::with_capacity(plain_spans.len());
            for sp in plain_spans {
                let item = items.iter().find(|it| it.id() == sp.row_key.item)?;
                let fp = raw_content_fingerprint_for_item(item)?;
                out.push(FrozenSelectionSpan {
                    row_key: sp.row_key,
                    start_utf16: sp.start_utf16,
                    end_utf16: sp.end_utf16,
                    content_version: sp.content_version,
                    raw_content_fingerprint: fp,
                    turn_process_state_key: tp_key.clone(),
                });
            }
            Some(out)
        };

        // 1. Intra-row selection with real endpoints.
        if let Some(range) = sel.intra_row_utf16_range() {
            let Some(anchor) = sel.anchor.as_ref() else {
                return Vec::new();
            };
            let Some(display_idx) =
                resolve_selection_endpoint_row(proj, items, origin, thread_id, &anchor.key)
                    .map(|(_, idx)| idx)
                    .or(sel.display_row_index)
            else {
                return Vec::new();
            };
            let Some(display_row) = proj.rows.get(display_idx) else {
                return Vec::new();
            };
            let Some(plain_spans) = self.collect_display_row_selection_spans(
                ui,
                origin,
                thread_id,
                display_row,
                items,
                range.start,
                Some(range.end),
                false,
            ) else {
                return Vec::new();
            };
            return freeze_plain_spans(plain_spans, turn_key_for_row(display_row))
                .unwrap_or_default();
        }

        // 2. Cross-row selection spanning multiple display rows.
        if let (Some(anchor), Some(focus)) = (sel.anchor.as_ref(), sel.focus.as_ref()) {
            if anchor.key == focus.key {
                return Vec::new();
            }
            let Some((_, disp_a)) =
                resolve_selection_endpoint_row(proj, items, origin, thread_id, &anchor.key)
            else {
                return Vec::new();
            };
            let Some((_, disp_b)) =
                resolve_selection_endpoint_row(proj, items, origin, thread_id, &focus.key)
            else {
                return Vec::new();
            };
            let ((first_disp, first_off), (last_disp, last_off)) = if disp_a <= disp_b {
                ((disp_a, anchor.offset), (disp_b, focus.offset))
            } else {
                ((disp_b, focus.offset), (disp_a, anchor.offset))
            };
            let mut frozen = Vec::new();
            for d in first_disp..=last_disp {
                let Some(row) = proj.rows.get(d) else {
                    continue;
                };
                let row_start = if d == first_disp { first_off } else { 0 };
                let row_end = if d == last_disp { Some(last_off) } else { None };
                match row {
                    TranscriptDisplayRow::Single { transcript_index } => {
                        let Some(item) = items.get(*transcript_index) else {
                            continue;
                        };
                        if !is_annotatable_transcript_item(item) {
                            continue;
                        }
                        let Some(row_spans) = self.collect_display_row_selection_spans(
                            ui, origin, thread_id, row, items, row_start, row_end, true,
                        ) else {
                            return Vec::new();
                        };
                        let Some(frozen_part) = freeze_plain_spans(row_spans, None) else {
                            return Vec::new();
                        };
                        frozen.extend(frozen_part);
                    }
                    TranscriptDisplayRow::TurnProcess { turn_key, .. } => {
                        let state_key = turn_process_state_key(thread_id, turn_key);
                        if !self.expanded_turn_processes.borrow().contains(&state_key) {
                            continue;
                        }
                        let Some(row_spans) = self.collect_display_row_selection_spans(
                            ui, origin, thread_id, row, items, row_start, row_end, true,
                        ) else {
                            return Vec::new();
                        };
                        let Some(frozen_part) = freeze_plain_spans(row_spans, Some(state_key))
                        else {
                            return Vec::new();
                        };
                        frozen.extend(frozen_part);
                    }
                    TranscriptDisplayRow::ToolGroup { .. } => continue,
                }
            }
            return frozen;
        }

        Vec::new()
    }

    fn dispatch_close_unpersisted_selection_popover(
        &self,
        ui: &UiStore,
        payload: Option<String>,
    ) -> bool {
        let intent = UiIntent::Custom {
            domain: "message_extras",
            action: "close_unpersisted_selection_popover".to_owned(),
            payload,
        };
        ui.intent_handlers.dispatch(ui, &intent)
    }

    fn collect_turn_process_scope_for_state_key(
        &self,
        ui: &UiStore,
        state_key: &str,
    ) -> (Option<Origin>, Option<String>, Vec<String>) {
        // `turn_process_state_key(thread_id, turn_key)` formats as `"{thread_id}\0turn\0{turn_key}"`.
        let (thread_id, turn_key) = match state_key.split_once("\0turn\0") {
            Some((tid, tk)) if !tid.is_empty() => (Some(tid.to_owned()), Some(tk.to_owned())),
            _ => (None, None),
        };
        let (origin, items) = {
            let model = ui.model.borrow();
            if let Some(ref tid) = thread_id {
                if let Some(r) = model
                    .active_remote_thread
                    .as_ref()
                    .filter(|r| r.summary.thread_id == *tid)
                {
                    (
                        Some(Origin::Remote {
                            host: r.host_id.clone(),
                        }),
                        Some(r.thread.transcript.clone()),
                    )
                } else if let Some(t) = model
                    .viewing_archived_thread
                    .as_ref()
                    .filter(|t| t.id == *tid)
                    .or_else(|| model.threads.iter().find(|t| t.id == *tid))
                {
                    (Some(Origin::Local), Some(t.transcript.clone()))
                } else {
                    (None, None)
                }
            } else {
                (None, None)
            }
        };
        let mut item_ids: Vec<String> = Vec::new();
        if let (Some(tk), Some(transcript)) = (turn_key.as_deref(), items.as_deref()) {
            let proj = {
                let cached = self.last_projection.borrow();
                if cached.rows.is_empty() {
                    drop(cached);
                    build_transcript_display_projection(transcript)
                } else {
                    cached.clone()
                }
            };
            for row in &proj.rows {
                if let TranscriptDisplayRow::TurnProcess {
                    turn_key: row_tk,
                    items: proc_items,
                    ..
                } = row
                    && row_tk == tk
                {
                    for p in proc_items {
                        if let ProcessDisplayItem::Single { transcript_index } = p
                            && let Some(item) = transcript.get(*transcript_index)
                        {
                            let id = item.id().to_owned();
                            if !item_ids.contains(&id) {
                                item_ids.push(id);
                            }
                        }
                    }
                    break;
                }
            }
        }
        (origin, thread_id, item_ids)
    }

    /// Toggles the expansion state of a `TurnProcess` row and clears any active outer selection
    /// and unpersisted new-selection annotation popover anchored inside that `TurnProcess`
    /// (`B07`, `D11`).
    pub fn toggle_turn_process_expanded(&self, ui: &UiStore, state_key: &str) {
        let collapsed = {
            let mut set = self.expanded_turn_processes.borrow_mut();
            if set.remove(state_key) {
                true
            } else {
                set.insert(state_key.to_owned());
                false
            }
        };
        let (sel_uses_turn, sel_origin, sel_thread, mut sel_items) = {
            let sel = self.outer_selection.borrow();
            let mut uses = false;
            let mut origin = None;
            let mut thread = None;
            let mut items = Vec::new();
            for span in &sel.frozen_spans {
                if span.turn_process_state_key.as_deref() == Some(state_key) {
                    uses = true;
                    if origin.is_none() {
                        origin = Some(span.row_key.origin.clone());
                        thread = Some(span.row_key.thread.clone());
                    }
                    if !items.contains(&span.row_key.item) {
                        items.push(span.row_key.item.clone());
                    }
                }
            }
            (uses, origin, thread, items)
        };
        if sel_uses_turn {
            self.clear_outer_selection(ui);
        }
        if sel_uses_turn || collapsed {
            let (tp_origin, tp_thread, tp_items) =
                self.collect_turn_process_scope_for_state_key(ui, state_key);
            let origin = sel_origin.or(tp_origin);
            let thread = sel_thread.or(tp_thread);
            for id in tp_items {
                if !sel_items.contains(&id) {
                    sel_items.push(id);
                }
            }
            if let Some(payload) = format_unpersisted_popover_close_payload(
                origin.as_ref(),
                thread.as_deref(),
                &sel_items,
            ) {
                let _ = self.dispatch_close_unpersisted_selection_popover(ui, Some(payload));
            }
        }
        Self::bump(self.expand_rev);
    }

    fn invalidate_stale_outer_selection(&self, ui: &UiStore) {
        let close_payload = {
            let sel = self.outer_selection.borrow();
            let mut origin: Option<Origin> = None;
            let mut thread: Option<String> = None;
            let mut item_ids: Vec<String> = Vec::new();
            for span in &sel.frozen_spans {
                if origin.is_none() {
                    origin = Some(span.row_key.origin.clone());
                    thread = Some(span.row_key.thread.clone());
                }
                if !span.row_key.item.is_empty() && !item_ids.contains(&span.row_key.item) {
                    item_ids.push(span.row_key.item.clone());
                }
            }
            if item_ids.is_empty()
                && let Some(ref rk) = sel.row_key
                && !rk.item.is_empty()
            {
                origin = Some(rk.origin.clone());
                thread = Some(rk.thread.clone());
                item_ids.push(rk.item.clone());
            }
            format_unpersisted_popover_close_payload(origin.as_ref(), thread.as_deref(), &item_ids)
        };
        self.clear_outer_selection(ui);
        // D11 + F10: delegate item-scoped unpersisted selection popover cleanup to `210` ONLY when
        // exact selection item IDs are known so we never close unrelated unpersisted popovers on
        // other messages in the same thread.
        if let Some(payload) = close_payload {
            let handled_by_extras =
                self.dispatch_close_unpersisted_selection_popover(ui, Some(payload));
            if !handled_by_extras {
                let cleared_popover = {
                    let mut overlays = ui.overlays.borrow_mut();
                    let prev = overlays.annotation_popover_open;
                    overlays.annotation_popover_open = false;
                    prev
                };
                if cleared_popover {
                    let mut dirty = DirtyFlags::default();
                    dirty.overlay = true;
                    ui.commit_dirty(&dirty);
                }
            }
        }
    }

    /// Parses and commits a live NSH [`TextSelectionEvent`] onto `self.outer_selection` (`P1-1`).
    pub fn apply_selection_event(
        &self,
        ui: &UiStore,
        origin: &Origin,
        thread_id: &str,
        ev: &TextSelectionEvent,
    ) {
        let parsed = self.parse_selection_event(ui, origin, thread_id, ev);
        self.update_outer_selection(ui, parsed);
    }

    pub fn update_outer_selection(&self, ui: &UiStore, next: OuterTranscriptSelection) {
        let has_sel = !next.is_empty();
        *self.outer_selection.borrow_mut() = next;
        let changed = {
            let mut overlays = ui.overlays.borrow_mut();
            let prev = overlays.has_clearable_selection;
            overlays.has_clearable_selection = has_sel;
            prev != has_sel
        };
        if changed {
            let mut dirty = DirtyFlags::default();
            dirty.overlay = true;
            ui.commit_dirty(&dirty);
        }
    }

    pub fn clear_outer_selection(&self, ui: &UiStore) {
        *self.outer_selection.borrow_mut() = OuterTranscriptSelection::default();
        if let Some(el) = *self.list_ref.borrow()
            && try_os().is_some()
        {
            el.clear_selection();
        }
        let changed = {
            let mut overlays = ui.overlays.borrow_mut();
            let prev = overlays.has_clearable_selection;
            overlays.has_clearable_selection = false;
            prev
        };
        if changed {
            let mut dirty = DirtyFlags::default();
            dirty.overlay = true;
            ui.commit_dirty(&dirty);
        }
    }

    fn show_transcript_toast(ui: &UiStore, tone: ToastTone, msg: impl Into<String>) {
        let id = ui.toast.borrow_mut().show(tone, msg.into());
        ui.signals.toast_action.set(None);
        ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
        let mut dirty = DirtyFlags::default();
        dirty.toast = true;
        ui.commit_dirty(&dirty);
    }

    /// Enumerates all selectable message `TextView` sub-items rendered inside an expanded
    /// `TurnProcess` cell in exact document order (`(row_key, is_annotatable, cell_start, cell_end)`),
    /// skipping `.select_none()` `ToolCall` / `ToolGroup` / `Interaction` / `SystemNotice` cards
    /// and advancing by [`TURN_PROCESS_BLOCK_SEPARATOR_UTF16`] (`\n\n`) between consecutive message
    /// `TextView`s to mirror NSH `copied_utf16_len_up_to` (`P1-1`).
    fn collect_expanded_turn_process_segments(
        &self,
        ui: &UiStore,
        origin: &Origin,
        thread_id: &str,
        turn_key: &str,
        sub_items: &[ProcessDisplayItem],
        items: &[TranscriptItem],
    ) -> Option<Vec<(RowKey, bool, u32, u32)>> {
        let state_key = turn_process_state_key(thread_id, turn_key);
        if !self.expanded_turn_processes.borrow().contains(&state_key) {
            return None;
        }
        let mut segments = Vec::new();
        let mut cursor = 0u32;
        for sub in sub_items {
            let ProcessDisplayItem::Single { transcript_index } = sub else {
                continue;
            };
            let Some(item) = items.get(*transcript_index) else {
                continue;
            };
            if !renders_selectable_message_text_view(item) {
                continue;
            }
            let rk = make_row_key(origin, thread_id, item.id());
            let sm = self.lookup_source_map(ui, &rk)?;
            let plain_len = sm.plain_len();
            if plain_len == 0 {
                continue;
            }
            if !segments.is_empty() {
                cursor = cursor.checked_add(TURN_PROCESS_BLOCK_SEPARATOR_UTF16)?;
            }
            let end = cursor.checked_add(plain_len)?;
            segments.push((rk, is_annotatable_transcript_item(item), cursor, end));
            cursor = end;
        }
        Some(segments)
    }

    /// Projects a cell-local UTF-16 range `[cell_start, cell_end_opt)` on `display_row` into
    /// exact 0-based `TextView` [`SelectionPlainSpan`]s (`P1-1`, `P2-4`).
    ///
    /// - `Single`: requires [`is_annotatable_transcript_item`] (safely refuses `SystemNotice`,
    ///   watch cards, `ToolCall`, `Interaction`, and streaming assistant messages).
    /// - `TurnProcess`: requires expanded state and slices `[cell_start, cell_end)` across every
    ///   rendered message `TextView` sub-item, yielding exact sub-item `RowKey`s and 0-based
    ///   offsets without ever misbinding to a preceding `ToolCall`.
    /// - `ToolGroup`: non-annotatable.
    #[allow(clippy::too_many_arguments)]
    fn collect_display_row_selection_spans(
        &self,
        ui: &UiStore,
        origin: &Origin,
        thread_id: &str,
        display_row: &TranscriptDisplayRow,
        items: &[TranscriptItem],
        cell_start: u32,
        cell_end_opt: Option<u32>,
        clamp_single_to_sourcemap: bool,
    ) -> Option<Vec<SelectionPlainSpan>> {
        let content_version_for = |rk: &RowKey| {
            ui.rows
                .borrow()
                .get_slot(rk)
                .map(|s| s.content_rev.get_untracked())
                .unwrap_or(0)
        };

        match display_row {
            TranscriptDisplayRow::Single { transcript_index } => {
                let item = items.get(*transcript_index)?;
                if !is_annotatable_transcript_item(item) {
                    return None;
                }
                let rk = make_row_key(origin, thread_id, item.id());
                let (start_utf16, end_utf16) = if clamp_single_to_sourcemap {
                    let sm = self.lookup_source_map(ui, &rk)?;
                    let end = cell_end_opt.map_or(sm.plain_len(), |e| e.min(sm.plain_len()));
                    (cell_start.min(sm.plain_len()), end)
                } else {
                    let end = match cell_end_opt {
                        Some(e) => e,
                        None => self.lookup_source_map(ui, &rk)?.plain_len(),
                    };
                    (cell_start, end)
                };
                if start_utf16 < end_utf16 {
                    Some(vec![SelectionPlainSpan {
                        content_version: content_version_for(&rk),
                        row_key: rk,
                        start_utf16,
                        end_utf16,
                    }])
                } else {
                    Some(Vec::new())
                }
            }
            TranscriptDisplayRow::TurnProcess {
                turn_key,
                items: sub_items,
                ..
            } => {
                let segments = self.collect_expanded_turn_process_segments(
                    ui, origin, thread_id, turn_key, sub_items, items,
                )?;
                let total_len = segments.last().map_or(0, |s| s.3);
                let effective_end = cell_end_opt.map_or(total_len, |e| e.min(total_len));
                if cell_start >= effective_end {
                    return Some(Vec::new());
                }
                let mut out = Vec::new();
                for (rk, annotatable, seg_start, seg_end) in segments {
                    let ov_start = cell_start.max(seg_start);
                    let ov_end = effective_end.min(seg_end);
                    if ov_start < ov_end {
                        if !annotatable {
                            return None;
                        }
                        out.push(SelectionPlainSpan {
                            content_version: content_version_for(&rk),
                            row_key: rk,
                            start_utf16: ov_start - seg_start,
                            end_utf16: ov_end - seg_start,
                        });
                    }
                }
                Some(out)
            }
            TranscriptDisplayRow::ToolGroup { .. } => None,
        }
    }

    fn build_structured_selection_payload(
        &self,
        ui: &UiStore,
        sel: &OuterTranscriptSelection,
    ) -> Option<StructuredAnnotationSelectionPayload> {
        let selected_text = sel.text.trim().to_owned();
        if selected_text.is_empty() {
            return None;
        }
        let (origin, thread_id) = active_origin_and_thread_from_model(ui).or_else(|| {
            sel.row_key
                .as_ref()
                .map(|rk| (rk.origin.clone(), rk.thread.clone()))
        })?;
        let items = snapshot_thread_items(ui, &origin, &thread_id);

        // B07: When captured from a live NSH selection event, NEVER re-resolve numeric row indices
        // (`anchor.key` / `focus.key`) against the latest projection! Validate strictly against the
        // capture-time frozen stable identity (`RowKey`), `content_version`, raw content
        // fingerprint, `TurnProcess` expansion state, and `SourceMap` bounds.
        if sel.frozen_from_live_event {
            let valid = (|| -> Option<StructuredAnnotationSelectionPayload> {
                if sel.frozen_spans.is_empty() {
                    return None;
                }
                if sel.frozen_origin.as_ref() != Some(&origin)
                    || sel.frozen_thread_id.as_deref() != Some(thread_id.as_str())
                {
                    return None;
                }
                let mut verified_spans = Vec::with_capacity(sel.frozen_spans.len());
                for span in &sel.frozen_spans {
                    if span.start_utf16 >= span.end_utf16
                        || span.row_key.origin != origin
                        || span.row_key.thread != thread_id
                    {
                        return None;
                    }
                    let item = items.iter().find(|it| it.id() == span.row_key.item)?;
                    if !is_annotatable_transcript_item(item) {
                        return None;
                    }
                    let current_rev = ui
                        .rows
                        .borrow()
                        .get_slot(&span.row_key)
                        .map(|s| s.content_rev.get_untracked())
                        .unwrap_or(0);
                    if current_rev != span.content_version {
                        return None;
                    }
                    if raw_content_fingerprint_for_item(item) != Some(span.raw_content_fingerprint)
                    {
                        return None;
                    }
                    if let Some(ref tp_key) = span.turn_process_state_key
                        && !self.expanded_turn_processes.borrow().contains(tp_key)
                    {
                        return None;
                    }
                    let sm = self.lookup_source_map(ui, &span.row_key)?;
                    if span.end_utf16 > sm.plain_len() {
                        return None;
                    }
                    verified_spans.push(SelectionPlainSpan {
                        row_key: span.row_key.clone(),
                        content_version: span.content_version,
                        start_utf16: span.start_utf16,
                        end_utf16: span.end_utf16,
                    });
                }
                let primary = verified_spans.first()?.clone();
                Some(StructuredAnnotationSelectionPayload {
                    row_key: primary.row_key,
                    content_version: primary.content_version,
                    start_utf16: primary.start_utf16,
                    end_utf16: primary.end_utf16,
                    selected_text,
                    spans: verified_spans,
                })
            })();
            if valid.is_none() {
                self.invalidate_stale_outer_selection(ui);
            }
            return valid;
        }

        // Compatibility fallback strictly for unit tests that manually construct an
        // `OuterTranscriptSelection` with `frozen_from_live_event == false`.
        let cached = self.last_projection.borrow().clone();
        let proj = if cached.rows.is_empty() && !items.is_empty() {
            build_transcript_display_projection(&items)
        } else {
            cached
        };

        // 1. Intra-row selection with real UTF-16 anchor/focus endpoints (supports BOTH Single
        //    rows and expanded `TurnProcess` aggregate rows with multiple message sub-items).
        if let Some(range) = sel.intra_row_utf16_range() {
            let anchor = sel.anchor.as_ref()?;
            let display_idx =
                resolve_selection_endpoint_row(&proj, &items, &origin, &thread_id, &anchor.key)
                    .map(|(_, idx)| idx)
                    .or(sel.display_row_index)?;
            let display_row = proj.rows.get(display_idx)?;
            let spans = self.collect_display_row_selection_spans(
                ui,
                &origin,
                &thread_id,
                display_row,
                &items,
                range.start,
                Some(range.end),
                false,
            )?;
            let primary = spans.first()?.clone();
            return Some(StructuredAnnotationSelectionPayload {
                row_key: primary.row_key,
                content_version: primary.content_version,
                start_utf16: primary.start_utf16,
                end_utf16: primary.end_utf16,
                selected_text,
                spans,
            });
        }

        // 2. Cross-row selection spanning multiple display rows (supports Single <-> Single and
        //    expanded `TurnProcess` sub-items <-> Single rows).
        if let (Some(anchor), Some(focus)) = (sel.anchor.as_ref(), sel.focus.as_ref()) {
            if anchor.key == focus.key {
                // Collapsed intra-row selection (`anchor.offset == focus.offset`): refuse.
                return None;
            }
            let (_, disp_a) =
                resolve_selection_endpoint_row(&proj, &items, &origin, &thread_id, &anchor.key)?;
            let (_, disp_b) =
                resolve_selection_endpoint_row(&proj, &items, &origin, &thread_id, &focus.key)?;
            let ((first_disp, first_off), (last_disp, last_off)) = if disp_a <= disp_b {
                ((disp_a, anchor.offset), (disp_b, focus.offset))
            } else {
                ((disp_b, focus.offset), (disp_a, anchor.offset))
            };
            let mut spans = Vec::new();
            for d in first_disp..=last_disp {
                let Some(row) = proj.rows.get(d) else {
                    continue;
                };
                let row_start = if d == first_disp { first_off } else { 0 };
                let row_end = if d == last_disp { Some(last_off) } else { None };
                match row {
                    TranscriptDisplayRow::Single { transcript_index } => {
                        let Some(item) = items.get(*transcript_index) else {
                            continue;
                        };
                        if !is_annotatable_transcript_item(item) {
                            continue;
                        }
                        let row_spans = self.collect_display_row_selection_spans(
                            ui, &origin, &thread_id, row, &items, row_start, row_end, true,
                        )?;
                        spans.extend(row_spans);
                    }
                    TranscriptDisplayRow::TurnProcess { turn_key, .. } => {
                        let state_key = turn_process_state_key(&thread_id, turn_key);
                        if !self.expanded_turn_processes.borrow().contains(&state_key) {
                            continue;
                        }
                        let row_spans = self.collect_display_row_selection_spans(
                            ui, &origin, &thread_id, row, &items, row_start, row_end, true,
                        )?;
                        spans.extend(row_spans);
                    }
                    TranscriptDisplayRow::ToolGroup { .. } => continue,
                }
            }
            let primary = spans.first()?.clone();
            return Some(StructuredAnnotationSelectionPayload {
                row_key: primary.row_key,
                content_version: primary.content_version,
                start_utf16: primary.start_utf16,
                end_utf16: primary.end_utf16,
                selected_text,
                spans,
            });
        }

        // P2-4: NEVER fall back to global `sel.start_utf16` or `selected_text.len()` endpoint
        // guessing when explicit `anchor` & `focus` endpoints are missing or incomplete.
        None
    }

    pub fn handle_selection_action(
        &self,
        cx: &FeatureCtx,
        action: UnfocusedSelectionAction,
    ) -> bool {
        let sel = self.outer_selection.borrow().clone();
        if sel.is_empty() {
            return false;
        }
        let selected_text = sel.text.trim().to_owned();
        match action {
            UnfocusedSelectionAction::Copy => {
                copy_text_safe(&selected_text);
                Self::show_transcript_toast(&cx.store, ToastTone::Success, "已复制选中内容");
                true
            }
            UnfocusedSelectionAction::Quote => {
                // P1-03: NEVER fabricate `0..selected_text.len()`! Always carry real `RowKey`,
                // `content_version`, and UTF-16 endpoints through `SourceMap::source_ranges`
                // (`plain_range_to_raw_ranges`) and preserve multi-span `extra_ranges`.
                let Some(payload) = self.build_structured_selection_payload(&cx.store, &sel) else {
                    Self::show_transcript_toast(
                        &cx.store,
                        ToastTone::Warning,
                        "引用选区缺少有效定位，请重新选择消息文本",
                    );
                    return false;
                };
                let Some(resolved) =
                    resolve_selection_payload_to_raw_spans(&cx.store, &payload, |rk| {
                        self.lookup_source_map(&cx.store, rk)
                    })
                else {
                    Self::show_transcript_toast(
                        &cx.store,
                        ToastTone::Warning,
                        "引用定位尚未就绪或原文已更新，请稍候或重新选择文本",
                    );
                    return false;
                };
                let ann = DraftAnnotation::new(
                    format!("quote-{}", cx.store.next_reveal_request_id()),
                    resolved.primary_row_key.item,
                    resolved.primary_range,
                    payload.selected_text,
                    String::new(),
                )
                .with_extra_ranges(resolved.extra_ranges);
                cx.dispatch(UiIntent::MutateDraft {
                    target_owner: None,
                    expected_version: None,
                    mutation: DraftMutation::UpsertAnnotation(ann),
                });
                true
            }
            UnfocusedSelectionAction::Annotate => {
                // P1-03: pass structured JSON payload (`row_key`, `content_version`,
                // `start_utf16`, `end_utf16`, `selected_text`, `spans`) to `210` without
                // prematurely flipping `annotation_popover_open` or guessing `item|text`.
                let Some(payload) = self.build_structured_selection_payload(&cx.store, &sel) else {
                    let mut dirty = DirtyFlags::default();
                    if cx.store.overlays.borrow().annotation_popover_open {
                        cx.store.overlays.borrow_mut().annotation_popover_open = false;
                        dirty.overlay = true;
                        cx.store.commit_dirty(&dirty);
                    }
                    Self::show_transcript_toast(
                        &cx.store,
                        ToastTone::Warning,
                        "批注选区缺少有效定位，请重新选择消息文本",
                    );
                    return false;
                };
                let Some(encoded) = payload.encode() else {
                    return false;
                };
                cx.dispatch(UiIntent::Custom {
                    domain: "message_extras",
                    action: "open_annotation_popover".to_owned(),
                    payload: Some(encoded),
                });
                true
            }
            UnfocusedSelectionAction::SendToBtw => {
                // P1-04 / P2-4: unify on `ACTION_DOMAIN_AUXILIARY / ACTION_ENQUEUE_BTW_SELECTION`
                // with full `BtwSelectionPayload` and ZERO redundant `OpenRightRoute`. Strictly
                // require structured `anchor`/`focus` endpoints—never guess `unwrap_or(0)` or
                // fall back to the last message when real endpoints are missing.
                let Some(structured) = self.build_structured_selection_payload(&cx.store, &sel)
                else {
                    Self::show_transcript_toast(
                        &cx.store,
                        ToastTone::Warning,
                        "请先在对话消息中选择要送入 /btw 解释的文本",
                    );
                    return false;
                };
                let (row_key, start_utf16, end_utf16, excerpt) = (
                    structured.row_key,
                    structured.start_utf16 as usize,
                    structured.end_utf16 as usize,
                    structured.selected_text,
                );
                let Some(btw_payload) = build_btw_selection_payload_for_row(
                    &cx.store,
                    &row_key,
                    start_utf16,
                    end_utf16,
                    excerpt,
                ) else {
                    Self::show_transcript_toast(
                        &cx.store,
                        ToastTone::Warning,
                        "当前选区无法送入 /btw，请重新选择文本",
                    );
                    return false;
                };
                let Some(encoded) = btw_payload.encode() else {
                    return false;
                };
                cx.dispatch(UiIntent::Custom {
                    domain: ACTION_DOMAIN_AUXILIARY,
                    action: ACTION_ENQUEUE_BTW_SELECTION.to_owned(),
                    payload: Some(encoded),
                });
                true
            }
        }
    }

    fn cancel_active_reveal_only(&self, ui: &UiStore) {
        let mut slot = self.active_reveal.borrow_mut();
        let cancelled_req_id = slot.as_ref().map(|h| h.request_id);
        if let Some(ref handle) = *slot
            && let Some(ann) = self.mounted_annotations.borrow().get(&handle.row_key)
        {
            ann.cancel_reveal();
        }
        cancel_and_release_reveal(ui, &mut slot);
        if let Some(req_id) = cancelled_req_id
            && ui
                .signals
                .pending_reveal_annotation
                .get_untracked()
                .is_some_and(|r| r.request_id == req_id)
        {
            ui.signals.pending_reveal_annotation.set(None);
        }
    }

    pub fn cancel_active_reveal(&self, ui: &UiStore) {
        // N06: manual scroll, drag, jump-to-bottom, or new reveal cancels BOTH the active reveal
        // handle AND any cross-page `pending_focus_locate` search so late older pages never hijack
        // the user's current viewport position.
        *self.pending_focus_locate.borrow_mut() = None;
        self.cancel_active_reveal_only(ui);
    }

    /// Handles `transcript / jump_tool_item` (`payload = "<thread_id>|<tool_item_id>"`, `P1-12`).
    pub fn handle_jump_tool_item(
        &self,
        cx: &FeatureCtx,
        ui: &UiStore,
        payload: Option<&str>,
    ) -> bool {
        let Some(raw) = payload.map(str::trim).filter(|s| !s.is_empty()) else {
            Self::show_transcript_toast(ui, ToastTone::Warning, "无法定位工具卡片：目标参数为空");
            return true;
        };
        let (requested_tid, tool_item_id) = match raw.split_once('|') {
            Some((tid, item)) => (tid.trim(), item.trim()),
            None => ("", raw),
        };
        if tool_item_id.is_empty() {
            Self::show_transcript_toast(ui, ToastTone::Warning, "无法定位工具卡片：缺少条目 ID");
            return true;
        }
        let Some((active_origin, active_tid)) = active_origin_and_thread_from_model(ui) else {
            Self::show_transcript_toast(ui, ToastTone::Warning, "当前未打开会话，无法定位原工具卡");
            return true;
        };
        if !requested_tid.is_empty() && requested_tid != active_tid {
            Self::show_transcript_toast(ui, ToastTone::Warning, "目标工具卡不属于当前活动会话");
            return true;
        }

        let (is_resident, has_older) = {
            let model = ui.model.borrow();
            match lookup_thread_ref(&model, &active_origin, &active_tid) {
                Some(t) => (
                    t.find_transcript_item_index(tool_item_id).is_some(),
                    t.has_more_history(),
                ),
                None => (false, false),
            }
        };
        if !is_resident && !has_older {
            Self::show_transcript_toast(ui, ToastTone::Warning, "当前会话中未找到对应的工具卡片");
            return true;
        }

        let host_id = match active_origin {
            Origin::Local => None,
            Origin::Remote { host } => Some(host),
        };
        let req = RevealAnnotationRequest {
            request_id: ui.next_reveal_request_id(),
            host_id,
            thread_id: active_tid,
            item_id: tool_item_id.to_owned(),
            annotation_id: format!("tool-jump:{tool_item_id}"),
        };
        ui.signals.pending_reveal_annotation.set(Some(req.clone()));
        let jumped = self.start_reveal_request_once(cx, &req);
        if !jumped && !is_resident && self.active_reveal.borrow().is_some() {
            Self::show_transcript_toast(
                ui,
                ToastTone::Info,
                "原工具卡位于更早历史中，正在加载并定位…",
            );
        }
        true
    }

    /// Handles `composer / focus_locate` & `transcript / focus_locate` (`P1-12`, `P2-3`).
    pub fn handle_focus_locate(
        &self,
        cx: &FeatureCtx,
        ui: &UiStore,
        payload: Option<&str>,
    ) -> bool {
        let Some(needle) = payload.map(str::trim).filter(|s| !s.is_empty()) else {
            Self::show_transcript_toast(ui, ToastTone::Warning, "未提供可定位的目标关键词");
            return true;
        };

        let (found_in_transcript, found_in_draft, older_history_target) = {
            let model = ui.model.borrow();
            let active_pair = active_origin_and_thread_from_model_ref(&model);
            let needle_lower = needle.to_ascii_lowercase();
            let mut transcript_hit = None;
            let mut older_target = None;
            if let Some((origin, tid)) = active_pair
                && let Some(thread) = lookup_thread_ref(&model, &origin, &tid)
            {
                if let Some((item_id, raw_range)) =
                    find_focus_locate_hit(&thread.transcript, needle)
                {
                    transcript_hit = Some((origin, tid, item_id, raw_range));
                } else if thread.has_more_history() {
                    older_target = Some((origin, tid, thread.earliest_loaded_seq));
                }
            }
            let owner = model.active_composer_draft_key();
            let draft_text = model.draft_for(owner.as_deref());
            let draft_hit = draft_text.contains(needle)
                || draft_text.to_ascii_lowercase().contains(&needle_lower);
            (transcript_hit, draft_hit, older_target)
        };

        if let Some((origin, tid, item_id, raw_range)) = found_in_transcript {
            *self.pending_focus_locate.borrow_mut() = None;
            let host_id = match origin {
                Origin::Local => None,
                Origin::Remote { host } => Some(host),
            };
            let req = RevealAnnotationRequest {
                request_id: ui.next_reveal_request_id(),
                host_id,
                thread_id: tid,
                item_id: item_id.clone(),
                annotation_id: format_focus_locate_annotation_id(&item_id, raw_range),
            };
            ui.signals.pending_reveal_annotation.set(Some(req.clone()));
            let _ = self.start_reveal_request_once(cx, &req);
            Self::show_transcript_toast(ui, ToastTone::Info, format!("已在对话流中定位：{needle}"));
            return true;
        }

        if found_in_draft {
            *self.pending_focus_locate.borrow_mut() = None;
            let _ = cx
                .ports
                .focus_consumers
                .focus_region(ShellFocusRegion::Composer);
            Self::show_transcript_toast(
                ui,
                ToastTone::Info,
                format!("已定位到当前草稿中的 {needle}"),
            );
            return true;
        }

        if let Some((origin, tid, last_cursor)) = older_history_target {
            *self.pending_focus_locate.borrow_mut() = Some(PendingFocusLocate {
                origin,
                thread_id: tid,
                needle: needle.to_owned(),
                pages_loaded: 1,
                last_cursor,
            });
            let dispatched = self.request_load_older_for_active_thread(cx).is_some();
            if dispatched {
                Self::bump(self.pagination_rev);
            }
            if self.pending_focus_locate.borrow().is_some() {
                Self::show_transcript_toast(
                    ui,
                    ToastTone::Info,
                    format!("已加载内容中未找到 “{needle}”，正在加载更早历史并继续定位…"),
                );
            }
            return true;
        }

        *self.pending_focus_locate.borrow_mut() = None;
        let has_active_thread = active_origin_and_thread_from_model(ui).is_some();
        Self::show_transcript_toast(
            ui,
            ToastTone::Warning,
            if has_active_thread {
                format!("已加载全部历史消息，仍未在当前会话或草稿中找到 “{needle}”")
            } else {
                format!("未在当前会话或草稿中找到 “{needle}”")
            },
        );
        true
    }

    /// Re-evaluates a pending `focus_locate` history search after new pages arrive (`P2-3`).
    pub fn resume_pending_focus_locate_if_matching(
        &self,
        cx: &FeatureCtx,
        is_older_page_reply: bool,
    ) -> bool {
        let Some(pending) = self.pending_focus_locate.borrow().clone() else {
            return false;
        };
        let active_pair = active_origin_and_thread_from_model(&cx.store);
        if active_pair != Some((pending.origin.clone(), pending.thread_id.clone())) {
            return false;
        }

        let (matched_item, has_older, earliest_seq) = {
            let model = cx.store.model.borrow();
            match lookup_thread_ref(&model, &pending.origin, &pending.thread_id) {
                Some(t) => (
                    find_focus_locate_hit(&t.transcript, &pending.needle),
                    t.has_more_history(),
                    t.earliest_loaded_seq,
                ),
                None => (None, false, None),
            }
        };

        if let Some((item_id, raw_range)) = matched_item {
            *self.pending_focus_locate.borrow_mut() = None;
            let host_id = match pending.origin {
                Origin::Local => None,
                Origin::Remote { host } => Some(host),
            };
            let req = RevealAnnotationRequest {
                request_id: cx.store.next_reveal_request_id(),
                host_id,
                thread_id: pending.thread_id,
                item_id: item_id.clone(),
                annotation_id: format_focus_locate_annotation_id(&item_id, raw_range),
            };
            cx.store
                .signals
                .pending_reveal_annotation
                .set(Some(req.clone()));
            let _ = self.start_reveal_request_once(cx, &req);
            Self::show_transcript_toast(
                &cx.store,
                ToastTone::Info,
                format!("已在对话流中定位：{}", pending.needle),
            );
            return true;
        }

        if !is_older_page_reply {
            return false;
        }

        if !has_older {
            *self.pending_focus_locate.borrow_mut() = None;
            Self::show_transcript_toast(
                &cx.store,
                ToastTone::Warning,
                format!(
                    "已加载全部历史消息，仍未在当前会话或草稿中找到 “{}”",
                    pending.needle
                ),
            );
            return false;
        }

        let cursor_advanced =
            earliest_seq.is_some_and(|cur| pending.last_cursor.is_none_or(|prev| cur < prev));
        if pending.pages_loaded >= MAX_FOCUS_LOCATE_PAGE_STEPS || !cursor_advanced {
            *self.pending_focus_locate.borrow_mut() = None;
            Self::show_transcript_toast(
                &cx.store,
                ToastTone::Warning,
                format!("历史补页已停止，未在当前会话中找到 “{}”", pending.needle),
            );
            return false;
        }

        if let Some(ref mut slot) = *self.pending_focus_locate.borrow_mut() {
            slot.pages_loaded = slot.pages_loaded.saturating_add(1);
            slot.last_cursor = earliest_seq;
        }
        if self.request_load_older_for_active_thread(cx).is_some() {
            Self::bump(self.pagination_rev);
            return true;
        }
        false
    }

    /// Reentrancy-safe wrapper dispatching an upward (`Older`) page request after releasing
    /// `self.pagination.borrow_mut()`, so synchronous `PageOutcomeKind::Failed` callbacks never
    /// collide with an active `RefCell` borrow (`B02`).
    pub fn request_load_older_for_active_thread(
        &self,
        cx: &FeatureCtx,
    ) -> Option<TranscriptPageKind> {
        let (kind, intent) = {
            let mut pag = self.pagination.borrow_mut();
            prepare_load_older_for_active_thread(&cx.store, &mut pag)?
        };
        if let Some(intent) = intent {
            cx.dispatch(intent);
        }
        Some(kind)
    }

    /// Reentrancy-safe wrapper dispatching a downward (`Newer`) page request after releasing
    /// `self.pagination.borrow_mut()` (`B02`).
    pub fn request_load_newer_for_active_thread(
        &self,
        cx: &FeatureCtx,
    ) -> Option<TranscriptPageKind> {
        let (kind, intent) = {
            let mut pag = self.pagination.borrow_mut();
            prepare_load_newer_for_active_thread(&cx.store, &mut pag)?
        };
        if let Some(intent) = intent {
            cx.dispatch(intent);
        }
        Some(kind)
    }

    /// Single idempotent reveal start entry shared by the intent handler and reactive Effect 2
    /// (`P1-6`): deduplicates by `request_id` so the same reveal request is NEVER started twice.
    pub fn start_reveal_request_once(
        &self,
        cx: &FeatureCtx,
        req: &RevealAnnotationRequest,
    ) -> bool {
        if req.request_id != 0 && self.last_seen_reveal_req_id.get() == req.request_id {
            return false;
        }
        self.start_reveal_request(cx, req)
    }

    pub fn start_reveal_request(&self, cx: &FeatureCtx, req: &RevealAnnotationRequest) -> bool {
        if req.request_id != 0 {
            self.last_seen_reveal_req_id.set(req.request_id);
        }
        // Release any previous reveal protection before arming the new target.
        self.cancel_active_reveal(&cx.store);

        let (handle, is_resident, follow_intent) = {
            let mut pag = self.pagination.borrow_mut();
            prepare_reveal_request(&cx.store, &mut pag, req, self.reveal_cancelled)
        };
        let target_row_key = handle.row_key.clone();
        *self.active_reveal.borrow_mut() = Some(handle);
        Self::bump(self.pagination_rev);

        // Dispatch AFTER releasing `pagination` and arming `active_reveal` so a synchronous
        // `PageOutcomeKind::Failed` cleanly clears both without `RefCell` reentrancy (`B02`).
        if let Some(intent) = follow_intent {
            cx.dispatch(intent);
        }

        if is_resident {
            self.scroll_to_resident_item(cx, &target_row_key);
        }
        is_resident
    }

    /// Re-evaluates a pending `active_reveal` after `ThreadSelected`, `ThreadTailPageLoaded`,
    /// `OlderTranscriptPageLoaded`, `RemoteThreadOpened`, or `RemoteThreadResynced` (`P1-6`).
    ///
    /// - If the target thread is now active and the item is resident -> expands enclosing groups
    ///   and scrolls to the item (with intra-row offset).
    /// - If the target thread is now active but the item is still in older history -> dispatches
    ///   older history page load under `PageConsumer::Transcript`.
    pub fn resume_pending_reveal_if_matching(&self, cx: &FeatureCtx) -> bool {
        let Some(handle) = self
            .active_reveal
            .borrow()
            .as_ref()
            .filter(|r| !r.is_cancelled())
            .cloned()
        else {
            return false;
        };

        let active_pair = {
            let model = cx.store.model.borrow();
            if let Some(r) = model.active_remote_thread.as_ref() {
                Some((
                    Origin::Remote {
                        host: r.host_id.clone(),
                    },
                    r.summary.thread_id.clone(),
                ))
            } else {
                model
                    .active_thread_id
                    .as_ref()
                    .map(|tid| (Origin::Local, tid.clone()))
            }
        };
        if active_pair != Some((handle.row_key.origin.clone(), handle.row_key.thread.clone())) {
            return false;
        }

        let (is_resident, has_older) = {
            let model = cx.store.model.borrow();
            match lookup_thread_ref(&model, &handle.row_key.origin, &handle.row_key.thread) {
                Some(t) => (
                    t.find_transcript_item_index(&handle.row_key.item).is_some(),
                    t.has_more_history(),
                ),
                None => (false, false),
            }
        };

        if is_resident {
            return self.scroll_to_resident_item(cx, &handle.row_key);
        }

        if has_older {
            if self.request_load_older_for_active_thread(cx).is_some() {
                Self::bump(self.pagination_rev);
                return true;
            }
            return false;
        }

        // P2-3: history is completely exhausted and target is still missing -> release stale
        // `pending_reveal_annotation` / `active_reveal` protection and show a clear terminal toast.
        let ann_id = handle.annotation_id;
        self.cancel_active_reveal(&cx.store);
        let msg = if ann_id.starts_with("tool-jump:") {
            "已加载全部历史消息，仍未找到对应的工具卡片"
        } else if ann_id.starts_with("focus-locate:") {
            "已加载全部历史消息，仍未找到目标定位条目"
        } else {
            "已加载全部历史消息，仍未找到对应的目标消息"
        };
        Self::show_transcript_toast(&cx.store, ToastTone::Warning, msg);
        false
    }

    pub fn scroll_to_resident_item(&self, cx: &FeatureCtx, target_key: &RowKey) -> bool {
        let Some((display_ix, turn_key, group_key, intra_offset)) = ({
            let model = cx.store.model.borrow();
            let thread = lookup_thread_ref(&model, &target_key.origin, &target_key.thread)
                .or_else(|| model.active_display_thread());
            thread.and_then(|t| {
                if t.id != target_key.thread {
                    return None;
                }
                let raw_ix = t.find_transcript_item_index(&target_key.item)?;
                let proj = build_transcript_display_projection(&t.transcript);
                let (disp_ix, tk, gk) = proj.enclosing_groups_for_transcript_index(raw_ix)?;
                let offset = estimate_intra_row_offset_for_display_row(&proj, disp_ix, raw_ix);
                Some((disp_ix, tk, gk, offset))
            })
        }) else {
            return false;
        };

        let mut expanded_any = false;
        if let Some(tk) = turn_key {
            let key = turn_process_state_key(&target_key.thread, &tk);
            if self.expanded_turn_processes.borrow_mut().insert(key) {
                expanded_any = true;
            }
        }
        if let Some(gk) = group_key {
            let key = tool_group_state_key(&target_key.thread, &gk);
            if self.expanded_tool_groups.borrow_mut().insert(key) {
                expanded_any = true;
            }
        }
        if expanded_any {
            Self::bump(self.expand_rev);
        }

        if let Some(el) = *self.list_ref.borrow()
            && try_os().is_some()
        {
            el.scroll_to_index(display_ix as u32, percentage(0.25), px(intra_offset), true);
        }

        let mounted_ann = self.mounted_annotations.borrow().get(target_key).cloned();
        let active_handle = self
            .active_reveal
            .borrow()
            .as_ref()
            .filter(|r| !r.is_cancelled() && r.row_key == *target_key)
            .cloned();
        if let (Some(ann), Some(handle)) = (mounted_ann, active_handle) {
            let is_row_level_jump = handle.annotation_id.starts_with("prompt-anchor:")
                || handle.annotation_id.starts_with("tool-jump:")
                || (handle.annotation_id.starts_with("focus-locate:")
                    && parse_focus_locate_raw_range(&handle.annotation_id, &target_key.item)
                        .is_none());
            let precise_range = if is_row_level_jump {
                Some(TextViewRange::new(0, 0))
            } else {
                resolve_precise_reveal_range_for_row(
                    &cx.store,
                    target_key,
                    self.lookup_source_map(&cx.store, target_key).as_deref(),
                    &handle.annotation_id,
                )
            };
            if let Some(range) = precise_range {
                self.reveal_mount_trigger_count
                    .set(self.reveal_mount_trigger_count.get().saturating_add(1));
                if try_os().is_some() {
                    ann.reveal_precise(range, handle.request_id);
                }
            }
        }

        true
    }

    pub fn release_all_protections_for_thread(&self, ui: &UiStore, origin: &Origin, thread: &str) {
        let should_cancel_reveal = self
            .active_reveal
            .borrow()
            .as_ref()
            .is_some_and(|r| &r.row_key.origin == origin && r.row_key.thread == thread);
        if should_cancel_reveal {
            self.cancel_active_reveal(ui);
        }
        let matching_keys: Vec<RowKey> = self
            .mounted_annotations
            .borrow()
            .keys()
            .filter(|k| &k.origin == origin && k.thread == thread)
            .cloned()
            .collect();
        let mut rows = ui.rows.borrow_mut();
        for key in matching_keys {
            rows.unprotect_row(&key);
        }
    }

    pub fn jump_to_bottom(&self, cx: &FeatureCtx) {
        self.cancel_active_reveal(&cx.store);

        let reload_remote = cx
            .store
            .model
            .borrow()
            .active_remote_thread
            .as_ref()
            .filter(|r| r.thread.has_newer_history)
            .map(|r| {
                (
                    r.host_id.clone(),
                    r.shared_workspace_id.clone(),
                    r.summary.thread_id.clone(),
                )
            });
        if let Some((host_id, shared_workspace_id, thread_id)) = reload_remote {
            self.pagination.borrow_mut().reset_for_thread_switch();
            cx.dispatch(UiIntent::SelectThread {
                host_id: Some(host_id),
                shared_workspace_id: Some(shared_workspace_id),
                thread_id,
                target_seq: None,
            });
            Self::bump(self.pagination_rev);
            return;
        }

        let reload_local = {
            let model = cx.store.model.borrow();
            model
                .active_thread()
                .filter(|t| {
                    t.has_newer_history
                        && !workbench_core::model::WorkbenchStore::is_optimistic_thread_id(&t.id)
                })
                .map(|t| t.id.clone())
        };
        if let Some(thread_id) = reload_local {
            self.pagination.borrow_mut().reset_for_thread_switch();
            cx.dispatch(UiIntent::SelectThread {
                host_id: None,
                shared_workspace_id: None,
                thread_id,
                target_seq: None,
            });
            Self::bump(self.pagination_rev);
            return;
        }

        {
            let mut pag = self.pagination.borrow_mut();
            pag.scroll_anchor = workbench_core::model::ScrollAnchorState::AtBottom;
            pag.detached_updates.clear();
            pag.viewport.is_at_bottom = true;
        }
        if let Some(el) = *self.list_ref.borrow()
            && try_os().is_some()
        {
            el.scroll_to_end(true);
        }
        Self::bump(self.pagination_rev);
        Self::bump(self.viewport_rev);
    }

    pub fn visible_watchdog_alerts(&self, ui: &UiStore) -> Vec<WatchdogAlertEntry> {
        let ignored = self.ignored_watchdog_alerts.borrow();
        let active_local_id = ui.signals.active_thread.get_untracked().local_thread_id;
        let all = ui.watchdog_alerts.borrow();
        all.iter()
            .filter(|alert| {
                let key = (
                    alert.thread_id.clone(),
                    std::mem::discriminant(&alert.phase),
                );
                if ignored.contains(&key) {
                    return false;
                }
                match active_local_id.as_deref() {
                    Some(tid) => {
                        alert.thread_id == tid || alert.parent_thread_id.as_deref() == Some(tid)
                    }
                    None => true,
                }
            })
            .cloned()
            .collect()
    }

    fn record_landed_page_outcome(
        &self,
        host_id: Option<String>,
        thread_id: String,
        direction: PageDirection,
        earliest_seq: Option<i64>,
        latest_seq: Option<i64>,
        items_count: usize,
    ) {
        let mut q = self.recent_landed_page_outcomes.borrow_mut();
        if q.len() >= 32 {
            let _ = q.pop_front();
        }
        q.push_back((
            host_id,
            thread_id,
            direction,
            earliest_seq,
            latest_seq,
            items_count,
        ));
    }

    fn consume_landed_page_outcome(
        &self,
        host_id: Option<&str>,
        thread_id: &str,
        direction: PageDirection,
        earliest_seq: Option<i64>,
        latest_seq: Option<i64>,
        items_count: usize,
    ) -> bool {
        let mut q = self.recent_landed_page_outcomes.borrow_mut();
        if let Some(pos) = q.iter().position(|(h, t, dir, es, ls, cnt)| {
            h.as_deref() == host_id
                && t == thread_id
                && *dir == direction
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

    fn record_failed_page_outcome(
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

    fn prune_expired_failed_page_outcomes(&self) {
        let now = Instant::now();
        self.recent_failed_page_outcomes.borrow_mut().retain(|e| {
            now.saturating_duration_since(e.recorded_at) <= RECENT_FAILED_PAGE_OUTCOME_TTL
        });
    }

    fn consume_failed_page_outcome_for_core_error(&self, operation: &str, message: &str) -> bool {
        let (base_op, target_arg) = parse_error_operation_and_target(operation);
        let explicit_target = target_arg.map(str::trim).filter(|s| !s.is_empty());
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
            match (is_remote, explicit_target) {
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

    /// Consumes authoritative [`PageOutcomeNotice`] broadcasts from `ui.page_outcomes` (`B01`/`B02`).
    ///
    /// Strictly ignores `PageConsumer::LibraryInspector` notices for `207` pagination state, while
    /// recording every failed notice so the trailing untargeted `CoreEvent::Error` observer in the
    /// same reducer frame never misattributes an inspector or background-thread error to the active
    /// transcript stream.
    pub fn handle_page_outcome(&self, ui: &UiStore, notice: &PageOutcomeNotice) {
        match &notice.outcome {
            PageOutcomeKind::Landed {
                items_count,
                earliest_seq,
                latest_seq,
                ..
            } => {
                if notice.consumer != PageConsumer::Transcript {
                    return;
                }
                self.record_landed_page_outcome(
                    notice.host_id.clone(),
                    notice.thread_id.clone(),
                    notice.direction,
                    *earliest_seq,
                    *latest_seq,
                    *items_count,
                );
            }
            PageOutcomeKind::Failed { reason } => {
                self.record_failed_page_outcome(
                    notice.host_id.clone(),
                    notice.thread_id.clone(),
                    notice.direction,
                    reason.clone(),
                );
                if notice.consumer != PageConsumer::Transcript {
                    return;
                }
                self.clear_failed_pagination_for_target(
                    ui,
                    notice.host_id.as_deref(),
                    &notice.thread_id,
                    notice.direction,
                    reason,
                );
            }
        }
    }

    fn clear_failed_pagination_for_target(
        &self,
        ui: &UiStore,
        host_id: Option<&str>,
        thread_id: &str,
        direction: PageDirection,
        reason: &str,
    ) {
        // D06 + F07: check coordinator activity with cursor precision (including
        // `remote_queued_pages` and local `is_generation_valid`) so superseded old-cursor failures
        // preserve active waits while a genuine failure of our own cursor is NEVER masked by an
        // unrelated cursor in the coordinator!
        let coord = ui.page_coordinator.borrow();
        let has_any_active_for_dir =
            coord_has_active_transcript_page(&coord, host_id, thread_id, direction);
        let cursor_still_active = |cursor: Option<i64>, dir: PageDirection| -> bool {
            match cursor {
                Some(c) => coord_has_active_transcript_cursor(&coord, host_id, thread_id, dir, c),
                None => has_any_active_for_dir,
            }
        };

        let target_origin = match host_id {
            Some(h) => Origin::Remote { host: h.to_owned() },
            None => Origin::Local,
        };
        let remote_draft_key = host_id.map(|h| WorkbenchStore::remote_draft_key(h, thread_id));
        let matches_pag_key = |key: &str| -> bool {
            match remote_draft_key.as_deref() {
                Some(dk) => key == dk || key == thread_id,
                None => key == thread_id,
            }
        };

        let (cleared_pag, reveal_still_active) = {
            let mut pag = self.pagination.borrow_mut();
            let mut cleared = false;
            let older_cursor_snapshot = pag.pending_older_cursor;
            let reveal_active = cursor_still_active(older_cursor_snapshot, PageDirection::Older);
            match direction {
                PageDirection::Older => {
                    if pag
                        .pending_older
                        .as_ref()
                        .is_some_and(|p| matches_pag_key(&p.thread_key))
                        && !cursor_still_active(pag.pending_older_cursor, PageDirection::Older)
                    {
                        pag.pending_older = None;
                        pag.pending_older_cursor = None;
                        cleared = true;
                    }
                    if pag
                        .pending_until_seq
                        .as_ref()
                        .is_some_and(|(t, _)| matches_pag_key(t))
                        && !cursor_still_active(pag.pending_until_seq_cursor, PageDirection::Older)
                    {
                        pag.pending_until_seq = None;
                        pag.pending_until_seq_cursor = None;
                        cleared = true;
                    }
                }
                PageDirection::Newer => {
                    if pag
                        .pending_newer_thread_key
                        .as_deref()
                        .is_some_and(matches_pag_key)
                        && !cursor_still_active(pag.pending_newer_cursor, PageDirection::Newer)
                    {
                        pag.pending_newer_thread_key = None;
                        pag.pending_newer_cursor = None;
                        cleared = true;
                    }
                }
            }
            (cleared, reveal_active)
        };

        let focus_should_clear = direction == PageDirection::Older
            && self
                .pending_focus_locate
                .borrow()
                .as_ref()
                .is_some_and(|p| {
                    p.origin == target_origin
                        && p.thread_id == thread_id
                        && !cursor_still_active(p.last_cursor, PageDirection::Older)
                });
        drop(coord);

        let detail = reason.trim();
        let mut toast_shown = false;

        if direction == PageDirection::Older {
            // Clear pending cross-page focus locate ONLY for this exact `(origin, thread)` when
            // its own requested cursor is no longer active in `PageCoordinatorState`.
            if focus_should_clear
                && let Some(failed_focus) = self.pending_focus_locate.borrow_mut().take()
            {
                let msg = if detail.is_empty() {
                    format!("加载更早历史失败，无法继续定位 “{}”", failed_focus.needle)
                } else {
                    format!(
                        "加载更早历史失败（{detail}），无法继续定位 “{}”",
                        failed_focus.needle
                    )
                };
                Self::show_transcript_toast(ui, ToastTone::Warning, msg);
                toast_shown = true;
            }

            // Clear active reveal ONLY when it targets this exact `(origin, thread)` and no active
            // coordinator request remains for its older-history load.
            let reveal_ann_id = (!reveal_still_active)
                .then(|| {
                    self.active_reveal
                        .borrow()
                        .as_ref()
                        .filter(|r| {
                            !r.is_cancelled()
                                && r.row_key.origin == target_origin
                                && r.row_key.thread == thread_id
                        })
                        .map(|r| r.annotation_id.clone())
                })
                .flatten();
            if let Some(ann_id) = reveal_ann_id {
                self.cancel_active_reveal_only(ui);
                let target_desc = if ann_id.starts_with("tool-jump:") {
                    "无法定位工具调用"
                } else {
                    "无法定位目标消息"
                };
                let msg = if detail.is_empty() {
                    format!("历史补页失败，{target_desc}")
                } else {
                    format!("历史补页失败（{detail}），{target_desc}")
                };
                Self::show_transcript_toast(ui, ToastTone::Warning, msg);
                toast_shown = true;
            }
        }

        if cleared_pag {
            if !toast_shown {
                let dir_label = match direction {
                    PageDirection::Older => "加载更早历史失败",
                    PageDirection::Newer => "加载较新历史失败",
                };
                let msg = if detail.is_empty() {
                    format!("{dir_label}，请重试")
                } else {
                    format!("{dir_label}（{detail}），请重试")
                };
                Self::show_transcript_toast(ui, ToastTone::Warning, msg);
            }
            Self::bump(self.pagination_rev);
        }
    }

    pub fn handle_core_event(&self, cx: &FeatureCtx, ui: &UiStore, event: &CoreEvent) {
        self.prune_expired_failed_page_outcomes();
        match event {
            CoreEvent::OlderTranscriptPageLoaded(page) => {
                // B01: trust authoritative `PageOutcomeKind::Landed` from `ui.page_outcomes` first
                // so concurrent promotion of queued sibling threads into `older_in_flight` never
                // falsely rejects a landed Transcript page; fall back to heuristic guard only for
                // direct event-observer unit tests without reducer.
                let confirmed_by_bus = self.consume_landed_page_outcome(
                    None,
                    &page.thread_id,
                    PageDirection::Older,
                    page.earliest_seq,
                    page.latest_seq,
                    page.items.len(),
                );
                if !confirmed_by_bus
                    && !is_accepted_local_transcript_page(ui, page, PageDirection::Older)
                {
                    return;
                }
                let tid = page.thread_id.clone();
                let is_active_local = {
                    let model = ui.model.borrow();
                    model.active_remote_thread.is_none()
                        && (model.active_thread_id.as_deref() == Some(tid.as_str())
                            || model
                                .viewing_archived_thread
                                .as_ref()
                                .is_some_and(|t| t.id == tid))
                };
                if !is_active_local {
                    return;
                }
                {
                    let mut pag = self.pagination.borrow_mut();
                    if pag
                        .pending_older
                        .as_ref()
                        .is_some_and(|p| p.thread_key == tid)
                    {
                        pag.pending_older = None;
                        pag.pending_older_cursor = None;
                    }
                    if pag
                        .pending_until_seq
                        .as_ref()
                        .is_some_and(|(t, _)| t == &tid)
                    {
                        pag.pending_until_seq = None;
                        pag.pending_until_seq_cursor = None;
                    }
                }
                // Migrate expanded tool groups & turn processes after prepend.
                if let Some(items) = ui
                    .model
                    .borrow()
                    .threads
                    .iter()
                    .find(|t| t.id == tid)
                    .map(|t| t.transcript.clone())
                {
                    let proj = build_transcript_display_projection(&items);
                    migrate_expanded_tool_groups_for_prepend(
                        &mut self.expanded_tool_groups.borrow_mut(),
                        &tid,
                        &items,
                        &proj.rows,
                    );
                    migrate_expanded_turn_processes_for_prepend(
                        &mut self.expanded_turn_processes.borrow_mut(),
                        &tid,
                        &items,
                        &proj.rows,
                    );
                }
                Self::bump(self.projection_rev);
                Self::bump(self.pagination_rev);
                Self::bump(self.thread_meta_rev);

                let _ = self.resume_pending_reveal_if_matching(cx);
                let _ = self.resume_pending_focus_locate_if_matching(cx, true);
            }
            CoreEvent::NewerTranscriptPageLoaded(page) => {
                // B01: trust authoritative `PageOutcomeKind::Landed` from `ui.page_outcomes` first;
                // fall back to heuristic guard only for direct event-observer unit tests.
                let confirmed_by_bus = self.consume_landed_page_outcome(
                    None,
                    &page.thread_id,
                    PageDirection::Newer,
                    page.earliest_seq,
                    page.latest_seq,
                    page.items.len(),
                );
                if !confirmed_by_bus
                    && !is_accepted_local_transcript_page(ui, page, PageDirection::Newer)
                {
                    return;
                }
                let tid = page.thread_id.clone();
                let is_active_local = {
                    let model = ui.model.borrow();
                    model.active_remote_thread.is_none()
                        && (model.active_thread_id.as_deref() == Some(tid.as_str())
                            || model
                                .viewing_archived_thread
                                .as_ref()
                                .is_some_and(|t| t.id == tid))
                };
                if !is_active_local {
                    return;
                }
                {
                    let mut pag = self.pagination.borrow_mut();
                    if pag.pending_newer_thread_key.as_deref() == Some(tid.as_str()) {
                        pag.pending_newer_thread_key = None;
                        pag.pending_newer_cursor = None;
                    }
                }
                Self::bump(self.projection_rev);
                Self::bump(self.pagination_rev);
                Self::bump(self.thread_meta_rev);
            }
            CoreEvent::RemoteThreadResynced {
                host_id,
                thread_id,
                items,
                reason,
                ..
            } => {
                // E03: detect late abandoned remote page replies that the parent reducer
                // deliberately isolated (no `PageOutcomeKind::Landed` emitted AND the active
                // coordinator slot for `(host_id, thread_id, dir)` is still alive). Never clear
                // live `pending_older`/`pending_newer` or stall `pending_focus_locate` on an
                // isolated late reply!
                let remote_dir = match reason {
                    RemoteResyncReason::OlderHistoryPage { .. } => Some(PageDirection::Older),
                    RemoteResyncReason::NewerHistoryPage { .. } => Some(PageDirection::Newer),
                    RemoteResyncReason::Lagged { .. } | RemoteResyncReason::Reconnected => None,
                };
                let confirmed_by_bus = remote_dir.is_some_and(|dir| {
                    self.consume_landed_page_outcome(
                        Some(host_id.as_str()),
                        thread_id,
                        dir,
                        items.first().map(|i| i.item_seq),
                        items.last().map(|i| i.item_seq),
                        items.len(),
                    )
                });
                let isolated_late_remote_page = remote_dir.is_some_and(|dir| {
                    !confirmed_by_bus
                        && coord_has_active_transcript_page(
                            &ui.page_coordinator.borrow(),
                            Some(host_id.as_str()),
                            thread_id,
                            dir,
                        )
                });

                // P1-3: clear remote bidirectional pagination pending markers using the exact
                // remote draft key & `RemoteResyncReason` so consecutive remote page loads never
                // stall permanently in "loading".
                let draft_key = WorkbenchStore::remote_draft_key(host_id, thread_id);
                let matches_key = |k: &str| k == draft_key || k == thread_id;
                if !isolated_late_remote_page {
                    let mut pag = self.pagination.borrow_mut();
                    match reason {
                        RemoteResyncReason::OlderHistoryPage { .. } => {
                            if pag
                                .pending_older
                                .as_ref()
                                .is_some_and(|p| matches_key(&p.thread_key))
                            {
                                pag.pending_older = None;
                                pag.pending_older_cursor = None;
                            }
                            if pag
                                .pending_until_seq
                                .as_ref()
                                .is_some_and(|(t, _)| matches_key(t))
                            {
                                pag.pending_until_seq = None;
                                pag.pending_until_seq_cursor = None;
                            }
                        }
                        RemoteResyncReason::NewerHistoryPage { .. } => {
                            if pag
                                .pending_newer_thread_key
                                .as_deref()
                                .is_some_and(matches_key)
                            {
                                pag.pending_newer_thread_key = None;
                                pag.pending_newer_cursor = None;
                            }
                        }
                        RemoteResyncReason::Lagged { .. } | RemoteResyncReason::Reconnected => {
                            if pag
                                .pending_older
                                .as_ref()
                                .is_some_and(|p| matches_key(&p.thread_key))
                            {
                                pag.pending_older = None;
                                pag.pending_older_cursor = None;
                            }
                            if pag
                                .pending_newer_thread_key
                                .as_deref()
                                .is_some_and(matches_key)
                            {
                                pag.pending_newer_thread_key = None;
                                pag.pending_newer_cursor = None;
                            }
                            if pag
                                .pending_until_seq
                                .as_ref()
                                .is_some_and(|(t, _)| matches_key(t))
                            {
                                pag.pending_until_seq = None;
                                pag.pending_until_seq_cursor = None;
                            }
                        }
                    }
                }
                if matches!(reason, RemoteResyncReason::OlderHistoryPage { .. })
                    && let Some(items) = ui
                        .model
                        .borrow()
                        .active_remote_thread
                        .as_ref()
                        .filter(|r| r.host_id == *host_id && r.summary.thread_id == *thread_id)
                        .map(|r| r.thread.transcript.clone())
                {
                    let proj = build_transcript_display_projection(&items);
                    migrate_expanded_tool_groups_for_prepend(
                        &mut self.expanded_tool_groups.borrow_mut(),
                        thread_id,
                        &items,
                        &proj.rows,
                    );
                    migrate_expanded_turn_processes_for_prepend(
                        &mut self.expanded_turn_processes.borrow_mut(),
                        thread_id,
                        &items,
                        &proj.rows,
                    );
                }
                Self::bump(self.projection_rev);
                Self::bump(self.banner_rev);
                Self::bump(self.running_footer_rev);
                Self::bump(self.pagination_rev);
                Self::bump(self.thread_meta_rev);

                let _ = self.resume_pending_reveal_if_matching(cx);
                let _ = self.resume_pending_focus_locate_if_matching(
                    cx,
                    matches!(reason, RemoteResyncReason::OlderHistoryPage { .. })
                        && !isolated_late_remote_page,
                );
            }
            CoreEvent::RemoteThreadClosed { host_id, thread_id } => {
                let closing_origin = Origin::Remote {
                    host: host_id.clone(),
                };
                if self
                    .pending_focus_locate
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.origin == closing_origin && p.thread_id == *thread_id)
                {
                    *self.pending_focus_locate.borrow_mut() = None;
                }
                let draft_key = WorkbenchStore::remote_draft_key(host_id, thread_id);
                let matches_key = |k: &str| k == draft_key || k == thread_id;
                {
                    let mut pag = self.pagination.borrow_mut();
                    if pag
                        .pending_older
                        .as_ref()
                        .is_some_and(|p| matches_key(&p.thread_key))
                    {
                        pag.pending_older = None;
                        pag.pending_older_cursor = None;
                    }
                    if pag
                        .pending_newer_thread_key
                        .as_deref()
                        .is_some_and(matches_key)
                    {
                        pag.pending_newer_thread_key = None;
                        pag.pending_newer_cursor = None;
                    }
                    if pag
                        .pending_until_seq
                        .as_ref()
                        .is_some_and(|(t, _)| matches_key(t))
                    {
                        pag.pending_until_seq = None;
                        pag.pending_until_seq_cursor = None;
                    }
                }
                self.release_all_protections_for_thread(
                    ui,
                    &Origin::Remote {
                        host: host_id.clone(),
                    },
                    thread_id,
                );
                Self::bump(self.projection_rev);
                Self::bump(self.banner_rev);
                Self::bump(self.running_footer_rev);
                Self::bump(self.pagination_rev);
                Self::bump(self.thread_meta_rev);
            }
            CoreEvent::ThreadSelected { .. } => {
                // WO-209c / R2-P1-03: cancel inline edit ONLY if committed authoritative
                // `signals.active_thread` genuinely left the edited local thread (never on stale
                // late `ThreadSelected` or same-thread refresh).
                let _ = self.cancel_inline_edit_if_active_target_left(ui);
                Self::bump(self.projection_rev);
                Self::bump(self.banner_rev);
                Self::bump(self.running_footer_rev);
                Self::bump(self.pagination_rev);
                Self::bump(self.thread_meta_rev);

                let _ = self.resume_pending_reveal_if_matching(cx);
                let _ = self.resume_pending_focus_locate_if_matching(cx, false);
            }
            CoreEvent::ThreadCreated { .. } => {
                // WO-209c / R2-P1-03: cancel inline edit ONLY if committed authoritative
                // `signals.active_thread` genuinely switched away to the newly created thread.
                let _ = self.cancel_inline_edit_if_active_target_left(ui);
                Self::bump(self.projection_rev);
                Self::bump(self.banner_rev);
                Self::bump(self.running_footer_rev);
                Self::bump(self.pagination_rev);
                Self::bump(self.thread_meta_rev);
            }
            CoreEvent::RemoteThreadOpened { .. } => {
                // WO-209c / R2-P1-03: background/stale `RemoteThreadOpened` (`accept_active=false`)
                // leaves `signals.active_thread` on the local edited thread and MUST preserve edit.
                let _ = self.cancel_inline_edit_if_active_target_left(ui);
                Self::bump(self.projection_rev);
                Self::bump(self.banner_rev);
                Self::bump(self.running_footer_rev);
                Self::bump(self.pagination_rev);
                Self::bump(self.thread_meta_rev);

                let _ = self.resume_pending_reveal_if_matching(cx);
                let _ = self.resume_pending_focus_locate_if_matching(cx, false);
            }
            CoreEvent::ThreadTailPageLoaded { .. } => {
                Self::bump(self.projection_rev);
                Self::bump(self.banner_rev);
                Self::bump(self.running_footer_rev);
                Self::bump(self.pagination_rev);
                Self::bump(self.thread_meta_rev);

                let _ = self.resume_pending_reveal_if_matching(cx);
                let _ = self.resume_pending_focus_locate_if_matching(cx, false);
            }
            CoreEvent::TranscriptItemAppended { thread_id, item }
            | CoreEvent::TranscriptItemUpserted { thread_id, item } => {
                let is_active = ui
                    .signals
                    .active_thread
                    .get_untracked()
                    .local_thread_id
                    .as_deref()
                    == Some(thread_id.as_str());
                if is_active {
                    let mut pag = self.pagination.borrow_mut();
                    if pag.is_detached_from_bottom() {
                        record_detached_item_update(&mut pag, &item.item);
                        Self::bump(self.pagination_rev);
                    }
                }
                Self::bump(self.projection_rev);
            }
            CoreEvent::InteractionRequested { updated_thread, .. }
            | CoreEvent::InteractionResolved { updated_thread, .. } => {
                let is_active = ui
                    .signals
                    .active_thread
                    .get_untracked()
                    .local_thread_id
                    .as_deref()
                    == Some(updated_thread.id.as_str());
                if is_active {
                    let mut pag = self.pagination.borrow_mut();
                    if pag.is_detached_from_bottom() {
                        pag.detached_updates.record_tail_changed(false);
                    }
                }
                Self::bump(self.running_footer_rev);
                Self::bump(self.pagination_rev);
                Self::bump(self.thread_meta_rev);
                Self::bump(self.projection_rev);
            }
            CoreEvent::RemoteInteractionResolved {
                host_id, thread_id, ..
            } => {
                let active = ui.signals.active_thread.get_untracked();
                let is_active_remote = active.remote_host_id.as_deref() == Some(host_id.as_str())
                    && active.remote_thread_id.as_deref() == Some(thread_id.as_str());
                if is_active_remote {
                    let mut pag = self.pagination.borrow_mut();
                    if pag.is_detached_from_bottom() {
                        pag.detached_updates.record_tail_changed(false);
                    }
                }
                Self::bump(self.running_footer_rev);
                Self::bump(self.pagination_rev);
                Self::bump(self.thread_meta_rev);
                Self::bump(self.projection_rev);
            }
            CoreEvent::RemoteHostPendingInteractionsSynced { .. } => {
                Self::bump(self.running_footer_rev);
                Self::bump(self.pagination_rev);
                Self::bump(self.thread_meta_rev);
                Self::bump(self.projection_rev);
            }
            CoreEvent::StreamTextDelta { thread_id, .. }
            | CoreEvent::ReasoningDelta { thread_id, .. }
            | CoreEvent::ToolOutputDelta { thread_id, .. } => {
                let is_active = ui
                    .signals
                    .active_thread
                    .get_untracked()
                    .local_thread_id
                    .as_deref()
                    == Some(thread_id.as_str());
                if is_active {
                    let mut pag = self.pagination.borrow_mut();
                    if pag.is_detached_from_bottom() {
                        // Streaming deltas on the same message NEVER inflate `new_message_count`.
                        pag.detached_updates.record_tail_changed(false);
                        Self::bump(self.pagination_rev);
                    }
                }
            }
            CoreEvent::RemoteThreadUpdated {
                host_id,
                thread_id,
                update,
                ..
            } => {
                let active = ui.signals.active_thread.get_untracked();
                let is_active_remote = active.remote_host_id.as_deref() == Some(host_id.as_str())
                    && active.remote_thread_id.as_deref() == Some(thread_id.as_str());
                if is_active_remote {
                    let mut pag = self.pagination.borrow_mut();
                    if pag.is_detached_from_bottom() {
                        match update {
                            RemoteThreadViewUpdate::TranscriptItemAppended { item }
                            | RemoteThreadViewUpdate::TranscriptItemUpserted { item } => {
                                record_detached_item_update(&mut pag, &item.item);
                            }
                            RemoteThreadViewUpdate::StreamTextDelta { .. }
                            | RemoteThreadViewUpdate::ReasoningDelta { .. }
                            | RemoteThreadViewUpdate::ToolOutputDelta { .. } => {
                                pag.detached_updates.record_tail_changed(false);
                            }
                            _ => {
                                pag.detached_updates.record_tail_changed(true);
                            }
                        }
                        Self::bump(self.pagination_rev);
                    }
                }
                // P1-5 / §2.4: remote run state & interaction updates refresh footer + volatile
                // metadata; timer ticks (`TurnMetricsUpdated`) refresh ONLY footer & pagination.
                match update {
                    RemoteThreadViewUpdate::ThreadStateUpdated { .. }
                    | RemoteThreadViewUpdate::InteractionRequested { .. }
                    | RemoteThreadViewUpdate::InteractionResolved { .. } => {
                        Self::bump(self.running_footer_rev);
                        Self::bump(self.pagination_rev);
                        Self::bump(self.thread_meta_rev);
                    }
                    RemoteThreadViewUpdate::TurnMetricsUpdated { .. } => {
                        Self::bump(self.running_footer_rev);
                        Self::bump(self.pagination_rev);
                    }
                    RemoteThreadViewUpdate::ThreadTitleUpdated { .. } => {
                        Self::bump(self.thread_meta_rev);
                    }
                    _ => {}
                }
                Self::bump(self.projection_rev);
            }
            CoreEvent::ThreadArchived {
                archived_thread_ids,
                ..
            } => {
                for tid in archived_thread_ids {
                    self.release_all_protections_for_thread(ui, &Origin::Local, tid);
                }
                if self
                    .edit_session
                    .borrow()
                    .as_ref()
                    .is_some_and(|s| archived_thread_ids.contains(&s.thread_id))
                {
                    let _ = self.cancel_inline_edit(ui);
                }
                Self::bump(self.projection_rev);
                Self::bump(self.thread_meta_rev);
            }
            CoreEvent::ThreadUnarchived { .. }
            | CoreEvent::ThreadConfigUpdated { .. }
            | CoreEvent::RemoteThreadConfigUpdated { .. } => {
                Self::bump(self.thread_meta_rev);
                Self::bump(self.projection_rev);
            }
            CoreEvent::WatchdogStatusUpdated { alerts } => {
                let now = Instant::now();
                // Detect recovered notice using the previous ignored set BEFORE pruning it so
                // manually-ignored alerts that disappear do not emit false recovery dividers.
                let recovered = {
                    let prev = self.prev_watchdog_alerts.borrow();
                    let ignored = self.ignored_watchdog_alerts.borrow();
                    detect_watchdog_recovered_notice(&prev, alerts, &ignored, now)
                };

                // P1-4 / P2-5: prune ignored & expanded sets strictly to still-active alerts so
                // future recurrences of `(thread_id, phase)` are NEVER permanently muted.
                self.ignored_watchdog_alerts
                    .borrow_mut()
                    .retain(|(tid, phase_disc)| {
                        alerts.iter().any(|a| {
                            a.thread_id == *tid && std::mem::discriminant(&a.phase) == *phase_disc
                        })
                    });
                self.expanded_watchdog_alerts
                    .borrow_mut()
                    .retain(|tid| alerts.iter().any(|a| a.thread_id == *tid));

                // Clear expired recovered notice or any recovered notice whose thread re-alerted.
                {
                    let mut notice_slot = self.watchdog_recovered_notice.borrow_mut();
                    if let Some(existing) = notice_slot.as_ref()
                        && (existing.is_expired(now)
                            || alerts.iter().any(|a| a.thread_id == existing.thread_id))
                    {
                        *notice_slot = None;
                        if let Some(prev_timer) = self.watchdog_notice_timer.borrow_mut().take() {
                            prev_timer.cancel();
                        }
                    }
                    if let Some(notice) = recovered {
                        *notice_slot = Some(notice);
                        if let Some(prev_timer) = self.watchdog_notice_timer.borrow_mut().take() {
                            prev_timer.cancel();
                        }
                        if try_os().is_some()
                            && let Some(ctrl_rc) = lookup_controller(ui)
                        {
                            let ctrl_weak = Rc::downgrade(&ctrl_rc);
                            let handle = ui.app_owner.run(move || {
                                set_timeout(WATCHDOG_RECOVERED_NOTICE_TTL, move || {
                                    if let Some(c) = ctrl_weak.upgrade() {
                                        let mut slot = c.watchdog_recovered_notice.borrow_mut();
                                        if slot
                                            .as_ref()
                                            .is_some_and(|n| n.is_expired(Instant::now()))
                                        {
                                            *slot = None;
                                            Self::bump(c.watchdog_rev);
                                        }
                                    }
                                })
                            });
                            *self.watchdog_notice_timer.borrow_mut() = Some(handle);
                        }
                    }
                }

                *self.prev_watchdog_alerts.borrow_mut() = alerts.clone();
                Self::bump(self.watchdog_rev);
                Self::bump(self.pagination_rev);
            }
            CoreEvent::DisconnectCheckPending { .. }
            | CoreEvent::DisconnectRetryPrompt { .. }
            | CoreEvent::DisconnectRecoveryResolved { .. } => {
                Self::bump(self.banner_rev);
            }
            CoreEvent::ThreadStateUpdated { .. } => {
                Self::bump(self.running_footer_rev);
                Self::bump(self.pagination_rev);
                Self::bump(self.thread_meta_rev);
            }
            CoreEvent::TurnMetricsUpdated { .. } => {
                // §2.4: periodic elapsed-second ticks refresh ONLY the running footer & floating
                // tail bubble, never triggering unrelated visible-row metadata recomputation.
                Self::bump(self.running_footer_rev);
                Self::bump(self.pagination_rev);
            }
            CoreEvent::Error { operation, message } => {
                // B01: if `ui.page_outcomes` already attributed (or deliberately ignored for
                // `LibraryInspector`) this exact pagination error in the same reducer frame,
                // skip the legacy untargeted fallback so background/inspector errors NEVER touch
                // the active transcript stream!
                if self.consume_failed_page_outcome_for_core_error(operation, message) {
                    return;
                }
                let (base_op, target_arg) = parse_error_operation_and_target(operation);
                let explicit_target = target_arg.map(str::trim).filter(|s| !s.is_empty());
                let is_local_older = matches!(
                    base_op,
                    "LoadOlderTranscriptPage" | "LoadTranscriptUntilSeq"
                );
                let is_local_newer = base_op == "LoadNewerTranscriptPage";
                let is_remote_page = base_op == "LoadRemoteTranscriptPage";
                if is_local_older || is_local_newer || is_remote_page {
                    let (active_local_tid, active_remote_pair) = {
                        let model = ui.model.borrow();
                        if let Some(r) = model.active_remote_thread.as_ref() {
                            (None, Some((r.host_id.clone(), r.summary.thread_id.clone())))
                        } else {
                            let local = model.active_thread_id.clone().or_else(|| {
                                model.viewing_archived_thread.as_ref().map(|t| t.id.clone())
                            });
                            (local, None)
                        }
                    };
                    let matches_local_tid = |tid: &str| -> bool {
                        match explicit_target {
                            Some(arg) => tid == arg,
                            None => active_local_tid.as_deref() == Some(tid),
                        }
                    };
                    let matches_remote_pair = |host: &str, tid: &str| -> bool {
                        match explicit_target {
                            Some(arg) => {
                                if let Some((h, t)) = arg.split_once('/') {
                                    host == h && tid == t
                                } else {
                                    tid == arg
                                }
                            }
                            None => active_remote_pair
                                .as_ref()
                                .is_some_and(|(ah, at)| ah == host && at == tid),
                        }
                    };
                    let matches_pag_key = |key: &str| -> bool {
                        if is_local_older || is_local_newer {
                            matches_local_tid(key)
                        } else if let Some((ref ah, ref at)) = active_remote_pair {
                            if !matches_remote_pair(ah, at) {
                                return false;
                            }
                            let draft_key = WorkbenchStore::remote_draft_key(ah, at);
                            key == draft_key || key == at
                        } else if let Some(arg) = explicit_target
                            && let Some((h, t)) = arg.split_once('/')
                        {
                            let draft_key = WorkbenchStore::remote_draft_key(h, t);
                            key == draft_key || key == t
                        } else {
                            false
                        }
                    };

                    // E03 + F07: if parent `PageCoordinatorState` STILL holds an active,
                    // pending-dispatch, or queued `Transcript` request (including
                    // `remote_queued_pages`) for this target/direction, the parent reducer
                    // deliberately isolated this raw `CoreEvent::Error` (or issued a confirmation
                    // read) and did NOT fail the live request -> skip fallback cleanup completely!
                    let coord_active_for_target = |dir: PageDirection| -> bool {
                        let coord = ui.page_coordinator.borrow();
                        if is_local_older || is_local_newer {
                            let local_tid = explicit_target.or(active_local_tid.as_deref());
                            local_tid.is_some_and(|tid| {
                                coord_has_active_transcript_page(&coord, None, tid, dir)
                            })
                        } else if let Some(arg) = explicit_target
                            && let Some((h, t)) = arg.split_once('/')
                        {
                            coord_has_active_transcript_page(&coord, Some(h), t, dir)
                        } else if let Some((ref ah, ref at)) = active_remote_pair
                            && matches_remote_pair(ah, at)
                        {
                            coord_has_active_transcript_page(
                                &coord,
                                Some(ah.as_str()),
                                at.as_str(),
                                dir,
                            )
                        } else {
                            false
                        }
                    };
                    let older_guarded_by_coord = (is_local_older || is_remote_page)
                        && coord_active_for_target(PageDirection::Older);
                    let newer_guarded_by_coord = (is_local_newer || is_remote_page)
                        && coord_active_for_target(PageDirection::Newer);

                    let mut cleared_pag = false;
                    {
                        let mut pag = self.pagination.borrow_mut();
                        if (is_local_older || is_remote_page) && !older_guarded_by_coord {
                            if pag
                                .pending_older
                                .as_ref()
                                .is_some_and(|p| matches_pag_key(&p.thread_key))
                            {
                                pag.pending_older = None;
                                pag.pending_older_cursor = None;
                                cleared_pag = true;
                            }
                            if pag
                                .pending_until_seq
                                .as_ref()
                                .is_some_and(|(t, _)| matches_pag_key(t))
                            {
                                pag.pending_until_seq = None;
                                pag.pending_until_seq_cursor = None;
                                cleared_pag = true;
                            }
                        }
                        if (is_local_newer || is_remote_page)
                            && !newer_guarded_by_coord
                            && pag
                                .pending_newer_thread_key
                                .as_deref()
                                .is_some_and(matches_pag_key)
                        {
                            pag.pending_newer_thread_key = None;
                            pag.pending_newer_cursor = None;
                            cleared_pag = true;
                        }
                    }

                    // P2-1 / P2-3 / E03: clear failed `tool-jump:` reveal ONLY when the failed page
                    // belongs to that exact `(origin, thread)` and parent coordinator no longer
                    // tracks an active `Older` request for it.
                    let tool_jump_matches = !older_guarded_by_coord
                        && self.active_reveal.borrow().as_ref().is_some_and(|r| {
                            !r.is_cancelled()
                                && r.annotation_id.starts_with("tool-jump:")
                                && match &r.row_key.origin {
                                    Origin::Local => {
                                        is_local_older && matches_local_tid(&r.row_key.thread)
                                    }
                                    Origin::Remote { host } => {
                                        is_remote_page
                                            && matches_remote_pair(host, &r.row_key.thread)
                                    }
                                }
                        });
                    if tool_jump_matches {
                        self.cancel_active_reveal_only(ui);
                        let detail = message.trim();
                        let toast_msg = if detail.is_empty() {
                            "历史补页失败，无法定位工具调用".to_owned()
                        } else {
                            format!("历史补页失败（{detail}），无法定位工具调用")
                        };
                        Self::show_transcript_toast(ui, ToastTone::Warning, toast_msg);
                    }

                    // P2-1 / E03: strictly isolate `pending_focus_locate` by exact `(origin, thread)`
                    // and skip fallback cleanup while parent coordinator still tracks active work.
                    let focus_matches = !older_guarded_by_coord
                        && self
                            .pending_focus_locate
                            .borrow()
                            .as_ref()
                            .is_some_and(|p| match &p.origin {
                                Origin::Local => is_local_older && matches_local_tid(&p.thread_id),
                                Origin::Remote { host } => {
                                    is_remote_page && matches_remote_pair(host, &p.thread_id)
                                }
                            });
                    if focus_matches
                        && let Some(failed_focus) = self.pending_focus_locate.borrow_mut().take()
                    {
                        Self::show_transcript_toast(
                            ui,
                            ToastTone::Warning,
                            format!(
                                "加载更早历史失败（{}），无法继续定位 “{}”",
                                message.trim(),
                                failed_focus.needle
                            ),
                        );
                    }
                    if cleared_pag {
                        Self::bump(self.pagination_rev);
                    }
                }
            }
            _ => {}
        }
    }
}

fn raw_content_fingerprint_for_item(item: &TranscriptItem) -> Option<u64> {
    if !is_annotatable_transcript_item(item) {
        return None;
    }
    let (kind_tag, content) = match item {
        TranscriptItem::UserMessage { content, .. } => (1u8, content.as_str()),
        TranscriptItem::AssistantMessage {
            content,
            is_streaming: false,
            ..
        } => (2u8, content.as_str()),
        _ => return None,
    };
    // Deterministic 64-bit FNV-1a over `(kind_tag, byte_len, content_bytes)` so any mutation
    // to raw Markdown is caught even when `RowSlot` was never allocated (`B07`).
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let prime: u64 = 0x0000_0100_0000_01b3;
    hash ^= u64::from(kind_tag);
    hash = hash.wrapping_mul(prime);
    for b in (content.len() as u64).to_le_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(prime);
    }
    for &b in content.as_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(prime);
    }
    Some(hash)
}

fn is_annotatable_transcript_item(item: &TranscriptItem) -> bool {
    match item {
        TranscriptItem::UserMessage { content, .. } => {
            !is_child_stall_check_user_message(content)
                && !(is_watch_wake_user_message(content)
                    && parse_watch_wake_notice(content).is_some())
        }
        TranscriptItem::AssistantMessage {
            is_streaming: false,
            ..
        } => true,
        _ => false,
    }
}

fn renders_selectable_message_text_view(item: &TranscriptItem) -> bool {
    match item {
        TranscriptItem::UserMessage { content, .. } => {
            !is_child_stall_check_user_message(content)
                && !(is_watch_wake_user_message(content)
                    && parse_watch_wake_notice(content).is_some())
        }
        TranscriptItem::AssistantMessage { .. } => true,
        _ => false,
    }
}

fn resolve_selection_endpoint_row(
    proj: &TranscriptDisplayProjection,
    items: &[TranscriptItem],
    origin: &Origin,
    thread_id: &str,
    ep_key: &str,
) -> Option<(RowKey, usize)> {
    if let Some(display_idx) = ep_key
        .parse::<usize>()
        .ok()
        .filter(|&i| i < proj.rows.len())
        .or_else(|| proj.structural_keys.iter().position(|k| k == ep_key))
        .or_else(|| proj.row_keys.iter().position(|k| k == ep_key))
    {
        let raw_idx = proj.rows.get(display_idx)?.first_transcript_index();
        let item_id = items.get(raw_idx)?.id();
        return Some((make_row_key(origin, thread_id, item_id), display_idx));
    }
    let item_id = ep_key.strip_prefix("S:").unwrap_or(ep_key);
    if item_id.is_empty() {
        return None;
    }
    let raw_idx = items.iter().position(|it| it.id() == item_id)?;
    let display_idx = proj
        .item_to_row
        .get(raw_idx)
        .copied()
        .filter(|&r| r < proj.rows.len())?;
    Some((make_row_key(origin, thread_id, item_id), display_idx))
}

fn find_needle_utf8_range(haystack: &str, needle: &str) -> Option<std::ops::Range<usize>> {
    if needle.is_empty() {
        return None;
    }
    if let Some(start) = haystack.find(needle) {
        let end = start + needle.len();
        if haystack.is_char_boundary(start) && haystack.is_char_boundary(end) {
            return Some(start..end);
        }
    }
    let hay_bytes = haystack.as_bytes();
    let needle_lower = needle.to_ascii_lowercase();
    let nb = needle_lower.as_bytes();
    if nb.len() > hay_bytes.len() {
        return None;
    }
    for (byte_idx, _) in haystack.char_indices() {
        let end = byte_idx + nb.len();
        if end > hay_bytes.len() {
            break;
        }
        if haystack.is_char_boundary(end) && hay_bytes[byte_idx..end].eq_ignore_ascii_case(nb) {
            return Some(byte_idx..end);
        }
    }
    None
}

fn format_focus_locate_annotation_id(
    item_id: &str,
    raw_range: Option<std::ops::Range<usize>>,
) -> String {
    match raw_range {
        Some(range) if range.start < range.end => {
            format!("focus-locate:{item_id}:{}:{}", range.start, range.end)
        }
        _ => format!("focus-locate:{item_id}"),
    }
}

fn find_focus_locate_hit(
    transcript: &[TranscriptItem],
    needle: &str,
) -> Option<(String, Option<std::ops::Range<usize>>)> {
    let needle_lower = needle.to_ascii_lowercase();
    transcript.iter().rev().find_map(|item| match item {
        TranscriptItem::UserMessage {
            id,
            content,
            references,
            ..
        } => {
            if let Some(range) = find_needle_utf8_range(content, needle) {
                return Some((id.clone(), Some(range)));
            }
            let ref_matched = references.iter().any(|r| {
                r.uri.contains(needle)
                    || r.title.contains(needle)
                    || r.uri.to_ascii_lowercase().contains(&needle_lower)
                    || r.title.to_ascii_lowercase().contains(&needle_lower)
            });
            ref_matched.then(|| (id.clone(), None))
        }
        TranscriptItem::AssistantMessage { id, content, .. } => {
            find_needle_utf8_range(content, needle).map(|range| (id.clone(), Some(range)))
        }
        TranscriptItem::ToolCall(rec) => {
            let matched = rec.id == needle
                || rec.tool_name.contains(needle)
                || rec.collapsed_summary().contains(needle);
            matched.then(|| (rec.id.clone(), None))
        }
        _ => None,
    })
}

fn parse_error_operation_and_target(operation: &str) -> (&str, Option<&str>) {
    let trimmed = operation.trim();
    if let Some((prefix, rest)) = trimmed.split_once('(')
        && let Some(inner) = rest.strip_suffix(')')
    {
        return (prefix.trim(), Some(inner.trim()));
    }
    (trimmed, None)
}

/// Aligns detached-scroll accounting with GPUI (`crates/app/src/layout/events.rs:1117-1132`):
/// only newly appended/upserted `UserMessage`/`AssistantMessage` entries increment the unread
/// message counter; tool calls, reasoning, and interaction items mark `tail_changed` only.
fn record_detached_item_update(pag: &mut PaginationState, item: &TranscriptItem) {
    match item {
        TranscriptItem::UserMessage { id, .. } | TranscriptItem::AssistantMessage { id, .. } => {
            pag.detached_updates.record_message_appended(id);
        }
        _ => {
            pag.detached_updates.record_tail_changed(false);
        }
    }
}

/// Live transcript viewport snapshot exposed to `210`'s Prompt Anchor Rail for automatic active
/// anchor tracking (`P2-02`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveTranscriptViewportPosition {
    pub origin: Origin,
    pub thread_id: String,
    pub top_item_id: Option<String>,
    pub visible_item_ids: Vec<String>,
    pub is_at_bottom: bool,
}

/// Looks up a row's authoritative [`SourceMap`] registered on `207` (`TranscriptController`).
pub fn lookup_mounted_source_map(ui: &UiStore, row_key: &RowKey) -> Option<Rc<SourceMap>> {
    lookup_controller(ui).and_then(|ctrl| ctrl.lookup_own_source_map(row_key))
}

/// Reactively reads the active transcript's live visible viewport position for `PromptRail`
/// (`P2-02`: subscribes to `ctrl.viewport_rev` when mounted).
pub fn read_live_transcript_viewport(ui: &UiStore) -> Option<LiveTranscriptViewportPosition> {
    let ctrl = lookup_controller(ui)?;
    let _ = ctrl.viewport_rev.get();
    let (origin, thread_id) = ctrl
        .last_active_origin_thread
        .borrow()
        .clone()
        .or_else(|| active_origin_and_thread_from_model(ui))?;
    let pag = ctrl.pagination.borrow();
    Some(LiveTranscriptViewportPosition {
        origin,
        thread_id,
        top_item_id: pag.viewport.visible_item_ids.first().cloned(),
        visible_item_ids: pag.viewport.visible_item_ids.clone(),
        is_at_bottom: pag.viewport.is_at_bottom,
    })
}

/// Ensures or retrieves the [`TranscriptController`] bound to `cx.store`.
pub fn ensure_controller(cx: &FeatureCtx) -> Rc<TranscriptController> {
    if let Some(existing) = lookup_controller(&cx.store) {
        return existing;
    }
    let ctrl = Rc::new(TranscriptController::new_in_owner(cx.store.app_owner));
    register_controller(&cx.store, &ctrl);
    let key = store_key(&cx.store);
    cx.store.app_owner.run(|| {
        cleanup(move || unregister_controller(key));
    });
    ctrl
}

/// One-time root installation hook invoked from `features::install_all`.
pub fn install_transcript_hooks(cx: &FeatureCtx) {
    let ctrl = ensure_controller(cx);
    provide_context(Rc::clone(&ctrl));

    // 1. F6 focus region consumer (`ShellFocusRegion::Transcript`):
    //    returns `false` in empty state or when unmounted so F6 never stalls.
    {
        let ctrl_f6 = Rc::clone(&ctrl);
        let ui_f6 = Rc::clone(&cx.store);
        cx.register_focus_region_consumer(ShellFocusRegion::Transcript, move || {
            ctrl_f6.focus_transcript(&ui_f6)
        });
    }

    // 2. Stage 2 intent handler (`transcript-207`) for selection actions, clear selection,
    //    dismissing inline user-message edit, reveal annotation, and transcript custom actions.
    {
        let ctrl_int = Rc::clone(&ctrl);
        let cx_int = cx.clone();
        cx.register_intent_handler("transcript-207", move |ui, intent| match intent {
            UiIntent::TriggerSelectionAction(action) => {
                ctrl_int.handle_selection_action(&cx_int, *action)
            }
            UiIntent::ClearSelection => {
                ctrl_int.clear_outer_selection(ui);
                true
            }
            // P1-04: NEVER wildcard-match `UiIntent::DismissOverlay(_)` here! Dismissing
            // unrelated overlays (`NarrowSidebarDrawer`, `ComposerMenu`, `SlashMenu`,
            // `MentionMenu`, etc.) must NOT discard an active inline edit session; inline edit
            // only closes on explicit `transcript/cancel_inline_edit` or genuine session switch.
            UiIntent::RevealAnnotation { .. } => {
                if let Some(req) = ui.signals.pending_reveal_annotation.get_untracked() {
                    let _ = ctrl_int.start_reveal_request_once(&cx_int, &req);
                }
                true
            }
            UiIntent::Custom {
                domain: "composer" | "transcript",
                action,
                payload,
            } if action == "focus_locate" => {
                ctrl_int.handle_focus_locate(&cx_int, ui, payload.as_deref())
            }
            UiIntent::Custom {
                domain: "transcript",
                action,
                payload,
            } => match action.as_str() {
                "jump_to_bottom" => {
                    ctrl_int.jump_to_bottom(&cx_int);
                    true
                }
                "jump_tool_item" => ctrl_int.handle_jump_tool_item(&cx_int, ui, payload.as_deref()),
                "cancel_inline_edit" => ctrl_int.cancel_inline_edit(ui),
                "toggle_turn_process" => {
                    if let Some(key) = payload.as_deref() {
                        ctrl_int.toggle_turn_process_expanded(ui, key);
                        return true;
                    }
                    false
                }
                "toggle_tool_group" => {
                    if let Some(key) = payload.as_deref() {
                        let mut set = ctrl_int.expanded_tool_groups.borrow_mut();
                        if !set.remove(key) {
                            set.insert(key.to_owned());
                        }
                        TranscriptController::bump(ctrl_int.expand_rev);
                        return true;
                    }
                    false
                }
                _ => false,
            },
            _ => false,
        });
    }

    // 3. Stage 2 read-only `CoreEvent` observer (`transcript-207`) so transcript state stays
    //    perfectly reactive WITHOUT ever subscribing to `sidebar_rev` or `workspace_rev`.
    {
        let ctrl_obs = Rc::clone(&ctrl);
        let cx_obs = cx.clone();
        cx.register_event_observer("transcript-207", move |ui, event| {
            ctrl_obs.handle_core_event(&cx_obs, ui, event);
        });
    }

    // 4. Subscribe to authoritative `ui.page_outcomes` (`B01` / `B02`) for exact target
    //    attribution and consumer isolation (`PageConsumer::Transcript` vs `LibraryInspector`).
    {
        let ctrl_po = Rc::clone(&ctrl);
        cx.store
            .page_outcomes
            .subscribe(move |ui: &UiStore, notice: &PageOutcomeNotice| {
                ctrl_po.handle_page_outcome(ui, notice);
            });
    }
}

/// Mounts the main transcript stream slot ONCE inside `shell/layout.rs`.
pub fn mount_transcript_stream(cx: FeatureCtx) -> AnyElement {
    let ctrl = use_context::<Rc<TranscriptController>>().unwrap_or_else(|| ensure_controller(&cx));

    // Effect 1: track active thread changes -> release old protections, reset pagination/edit/selection.
    {
        let ctrl_sw = Rc::clone(&ctrl);
        let cx_sw = cx.clone();
        let ui_sw = Rc::clone(&cx.store);
        effect(move || {
            let active = ui_sw.signals.active_thread.get();
            let next_pair = active_origin_and_thread(&active);
            let prev_pair = ctrl_sw.last_active_origin_thread.borrow().clone();
            if prev_pair != next_pair {
                if let Some((prev_origin, prev_tid)) = prev_pair {
                    ctrl_sw.release_all_protections_for_thread(&ui_sw, &prev_origin, &prev_tid);
                }
                // Preserve an in-flight cross-thread reveal when switching TO its target thread
                // (`P1-6`); cancel only when switching away to an unrelated thread.
                let switching_to_reveal_target =
                    ctrl_sw.active_reveal.borrow().as_ref().is_some_and(|r| {
                        !r.is_cancelled()
                            && next_pair.as_ref()
                                == Some(&(r.row_key.origin.clone(), r.row_key.thread.clone()))
                    });
                if !switching_to_reveal_target {
                    ctrl_sw.cancel_active_reveal(&ui_sw);
                }
                *ctrl_sw.pending_focus_locate.borrow_mut() = None;
                // Clear recovered watchdog divider on thread switch (`P1-4`).
                *ctrl_sw.watchdog_recovered_notice.borrow_mut() = None;
                if let Some(prev_timer) = ctrl_sw.watchdog_notice_timer.borrow_mut().take() {
                    prev_timer.cancel();
                }
                let _ = ctrl_sw.cancel_inline_edit(&ui_sw);
                ctrl_sw.clear_outer_selection(&ui_sw);
                ctrl_sw.pagination.borrow_mut().reset_for_thread_switch();
                *ctrl_sw.last_active_origin_thread.borrow_mut() = next_pair.clone();
                if let Some((origin, tid)) = next_pair {
                    let _ = ui_sw
                        .rows
                        .borrow_mut()
                        .ensure_thread_keys_signal(origin, tid);
                }
                TranscriptController::bump(ctrl_sw.projection_rev);
                TranscriptController::bump(ctrl_sw.thread_meta_rev);
                TranscriptController::bump(ctrl_sw.pagination_rev);
                TranscriptController::bump(ctrl_sw.viewport_rev);
                TranscriptController::bump(ctrl_sw.banner_rev);
                TranscriptController::bump(ctrl_sw.running_footer_rev);
                TranscriptController::bump(ctrl_sw.watchdog_rev);
                if switching_to_reveal_target {
                    let _ = ctrl_sw.resume_pending_reveal_if_matching(&cx_sw);
                }
            }
        });
    }

    // Effect 2: react to `signals.pending_reveal_annotation` updates via the single idempotent
    // `start_reveal_request_once` entry (`P1-6`: never double-starts after the intent handler).
    {
        let ctrl_rev = Rc::clone(&ctrl);
        let cx_rev = cx.clone();
        effect(move || {
            if let Some(req) = cx_rev.store.signals.pending_reveal_annotation.get() {
                let _ = ctrl_rev.start_reveal_request_once(&cx_rev, &req);
            }
        });
    }

    // Effect 3: react to `signals.needs_page_reload_rev` for non-resident flushes (`P1-3`).
    {
        let cx_reload = cx.clone();
        effect(move || {
            let rev = cx_reload.store.signals.needs_page_reload_rev.get();
            if rev > 0 {
                let _ = maybe_reload_needed_active_page(&cx_reload);
            }
        });
    }

    // Cleanup mounted refs & protections if the transcript host is ever unmounted.
    {
        let ctrl_clean = Rc::clone(&ctrl);
        let ui_clean = Rc::clone(&cx.store);
        cleanup(move || {
            ctrl_clean.mounted_active.set(false);
            *ctrl_clean.list_ref.borrow_mut() = None;
            *ctrl_clean.container_ref.borrow_mut() = None;
            ctrl_clean.cancel_active_reveal(&ui_clean);
            if let Some((origin, tid)) = ctrl_clean.last_active_origin_thread.borrow().clone() {
                ctrl_clean.release_all_protections_for_thread(&ui_clean, &origin, &tid);
            }
        });
    }

    let ctrl_view = Rc::clone(&ctrl);
    let cx_view = cx.clone();
    dynamic(move || {
        let active = cx_view.store.signals.active_thread.get();
        let _ = cx_view.store.signals.theme_mode.get();
        let content_width = cx_view.store.signals.main_content_width.get();
        let theme = current_theme();

        let Some((origin, thread_id)) = active_origin_and_thread(&active) else {
            // Empty state: clear transcript list ref so F6 omits Transcript cleanly.
            ctrl_view.mounted_active.set(false);
            *ctrl_view.list_ref.borrow_mut() = None;
            let wd_section = render_watchdog_host(&cx_view, &ctrl_view, None);
            return render_empty_state(&cx_view, &theme, content_width, Some(wd_section));
        };

        render_active_transcript_view(
            cx_view.clone(),
            Rc::clone(&ctrl_view),
            origin,
            thread_id,
            content_width,
        )
    })
    .into_element()
}

fn active_origin_and_thread(active: &crate::store::ActiveThreadSignal) -> Option<(Origin, String)> {
    if let (Some(host), Some(tid)) = (&active.remote_host_id, &active.remote_thread_id) {
        Some((Origin::Remote { host: host.clone() }, tid.clone()))
    } else {
        active
            .local_thread_id
            .as_ref()
            .map(|tid| (Origin::Local, tid.clone()))
    }
}

fn active_origin_and_thread_from_model_ref(model: &WorkbenchStore) -> Option<(Origin, String)> {
    if let Some(r) = model.active_remote_thread.as_ref() {
        Some((
            Origin::Remote {
                host: r.host_id.clone(),
            },
            r.summary.thread_id.clone(),
        ))
    } else if let Some(t) = model.viewing_archived_thread.as_ref() {
        Some((Origin::Local, t.id.clone()))
    } else {
        model
            .active_thread_id
            .as_ref()
            .map(|tid| (Origin::Local, tid.clone()))
    }
}

fn active_origin_and_thread_from_model(ui: &UiStore) -> Option<(Origin, String)> {
    let model = ui.model.borrow();
    active_origin_and_thread_from_model_ref(&model)
}

fn render_active_transcript_view(
    cx: FeatureCtx,
    ctrl: Rc<TranscriptController>,
    origin: Origin,
    thread_id: String,
    content_width: f32,
) -> AnyElement {
    let thread_keys_sig = cx
        .store
        .rows
        .borrow_mut()
        .ensure_thread_keys_signal(origin.clone(), thread_id.clone());

    let live_list_ref = try_os().map(|_| element_ref());
    let live_container_ref = try_os().map(|_| element_ref());
    ctrl.mounted_active.set(true);
    *ctrl.list_ref.borrow_mut() = live_list_ref;
    *ctrl.container_ref.borrow_mut() = live_container_ref;

    let origin_proj = origin.clone();
    let tid_proj = thread_id.clone();
    let ui_proj = Rc::clone(&cx.store);
    let ctrl_proj = Rc::clone(&ctrl);

    // Memoized display projection driven ONLY by this thread's row-key list & transcript-local
    // `projection_rev` (NEVER `sidebar_rev`, NEVER `workspace_rev`, NEVER per-token `content_rev`!).
    let projection = computed(move || {
        let _keys = thread_keys_sig.get();
        let _rev = ctrl_proj.projection_rev.get();
        let items = snapshot_thread_items(&ui_proj, &origin_proj, &tid_proj);
        let proj = build_transcript_display_projection(&items);
        let patch = {
            let prev = ctrl_proj.last_projection.borrow();
            compute_display_list_patch(
                &prev.rows,
                &prev.structural_keys,
                prev.rows.len(),
                &proj.rows,
                &proj.structural_keys,
                true,
            )
        };
        if !matches!(patch, DisplayListPatch::None) {
            ctrl_proj
                .structural_patch_count
                .set(ctrl_proj.structural_patch_count.get().saturating_add(1));
        }
        *ctrl_proj.last_projection.borrow_mut() = proj.clone();
        proj
    });

    let callbacks = build_row_callbacks(&cx, &ctrl, &thread_id);

    // Independent disconnect recovery banner host.
    let disconnect_banner_host = {
        let cx_b = cx.clone();
        let ctrl_b = Rc::clone(&ctrl);
        let tid_b = thread_id.clone();
        let is_local = origin == Origin::Local;
        dynamic(move || {
            let _ = ctrl_b.banner_rev.get();
            let _ = cx_b.store.signals.theme_mode.get();
            if !is_local {
                return view().w_full().into_element();
            }
            let banner = cx_b
                .store
                .model
                .borrow()
                .disconnect_banner_for(&tid_b)
                .cloned();
            let Some(banner) = banner else {
                return view().w_full().into_element();
            };
            let theme = current_theme();
            render_disconnect_recovery_banner(&cx_b, &theme, &tid_b, &banner)
        })
    };

    // Independent top "Load Earlier History" banner host.
    let older_banner_host = {
        let cx_o = cx.clone();
        let ctrl_o = Rc::clone(&ctrl);
        let origin_o = origin.clone();
        let tid_o = thread_id.clone();
        dynamic(move || {
            let _ = ctrl_o.pagination_rev.get();
            let _ = ctrl_o.projection_rev.get();
            let _ = cx_o.store.signals.theme_mode.get();
            let theme = current_theme();
            let ui_font = px(theme.typo.ui_sm_size.max(15.0));
            let hover_bg = theme.hover;
            let (has_older, loading_key) = snapshot_history_flags(&cx_o.store, &origin_o, &tid_o);
            if !has_older {
                return view().w_full().into_element();
            }
            let is_loading = ctrl_o
                .pagination
                .borrow()
                .is_loading_older_for(&loading_key);
            let click_cx = cx_o.clone();
            let click_ctrl = Rc::clone(&ctrl_o);
            view()
                .test_id("transcript-load-older-banner")
                .w_full()
                .pb(px(12.))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    view()
                        .test_id("btn-load-older-history")
                        .px(px(14.))
                        .py(px(6.))
                        .rounded(theme.r_control)
                        .bg(theme.panel)
                        .border_1()
                        .border_color(theme.line)
                        .when(!is_loading, |el| {
                            el.cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_press(move || {
                                    if click_ctrl
                                        .request_load_older_for_active_thread(&click_cx)
                                        .is_some()
                                    {
                                        TranscriptController::bump(click_ctrl.pagination_rev);
                                    }
                                })
                        })
                        .child(
                            text(if is_loading {
                                "正在加载更早消息…"
                            } else {
                                "加载更早消息"
                            })
                            .text_size(ui_font)
                            .text_color(theme.text_muted),
                        ),
                )
                .into_element()
        })
    };

    // Independent footer inside the list: running timer + watchdog timeline + newer-history button.
    let list_footer_host = {
        let cx_f = cx.clone();
        let ctrl_f = Rc::clone(&ctrl);
        let origin_f = origin.clone();
        let tid_f = thread_id.clone();
        dynamic(move || {
            let _ = ctrl_f.running_footer_rev.get();
            let _ = ctrl_f.pagination_rev.get();
            let _ = cx_f.store.signals.theme_mode.get();
            let theme = current_theme();
            let ui_font = px(theme.typo.ui_sm_size.max(15.0));
            let hover_bg = theme.hover;

            let (running_footer, has_newer, loading_key) = {
                let model = cx_f.store.model.borrow();
                let thread = lookup_thread_ref(&model, &origin_f, &tid_f);
                let rf = thread.and_then(resolve_running_footer_state);
                let hn = thread.is_some_and(|t| t.has_newer_history);
                let lk = match &origin_f {
                    Origin::Local => tid_f.clone(),
                    Origin::Remote { .. } => model
                        .active_remote_thread
                        .as_ref()
                        .map(|r| r.draft_key())
                        .unwrap_or_else(|| tid_f.clone()),
                };
                (rf, hn, lk)
            };
            let is_loading_newer = ctrl_f
                .pagination
                .borrow()
                .is_loading_newer_for(&loading_key);
            let click_cx = cx_f.clone();
            let click_ctrl = Rc::clone(&ctrl_f);

            let wd_el = render_watchdog_host(&cx_f, &ctrl_f, Some(tid_f.clone()));

            // P1-7: render live tail watch branch deck when the current turn is NOT anchored on a
            // watch wake notice and active child branches exist.
            let live_watch_el = {
                let cx_lw = cx_f.clone();
                let ctrl_lw = Rc::clone(&ctrl_f);
                let origin_lw = origin_f.clone();
                let tid_lw = tid_f.clone();
                dynamic(move || {
                    let _ = ctrl_lw.projection_rev.get();
                    let _ = ctrl_lw.running_footer_rev.get();
                    let _ = ctrl_lw.expand_rev.get();
                    let _ = cx_lw.store.signals.theme_mode.get();
                    if origin_lw != Origin::Local {
                        return view().w_full().into_element();
                    }
                    let branches = {
                        let model = cx_lw.store.model.borrow();
                        let is_wake_turn = lookup_thread_ref(&model, &origin_lw, &tid_lw)
                            .and_then(|t| current_wake_item_id(&t.transcript))
                            .is_some();
                        if is_wake_turn {
                            Vec::new()
                        } else {
                            let mut live = Vec::new();
                            append_live_branches(&model, &tid_lw, &mut live);
                            live
                        }
                    };
                    if branches.is_empty() {
                        return view().w_full().into_element();
                    }
                    let deck_key = format!("live-watch-{tid_lw}");
                    let toggled = ctrl_lw.toggled_watch_entries.borrow().contains(&deck_key);
                    let collapsed = effective_entries_collapsed(&branches, toggled);
                    let toggle_ctrl = Rc::clone(&ctrl_lw);
                    let theme_lw = current_theme();
                    render_live_watch_deck(
                        &cx_lw,
                        &theme_lw,
                        &tid_lw,
                        &branches,
                        collapsed,
                        move || {
                            let mut set = toggle_ctrl.toggled_watch_entries.borrow_mut();
                            if !set.remove(&deck_key) {
                                set.insert(deck_key.clone());
                            }
                            TranscriptController::bump(toggle_ctrl.expand_rev);
                        },
                    )
                })
            };

            view()
                .test_id("transcript-list-footer")
                .w_full()
                .pt(px(10.))
                .pb(px(28.))
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(live_watch_el)
                .when_some(running_footer, |col, rf| {
                    let status_label = if rf.waiting_user {
                        "等待你确认交互…".to_string()
                    } else {
                        format_running_footer_text(rf.elapsed_secs)
                    };
                    let dot_color = if rf.waiting_user {
                        theme.signal_pending
                    } else {
                        theme.signal_running
                    };
                    col.child(
                        view()
                            .test_id("transcript-running-footer")
                            .w_full()
                            .px(px(12.))
                            .py(px(6.))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .child(view().size(px(7.)).rounded_full().bg(dot_color))
                            .child(
                                text(SharedString::from(status_label))
                                    .text_size(ui_font)
                                    .text_color(theme.text_muted),
                            ),
                    )
                })
                .child(wd_el)
                .when(has_newer, |col| {
                    col.child(
                        view()
                            .test_id("btn-load-newer-history")
                            .px(px(14.))
                            .py(px(6.))
                            .rounded(theme.r_control)
                            .bg(theme.panel)
                            .border_1()
                            .border_color(theme.line)
                            .when(!is_loading_newer, |el| {
                                el.cursor_pointer().hover(move |s| s.bg(hover_bg)).on_press(
                                    move || {
                                        if click_ctrl
                                            .request_load_newer_for_active_thread(&click_cx)
                                            .is_some()
                                        {
                                            TranscriptController::bump(click_ctrl.pagination_rev);
                                        }
                                    },
                                )
                            })
                            .child(
                                text(if is_loading_newer {
                                    "正在加载更新消息…"
                                } else {
                                    "加载更新消息"
                                })
                                .text_size(ui_font)
                                .text_color(theme.text_muted),
                            ),
                    )
                })
                .into_element()
        })
    };

    // Independent floating tail bubble (WatchdogAlert supersedes JumpToBottom).
    let floating_bubble_host = {
        let cx_fb = cx.clone();
        let ctrl_fb = Rc::clone(&ctrl);
        let origin_fb = origin.clone();
        let tid_fb = thread_id.clone();
        dynamic(move || {
            let _ = ctrl_fb.pagination_rev.get();
            let _ = ctrl_fb.watchdog_rev.get();
            let _ = ctrl_fb.running_footer_rev.get();
            let _ = cx_fb.store.signals.theme_mode.get();
            let theme = current_theme();
            let ui_font = px(theme.typo.ui_sm_size.max(15.0));

            let is_running = {
                let model = cx_fb.store.model.borrow();
                lookup_thread_ref(&model, &origin_fb, &tid_fb).is_some_and(|t| t.state.is_running())
            };
            let (show_jump, jump_label) = {
                let pag = ctrl_fb.pagination.borrow();
                (
                    pag.is_detached_from_bottom(),
                    pag.detached_updates.format_jump_label(is_running),
                )
            };
            let alerts = ctrl_fb.visible_watchdog_alerts(&cx_fb.store);
            let bubble = resolve_floating_tail_bubble(&alerts, show_jump, &jump_label);
            let click_cx = cx_fb.clone();
            let click_ctrl = Rc::clone(&ctrl_fb);

            match bubble {
                FloatingTailBubble::None => view()
                    .test_id("transcript-floating-tail-empty")
                    .w(px(0.))
                    .h(px(0.))
                    .into_element(),
                FloatingTailBubble::WatchdogAlert { tone, label, .. } => {
                    let sig = theme.signal(tone);
                    view()
                        .test_id("transcript-floating-watchdog-bubble")
                        .absolute()
                        .bottom(px(14.))
                        .left(px(0.))
                        .right(px(0.))
                        .pointer_events(PointerEvents::BoxNone)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            view()
                                .px(px(14.))
                                .py(px(7.))
                                .rounded_full()
                                .bg(theme.floating)
                                .border_1()
                                .border_color(sig.border)
                                .shadow(theme.sh_floating.clone())
                                .cursor_pointer()
                                .on_press(move || click_ctrl.jump_to_bottom(&click_cx))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.))
                                .child(view().size(px(8.)).rounded_full().bg(sig.dot))
                                .child(
                                    text(SharedString::from(label))
                                        .text_size(ui_font)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(sig.ink),
                                ),
                        )
                        .into_element()
                }
                FloatingTailBubble::JumpToBottom { label } => view()
                    .test_id("transcript-floating-jump-bottom")
                    .absolute()
                    .bottom(px(14.))
                    .left(px(0.))
                    .right(px(0.))
                    .pointer_events(PointerEvents::BoxNone)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        view()
                            .px(px(14.))
                            .py(px(7.))
                            .rounded_full()
                            .bg(theme.floating)
                            .border_1()
                            .border_color(theme.line_strong)
                            .shadow(theme.sh_floating.clone())
                            .cursor_pointer()
                            .on_press(move || click_ctrl.jump_to_bottom(&click_cx))
                            .child(
                                text(SharedString::from(label))
                                    .text_size(ui_font)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text),
                            ),
                    )
                    .into_element(),
            }
        })
    };

    // Virtualized `List` driven by `projection` (`P0-1`):
    // - Cell content reads BOTH `at.index()` and `projection` inside `dynamic(...)` so cell
    //   recycling, same-count `Single -> ToolGroup` merges, same-count page replacements, and
    //   prepend index shifts ALWAYS render the live row for the current position;
    // - `key_at` uses tracked `projection.with(...)` + structural keys (`S:`, `G:`, `T:`) so NSH
    //   always detects structural/range diffs even when `rows.len()` is unchanged.
    let count_memo = computed(move || projection.with(|p| p.rows.len()));
    let cx_row = cx.clone();
    let ctrl_row = Rc::clone(&ctrl);
    let origin_row = origin.clone();
    let tid_row = thread_id.clone();

    let mut vlist = list(count_memo, move |at: Position| {
        let cx_cell = cx_row.clone();
        let ctrl_cell = Rc::clone(&ctrl_row);
        let origin_cell = origin_row.clone();
        let tid_cell = tid_row.clone();
        let cbs_cell = callbacks.clone();
        // Per-cell Memo keyed on BOTH `(row, structural_key)`:
        // - Unchanged rows stay memo-equal across appends & 60 tok/s streaming (zero rebuilds);
        // - Cell recycling (`at.index()`), same-count `Single -> ToolGroup`, same-count page
        //   replacement (`S:u-1 -> S:u-9`), and prepend shifts immediately trigger re-render.
        let row_memo = computed(move || {
            let idx = at.index();
            projection.with(|p| {
                (
                    p.rows.get(idx).cloned(),
                    p.structural_keys.get(idx).cloned(),
                )
            })
        });
        dynamic(move || {
            let (row_opt, _structural_key) = row_memo.get();
            let Some(display_row) = row_opt else {
                return view().w_full().into_element();
            };
            let meta = build_row_host_meta(
                &cx_cell.store,
                &ctrl_cell,
                &origin_cell,
                &tid_cell,
                cbs_cell.clone(),
            );
            view()
                .w_full()
                .flex()
                .flex_col()
                .items_center()
                .px(px(20.))
                .child(
                    view()
                        .w_full()
                        .max_w(px(content_width))
                        .child(render_display_row_host(cx_cell.clone(), meta, display_row)),
                )
                .into_element()
        })
    })
    .test_id("transcript-virtual-list")
    .key_at(move |idx| {
        projection.with(|p| {
            p.structural_keys
                .get(idx)
                .cloned()
                .unwrap_or_else(|| format!("row-{idx}"))
        })
    })
    .flex_1()
    .min_h(px(0.))
    .w_full()
    .row_gap(px(14.))
    .content_padding_y(px(16.))
    .follow_end(Some(px(48.)))
    .initial_scroll_at_end()
    .selectable(true)
    .focusable(true)
    .header(
        view()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .px(px(20.))
            .child(
                view()
                    .w_full()
                    .max_w(px(content_width))
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(disconnect_banner_host)
                    .child(older_banner_host),
            ),
    )
    .footer(
        view()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .px(px(20.))
            .child(
                view()
                    .w_full()
                    .max_w(px(content_width))
                    .child(list_footer_host),
            ),
    );

    if let Some(el_ref) = live_list_ref {
        vlist = vlist.element_ref(&el_ref);
    }

    // Bind outer selection change -> `OuterTranscriptSelection` + `signals.overlay_rev`.
    {
        let ctrl_sel = Rc::clone(&ctrl);
        let ui_sel = Rc::clone(&cx.store);
        let origin_sel = origin.clone();
        let tid_sel = thread_id.clone();
        vlist = vlist.on_text_selection_change(move |ev: &TextSelectionEvent| {
            ctrl_sel.apply_selection_event(&ui_sel, &origin_sel, &tid_sel, ev);
        });
    }

    // Bind scroll metrics + drag-start manual-scroll reveal cancellation.
    {
        let ctrl_sc = Rc::clone(&ctrl);
        let ctrl_drag = Rc::clone(&ctrl);
        let ui_drag = Rc::clone(&cx.store);
        vlist = vlist
            .on_scroll(move |ev: &ScrollEvent| {
                let (was_detached, was_at_bottom) = {
                    let pag = ctrl_sc.pagination.borrow();
                    (pag.is_detached_from_bottom(), pag.viewport.is_at_bottom)
                };
                let (now_detached, now_at_bottom) = {
                    let mut pag = ctrl_sc.pagination.borrow_mut();
                    let top_id = pag.viewport.visible_item_ids.first().cloned();
                    pag.update_scroll_metrics(
                        ev.offset.y.0,
                        ev.content_size.height.0,
                        ev.size.height.0,
                        top_id.as_deref(),
                    );
                    (pag.is_detached_from_bottom(), pag.viewport.is_at_bottom)
                };
                if now_detached != was_detached {
                    TranscriptController::bump(ctrl_sc.pagination_rev);
                }
                if now_at_bottom != was_at_bottom {
                    TranscriptController::bump(ctrl_sc.viewport_rev);
                }
            })
            .on_scroll_drag_start(move |_: &Point<Points>| {
                ctrl_drag.cancel_active_reveal(&ui_drag);
            });
    }

    // Bind wheel -> manual-scroll reveal cancel + top/bottom boundary auto-pagination.
    {
        let ctrl_wh = Rc::clone(&ctrl);
        let cx_wh = cx.clone();
        let origin_wh = origin.clone();
        let tid_wh = thread_id.clone();
        vlist = vlist.on_wheel(move |ev: &WheelEvent| {
            let delta_y = ev.delta.points(px(20.)).y.0;
            if delta_y.abs() > 0.5 {
                ctrl_wh.cancel_active_reveal(&cx_wh.store);
            }
            let (has_older, loading_key) =
                snapshot_history_flags(&cx_wh.store, &origin_wh, &tid_wh);
            let has_newer = {
                let model = cx_wh.store.model.borrow();
                lookup_thread_ref(&model, &origin_wh, &tid_wh).is_some_and(|t| t.has_newer_history)
            };
            let (want_older, want_newer) = {
                let pag = ctrl_wh.pagination.borrow();
                let older = should_auto_load_earlier_on_scroll(
                    delta_y,
                    pag.viewport.is_at_top,
                    has_older,
                    pag.is_loading_older_for(&loading_key),
                );
                let newer = !older
                    && should_auto_load_newer_on_scroll(
                        delta_y,
                        pag.viewport.is_at_bottom,
                        has_newer,
                        pag.is_loading_newer_for(&loading_key),
                    );
                (older, newer)
            };
            if want_older {
                if ctrl_wh
                    .request_load_older_for_active_thread(&cx_wh)
                    .is_some()
                {
                    TranscriptController::bump(ctrl_wh.pagination_rev);
                }
            } else if want_newer
                && ctrl_wh
                    .request_load_newer_for_active_thread(&cx_wh)
                    .is_some()
            {
                TranscriptController::bump(ctrl_wh.pagination_rev);
            }
        });
    }

    // Bind list start/end auto-load hooks (bidirectional pagination under `PageConsumer::Transcript`).
    {
        let ctrl_start = Rc::clone(&ctrl);
        let cx_start = cx.clone();
        vlist = vlist.on_load_more_at_start(move || {
            if ctrl_start
                .request_load_older_for_active_thread(&cx_start)
                .is_some()
            {
                TranscriptController::bump(ctrl_start.pagination_rev);
            }
        });
    }
    {
        let ctrl_end = Rc::clone(&ctrl);
        let cx_end = cx.clone();
        vlist = vlist.on_load_more(move || {
            if ctrl_end
                .request_load_newer_for_active_thread(&cx_end)
                .is_some()
            {
                TranscriptController::bump(ctrl_end.pagination_rev);
            }
        });
    }

    // Bind viewability tracking -> update visible items & strictly sign ONLY non-empty rows (`R2-07`).
    {
        let ctrl_vis = Rc::clone(&ctrl);
        let ui_vis = Rc::clone(&cx.store);
        let origin_vis = origin.clone();
        let tid_vis = thread_id.clone();
        vlist = vlist.on_viewable_items_change(move |report: &ViewableItems| {
            let items = snapshot_thread_items(&ui_vis, &origin_vis, &tid_vis);
            let visible_ids = ctrl_vis
                .last_projection
                .borrow()
                .collect_visible_item_ids_with_expansion(
                    &items,
                    report.viewable,
                    &tid_vis,
                    &ctrl_vis.expanded_tool_groups.borrow(),
                    &ctrl_vis.expanded_turn_processes.borrow(),
                );
            let prev_top = ctrl_vis
                .pagination
                .borrow()
                .viewport
                .visible_item_ids
                .first()
                .cloned();
            let next_top = visible_ids.first().cloned();
            {
                let mut pag = ctrl_vis.pagination.borrow_mut();
                pag.viewport.visible_display_rows = report.viewable;
                pag.viewport.visible_item_ids = visible_ids;
                if pag.viewport.has_visible_items() {
                    let seq = ui_vis.metrics.borrow().last_applied;
                    if seq > 0 {
                        let _ = sign_visible_transcript_latency(
                            &ui_vis,
                            &pag.viewport,
                            seq,
                            Instant::now(),
                        );
                        pag.last_signed_seq = seq;
                    }
                }
            }
            if prev_top != next_top {
                TranscriptController::bump(ctrl_vis.viewport_rev);
            }
        });
    }

    let mut root = view()
        .test_id("slot-transcript-207")
        .relative()
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(vlist)
        .child(floating_bubble_host);

    if let Some(el_ref) = live_container_ref {
        root = root.element_ref(&el_ref);
    }

    root.into_element()
}

fn render_watchdog_host(
    cx: &FeatureCtx,
    ctrl: &Rc<TranscriptController>,
    active_thread_id: Option<String>,
) -> AnyElement {
    let cx_wd = cx.clone();
    let ctrl_wd = Rc::clone(ctrl);
    dynamic(move || {
        let _ = ctrl_wd.watchdog_rev.get();
        let _ = cx_wd.store.signals.theme_mode.get();
        let theme = current_theme();
        let visible_alerts = ctrl_wd.visible_watchdog_alerts(&cx_wd.store);
        let expanded = ctrl_wd.expanded_watchdog_alerts.borrow().clone();
        let recovered = ctrl_wd.watchdog_recovered_notice.borrow().clone();

        let ctrl_exp = Rc::clone(&ctrl_wd);
        let ctrl_ign = Rc::clone(&ctrl_wd);
        render_watchdog_inline_timeline(
            &cx_wd,
            &theme,
            &visible_alerts,
            &expanded,
            recovered.as_ref(),
            active_thread_id.as_deref(),
            move |tid| {
                let mut set = ctrl_exp.expanded_watchdog_alerts.borrow_mut();
                if !set.remove(&tid) {
                    set.insert(tid);
                }
                TranscriptController::bump(ctrl_exp.watchdog_rev);
            },
            move |tid, phase| {
                ctrl_ign
                    .ignored_watchdog_alerts
                    .borrow_mut()
                    .insert((tid, std::mem::discriminant(&phase)));
                TranscriptController::bump(ctrl_ign.watchdog_rev);
                TranscriptController::bump(ctrl_ign.pagination_rev);
            },
        )
        .unwrap_or_else(|| view().w_full().into_element())
    })
    .into_element()
}

fn render_disconnect_recovery_banner(
    cx: &FeatureCtx,
    theme: &NshTheme,
    thread_id: &str,
    banner: &DisconnectBannerState,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.0));
    let (title, reason, prompt_text, primary_label, is_retry_prompt) = match banner {
        DisconnectBannerState::PendingCheck {
            prompt_text,
            reason,
            ..
        } => (
            "连接已断开 · 未自动重发",
            reason.as_str(),
            prompt_text.as_str(),
            "核对并恢复",
            false,
        ),
        DisconnectBannerState::RetryPrompt {
            prompt_text,
            reason,
        } => (
            "原生记录未包含本次回合 · 是否重试发送？",
            reason.as_str(),
            prompt_text.as_str(),
            "重试发送",
            true,
        ),
    };

    let preview_line = prompt_text
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or(prompt_text)
        .trim();
    let preview = super::watchdog::truncate_chars(preview_line, 68);
    let hover_bg = theme.hover;
    let cx_primary = cx.clone();
    let tid_primary = thread_id.to_owned();
    let cx_dismiss = cx.clone();
    let tid_dismiss = thread_id.to_owned();

    view()
        .test_id("disconnect-recovery-banner")
        .w_full()
        .px(px(14.))
        .py(px(10.))
        .rounded(theme.r_shell)
        .bg(theme.raised)
        .border_2()
        .border_color(theme.signal_error)
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(10.))
        .child(
            view()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    text(title)
                        .text_size(ui_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text),
                )
                .when(!preview.is_empty(), |col| {
                    col.child(
                        text(SharedString::from(format!("待确认提问：{preview}")))
                            .text_size(ui_font)
                            .text_color(theme.text_muted),
                    )
                })
                .when(!reason.trim().is_empty(), |col| {
                    col.child(
                        text(SharedString::from(reason.to_owned()))
                            .text_size(ui_font)
                            .text_color(theme.text_faint),
                    )
                }),
        )
        .child(
            view()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(
                    view()
                        .test_id("btn-disconnect-recovery-primary")
                        .px(px(12.))
                        .py(px(6.))
                        .rounded(theme.r_control)
                        .bg(theme.ink)
                        .cursor_pointer()
                        .on_press(move || {
                            let cmd = if is_retry_prompt {
                                UiCommand::ConfirmDisconnectRetry {
                                    thread_id: tid_primary.clone(),
                                }
                            } else {
                                UiCommand::CheckDisconnectRecovery {
                                    thread_id: tid_primary.clone(),
                                }
                            };
                            cx_primary.dispatch(UiIntent::DispatchCore(Box::new(cmd)));
                        })
                        .child(
                            text(primary_label)
                                .text_size(ui_font)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.ink_fg),
                        ),
                )
                .child(
                    view()
                        .test_id("btn-disconnect-recovery-dismiss")
                        .px(px(12.))
                        .py(px(6.))
                        .rounded(theme.r_control)
                        .bg(theme.inset)
                        .border_1()
                        .border_color(theme.line)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_press(move || {
                            cx_dismiss.dispatch(UiIntent::DispatchCore(Box::new(
                                UiCommand::DismissDisconnectRetry {
                                    thread_id: tid_dismiss.clone(),
                                },
                            )));
                        })
                        .child(text("放弃").text_size(ui_font).text_color(theme.text_muted)),
                ),
        )
        .into_element()
}

fn build_row_callbacks(
    cx: &FeatureCtx,
    ctrl: &Rc<TranscriptController>,
    thread_id: &str,
) -> RowCallbacks {
    let ctrl_copy = Rc::clone(ctrl);
    let ui_copy = Rc::clone(&cx.store);
    let ctrl_edit = Rc::clone(ctrl);
    let ui_edit = Rc::clone(&cx.store);
    let ctrl_cancel = Rc::clone(ctrl);
    let ui_cancel = Rc::clone(&cx.store);
    let ctrl_submit = Rc::clone(ctrl);
    let cx_submit = cx.clone();
    let ctrl_fold = Rc::clone(ctrl);
    let ctrl_tg = Rc::clone(ctrl);
    let tid_tg = thread_id.to_owned();
    let ctrl_tp = Rc::clone(ctrl);
    let ui_tp = Rc::clone(&cx.store);
    let tid_tp = thread_id.to_owned();
    let ctrl_we = Rc::clone(ctrl);
    let ctrl_wr = Rc::clone(ctrl);
    let cx_lb = cx.clone();
    let ctrl_focus = Rc::clone(ctrl);
    let ui_focus = Rc::clone(&cx.store);
    let ctrl_reg = Rc::clone(ctrl);
    let ui_reg = Rc::clone(&cx.store);
    let ctrl_unreg = Rc::clone(ctrl);

    RowCallbacks {
        on_copy_text: Rc::new(move |feedback_key: String, payload: String| {
            copy_text_safe(&payload);
            ctrl_copy.copied_key.set(Some(feedback_key.clone()));
            if let Some(prev_timer) = ctrl_copy.copied_reset_timer.borrow_mut().take() {
                prev_timer.cancel();
            }
            if try_os().is_some() {
                let copied_sig = ctrl_copy.copied_key;
                let expected = feedback_key;
                let handle = ui_copy.app_owner.run(move || {
                    set_timeout(Duration::from_secs(2), move || {
                        if untracked(|| copied_sig.try_get()).flatten().as_deref()
                            == Some(expected.as_str())
                        {
                            copied_sig.set(None);
                        }
                    })
                });
                *ctrl_copy.copied_reset_timer.borrow_mut() = Some(handle);
            }
        }),
        on_begin_edit: Rc::new(move |tid: String, item_id: String, orig: String| {
            let _ = ctrl_edit.begin_inline_edit(&ui_edit, tid, item_id, orig);
        }),
        on_cancel_edit: Rc::new(move || {
            let _ = ctrl_cancel.cancel_inline_edit(&ui_cancel);
        }),
        on_submit_edit: Rc::new(move || {
            let _ = ctrl_submit.submit_inline_edit(&cx_submit);
        }),
        on_toggle_user_fold: Rc::new(move |item_id: String| {
            let mut set = ctrl_fold.expanded_user_messages.borrow_mut();
            if !set.remove(&item_id) {
                set.insert(item_id);
            }
            TranscriptController::bump(ctrl_fold.expand_rev);
        }),
        on_toggle_tool_group: Rc::new(move |group_key: String| {
            let state_key = tool_group_state_key(&tid_tg, &group_key);
            let mut set = ctrl_tg.expanded_tool_groups.borrow_mut();
            if !set.remove(&state_key) {
                set.insert(state_key);
            }
            TranscriptController::bump(ctrl_tg.expand_rev);
        }),
        on_toggle_turn_process: Rc::new(move |turn_key: String| {
            let state_key = turn_process_state_key(&tid_tp, &turn_key);
            ctrl_tp.toggle_turn_process_expanded(&ui_tp, &state_key);
        }),
        on_toggle_watch_entries: Rc::new(move |item_id: String| {
            let mut set = ctrl_we.toggled_watch_entries.borrow_mut();
            if !set.remove(&item_id) {
                set.insert(item_id);
            }
            TranscriptController::bump(ctrl_we.expand_rev);
        }),
        on_toggle_watch_raw: Rc::new(move |item_id: String| {
            let mut set = ctrl_wr.expanded_watch_raw.borrow_mut();
            if !set.remove(&item_id) {
                set.insert(item_id);
            }
            TranscriptController::bump(ctrl_wr.expand_rev);
        }),
        on_open_lightbox: Rc::new(move |req: LightboxOpenRequest| {
            cx_lb.store.overlays.borrow_mut().lightbox_open = true;
            let mut dirty = DirtyFlags::default();
            dirty.overlay = true;
            cx_lb.store.commit_dirty(&dirty);
            cx_lb.dispatch(UiIntent::Custom {
                domain: "message_extras",
                action: "open_lightbox".to_owned(),
                payload: Some(format!("{}|{}", req.row_key.item, req.source_id)),
            });
        }),
        on_restore_focus: Rc::new(move || {
            let _ = ctrl_focus.focus_transcript(&ui_focus);
        }),
        on_register_annotations: Rc::new(move |rk: RowKey, ann: TextViewAnnotations| {
            ctrl_reg
                .mounted_annotations
                .borrow_mut()
                .insert(rk.clone(), ann.clone());
            // P1-6 / P2-02: if this newly mounted row matches an active, non-cancelled reveal
            // request, trigger `reveal_precise` with the exact highlight range (or `0..0` for
            // row-level jumps) without clobbering annotation highlights on unready SourceMap.
            let pending = ctrl_reg
                .active_reveal
                .borrow()
                .as_ref()
                .filter(|r| !r.is_cancelled() && r.row_key == rk)
                .cloned();
            if let Some(handle) = pending {
                let is_row_level_jump = handle.annotation_id.starts_with("prompt-anchor:")
                    || handle.annotation_id.starts_with("tool-jump:")
                    || (handle.annotation_id.starts_with("focus-locate:")
                        && parse_focus_locate_raw_range(&handle.annotation_id, &rk.item).is_none());
                let range_opt = if is_row_level_jump {
                    Some(TextViewRange::new(0, 0))
                } else {
                    resolve_precise_reveal_range_for_row(
                        &ui_reg,
                        &rk,
                        ctrl_reg.lookup_source_map(&ui_reg, &rk).as_deref(),
                        &handle.annotation_id,
                    )
                };
                ctrl_reg
                    .reveal_mount_trigger_count
                    .set(ctrl_reg.reveal_mount_trigger_count.get().saturating_add(1));
                if let Some(range) = range_opt
                    && try_os().is_some()
                {
                    ann.reveal_precise(range, handle.request_id);
                }
            }
        }),
        on_unregister_annotations: Rc::new(move |rk: RowKey| {
            ctrl_unreg.mounted_annotations.borrow_mut().remove(&rk);
        }),
    }
}

fn build_row_host_meta(
    ui: &UiStore,
    ctrl: &Rc<TranscriptController>,
    origin: &Origin,
    thread_id: &str,
    callbacks: RowCallbacks,
) -> RowHostMeta {
    let volatile = snapshot_volatile_thread_meta(ui, origin, thread_id);
    let shared_workspace_id = match origin {
        Origin::Remote { host } => ui
            .model
            .borrow()
            .active_remote_thread
            .as_ref()
            .filter(|r| r.host_id == *host && r.summary.thread_id == thread_id)
            .map(|r| r.shared_workspace_id.clone()),
        Origin::Local => None,
    };

    RowHostMeta {
        origin: origin.clone(),
        shared_workspace_id,
        thread_id: thread_id.to_owned(),
        harness: volatile.harness,
        model_label: volatile.model_label,
        remote_host_label: volatile.remote_host_label,
        is_remote: volatile.is_remote,
        is_archived: volatile.is_archived,
        is_idle: volatile.is_idle,
        allow_fork: volatile.allow_fork,
        thread_active: volatile.thread_active,
        thread_meta_rev: ctrl.thread_meta_rev,
        copied_key: ctrl.copied_key,
        edit_session: Rc::clone(&ctrl.edit_session),
        edit_rev: ctrl.edit_rev,
        expand_rev: ctrl.expand_rev,
        expanded_tool_groups: Rc::clone(&ctrl.expanded_tool_groups),
        expanded_turn_processes: Rc::clone(&ctrl.expanded_turn_processes),
        expanded_user_messages: Rc::clone(&ctrl.expanded_user_messages),
        toggled_watch_entries: Rc::clone(&ctrl.toggled_watch_entries),
        expanded_watch_raw: Rc::clone(&ctrl.expanded_watch_raw),
        active_reveal: Rc::clone(&ctrl.active_reveal),
        reveal_cancelled: ctrl.reveal_cancelled,
        callbacks,
    }
}

fn lookup_thread_ref<'a>(
    model: &'a workbench_core::model::WorkbenchStore,
    origin: &Origin,
    thread_id: &str,
) -> Option<&'a ThreadSummary> {
    match origin {
        Origin::Local => model
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .or_else(|| {
                model
                    .viewing_archived_thread
                    .as_ref()
                    .filter(|t| t.id == thread_id)
            }),
        Origin::Remote { host } => model
            .active_remote_thread
            .as_ref()
            .filter(|r| r.host_id == *host && r.summary.thread_id == thread_id)
            .map(|r| &r.thread),
    }
}

fn snapshot_thread_items(
    ui: &UiStore,
    origin: &Origin,
    thread_id: &str,
) -> Vec<workbench_core::model::TranscriptItem> {
    let model = ui.model.borrow();
    lookup_thread_ref(&model, origin, thread_id)
        .map(|t| t.transcript.clone())
        .unwrap_or_default()
}

fn snapshot_history_flags(ui: &UiStore, origin: &Origin, thread_id: &str) -> (bool, String) {
    let model = ui.model.borrow();
    match origin {
        Origin::Local => {
            let has_older = lookup_thread_ref(&model, origin, thread_id)
                .is_some_and(ThreadSummary::has_more_history);
            (has_older, thread_id.to_owned())
        }
        Origin::Remote { host } => {
            let remote = model
                .active_remote_thread
                .as_ref()
                .filter(|r| r.host_id == *host && r.summary.thread_id == thread_id);
            let has_older = remote.is_some_and(|r| r.thread.has_more_history());
            let key = remote
                .map(|r| r.draft_key())
                .unwrap_or_else(|| thread_id.to_owned());
            (has_older, key)
        }
    }
}
