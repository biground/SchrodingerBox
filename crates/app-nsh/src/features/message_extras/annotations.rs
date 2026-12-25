//! Multi-color persistent `RangeHighlight` synchronization, `SourceMap` bidirectional
//! UTF-8 <-> UTF-16 offset projection, highlight hit interaction, and in-place annotation
//! popover UI (`WO-210`, `WO-200 §2`, `R2 §四`, GPUI `annotations.rs` 1:1).
//!
//! Strictly reuses `207`'s exact [`nsh_base::TextViewAnnotations`] handle passed via
//! [`MessageHostContext`] and `features::transcript::coords` projections without modifying
//! `features/transcript/**`.

use std::ops::Range;
use std::rc::Rc;

use nsh_base::{HighlightHit, RangeHighlight, SourceMap, TextViewRange};
use nsh_core::element::{input, try_os};
use nsh_core::prelude::*;
use workbench_core::model::{
    AnchorLinkifiedMarkdown, AnnotationSourceSpan, DraftAnnotation, TranscriptItem, WorkbenchStore,
    split_trailing_file_paths,
};

use crate::contracts::ports::{
    ACTION_DOMAIN_AUXILIARY, ACTION_ENQUEUE_BTW_SELECTION, BtwSelectionPayload,
};
use crate::contracts::{
    DraftMutation, FeatureCtx, MessageHostContext, RevealAnnotationRequest, UiIntent,
    is_diff_annotation,
};
use crate::features::transcript::coords::{
    SelectionPlainSpan, StructuredAnnotationSelectionPayload, UserMessageMarkdown,
    format_user_message_markdown, resolve_display_user_message_annotations,
};
use crate::store::{DirtyFlags, Origin, RowKey, UiStore};
use crate::theme::{NshTheme, TOAST_DEFAULT_DURATION, ToastTone, current_theme};

use super::{MessageExtrasController, extras_prose_font_px, extras_ui_font_px};

/// Highlight precedence tiers (`WO-200 §2.1`: focused > search > draft > submitted).
pub const PRIORITY_SUBMITTED: u8 = 10;
pub const PRIORITY_DRAFT: u8 = 20;
pub const PRIORITY_SEARCH: u8 = 30;
pub const PRIORITY_FOCUSED: u8 = 40;

/// Bounded upper cap on deferred `request_animation_frame` resync attempts while waiting for
/// `TextView` to publish its initial `SourceMap` (`P1-1`).
pub const MAX_SOURCEMAP_RESYNC_ATTEMPTS: u8 = 4;

/// Display Markdown coordinate bridge between raw Markdown (`R`) and `TextView` input (`D`).
#[derive(Debug, Clone)]
pub enum DisplayProjection {
    Raw,
    UserMessage(UserMessageMarkdown),
    Linkified(AnchorLinkifiedMarkdown),
}

impl DisplayProjection {
    pub fn raw_to_display_range(&self, raw_range: Range<usize>) -> Range<usize> {
        match self {
            Self::Raw => raw_range,
            Self::UserMessage(umd) => umd.raw_to_display_range(raw_range),
            Self::Linkified(link) => link.raw_to_display_range(raw_range),
        }
    }

    pub fn display_to_raw_range(
        &self,
        display_range: Range<usize>,
        raw_len: usize,
    ) -> Range<usize> {
        match self {
            Self::Raw => {
                let s = display_range.start.min(raw_len);
                let e = display_range.end.min(raw_len).max(s);
                s..e
            }
            Self::UserMessage(umd) => umd.display_to_raw_range(display_range, raw_len),
            Self::Linkified(link) => link.display_to_raw_range(display_range, raw_len),
        }
    }
}

/// Active in-place annotation popover state for creating or editing a note on a message excerpt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnotationPopoverState {
    /// Row where the popover UI is currently mounted/displayed (may be a secondary span row `B`).
    pub row_key: RowKey,
    /// Authoritative primary anchor row (`ann.target_item_id`, e.g. row `A`) preserved across
    /// edits, quote-only saves, and `/btw` routing (`B06`).
    pub primary_row_key: RowKey,
    pub annotation_id: Option<String>,
    pub source_range: Range<usize>,
    pub extra_ranges: Vec<AnnotationSourceSpan>,
    pub plain_range: Option<(usize, usize)>,
    pub quote: String,
    pub draft_note: String,
    pub is_submitted_readonly: bool,
}

fn draft_owner_key_for_row(row_key: &RowKey) -> Option<String> {
    if row_key.thread.trim().is_empty() {
        return None;
    }
    match &row_key.origin {
        Origin::Local => Some(row_key.thread.clone()),
        Origin::Remote { host } => Some(WorkbenchStore::remote_draft_key(host, &row_key.thread)),
    }
}

/// Builds an [`AnnotationPopoverState`] when opening an existing annotation from either its
/// primary row or any secondary cross-message span row (`B06`): `row_key` tracks the mounted
/// display row while `primary_row_key` strictly preserves `ann.target_item_id`.
pub fn build_popover_state_for_existing_annotation(
    mounted_row_key: &RowKey,
    ann: &DraftAnnotation,
    is_submitted_readonly: bool,
) -> AnnotationPopoverState {
    let primary_row_key = RowKey {
        origin: mounted_row_key.origin.clone(),
        thread: mounted_row_key.thread.clone(),
        item: ann.target_item_id.clone(),
    };
    AnnotationPopoverState {
        row_key: mounted_row_key.clone(),
        primary_row_key,
        annotation_id: Some(ann.id.clone()),
        source_range: ann.primary_range(),
        extra_ranges: ann.extra_ranges.clone(),
        plain_range: None,
        quote: ann.quote.clone(),
        draft_note: ann.note.clone(),
        is_submitted_readonly,
    }
}

/// Opens the annotation popover in response to a highlight click on `mounted_row_key` (`B06`).
pub fn open_popover_from_highlight_click(
    ui: &UiStore,
    ctrl: &MessageExtrasController,
    mounted_row_key: &RowKey,
    ann_id: &str,
    restore_focus: Option<Rc<dyn Fn()>>,
) -> bool {
    if ann_id.starts_with("search:") || ann_id.starts_with("focus-locate:") {
        return false;
    }
    *ctrl.focused_annotation_id.borrow_mut() = Some(ann_id.to_owned());
    let opened =
        if let Some((ann, is_submitted)) = find_annotation_by_id(ui, mounted_row_key, ann_id) {
            open_annotation_popover(
                ui,
                ctrl,
                build_popover_state_for_existing_annotation(mounted_row_key, &ann, is_submitted),
                restore_focus,
            );
            true
        } else {
            false
        };
    ctrl.bump_annotations();
    opened
}

/// Opens the annotation popover in response to a chip click on `mounted_row_key` (`B06`).
pub fn open_popover_from_chip_click(
    ui: &UiStore,
    ctrl: &MessageExtrasController,
    mounted_row_key: &RowKey,
    ann: &DraftAnnotation,
    is_submitted: bool,
    restore_focus: Option<Rc<dyn Fn()>>,
) {
    *ctrl.focused_annotation_id.borrow_mut() = Some(ann.id.clone());
    open_annotation_popover(
        ui,
        ctrl,
        build_popover_state_for_existing_annotation(mounted_row_key, ann, is_submitted),
        restore_focus,
    );
}

/// Commits a popover "Save note" or "Quote only (Q)" mutation without ever rebinding an existing
/// cross-message annotation's primary anchor to the mounted secondary row (`B06`).
pub fn commit_popover_annotation_upsert(
    cx: &FeatureCtx,
    ctrl: &MessageExtrasController,
    pop: &AnnotationPopoverState,
    note: String,
    quote_only: bool,
) -> bool {
    if pop.is_submitted_readonly {
        return false;
    }
    let next_note = if quote_only {
        String::new()
    } else {
        note.trim().to_owned()
    };
    let target_owner = draft_owner_key_for_row(&pop.primary_row_key);
    let resolved: Option<(u64, DraftAnnotation)> = {
        let model = cx.store.model.borrow();
        let ver = model.draft_version_for(target_owner.as_deref());
        let built = if let Some(ref existing_id) = pop.annotation_id {
            if let Some(live_ann) = model
                .draft_annotations_for(target_owner.as_deref())
                .iter()
                .find(|a| a.id == *existing_id)
            {
                // B06: preserve byte-for-byte `target_item_id`, `primary_range()`,
                // `extra_ranges`, and `quote` from the authoritative live draft annotation;
                // mutate ONLY `note`!
                Some(
                    DraftAnnotation::new(
                        live_ann.id.clone(),
                        live_ann.target_item_id.clone(),
                        live_ann.primary_range(),
                        live_ann.quote.clone(),
                        next_note,
                    )
                    .with_extra_ranges(live_ann.extra_ranges.clone()),
                )
            } else {
                // D10: editing an existing annotation that was concurrently deleted (e.g. from the
                // composer attachment chip while the popover remained open) MUST NEVER resurrect
                // it from the stale popover snapshot!
                None
            }
        } else {
            let prefix = if quote_only { "quote" } else { "ann" };
            let id = format!("{prefix}-{}", cx.store.next_reveal_request_id());
            Some(
                DraftAnnotation::new(
                    id,
                    pop.primary_row_key.item.clone(),
                    pop.source_range.clone(),
                    pop.quote.clone(),
                    next_note,
                )
                .with_extra_ranges(pop.extra_ranges.clone()),
            )
        };
        built.map(|ann| (ver, ann))
    };
    let Some((current_version, ann)) = resolved else {
        let _ = close_annotation_popover(&cx.store, ctrl);
        let id = cx.store.toast.borrow_mut().show(
            ToastTone::Warning,
            "该批注已被移除，未保存修改；如需添加请重新划选文本".to_owned(),
        );
        cx.store.signals.toast_action.set(None);
        cx.store.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
        let mut dirty = DirtyFlags::default();
        dirty.toast = true;
        cx.store.commit_dirty(&dirty);
        return false;
    };
    cx.dispatch(UiIntent::MutateDraft {
        target_owner,
        expected_version: Some(current_version),
        mutation: DraftMutation::UpsertAnnotation(ann),
    });
    let _ = close_annotation_popover(&cx.store, ctrl);
    true
}

/// Authoritative raw Markdown spans resolved from a [`StructuredAnnotationSelectionPayload`]
/// through `SourceMap` (`plain_range_to_raw_ranges`, `P1-03`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAnnotationSpans {
    pub primary_row_key: RowKey,
    pub primary_range: Range<usize>,
    pub extra_ranges: Vec<AnnotationSourceSpan>,
}

/// Builds the exact [`DisplayProjection`] and raw Markdown source slice for a finalized message
/// row, returning `None` for streaming messages or non-message items (`P1-03`).
pub fn build_display_projection_for_item<'a>(
    item: &'a TranscriptItem,
) -> Option<(DisplayProjection, &'a str)> {
    match item {
        TranscriptItem::AssistantMessage {
            is_streaming: true, ..
        } => None,
        TranscriptItem::AssistantMessage { content, .. } => {
            Some((DisplayProjection::Raw, content.as_str()))
        }
        TranscriptItem::UserMessage {
            content,
            annotations,
            ..
        } => {
            let (display_content, _) =
                resolve_display_user_message_annotations(content, annotations);
            let (body, _) = split_trailing_file_paths(&display_content);
            let umd = format_user_message_markdown(body);
            Some((DisplayProjection::UserMessage(umd), content.as_str()))
        }
        _ => None,
    }
}

/// Returns `true` strictly when `req` targets the exact `(origin, thread, item)` of `row_key`
/// (`P2-02`: never collapses local and remote sessions with identical `thread_id`/`item_id`).
pub fn matches_reveal_request(req: &RevealAnnotationRequest, row_key: &RowKey) -> bool {
    let origin_matches = match (&req.host_id, &row_key.origin) {
        (None, Origin::Local) => true,
        (Some(h), Origin::Remote { host }) => h == host,
        _ => false,
    };
    origin_matches && req.thread_id == row_key.thread && req.item_id == row_key.item
}

/// Resolves a [`StructuredAnnotationSelectionPayload`] to exact raw Markdown UTF-8 byte spans
/// strictly via [`plain_range_to_raw_ranges`] + authoritative [`SourceMap`] (`P1-03`).
///
/// Fails closed (`None`) whenever the active session no longer matches `row_key`, `content_version`
/// drifted, the item is still streaming, or any span's `SourceMap` is unavailable or unmappable.
pub fn resolve_selection_payload_to_raw_spans(
    ui: &UiStore,
    payload: &StructuredAnnotationSelectionPayload,
    lookup_source_map: impl Fn(&RowKey) -> Option<Rc<SourceMap>>,
) -> Option<ResolvedAnnotationSpans> {
    if payload.selected_text.trim().is_empty() {
        return None;
    }

    let fallback_span = [SelectionPlainSpan {
        row_key: payload.row_key.clone(),
        content_version: payload.content_version,
        start_utf16: payload.start_utf16,
        end_utf16: payload.end_utf16,
    }];
    let spans: &[SelectionPlainSpan] = if payload.spans.is_empty() {
        &fallback_span
    } else {
        &payload.spans
    };

    let model = ui.model.borrow();
    let active_matches = match &payload.row_key.origin {
        Origin::Remote { host } => model
            .active_remote_thread
            .as_ref()
            .is_some_and(|r| r.host_id == *host && r.summary.thread_id == payload.row_key.thread),
        Origin::Local => {
            model.active_remote_thread.is_none()
                && (model.active_thread_id.as_deref() == Some(payload.row_key.thread.as_str())
                    || model
                        .viewing_archived_thread
                        .as_ref()
                        .is_some_and(|t| t.id == payload.row_key.thread))
        }
    };
    if !active_matches {
        return None;
    }

    let transcript =
        lookup_thread_transcript(&model, &payload.row_key.origin, &payload.row_key.thread)?;
    let mut resolved: Vec<(RowKey, Range<usize>)> = Vec::new();

    for span in spans {
        if span.start_utf16 >= span.end_utf16
            || span.row_key.origin != payload.row_key.origin
            || span.row_key.thread != payload.row_key.thread
        {
            return None;
        }
        if let Some(slot) = ui.rows.borrow().get_slot(&span.row_key)
            && slot.content_rev.get_untracked() != span.content_version
        {
            return None;
        }
        let item = transcript.iter().find(|it| it.id() == span.row_key.item)?;
        let (projection, raw_content) = build_display_projection_for_item(item)?;
        let sm = lookup_source_map(&span.row_key)?;
        let raw_ranges = plain_range_to_raw_ranges(
            TextViewRange::new(span.start_utf16, span.end_utf16),
            &projection,
            Some(sm.as_ref()),
            "",
            raw_content.len(),
        );
        if raw_ranges.is_empty() {
            return None;
        }
        for raw_range in raw_ranges {
            if raw_range.start >= raw_range.end
                || raw_range.end > raw_content.len()
                || !raw_content.is_char_boundary(raw_range.start)
                || !raw_content.is_char_boundary(raw_range.end)
                || raw_content[raw_range.clone()].trim().is_empty()
            {
                return None;
            }
            resolved.push((span.row_key.clone(), raw_range));
        }
    }

    let mut iter = resolved.into_iter();
    let (primary_row_key, primary_range) = iter.next()?;
    let extra_ranges: Vec<AnnotationSourceSpan> = iter
        .map(|(rk, range)| AnnotationSourceSpan {
            target_item_id: rk.item,
            source_start: range.start,
            source_end: range.end,
        })
        .collect();

    Some(ResolvedAnnotationSpans {
        primary_row_key,
        primary_range,
        extra_ranges,
    })
}

/// Constructs a complete, target-preserving [`BtwSelectionPayload`] for a real non-empty
/// transcript selection (`207` B key & `210` popover `/btw` button, `P1-04`).
pub fn build_btw_selection_payload_for_row(
    ui: &UiStore,
    row_key: &RowKey,
    start_utf16: usize,
    end_utf16: usize,
    selected_text: String,
) -> Option<BtwSelectionPayload> {
    let trimmed = selected_text.trim().to_owned();
    if trimmed.is_empty() || row_key.item.trim().is_empty() {
        return None;
    }
    let model = ui.model.borrow();
    let (host_id, shared_workspace_id, item_seq) = match &row_key.origin {
        Origin::Local => {
            let seq = model
                .threads
                .iter()
                .find(|t| t.id == row_key.thread)
                .or_else(|| {
                    model
                        .viewing_archived_thread
                        .as_ref()
                        .filter(|t| t.id == row_key.thread)
                })
                .and_then(|t| {
                    let from_anchor = model
                        .prompt_anchors_for_thread(t)
                        .into_iter()
                        .find(|a| a.item_id == row_key.item)
                        .map(|a| a.item_seq);
                    from_anchor.or_else(|| {
                        let base = t.earliest_loaded_seq?;
                        let ix = t.find_transcript_item_index(&row_key.item)?;
                        Some(base.saturating_add(ix as i64))
                    })
                });
            (None, None, seq)
        }
        Origin::Remote { host } => {
            let remote = model
                .active_remote_thread
                .as_ref()
                .filter(|r| r.host_id == *host && r.summary.thread_id == row_key.thread);
            let sws = remote.map(|r| r.shared_workspace_id.clone());
            let seq = remote.and_then(|r| {
                r.items_by_seq
                    .iter()
                    .find_map(|(&s, entry)| (entry.item.id() == row_key.item).then_some(s))
                    .or_else(|| {
                        let base = r.thread.earliest_loaded_seq?;
                        let ix = r.thread.find_transcript_item_index(&row_key.item)?;
                        Some(base.saturating_add(ix as i64))
                    })
            });
            (Some(host.clone()), sws, seq)
        }
    };

    let thread_id = (!row_key.thread.trim().is_empty()).then(|| row_key.thread.clone());
    if end_utf16 <= start_utf16 {
        return None;
    }

    Some(BtwSelectionPayload {
        host_id,
        shared_workspace_id,
        thread_id,
        item_id: row_key.item.clone(),
        item_seq,
        start_utf16,
        end_utf16,
        selected_text: trimmed,
    })
}

/// Projects a raw Markdown UTF-8 byte range (`R`) into `TextView` plain-text UTF-16 ranges (`P`)
/// through `projection` (`R -> D`) and `nsh_base::SourceMap` (`D -> P`).
///
/// `P1-A` invariant: NEVER guess Markdown formatting via a character allowlist! Whenever
/// `source_map` is `None`, strictly return an empty `Vec` and wait for `TextView` to mount and
/// publish its authoritative `SourceMap` via deferred RAF resync.
pub fn raw_range_to_plain_ranges(
    raw_range: Range<usize>,
    projection: &DisplayProjection,
    source_map: Option<&SourceMap>,
    _display_text: &str,
) -> Vec<TextViewRange> {
    if raw_range.start >= raw_range.end {
        return Vec::new();
    }
    let display_range = projection.raw_to_display_range(raw_range);
    if display_range.start >= display_range.end {
        return Vec::new();
    }
    let Some(sm) = source_map else {
        return Vec::new();
    };
    sm.plain_ranges(display_range)
}

/// Projects a `TextView` plain-text UTF-16 range (`P`) back to original raw Markdown UTF-8 byte
/// ranges (`R`) through `nsh_base::SourceMap` (`P -> D`) and `projection` (`D -> R`).
///
/// Strictly requires an authoritative `SourceMap`; returns empty when `source_map` is `None`.
pub fn plain_range_to_raw_ranges(
    plain_range: TextViewRange,
    projection: &DisplayProjection,
    source_map: Option<&SourceMap>,
    _display_text: &str,
    raw_len: usize,
) -> Vec<Range<usize>> {
    if plain_range.start >= plain_range.end {
        return Vec::new();
    }
    let Some(sm) = source_map else {
        return Vec::new();
    };
    sm.source_ranges(plain_range)
        .into_iter()
        .map(|dr| projection.display_to_raw_range(dr, raw_len))
        .filter(|rr| rr.start < rr.end)
        .collect()
}

/// Outcome of projecting highlights for a message row, indicating whether `SourceMap` is still
/// pending on formatted Markdown so `sync_message_annotations_host` can schedule a bounded resync.
#[derive(Debug, Clone)]
pub struct HighlightBuildResult {
    pub highlights: Vec<RangeHighlight>,
    pub deferred_for_sourcemap: bool,
}

/// Collects all [`RangeHighlight`] entries (submitted, draft, search jump, focused) targeting
/// `row_key.item`, mapped via `SourceMap` onto `TextView`'s UTF-16 plain-text offsets.
///
/// Strictly skips streaming `AssistantMessage`s and aligns `UserMessage` body extraction with
/// `207`'s `split_trailing_file_paths` (`P2-9`).
pub fn build_item_range_highlights_detailed(
    model: &WorkbenchStore,
    row_key: &RowKey,
    item: &TranscriptItem,
    source_map: Option<&SourceMap>,
    focused_annotation_id: Option<&str>,
    theme: &NshTheme,
) -> HighlightBuildResult {
    let projection = match item {
        TranscriptItem::AssistantMessage {
            is_streaming: true, ..
        } => {
            return HighlightBuildResult {
                highlights: Vec::new(),
                deferred_for_sourcemap: false,
            };
        }
        TranscriptItem::AssistantMessage { .. } => DisplayProjection::Raw,
        TranscriptItem::UserMessage {
            content,
            annotations,
            ..
        } => {
            // P2-9: align 1:1 with `features/transcript/row.rs` (`resolve_display_user_message_annotations`
            // -> `split_trailing_file_paths` -> `format_user_message_markdown(body)`).
            let (display_content, _) =
                resolve_display_user_message_annotations(content, annotations);
            let (body, _) = split_trailing_file_paths(&display_content);
            let umd = format_user_message_markdown(body);
            DisplayProjection::UserMessage(umd)
        }
        _ => {
            return HighlightBuildResult {
                highlights: Vec::new(),
                deferred_for_sourcemap: false,
            };
        }
    };

    let mut out = Vec::new();
    let mut saw_any_target_span = false;
    let submitted_color = theme.annotation_submitted_highlight();
    let draft_color = theme.annotation_draft_highlight();
    let focused_color = theme.annotation_focused_highlight();
    let search_color = theme.search_match_highlight();
    let hover_color = theme.annotation_amber_soft();

    // 1. Submitted annotations carried by UserMessages in the exact same (origin, thread).
    if let Some(transcript) = lookup_thread_transcript(model, &row_key.origin, &row_key.thread) {
        for msg in transcript {
            if let TranscriptItem::UserMessage { annotations, .. } = msg {
                for ann in annotations {
                    if is_diff_annotation(ann) {
                        continue;
                    }
                    let is_focused = focused_annotation_id == Some(ann.id.as_str());
                    let (priority, color) = if is_focused {
                        (PRIORITY_FOCUSED, focused_color)
                    } else {
                        (PRIORITY_SUBMITTED, submitted_color)
                    };
                    for (tid, raw_range) in ann.all_spans() {
                        if tid != row_key.item {
                            continue;
                        }
                        saw_any_target_span = true;
                        for plain_range in
                            raw_range_to_plain_ranges(raw_range, &projection, source_map, "")
                        {
                            out.push(RangeHighlight {
                                id: SharedString::from(ann.id.clone()),
                                range: plain_range,
                                priority,
                                color,
                                hover: Some(hover_color),
                                active: Some(focused_color),
                            });
                        }
                    }
                }
            }
        }
    }

    // 2. Unsent draft annotations for this thread's draft owner.
    let draft_owner_key = match &row_key.origin {
        Origin::Local => Some(row_key.thread.clone()),
        Origin::Remote { host } => Some(WorkbenchStore::remote_draft_key(host, &row_key.thread)),
    };
    for ann in model.draft_annotations_for(draft_owner_key.as_deref()) {
        if is_diff_annotation(ann) {
            continue;
        }
        let is_focused = focused_annotation_id == Some(ann.id.as_str());
        let (priority, color) = if is_focused {
            (PRIORITY_FOCUSED, focused_color)
        } else {
            (PRIORITY_DRAFT, draft_color)
        };
        for (tid, raw_range) in ann.all_spans() {
            if tid != row_key.item {
                continue;
            }
            saw_any_target_span = true;
            for plain_range in raw_range_to_plain_ranges(raw_range, &projection, source_map, "") {
                out.push(RangeHighlight {
                    id: SharedString::from(ann.id.clone()),
                    range: plain_range,
                    priority,
                    color,
                    hover: Some(hover_color),
                    active: Some(focused_color),
                });
            }
        }
    }

    // 3. Optional active search jump highlight targeting this exact local item.
    if row_key.origin == Origin::Local
        && let Some(ref jump) = model.active_search_jump
        && jump.thread_id == row_key.thread
        && jump.item_id == row_key.item
        && let Some(ref span) = jump.source_highlight
    {
        saw_any_target_span = true;
        for plain_range in raw_range_to_plain_ranges(span.as_range(), &projection, source_map, "") {
            out.push(RangeHighlight {
                id: SharedString::from(format!("search:{}", jump.item_id)),
                range: plain_range,
                priority: PRIORITY_SEARCH,
                color: search_color,
                hover: None,
                active: None,
            });
        }
    }

    let deferred_for_sourcemap = source_map.is_none() && saw_any_target_span;

    HighlightBuildResult {
        highlights: out,
        deferred_for_sourcemap,
    }
}

/// Convenience wrapper returning only the resolved [`RangeHighlight`] list.
pub fn build_item_range_highlights(
    model: &WorkbenchStore,
    row_key: &RowKey,
    item: &TranscriptItem,
    source_map: Option<&SourceMap>,
    focused_annotation_id: Option<&str>,
    theme: &NshTheme,
) -> Vec<RangeHighlight> {
    build_item_range_highlights_detailed(
        model,
        row_key,
        item,
        source_map,
        focused_annotation_id,
        theme,
    )
    .highlights
}

/// Synchronizes persistent highlights, active focus, hover/press callbacks, deferred first-mount
/// `SourceMap` resync (`P1-1`), and cancellable `reveal_precise` directly onto `207`'s shared
/// `host.annotations` (`TextViewAnnotations`).
///
/// Returns `true` when `SourceMap` was not yet available for formatted Markdown and a bounded
/// resync was armed.
pub fn sync_message_annotations_host(
    cx: &FeatureCtx,
    ctrl: &Rc<MessageExtrasController>,
    host: &MessageHostContext,
    item: &TranscriptItem,
    annotations_rev: u64,
    composer_rev: u64,
) -> bool {
    let theme = current_theme();
    ctrl.register_row_annotations(host.row_key.clone(), host.annotations.clone());
    let focused_id = ctrl.focused_annotation_id.borrow().clone();
    let source_map = host
        .annotations
        .source_map()
        .or_else(|| ctrl.lookup_row_source_map(&host.row_key));

    let mut built = {
        let model = cx.store.model.borrow();
        build_item_range_highlights_detailed(
            &model,
            &host.row_key,
            item,
            source_map.as_deref(),
            focused_id.as_deref(),
            &theme,
        )
    };

    if source_map.is_some() {
        ctrl.sourcemap_resync_attempts
            .borrow_mut()
            .remove(&host.row_key);
    }

    let revision = host
        .content_rev
        .wrapping_mul(31)
        .wrapping_add(annotations_rev)
        .wrapping_mul(17)
        .wrapping_add(composer_rev);

    // P2-02: read live `pending_reveal_annotation` matching FULL `RowKey` (`origin`, `thread`,
    // `item`) so already-mounted long rows jump accurately between multiple annotations without
    // relying on stale mount-time `host.reveal_request_id` snapshots or colliding across
    // same-named local/remote threads.
    let pending_reveal = cx.store.signals.pending_reveal_annotation.get_untracked();
    let live_reveal_for_row = pending_reveal
        .as_ref()
        .filter(|r| matches_reveal_request(r, &host.row_key));
    let other_row_is_reveal_target = pending_reveal
        .as_ref()
        .is_some_and(|r| !matches_reveal_request(r, &host.row_key));
    let effective_reveal_request_id = live_reveal_for_row.map(|r| r.request_id).or_else(|| {
        (!other_row_is_reveal_target)
            .then_some(host.reveal_request_id)
            .flatten()
    });
    // P2-3: when `focus_locate` matched an inline raw byte range on this row, project it through
    // `DisplayProjection` + authoritative `SourceMap` into an inline `PRIORITY_SEARCH` highlight
    // so the matched text highlights and reveals precisely (instead of falling back to `0..0`).
    let mut focus_locate_deferred = false;
    if let Some(req) = live_reveal_for_row
        && let Some(raw_range) =
            parse_focus_locate_raw_range(&req.annotation_id, &host.row_key.item)
        && let Some((projection, _)) = build_display_projection_for_item(item)
    {
        if source_map.is_none() {
            focus_locate_deferred = true;
        } else {
            let search_color = theme.signal_pending.opacity(0.32);
            for plain_range in
                raw_range_to_plain_ranges(raw_range, &projection, source_map.as_deref(), "")
            {
                built.highlights.push(RangeHighlight {
                    id: SharedString::from(req.annotation_id.clone()),
                    range: plain_range,
                    priority: PRIORITY_SEARCH,
                    color: search_color,
                    hover: None,
                    active: None,
                });
            }
        }
    }
    let has_pending_reveal = effective_reveal_request_id.is_some();
    let deferred = built.deferred_for_sourcemap
        || focus_locate_deferred
        || (source_map.is_none() && has_pending_reveal);

    // P1-A: whenever `SourceMap` is still `None` and this row has any highlight or pending reveal,
    // NEVER fabricate raw-byte offsets; unconditionally schedule a bounded one-shot RAF resync
    // until `TextView` mounts and publishes its authoritative `SourceMap`.
    if deferred {
        let should_schedule = {
            let mut attempts = ctrl.sourcemap_resync_attempts.borrow_mut();
            let count = attempts.entry(host.row_key.clone()).or_insert(0);
            if *count < MAX_SOURCEMAP_RESYNC_ATTEMPTS {
                *count = count.saturating_add(1);
                true
            } else {
                false
            }
        };
        if should_schedule && try_os().is_some() {
            let ctrl_raf = Rc::clone(ctrl);
            request_animation_frame(move |_| {
                ctrl_raf.bump_annotations();
            });
        }
    } else {
        host.annotations
            .set_highlights(revision, built.highlights.clone());
        host.annotations.set_active(
            focused_id
                .as_deref()
                .map(|s| SharedString::from(s.to_owned())),
        );
    }

    // Register highlight hover & press listeners directly on `207`'s `TextViewAnnotations`.
    let ctrl_hover = Rc::clone(ctrl);
    host.annotations.on_hover(move |hit: Option<HighlightHit>| {
        let next = hit.map(|h| h.id.to_string());
        if *ctrl_hover.hovered_annotation_id.borrow() != next {
            *ctrl_hover.hovered_annotation_id.borrow_mut() = next;
        }
    });

    let ctrl_press = Rc::clone(ctrl);
    let ui_press = Rc::clone(&cx.store);
    let rk_press = host.row_key.clone();
    let restore_press = Rc::clone(&host.restore_focus);
    host.annotations.on_press(move |hit: HighlightHit| {
        let ann_id = hit.id.to_string();
        let _ = open_popover_from_highlight_click(
            &ui_press,
            &ctrl_press,
            &rk_press,
            &ann_id,
            Some(Rc::clone(&restore_press)),
        );
    });

    // Respect live `effective_reveal_request_id`, `host.reveal_cancelled`, and full `RowKey`
    // match (`P2-7`, `P2-02`).
    let cancelled = untracked(|| host.reveal_cancelled.try_get()).unwrap_or(true);
    if cancelled {
        host.annotations.cancel_reveal();
        ctrl.last_precise_reveal.borrow_mut().remove(&host.row_key);
    } else if let Some(req_id) = effective_reveal_request_id
        && !deferred
        && let Some(target_range) = resolve_reveal_plain_range(
            &cx.store,
            &host.row_key,
            &built.highlights,
            focused_id.as_deref(),
        )
    {
        let already_dispatched = ctrl
            .last_precise_reveal
            .borrow()
            .get(&host.row_key)
            .copied()
            == Some((req_id, target_range));
        if !already_dispatched {
            ctrl.last_precise_reveal
                .borrow_mut()
                .insert(host.row_key.clone(), (req_id, target_range));
            if try_os().is_some() {
                host.annotations.reveal_precise(target_range, req_id);
            }
        }
    }

    deferred
}

/// Resolves the exact plain-text UTF-16 [`TextViewRange`] for an active reveal target (`P2-7`, `P2-02`).
///
/// Strictly requires BOTH a full `RowKey` match (`origin` + `thread` + `item`) AND an exact
/// highlight ID match; returns `None` for unmatched IDs (such as `prompt-anchor:<item>`) so
/// `207` falls back cleanly to row/block-level positioning instead of mis-jumping.
pub fn resolve_reveal_plain_range(
    ui: &UiStore,
    row_key: &RowKey,
    highlights: &[RangeHighlight],
    focused_id: Option<&str>,
) -> Option<TextViewRange> {
    let pending_ann_id = ui
        .signals
        .pending_reveal_annotation
        .get_untracked()
        .filter(|r| matches_reveal_request(r, row_key))
        .map(|r| r.annotation_id);
    let target_id = pending_ann_id.as_deref().or(focused_id)?;
    highlights
        .iter()
        .find(|h| h.id.as_ref() == target_id)
        .map(|h| h.range)
}

/// Parses an inline raw UTF-8 byte range encoded in a `focus_locate` reveal ID
/// (`"focus-locate:<item_id>:<start>:<end>"`, `P2-3`).
pub fn parse_focus_locate_raw_range(annotation_id: &str, item_id: &str) -> Option<Range<usize>> {
    let rest = annotation_id.strip_prefix("focus-locate:")?;
    let rest = rest.strip_prefix(item_id)?.strip_prefix(':')?;
    let (start_str, end_str) = rest.split_once(':')?;
    let start = start_str.parse::<usize>().ok()?;
    let end = end_str.parse::<usize>().ok()?;
    (start < end).then_some(start..end)
}

/// Resolves the exact plain-text UTF-16 [`TextViewRange`] for `target_annotation_id` on `row_key`
/// using the live `SourceMap`, allowing `207` to trigger precise reveal directly on already-mounted
/// rows without ever overwriting with `0..0` (`P2-02`, `P2-3`).
pub fn resolve_precise_reveal_range_for_row(
    ui: &UiStore,
    row_key: &RowKey,
    source_map: Option<&SourceMap>,
    target_annotation_id: &str,
) -> Option<TextViewRange> {
    let sm = source_map?;
    let theme = current_theme();
    let model = ui.model.borrow();
    let transcript = lookup_thread_transcript(&model, &row_key.origin, &row_key.thread)?;
    let item = transcript.iter().find(|it| it.id() == row_key.item)?;
    if let Some(raw_range) = parse_focus_locate_raw_range(target_annotation_id, &row_key.item)
        && let Some((projection, _)) = build_display_projection_for_item(item)
    {
        let mapped = raw_range_to_plain_ranges(raw_range, &projection, Some(sm), "");
        if let Some(first) = mapped.first() {
            let end = mapped.last().map_or(first.end, |r| r.end);
            if end > first.start {
                return Some(TextViewRange::new(first.start, end));
            }
        }
    }
    let highlights = build_item_range_highlights(
        &model,
        row_key,
        item,
        Some(sm),
        Some(target_annotation_id),
        &theme,
    );
    highlights
        .iter()
        .find(|h| h.id.as_ref() == target_annotation_id)
        .map(|h| h.range)
}

/// Opens the in-place annotation popover, syncing `store.overlays.annotation_popover_open`
/// and bumping `signals.overlay_rev` and `ctrl.annotations_rev`.
pub fn open_annotation_popover(
    ui: &UiStore,
    ctrl: &MessageExtrasController,
    popover: AnnotationPopoverState,
    restore_focus: Option<Rc<dyn Fn()>>,
) {
    *ctrl.annotation_popover.borrow_mut() = Some(popover);
    if let Some(rf) = restore_focus {
        *ctrl.popover_restore_focus.borrow_mut() = Some(rf);
    }
    ctrl.bump_annotations();

    ui.overlays.borrow_mut().annotation_popover_open = true;
    let mut dirty = DirtyFlags::default();
    dirty.overlay = true;
    ui.commit_dirty(&dirty);
}

/// Closes the in-place annotation popover, clears `annotation_popover_open`, and restores focus.
pub fn close_annotation_popover(ui: &UiStore, ctrl: &MessageExtrasController) -> bool {
    close_annotation_popover_inner(ui, ctrl, true)
}

/// Closes the in-place annotation popover during a thread switch without invoking the stale row's
/// `restore_focus` callback so focus on the newly selected thread/sidebar is never stolen (`P2-8`).
pub fn close_annotation_popover_without_focus_restore(
    ui: &UiStore,
    ctrl: &MessageExtrasController,
) -> bool {
    close_annotation_popover_inner(ui, ctrl, false)
}

fn close_annotation_popover_inner(
    ui: &UiStore,
    ctrl: &MessageExtrasController,
    invoke_restore_focus: bool,
) -> bool {
    let had = ctrl.annotation_popover.borrow_mut().take().is_some();
    let restore = ctrl.popover_restore_focus.borrow_mut().take();
    let was_flag = {
        let mut overlays = ui.overlays.borrow_mut();
        let prev = overlays.annotation_popover_open;
        overlays.annotation_popover_open = false;
        prev
    };
    if had || was_flag {
        ctrl.bump_annotations();
        let mut dirty = DirtyFlags::default();
        dirty.overlay = true;
        ui.commit_dirty(&dirty);
        if invoke_restore_focus && let Some(cb) = restore {
            cb();
        }
        true
    } else {
        false
    }
}

/// Renders compact inline annotation badges and, when active for this row, the in-place
/// annotation popover (`>= 15px` UI typography).
pub fn render_message_annotation_extras(
    cx: &FeatureCtx,
    ctrl: &Rc<MessageExtrasController>,
    host: &MessageHostContext,
    item: &TranscriptItem,
) -> Option<AnyElement> {
    if matches!(
        item,
        TranscriptItem::AssistantMessage {
            is_streaming: true,
            ..
        }
    ) {
        return None;
    }

    let related_anns = collect_annotations_for_item(&cx.store, &host.row_key);
    let popover_for_row = ctrl
        .annotation_popover
        .borrow()
        .as_ref()
        .filter(|p| p.row_key == host.row_key)
        .cloned();

    if related_anns.is_empty() && popover_for_row.is_none() {
        return None;
    }

    let theme = current_theme();
    let ui_font = px(extras_ui_font_px(&theme));
    let prose_font = px(extras_prose_font_px(&theme));
    let amber_soft = theme.annotation_amber_soft();
    let amber_line = theme.annotation_amber_line();
    let amber_ink = theme.annotation_amber_ink();
    let hover_bg = theme.hover;

    let mut container = view()
        .test_id(&format!("msg-annotations-extras-{}", host.row_key.item))
        .w_full()
        .flex()
        .flex_col()
        .gap(px(6.));

    if !related_anns.is_empty() {
        let mut strip = view()
            .test_id(&format!("msg-annotations-strip-{}", host.row_key.item))
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.));

        for (ann, is_submitted) in related_anns {
            let label = if ann.is_quote_only() {
                format!("摘录 · {}", ann.compact_quote(24))
            } else {
                format!("批注 · {}", ann.compact_note(28))
            };
            let ctrl_click = Rc::clone(ctrl);
            let ui_click = Rc::clone(&cx.store);
            let rk_click = host.row_key.clone();
            let rf_click = Rc::clone(&host.restore_focus);
            let ann_click = ann.clone();

            strip = strip.child(
                view()
                    .test_id(&format!("chip-msg-annotation-{}", ann.id))
                    .px(px(10.))
                    .py(px(4.))
                    .rounded(theme.r_chip)
                    .bg(if is_submitted {
                        theme.accent_soft
                    } else {
                        amber_soft
                    })
                    .border_1()
                    .border_color(if is_submitted { theme.line } else { amber_line })
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_press(move || {
                        open_popover_from_chip_click(
                            &ui_click,
                            &ctrl_click,
                            &rk_click,
                            &ann_click,
                            is_submitted,
                            Some(Rc::clone(&rf_click)),
                        );
                    })
                    .child(
                        text(SharedString::from(label))
                            .select_none()
                            .text_size(ui_font)
                            .text_color(if is_submitted {
                                theme.accent_ink
                            } else {
                                amber_ink
                            }),
                    ),
            );
        }
        container = container.child(strip);
    }

    if let Some(pop) = popover_for_row {
        let note_sig = signal(pop.draft_note.clone());
        let cx_save = cx.clone();
        let ctrl_save = Rc::clone(ctrl);
        let pop_save = pop.clone();

        let cx_quote = cx.clone();
        let ctrl_quote = Rc::clone(ctrl);
        let pop_quote = pop.clone();

        let cx_btw = cx.clone();
        let ctrl_btw = Rc::clone(ctrl);
        let pop_btw = pop.clone();
        let host_btw = host.clone();
        let item_btw = item.clone();

        let cx_del = cx.clone();
        let ctrl_del = Rc::clone(ctrl);
        let del_id = pop.annotation_id.clone();
        let del_primary_rk = pop.primary_row_key.clone();

        let ctrl_cancel = Rc::clone(ctrl);
        let ui_cancel = Rc::clone(&cx.store);
        let ctrl_esc = Rc::clone(ctrl);
        let ui_esc = Rc::clone(&cx.store);
        let ctrl_note = Rc::clone(ctrl);

        let quote_preview = format!("“{}”", compact_quote_preview(&pop.quote, 80));
        let is_readonly = pop.is_submitted_readonly;
        let can_delete = !is_readonly && del_id.is_some();

        let mut popover_card = view()
            .test_id(&format!("annotation-popover-{}", host.row_key.item))
            .w_full()
            .p(px(12.))
            .rounded(theme.r_shell)
            .bg(theme.floating)
            .border_1()
            .border_color(amber_line)
            .shadow(theme.sh_floating.clone())
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                view()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        text(if is_readonly {
                            "已发送批注（只读）"
                        } else {
                            "行内批注"
                        })
                        .select_none()
                        .text_size(ui_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(amber_ink),
                    )
                    .child(
                        text("Esc 关闭")
                            .select_none()
                            .text_size(ui_font)
                            .text_color(theme.text_faint),
                    ),
            )
            .child(
                view()
                    .w_full()
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(theme.r_control)
                    .bg(theme.inset)
                    .border_l(px(3.))
                    .border_color(amber_line)
                    .child(
                        text(SharedString::from(quote_preview))
                            .select_none()
                            .text_size(ui_font)
                            .text_color(theme.text_muted),
                    ),
            );

        if is_readonly {
            popover_card = popover_card.child(
                text(SharedString::from(if pop.draft_note.trim().is_empty() {
                    "（纯摘录引用，无附加批注）".to_owned()
                } else {
                    pop.draft_note.clone()
                }))
                .select_none()
                .text_size(prose_font)
                .text_color(theme.text),
            );
        } else {
            popover_card = popover_card.child(
                input()
                    .test_id(&format!("input-annotation-note-{}", host.row_key.item))
                    .w_full()
                    .min_h(px(64.))
                    .multiline(true)
                    .text_size(prose_font)
                    .text_color(theme.text)
                    .value(move || note_sig.get())
                    .on_change(move |next: &str| {
                        note_sig.set(next.to_owned());
                        if let Some(ref mut active_pop) = *ctrl_note.annotation_popover.borrow_mut()
                        {
                            active_pop.draft_note = next.to_owned();
                        }
                    })
                    .on_key_down(move |ev: &KeyEvent| {
                        if ev.key.eq_ignore_ascii_case("escape") {
                            let _ = close_annotation_popover(&ui_esc, &ctrl_esc);
                        }
                    }),
            );
        }

        let mut footer = view()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                view()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .when(!is_readonly, |row| {
                        row.child(
                            view()
                                .test_id("btn-popover-quote-only")
                                .px(px(10.))
                                .py(px(5.))
                                .rounded(theme.r_control)
                                .bg(theme.panel)
                                .border_1()
                                .border_color(theme.line)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_press(move || {
                                    let _ = commit_popover_annotation_upsert(
                                        &cx_quote,
                                        &ctrl_quote,
                                        &pop_quote,
                                        String::new(),
                                        true,
                                    );
                                })
                                .child(
                                    text("仅加摘录 (Q)")
                                        .select_none()
                                        .text_size(ui_font)
                                        .text_color(theme.text_muted),
                                ),
                        )
                    })
                    .child(
                        view()
                            .test_id("btn-popover-send-btw")
                            .px(px(10.))
                            .py(px(5.))
                            .rounded(theme.r_control)
                            .bg(theme.aside_soft())
                            .border_1()
                            .border_color(theme.aside_border())
                            .cursor_pointer()
                            .on_press(move || {
                                let _ = dispatch_popover_send_to_btw(
                                    &cx_btw, &ctrl_btw, &host_btw, &item_btw, &pop_btw,
                                );
                            })
                            .child(
                                text("侧栏 /btw 解释")
                                    .select_none()
                                    .text_size(ui_font)
                                    .text_color(theme.aside_accent()),
                            ),
                    ),
            );

        let mut right_actions = view().flex().flex_row().items_center().gap(px(8.));

        if can_delete && let Some(id_to_del) = del_id {
            right_actions = right_actions.child(
                view()
                    .test_id("btn-popover-delete-annotation")
                    .px(px(10.))
                    .py(px(5.))
                    .rounded(theme.r_control)
                    .border_1()
                    .border_color(theme.signal_error.opacity(0.45))
                    .cursor_pointer()
                    .on_press(move || {
                        let target_owner = draft_owner_key_for_row(&del_primary_rk);
                        let expected_version = cx_del
                            .store
                            .model
                            .borrow()
                            .draft_version_for(target_owner.as_deref());
                        cx_del.dispatch(UiIntent::MutateDraft {
                            target_owner,
                            expected_version: Some(expected_version),
                            mutation: DraftMutation::RemoveAnnotation(id_to_del.clone()),
                        });
                        let _ = close_annotation_popover(&cx_del.store, &ctrl_del);
                    })
                    .child(
                        text("删除")
                            .select_none()
                            .text_size(ui_font)
                            .text_color(theme.signal_error_ink),
                    ),
            );
        }

        right_actions = right_actions.child(
            view()
                .test_id("btn-popover-cancel")
                .px(px(10.))
                .py(px(5.))
                .rounded(theme.r_control)
                .border_1()
                .border_color(theme.line)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || {
                    let _ = close_annotation_popover(&ui_cancel, &ctrl_cancel);
                })
                .child(
                    text("关闭")
                        .select_none()
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                ),
        );

        if !is_readonly {
            right_actions = right_actions.child(
                view()
                    .test_id("btn-popover-save")
                    .px(px(12.))
                    .py(px(5.))
                    .rounded(theme.r_control)
                    .bg(theme.brand)
                    .cursor_pointer()
                    .on_press(move || {
                        let note = note_sig.get_untracked();
                        let _ = commit_popover_annotation_upsert(
                            &cx_save, &ctrl_save, &pop_save, note, false,
                        );
                    })
                    .child(
                        text("保存批注")
                            .select_none()
                            .text_size(ui_font)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.brand_fg),
                    ),
            );
        }

        footer = footer.child(right_actions);
        popover_card = popover_card.child(footer);
        container = container.child(popover_card);
    }

    Some(container.into_element())
}

fn compact_quote_preview(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn lookup_thread_transcript<'a>(
    model: &'a WorkbenchStore,
    origin: &Origin,
    thread_id: &str,
) -> Option<&'a [TranscriptItem]> {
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
            })
            .map(|t| t.transcript.as_slice()),
        Origin::Remote { host } => model
            .active_remote_thread
            .as_ref()
            .filter(|r| r.host_id == *host && r.summary.thread_id == thread_id)
            .map(|r| r.thread.transcript.as_slice()),
    }
}

fn find_annotation_by_id(
    ui: &UiStore,
    row_key: &RowKey,
    ann_id: &str,
) -> Option<(DraftAnnotation, bool)> {
    let model = ui.model.borrow();
    let draft_owner_key = match &row_key.origin {
        Origin::Local => Some(row_key.thread.clone()),
        Origin::Remote { host } => Some(WorkbenchStore::remote_draft_key(host, &row_key.thread)),
    };
    if let Some(ann) = model
        .draft_annotations_for(draft_owner_key.as_deref())
        .iter()
        .find(|a| a.id == ann_id)
    {
        return Some((ann.clone(), false));
    }
    if let Some(transcript) = lookup_thread_transcript(&model, &row_key.origin, &row_key.thread) {
        for msg in transcript {
            if let TranscriptItem::UserMessage { annotations, .. } = msg
                && let Some(ann) = annotations.iter().find(|a| a.id == ann_id)
            {
                return Some((ann.clone(), true));
            }
        }
    }
    None
}

fn collect_annotations_for_item(ui: &UiStore, row_key: &RowKey) -> Vec<(DraftAnnotation, bool)> {
    let model = ui.model.borrow();
    let mut result = Vec::new();
    let draft_owner_key = match &row_key.origin {
        Origin::Local => Some(row_key.thread.clone()),
        Origin::Remote { host } => Some(WorkbenchStore::remote_draft_key(host, &row_key.thread)),
    };
    for ann in model.draft_annotations_for(draft_owner_key.as_deref()) {
        if !is_diff_annotation(ann) && ann.all_spans().any(|(tid, _)| tid == row_key.item) {
            result.push((ann.clone(), false));
        }
    }
    if let Some(transcript) = lookup_thread_transcript(&model, &row_key.origin, &row_key.thread) {
        for msg in transcript {
            if let TranscriptItem::UserMessage { annotations, .. } = msg {
                for ann in annotations {
                    if !is_diff_annotation(ann)
                        && ann.all_spans().any(|(tid, _)| tid == row_key.item)
                    {
                        result.push((ann.clone(), true));
                    }
                }
            }
        }
    }
    result
}

/// Dispatches a structured `ACTION_DOMAIN_AUXILIARY / ACTION_ENQUEUE_BTW_SELECTION` intent from
/// the in-place annotation popover without emitting a redundant `OpenRightRoute` (`P1-04`, `P2-4`).
///
/// Strictly refuses when neither a real UTF-16 `plain_range` nor an authoritative `SourceMap`
/// projection exists (NEVER guesses `(0, len)` or raw-byte UTF-16 offsets).
pub fn dispatch_popover_send_to_btw(
    cx: &FeatureCtx,
    ctrl: &MessageExtrasController,
    host: &MessageHostContext,
    item: &TranscriptItem,
    pop: &AnnotationPopoverState,
) -> bool {
    let trimmed = pop.quote.trim();
    if trimmed.is_empty() {
        return false;
    }
    // B06: ALWAYS anchor `/btw` projection and payload on `pop.primary_row_key` (never on the
    // mounted secondary span row `pop.row_key` / `host` when editing from a secondary span `B`).
    let anchor_rk = &pop.primary_row_key;
    let primary_item_owned = if *anchor_rk == host.row_key {
        Some(item.clone())
    } else {
        let model = cx.store.model.borrow();
        lookup_thread_transcript(&model, &anchor_rk.origin, &anchor_rk.thread)
            .and_then(|tx| tx.iter().find(|it| it.id() == anchor_rk.item).cloned())
    };
    let resolved_plain_range = if let Some((s, e)) = pop.plain_range
        && e > s
    {
        Some((s, e))
    } else if let Some(ref primary_item) = primary_item_owned
        && let Some((projection, _)) = build_display_projection_for_item(primary_item)
    {
        let sm = if *anchor_rk == host.row_key {
            host.annotations
                .source_map()
                .or_else(|| ctrl.lookup_row_source_map(anchor_rk))
                .or_else(|| {
                    crate::features::transcript::stream::lookup_mounted_source_map(
                        &cx.store, anchor_rk,
                    )
                })
        } else {
            ctrl.lookup_row_source_map(anchor_rk).or_else(|| {
                crate::features::transcript::stream::lookup_mounted_source_map(&cx.store, anchor_rk)
            })
        };
        let mapped =
            raw_range_to_plain_ranges(pop.source_range.clone(), &projection, sm.as_deref(), "");
        mapped.first().and_then(|first| {
            let end = mapped.last().map_or(first.end, |r| r.end);
            (end > first.start).then_some((first.start as usize, end as usize))
        })
    } else {
        None
    };

    let Some((start_utf16, end_utf16)) = resolved_plain_range else {
        let id = cx.store.toast.borrow_mut().show(
            ToastTone::Warning,
            "选区映射尚未就绪，暂无法送入 /btw 解释".to_owned(),
        );
        cx.store.signals.toast_action.set(None);
        cx.store.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
        let mut dirty = DirtyFlags::default();
        dirty.toast = true;
        cx.store.commit_dirty(&dirty);
        return false;
    };

    let Some(payload) = build_btw_selection_payload_for_row(
        &cx.store,
        anchor_rk,
        start_utf16,
        end_utf16,
        pop.quote.clone(),
    ) else {
        return false;
    };
    let Some(encoded) = payload.encode() else {
        return false;
    };

    cx.dispatch(UiIntent::Custom {
        domain: ACTION_DOMAIN_AUXILIARY,
        action: ACTION_ENQUEUE_BTW_SELECTION.to_owned(),
        payload: Some(encoded),
    });
    let _ = close_annotation_popover(&cx.store, ctrl);
    true
}

fn reject_popover_selection_and_cleanup(
    ui: &UiStore,
    ctrl: &MessageExtrasController,
    reason: &str,
) -> bool {
    let _ = ctrl.annotation_popover.borrow_mut().take();
    let _ = ctrl.popover_restore_focus.borrow_mut().take();
    let mut dirty = DirtyFlags::default();
    {
        let mut overlays = ui.overlays.borrow_mut();
        if overlays.annotation_popover_open {
            overlays.annotation_popover_open = false;
            dirty.overlay = true;
        }
    }
    let id = ui
        .toast
        .borrow_mut()
        .show(ToastTone::Warning, reason.to_owned());
    ui.signals.toast_action.set(None);
    ui.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
    dirty.toast = true;
    ui.commit_dirty(&dirty);
    ctrl.bump_annotations();
    false
}

/// Decodes the structured JSON [`StructuredAnnotationSelectionPayload`] emitted by `207`'s
/// `UnfocusedSelectionAction::Annotate`, reverse-maps exact raw Markdown ranges via
/// [`plain_range_to_raw_ranges`], and opens the in-place annotation popover (`P1-03`).
///
/// Strictly refuses unready `SourceMap`, mismatched `content_version`, or unparseable payloads
/// while recycling `overlays.annotation_popover_open` cleanly.
pub fn open_popover_from_selection_payload(
    ui: &UiStore,
    ctrl: &MessageExtrasController,
    payload: Option<&str>,
) -> bool {
    let Some(raw) = payload.map(str::trim).filter(|s| !s.is_empty()) else {
        return reject_popover_selection_and_cleanup(
            ui,
            ctrl,
            "批注选区为空，请重新选择文本后重试",
        );
    };
    let Some(parsed) = StructuredAnnotationSelectionPayload::decode(raw) else {
        return reject_popover_selection_and_cleanup(
            ui,
            ctrl,
            "批注选区载荷无效，请重新选择文本后重试",
        );
    };

    let Some(resolved) = resolve_selection_payload_to_raw_spans(ui, &parsed, |rk| {
        ctrl.lookup_row_source_map(rk)
            .or_else(|| crate::features::transcript::stream::lookup_mounted_source_map(ui, rk))
    }) else {
        return reject_popover_selection_and_cleanup(
            ui,
            ctrl,
            "批注选区映射尚未就绪或原文已更新，请稍候或重新选择文本",
        );
    };

    let restore_focus = ctrl.lookup_row_restore_focus(&resolved.primary_row_key);
    open_annotation_popover(
        ui,
        ctrl,
        AnnotationPopoverState {
            row_key: resolved.primary_row_key.clone(),
            primary_row_key: resolved.primary_row_key,
            annotation_id: None,
            source_range: resolved.primary_range,
            extra_ranges: resolved.extra_ranges,
            plain_range: Some((parsed.start_utf16 as usize, parsed.end_utf16 as usize)),
            quote: parsed.selected_text,
            draft_note: String::new(),
            is_submitted_readonly: false,
        },
        restore_focus,
    );
    true
}
