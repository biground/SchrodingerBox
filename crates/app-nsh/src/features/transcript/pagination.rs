//! Bidirectional automatic transcript history pagination, reading anchor snapshots,
//! detached tail updates, `needs_page_reload` recovery, strict non-empty visibility signing,
//! and cancellable reveal-annotation lifecycle (`WO-207`, `AUDIT_REPORT_R4 §4 / R7`).

use std::collections::BTreeSet;
use std::time::Instant;

use workbench_core::command::UiCommand;
use workbench_core::model::{
    DEFAULT_TRANSCRIPT_PAGE_SIZE, ScrollAnchorState, TranscriptPage, WorkbenchStore,
};

use crate::contracts::{
    FeatureCtx, PageConsumer, RevealAnnotationRequest, UiIntent, VisibleContentScope,
    mark_render_latency_presented_for_scope,
};
use crate::store::{Origin, PageDirection, RowKey, UiStore};

use super::coords::{RevealHandle, TranscriptViewportSnapshot};

/// Tracks unseen tail activity while the reader is scrolled off the bottom (`005` / C1).
///
/// Streaming deltas on the same message only mark `tail_changed = true` and NEVER inflate
/// `new_message_count`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DetachedUpdates {
    pub new_message_count: usize,
    pub tail_changed: bool,
    pub last_appended_id: Option<String>,
    pub seen_appended_ids: BTreeSet<String>,
    pub is_remote_unreliable: bool,
}

impl DetachedUpdates {
    pub fn clear(&mut self) {
        self.new_message_count = 0;
        self.tail_changed = false;
        self.last_appended_id = None;
        self.seen_appended_ids.clear();
        self.is_remote_unreliable = false;
    }

    pub fn record_message_appended(&mut self, item_id: &str) {
        if self.seen_appended_ids.insert(item_id.to_string()) {
            self.new_message_count = self.new_message_count.saturating_add(1);
            self.last_appended_id = Some(item_id.to_string());
        }
        self.tail_changed = true;
    }

    pub fn record_tail_changed(&mut self, is_remote_unreliable: bool) {
        self.tail_changed = true;
        if is_remote_unreliable {
            self.is_remote_unreliable = true;
        }
    }

    pub fn format_jump_label(&self, is_running: bool) -> String {
        if self.new_message_count > 0 {
            if is_running {
                format!("{} 条新消息 · 运行中", self.new_message_count)
            } else {
                format!("{} 条新消息", self.new_message_count)
            }
        } else if self.is_remote_unreliable && self.tail_changed {
            "有更新".to_string()
        } else if self.tail_changed && is_running {
            "有新输出 · 运行中".to_string()
        } else if self.tail_changed {
            "有新输出".to_string()
        } else if is_running {
            "回到底部 · 运行中".to_string()
        } else {
            "回到底部".to_string()
        }
    }
}

/// Snapshot of the topmost visible reading anchor captured right before prepending older history.
#[derive(Debug, Clone, PartialEq)]
pub struct TopAnchorSnapshot {
    pub item_id: String,
    pub offset_px: f32,
}

/// Pending upward history-load anchor tracked per thread key so reading position is restored
/// cleanly after `OlderTranscriptPageLoaded` / `RemoteTranscriptPageLoaded` prepends items.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingHistoryAnchor {
    pub thread_key: String,
    pub top_anchor: Option<TopAnchorSnapshot>,
}

/// Distinguishes the three transcript history pagination request kinds (`AUDIT_REPORT_R4 §4`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptPageKind {
    Older,
    Newer,
    UntilSeq,
}

/// Consolidated pagination, scroll-anchor, and detached-updates state for the active transcript.
#[derive(Debug, Clone)]
pub struct PaginationState {
    pub scroll_anchor: ScrollAnchorState,
    pub detached_updates: DetachedUpdates,
    pub pending_older: Option<PendingHistoryAnchor>,
    pub pending_older_cursor: Option<i64>,
    pub pending_newer_thread_key: Option<String>,
    pub pending_newer_cursor: Option<i64>,
    pub pending_until_seq: Option<(String, i64)>,
    pub pending_until_seq_cursor: Option<i64>,
    pub viewport: TranscriptViewportSnapshot,
    pub last_signed_seq: u64,
}

impl Default for PaginationState {
    fn default() -> Self {
        Self {
            scroll_anchor: ScrollAnchorState::AtBottom,
            detached_updates: DetachedUpdates::default(),
            pending_older: None,
            pending_older_cursor: None,
            pending_newer_thread_key: None,
            pending_newer_cursor: None,
            pending_until_seq: None,
            pending_until_seq_cursor: None,
            viewport: TranscriptViewportSnapshot {
                is_at_bottom: true,
                ..Default::default()
            },
            last_signed_seq: 0,
        }
    }
}

impl PaginationState {
    pub fn reset_for_thread_switch(&mut self) {
        self.scroll_anchor = ScrollAnchorState::AtBottom;
        self.detached_updates.clear();
        self.pending_older = None;
        self.pending_older_cursor = None;
        self.pending_newer_thread_key = None;
        self.pending_newer_cursor = None;
        self.pending_until_seq = None;
        self.pending_until_seq_cursor = None;
        self.viewport = TranscriptViewportSnapshot {
            is_at_bottom: true,
            ..Default::default()
        };
    }

    pub fn is_loading_older_for(&self, thread_key: &str) -> bool {
        self.pending_older
            .as_ref()
            .is_some_and(|p| p.thread_key == thread_key)
    }

    pub fn is_loading_newer_for(&self, thread_key: &str) -> bool {
        self.pending_newer_thread_key.as_deref() == Some(thread_key)
    }

    pub fn is_detached_from_bottom(&self) -> bool {
        !self.viewport.is_at_bottom && !matches!(self.scroll_anchor, ScrollAnchorState::AtBottom)
    }

    pub fn update_scroll_metrics(
        &mut self,
        offset_y: f32,
        content_height: f32,
        viewport_height: f32,
        top_item_id: Option<&str>,
    ) {
        let max_scroll = (content_height - viewport_height).max(0.0);
        let at_top = offset_y <= 2.0 || max_scroll <= 0.5;
        let at_bottom = max_scroll <= 0.5 || offset_y >= (max_scroll - 24.0).max(0.0);
        self.viewport.scroll_offset_y = offset_y;
        self.viewport.content_height = content_height;
        self.viewport.viewport_height = viewport_height;
        self.viewport.is_at_top = at_top;
        self.viewport.is_at_bottom = at_bottom;

        if at_bottom {
            self.scroll_anchor = ScrollAnchorState::AtBottom;
            self.detached_updates.clear();
        } else {
            self.scroll_anchor
                .on_user_scroll(false, top_item_id, offset_y);
        }
    }

    pub fn top_anchor_snapshot(&self) -> Option<TopAnchorSnapshot> {
        let first_id = self.viewport.visible_item_ids.first()?.clone();
        Some(TopAnchorSnapshot {
            item_id: first_id,
            offset_px: self.viewport.scroll_offset_y,
        })
    }
}

/// Pure guard for triggering upward history loading at the top viewport boundary (`WO-115` / GPUI parity).
pub const fn should_auto_load_earlier_on_scroll(
    delta_y_px: f32,
    at_top_boundary: bool,
    has_more_history: bool,
    already_loading: bool,
) -> bool {
    delta_y_px > 0.0 && at_top_boundary && has_more_history && !already_loading
}

/// Pure guard for triggering downward history loading at the bottom viewport boundary (`WO-115` / GPUI parity).
pub const fn should_auto_load_newer_on_scroll(
    delta_y_px: f32,
    at_bottom_boundary: bool,
    has_newer_history: bool,
    already_loading: bool,
) -> bool {
    delta_y_px < -0.5 && at_bottom_boundary && has_newer_history && !already_loading
}

/// Plans an upward (`Older`) transcript history page request strictly under
/// [`PageConsumer::Transcript`] (or `LoadRemoteTranscriptPage` for remote threads) without
/// invoking `cx.dispatch` while the caller holds a `RefCell` borrow on `pagination` (`B02`).
pub fn prepare_load_older_for_active_thread(
    ui: &UiStore,
    pagination: &mut PaginationState,
) -> Option<(TranscriptPageKind, Option<UiIntent>)> {
    let remote = ui.model.borrow().active_remote_thread.clone();
    if let Some(remote) = remote {
        let key = remote.draft_key();
        if pagination.is_loading_older_for(&key) || !remote.thread.has_older_history {
            return None;
        }
        let before_seq = remote.thread.earliest_loaded_seq?;
        let top_anchor = pagination.top_anchor_snapshot();
        pagination.pending_older = Some(PendingHistoryAnchor {
            thread_key: key,
            top_anchor,
        });
        pagination.pending_older_cursor = Some(before_seq);
        return Some((
            TranscriptPageKind::Older,
            Some(UiIntent::DispatchCore(Box::new(
                UiCommand::LoadRemoteTranscriptPage {
                    host_id: remote.host_id,
                    thread_id: remote.summary.thread_id,
                    shared_workspace_id: Some(remote.shared_workspace_id),
                    before_seq: Some(before_seq),
                    after_seq: None,
                    limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
                },
            ))),
        ));
    }

    let (thread_id, has_older, before_seq, has_archived_mem_pages) = {
        let model = ui.model.borrow();
        let thread = model.active_thread()?;
        (
            thread.id.clone(),
            thread.has_more_history(),
            thread.earliest_loaded_seq,
            !thread.archived_history_pages.is_empty(),
        )
    };
    if !has_older || pagination.is_loading_older_for(&thread_id) {
        return None;
    }

    let top_anchor = pagination.top_anchor_snapshot();
    if let Some(before_seq) = before_seq {
        pagination.pending_older = Some(PendingHistoryAnchor {
            thread_key: thread_id.clone(),
            top_anchor,
        });
        pagination.pending_older_cursor = Some(before_seq);
        return Some((
            TranscriptPageKind::Older,
            Some(UiIntent::LoadOlderTranscript {
                consumer: PageConsumer::Transcript,
                thread_id,
                before_seq,
                limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
            }),
        ));
    }

    if has_archived_mem_pages {
        let prepended = ui.model.borrow_mut().load_earlier_history(&thread_id);
        if prepended > 0 {
            let mut dirty = crate::store::DirtyFlags::default();
            dirty.mark_thread_list_rebuild(Origin::Local, thread_id);
            dirty.prompt_rail = true;
            ui.commit_dirty(&dirty);
            return Some((TranscriptPageKind::Older, None));
        }
    }

    None
}

/// Dispatches an upward (`Older`) transcript history page request strictly under
/// [`PageConsumer::Transcript`] (or `LoadRemoteTranscriptPage` for remote threads).
pub fn dispatch_load_older_for_active_thread(
    cx: &FeatureCtx,
    pagination: &mut PaginationState,
) -> Option<TranscriptPageKind> {
    let (kind, intent) = prepare_load_older_for_active_thread(&cx.store, pagination)?;
    if let Some(intent) = intent {
        cx.dispatch(intent);
    }
    Some(kind)
}

/// Plans a downward (`Newer`) transcript history page request strictly under
/// [`PageConsumer::Transcript`] (or `LoadRemoteTranscriptPage` for remote threads) without
/// invoking `cx.dispatch` while the caller holds a `RefCell` borrow on `pagination` (`B02`).
pub fn prepare_load_newer_for_active_thread(
    ui: &UiStore,
    pagination: &mut PaginationState,
) -> Option<(TranscriptPageKind, Option<UiIntent>)> {
    let remote = ui.model.borrow().active_remote_thread.clone();
    if let Some(remote) = remote {
        let key = remote.draft_key();
        if pagination.is_loading_newer_for(&key) || !remote.thread.has_newer_history {
            return None;
        }
        let after_seq = remote.thread.latest_loaded_seq?;
        pagination.pending_newer_thread_key = Some(key);
        pagination.pending_newer_cursor = Some(after_seq);
        return Some((
            TranscriptPageKind::Newer,
            Some(UiIntent::DispatchCore(Box::new(
                UiCommand::LoadRemoteTranscriptPage {
                    host_id: remote.host_id,
                    thread_id: remote.summary.thread_id,
                    shared_workspace_id: Some(remote.shared_workspace_id),
                    before_seq: None,
                    after_seq: Some(after_seq),
                    limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
                },
            ))),
        ));
    }

    let (thread_id, has_newer, after_seq) = {
        let model = ui.model.borrow();
        let thread = model.active_thread()?;
        (
            thread.id.clone(),
            thread.has_newer_history,
            thread.latest_loaded_seq,
        )
    };
    if !has_newer || pagination.is_loading_newer_for(&thread_id) {
        return None;
    }
    let after_seq = after_seq?;
    pagination.pending_newer_thread_key = Some(thread_id.clone());
    pagination.pending_newer_cursor = Some(after_seq);
    Some((
        TranscriptPageKind::Newer,
        Some(UiIntent::LoadNewerTranscript {
            consumer: PageConsumer::Transcript,
            thread_id,
            after_seq,
            limit: DEFAULT_TRANSCRIPT_PAGE_SIZE,
        }),
    ))
}

/// Dispatches a downward (`Newer`) transcript history page request strictly under
/// [`PageConsumer::Transcript`] (or `LoadRemoteTranscriptPage` for remote threads).
pub fn dispatch_load_newer_for_active_thread(
    cx: &FeatureCtx,
    pagination: &mut PaginationState,
) -> Option<TranscriptPageKind> {
    let (kind, intent) = prepare_load_newer_for_active_thread(&cx.store, pagination)?;
    if let Some(intent) = intent {
        cx.dispatch(intent);
    }
    Some(kind)
}

/// Dispatches a `LoadTranscriptUntilSeq` request strictly under `PageConsumer::Transcript`
/// (routed via `UiIntent::DispatchCore` into `dispatch.rs`'s `PageCoordinatorState` single-flight
/// coordinator) when jumping to an unloaded older `target_seq`.
pub fn dispatch_load_until_seq(
    cx: &FeatureCtx,
    pagination: &mut PaginationState,
    thread_id: String,
    target_seq: i64,
    before_seq: i64,
) -> TranscriptPageKind {
    pagination.pending_until_seq = Some((thread_id.clone(), target_seq));
    pagination.pending_until_seq_cursor = Some(before_seq);
    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::LoadTranscriptUntilSeq {
            thread_id,
            target_seq,
            before_seq,
        },
    )));
    TranscriptPageKind::UntilSeq
}

/// Checks `store.needs_page_reload` for the currently active local or remote thread and
/// dispatches an authoritative reload if needed (`P1-3` / `WO-207`).
pub fn maybe_reload_needed_active_page(cx: &FeatureCtx) -> bool {
    let active = cx.store.signals.active_thread.get_untracked();
    if let Some(tid) = active.local_thread_id {
        let key = (Origin::Local, tid.clone());
        if cx.store.needs_page_reload.borrow().contains(&key) {
            let is_archived = cx.store.model.borrow().is_thread_archived(&tid);
            let _ = cx
                .store
                .clear_thread_needs_page_reload(&Origin::Local, &tid);
            if !is_archived && !WorkbenchStore::is_optimistic_thread_id(&tid) {
                cx.dispatch(UiIntent::SelectThread {
                    host_id: None,
                    shared_workspace_id: None,
                    thread_id: tid,
                    target_seq: None,
                });
                return true;
            }
        }
    } else if let (Some(host_id), Some(tid)) = (active.remote_host_id, active.remote_thread_id) {
        let origin = Origin::Remote {
            host: host_id.clone(),
        };
        let key = (origin.clone(), tid.clone());
        if cx.store.needs_page_reload.borrow().contains(&key) {
            let shared_workspace_id = cx
                .store
                .model
                .borrow()
                .active_remote_thread
                .as_ref()
                .filter(|r| r.host_id == host_id && r.summary.thread_id == tid)
                .map(|r| r.shared_workspace_id.clone());
            let _ = cx.store.clear_thread_needs_page_reload(&origin, &tid);
            cx.dispatch(UiIntent::SelectThread {
                host_id: Some(host_id),
                shared_workspace_id,
                thread_id: tid,
                target_seq: None,
            });
            return true;
        }
    }
    false
}

/// Evaluates a [`RevealAnnotationRequest`] against the active thread, protecting its target
/// [`RowKey`] in `UiStore::rows` and returning any follow-up `UiIntent` (select thread or load
/// older history) WITHOUT dispatching while the caller holds `pagination.borrow_mut()` (`B02`).
pub fn prepare_reveal_request(
    ui: &UiStore,
    pagination: &mut PaginationState,
    req: &RevealAnnotationRequest,
    cancelled_sig: nsh_core::prelude::Signal<bool>,
) -> (RevealHandle, bool, Option<UiIntent>) {
    let row_key = match &req.host_id {
        Some(host) => RowKey::remote(host.clone(), req.thread_id.clone(), req.item_id.clone()),
        None => RowKey::local(req.thread_id.clone(), req.item_id.clone()),
    };

    // Protect the reveal target row immediately (including after row recycle).
    {
        let mut rows = ui.rows.borrow_mut();
        rows.protect_row(row_key.clone());
    }

    cancelled_sig.set(false);
    let handle = RevealHandle {
        request_id: req.request_id,
        row_key,
        annotation_id: req.annotation_id.clone(),
        cancelled: cancelled_sig,
    };

    let (is_active_target, is_resident, has_older) = {
        let model = ui.model.borrow();
        let active_matches = match &req.host_id {
            Some(h) => model
                .active_remote_thread
                .as_ref()
                .is_some_and(|r| r.host_id == *h && r.summary.thread_id == req.thread_id),
            None => {
                model.active_remote_thread.is_none()
                    && model.active_thread_id.as_deref() == Some(req.thread_id.as_str())
            }
        };
        if !active_matches {
            (false, false, false)
        } else if let Some(thread) = model.active_display_thread() {
            let resident = thread.find_transcript_item_index(&req.item_id).is_some();
            (true, resident, thread.has_more_history())
        } else {
            (true, false, false)
        }
    };

    if !is_active_target {
        return (
            handle,
            false,
            Some(UiIntent::SelectThread {
                host_id: req.host_id.clone(),
                shared_workspace_id: None,
                thread_id: req.thread_id.clone(),
                target_seq: None,
            }),
        );
    }

    let follow_intent = if !is_resident && has_older {
        prepare_load_older_for_active_thread(ui, pagination).and_then(|(_, intent)| intent)
    } else {
        None
    };

    (handle, is_resident, follow_intent)
}

/// Evaluates a [`RevealAnnotationRequest`] against the active thread, protecting its target
/// [`RowKey`] in `UiStore::rows`, requesting missing history pages when needed, and returning
/// whether the target row is already resident.
pub fn begin_reveal_request(
    cx: &FeatureCtx,
    pagination: &mut PaginationState,
    req: &RevealAnnotationRequest,
    cancelled_sig: nsh_core::prelude::Signal<bool>,
) -> (RevealHandle, bool) {
    let (handle, is_resident, follow_intent) =
        prepare_reveal_request(&cx.store, pagination, req, cancelled_sig);
    if let Some(intent) = follow_intent {
        cx.dispatch(intent);
    }
    (handle, is_resident)
}

/// Cancels an active [`RevealHandle`] (on user manual scroll, thread switch, or archive) and
/// immediately releases its row eviction protection in `UiStore::rows`.
pub fn cancel_and_release_reveal(ui: &UiStore, handle: &mut Option<RevealHandle>) {
    if let Some(active) = handle.take() {
        active.cancel();
        ui.rows.borrow_mut().unprotect_row(&active.row_key);
    }
}

/// Precise ownership guard determining whether an incoming local `OlderTranscriptPageLoaded`
/// or `NewerTranscriptPageLoaded` event actually belongs to the main `PageConsumer::Transcript`
/// pipeline (`P2-2`).
///
/// - Rejects pages arriving during `PageCoordinatorState::is_read_isolated()`.
/// - Rejects pages written to `ui.transient.library_inspector_page`.
/// - Rejects pages when `older_in_flight` / `newer_in_flight` is still occupied (meaning reducer
///   did NOT consume the in-flight slot for this event), WITHOUT rejecting when a queued next
///   Transcript request was just promoted into `older_pending_dispatch` / `queued_older_transcript`.
/// - When `LibraryInspector` has been active in this direction (`inspector_*_generation > 0`),
///   rejects inspector-only directions (`transcript_*_generation == 0`) and verifies that `page`
///   was actually applied to the local thread in `ui.model` so stale `LibraryInspector` pages
///   dropped by the reducer never clear main transcript state or falsely trigger `CursorStalled`.
pub fn is_accepted_local_transcript_page(
    ui: &UiStore,
    page: &TranscriptPage,
    direction: PageDirection,
) -> bool {
    let (
        is_isolated,
        has_in_flight,
        inspector_gen,
        transcript_gen,
        pending_dispatch_transcript_cursor,
    ) = {
        let coord = ui.page_coordinator.borrow();
        match direction {
            PageDirection::Older => (
                coord.is_read_isolated(),
                coord.older_in_flight.is_some(),
                coord.inspector_older_generation,
                coord.transcript_older_generation,
                coord
                    .older_pending_dispatch
                    .as_ref()
                    .filter(|r| {
                        r.consumer == PageConsumer::Transcript && r.thread_id == page.thread_id
                    })
                    .map(|r| r.cursor_seq),
            ),
            PageDirection::Newer => (
                coord.is_read_isolated(),
                coord.newer_in_flight.is_some(),
                coord.inspector_newer_generation,
                coord.transcript_newer_generation,
                coord
                    .newer_pending_dispatch
                    .as_ref()
                    .filter(|r| {
                        r.consumer == PageConsumer::Transcript && r.thread_id == page.thread_id
                    })
                    .map(|r| r.cursor_seq),
            ),
        }
    };

    if is_isolated || has_in_flight {
        return false;
    }
    if ui.transient.borrow().library_inspector_page.as_ref() == Some(page) {
        return false;
    }

    if inspector_gen > 0 && transcript_gen == 0 {
        return false;
    }

    // P2-2: ALWAYS verify that `page` was actually applied to the local thread in `ui.model`
    // (regardless of whether `LibraryInspector` has ever been used), so stale/invalid-generation
    // Transcript pages dropped by the reducer NEVER clear main pagination or latch `CursorStalled`.
    let model = ui.model.borrow();
    let Some(thread) = model
        .threads
        .iter()
        .find(|t| t.id == page.thread_id)
        .or_else(|| {
            model
                .viewing_archived_thread
                .as_ref()
                .filter(|t| t.id == page.thread_id)
        })
    else {
        return false;
    };
    if !page
        .items
        .iter()
        .all(|s| thread.find_transcript_item_index(s.item.id()).is_some())
    {
        return false;
    }
    match direction {
        PageDirection::Older => {
            if let Some(pe) = page.earliest_seq
                && !thread.earliest_loaded_seq.is_some_and(|te| te <= pe)
            {
                return false;
            }
            if thread.has_older_history != page.has_more {
                return false;
            }
            if page.items.is_empty()
                && page.has_more
                && let Some(next_cursor) = pending_dispatch_transcript_cursor
                && page.earliest_seq.is_none_or(|pe| pe >= next_cursor)
            {
                return false;
            }
        }
        PageDirection::Newer => {
            if let Some(pl) = page.latest_seq
                && !thread.latest_loaded_seq.is_some_and(|tl| tl >= pl)
            {
                return false;
            }
            if thread.has_newer_history != page.has_newer {
                return false;
            }
            if page.items.is_empty()
                && page.has_newer
                && let Some(next_cursor) = pending_dispatch_transcript_cursor
                && page.latest_seq.is_none_or(|pl| pl <= next_cursor)
            {
                return false;
            }
        }
    }

    true
}

/// Signs render-latency visibility STRICTLY for the non-empty `visible_item_ids` currently
/// displayed in the active transcript (`AUDIT_REPORT_R4 §4 / R7` — zero-row sets MUST skip!).
pub fn sign_visible_transcript_latency(
    ui: &UiStore,
    viewport: &TranscriptViewportSnapshot,
    through_seq: u64,
    presented_at: Instant,
) -> usize {
    if viewport.visible_item_ids.is_empty() || through_seq == 0 {
        return 0;
    }
    let active = ui.signals.active_thread.get_untracked();
    let scope = if let (Some(host_id), Some(thread_id)) =
        (active.remote_host_id, active.remote_thread_id)
    {
        VisibleContentScope::remote(host_id, thread_id)
            .with_visible_items(viewport.visible_item_ids.clone())
    } else if let Some(thread_id) = active.local_thread_id {
        let model = ui.model.borrow();
        if model.is_viewing_archived_thread() || model.is_thread_archived(&thread_id) {
            return 0;
        }
        VisibleContentScope::local(thread_id).with_visible_items(viewport.visible_item_ids.clone())
    } else {
        return 0;
    };
    mark_render_latency_presented_for_scope("workbench", &scope, through_seq, presented_at)
}
