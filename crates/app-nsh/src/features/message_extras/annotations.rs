//! Multi-color persistent `RangeHighlight` synchronization, `SourceMap` bidirectional
//! UTF-8 <-> UTF-16 offset projection, highlight hit interaction, and in-place annotation
//! popover UI (`WO-210`, `WO-200 §2`, `R2 §四`, GPUI `annotations.rs` 1:1).
//!
//! Strictly reuses `207`'s exact [`nsh_base::TextViewAnnotations`] handle passed via
//! [`MessageHostContext`] and `features::transcript::coords` projections without modifying
//! `features/transcript/**`.

use std::ops::Range;
use std::rc::Rc;

use nsh_base::{Affinity, HighlightHit, RangeHighlight, SourceMap, TextViewRange};
use nsh_core::element::{input, try_os};
use nsh_core::prelude::*;
use workbench_core::model::{
    AnchorLinkifiedMarkdown, DraftAnnotation, TranscriptItem, WorkbenchStore,
    split_trailing_file_paths,
};

use crate::contracts::{
    DraftMutation, FeatureCtx, MessageHostContext, RightPanelRoute, SessionSubTab, UiIntent,
    is_diff_annotation,
};
use crate::features::transcript::coords::{
    UserMessageMarkdown, format_user_message_markdown, resolve_display_user_message_annotations,
    utf8_byte_to_utf16_unit, utf16_unit_to_utf8_byte,
};
use crate::store::{DirtyFlags, Origin, RowKey, UiStore};
use crate::theme::{NshTheme, current_theme};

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
    pub row_key: RowKey,
    pub annotation_id: Option<String>,
    pub source_range: Range<usize>,
    pub quote: String,
    pub draft_note: String,
    pub is_submitted_readonly: bool,
}

/// Returns `true` strictly when `display_text` contains no Markdown syntax characters, HTML
/// entities/tags, or CRLF sequences whose hidden bytes would shift UTF-8 -> UTF-16 offsets when
/// `SourceMap` is not yet populated (`P1-1`).
pub fn is_plain_unformatted_text(display_text: &str) -> bool {
    !display_text.bytes().any(|b| {
        matches!(
            b,
            b'*' | b'_'
                | b'`'
                | b'['
                | b']'
                | b'#'
                | b'>'
                | b'~'
                | b'\\'
                | b'&'
                | b'<'
                | b'|'
                | b'\r'
        )
    })
}

/// Projects a raw Markdown UTF-8 byte range (`R`) into `TextView` plain-text UTF-16 ranges (`P`)
/// through `projection` (`R -> D`) and `nsh_base::SourceMap` (`D -> P`).
///
/// `P1-1` invariant: when `source_map` is `None`, NEVER fabricate fake UTF-8 -> UTF-16 offsets on
/// Markdown containing formatting syntax (`**`, `` ` ``, links, headings, etc.)! Only plain
/// unformatted text falls back directly; formatted Markdown returns an empty `Vec` until
/// `TextView` populates its `SourceMap` and triggers our deferred resync.
pub fn raw_range_to_plain_ranges(
    raw_range: Range<usize>,
    projection: &DisplayProjection,
    source_map: Option<&SourceMap>,
    display_text: &str,
) -> Vec<TextViewRange> {
    if raw_range.start >= raw_range.end {
        return Vec::new();
    }
    let display_range = projection.raw_to_display_range(raw_range);
    if display_range.start >= display_range.end {
        return Vec::new();
    }
    if let Some(sm) = source_map {
        return sm.plain_ranges(display_range);
    }
    if !is_plain_unformatted_text(display_text) {
        return Vec::new();
    }
    let start = utf8_byte_to_utf16_unit(display_text, display_range.start);
    let end = utf8_byte_to_utf16_unit(display_text, display_range.end);
    if end > start {
        vec![TextViewRange::new(start, end)]
    } else {
        Vec::new()
    }
}

/// Projects a `TextView` plain-text UTF-16 range (`P`) back to original raw Markdown UTF-8 byte
/// ranges (`R`) through `nsh_base::SourceMap` (`P -> D`) and `projection` (`D -> R`).
pub fn plain_range_to_raw_ranges(
    plain_range: TextViewRange,
    projection: &DisplayProjection,
    source_map: Option<&SourceMap>,
    display_text: &str,
    raw_len: usize,
) -> Vec<Range<usize>> {
    if plain_range.start >= plain_range.end {
        return Vec::new();
    }
    let display_ranges = if let Some(sm) = source_map {
        sm.source_ranges(plain_range)
    } else if is_plain_unformatted_text(display_text) {
        let s = utf16_unit_to_utf8_byte(display_text, plain_range.start, Affinity::Downstream);
        let e = utf16_unit_to_utf8_byte(display_text, plain_range.end, Affinity::Upstream);
        if e > s { vec![s..e] } else { Vec::new() }
    } else {
        Vec::new()
    };
    display_ranges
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
    let (projection, display_text) = match item {
        TranscriptItem::AssistantMessage {
            is_streaming: true, ..
        } => {
            return HighlightBuildResult {
                highlights: Vec::new(),
                deferred_for_sourcemap: false,
            };
        }
        TranscriptItem::AssistantMessage { content, .. } => {
            (DisplayProjection::Raw, content.clone())
        }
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
            let disp = umd.display.clone();
            (DisplayProjection::UserMessage(umd), disp)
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
                        for plain_range in raw_range_to_plain_ranges(
                            raw_range,
                            &projection,
                            source_map,
                            &display_text,
                        ) {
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
            for plain_range in
                raw_range_to_plain_ranges(raw_range, &projection, source_map, &display_text)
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

    // 3. Optional active search jump highlight targeting this exact local item.
    if row_key.origin == Origin::Local
        && let Some(ref jump) = model.active_search_jump
        && jump.thread_id == row_key.thread
        && jump.item_id == row_key.item
        && let Some(ref span) = jump.source_highlight
    {
        saw_any_target_span = true;
        for plain_range in
            raw_range_to_plain_ranges(span.as_range(), &projection, source_map, &display_text)
        {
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

    let deferred_for_sourcemap =
        source_map.is_none() && saw_any_target_span && !is_plain_unformatted_text(&display_text);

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
    let focused_id = ctrl.focused_annotation_id.borrow().clone();
    let source_map = host.annotations.source_map();

    let built = {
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

    // P1-1: when `SourceMap` is still `None` on formatted Markdown, do NOT push wrong raw-offset
    // highlights; instead schedule a bounded one-shot RAF resync so as soon as `TextView` finishes
    // parsing and calls `set_source_map(Some(map))`, `dynamic` re-runs with exact coordinates.
    if built.deferred_for_sourcemap {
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
        if ann_id.starts_with("search:") {
            return;
        }
        *ctrl_press.focused_annotation_id.borrow_mut() = Some(ann_id.clone());
        if let Some((ann, is_submitted)) = find_annotation_by_id(&ui_press, &rk_press, &ann_id) {
            open_annotation_popover(
                &ui_press,
                &ctrl_press,
                AnnotationPopoverState {
                    row_key: rk_press.clone(),
                    annotation_id: Some(ann.id.clone()),
                    source_range: ann.primary_range(),
                    quote: ann.quote,
                    draft_note: ann.note,
                    is_submitted_readonly: is_submitted,
                },
                Some(Rc::clone(&restore_press)),
            );
        }
        ctrl_press.bump_annotations();
    });

    // Respect `host.reveal_request_id`, `host.reveal_cancelled`, and exact target match (`P2-7`).
    if let Some(req_id) = host.reveal_request_id {
        let cancelled = untracked(|| host.reveal_cancelled.try_get()).unwrap_or(true);
        if cancelled {
            host.annotations.cancel_reveal();
        } else if !built.deferred_for_sourcemap
            && let Some(target_range) = resolve_reveal_plain_range(
                &cx.store,
                &host.row_key,
                &built.highlights,
                focused_id.as_deref(),
            )
        {
            if try_os().is_some() {
                host.annotations.reveal_precise(target_range, req_id);
            }
        }
    }

    built.deferred_for_sourcemap
}

/// Resolves the exact plain-text UTF-16 [`TextViewRange`] for an active reveal target (`P2-7`).
///
/// Strictly requires an exact highlight ID match; returns `None` for unmatched IDs (such as
/// `prompt-anchor:<item>`) so `207` falls back cleanly to row/block-level positioning instead
/// of mis-jumping to an unrelated highlight.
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
        .filter(|r| r.item_id == row_key.item)
        .map(|r| r.annotation_id);
    let target_id = pending_ann_id.as_deref().or(focused_id)?;
    highlights
        .iter()
        .find(|h| h.id.as_ref() == target_id)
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
        if let Some(cb) = restore {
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
                        *ctrl_click.focused_annotation_id.borrow_mut() = Some(ann_click.id.clone());
                        open_annotation_popover(
                            &ui_click,
                            &ctrl_click,
                            AnnotationPopoverState {
                                row_key: rk_click.clone(),
                                annotation_id: Some(ann_click.id.clone()),
                                source_range: ann_click.primary_range(),
                                quote: ann_click.quote.clone(),
                                draft_note: ann_click.note.clone(),
                                is_submitted_readonly: is_submitted,
                            },
                            Some(Rc::clone(&rf_click)),
                        );
                    })
                    .child(
                        text(SharedString::from(label))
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
        let btw_quote = pop.quote.clone();

        let cx_del = cx.clone();
        let ctrl_del = Rc::clone(ctrl);
        let del_id = pop.annotation_id.clone();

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
                        .text_size(ui_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(amber_ink),
                    )
                    .child(
                        text("Esc 关闭")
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
                                    let id = pop_quote.annotation_id.clone().unwrap_or_else(|| {
                                        format!("quote-{}", cx_quote.store.next_reveal_request_id())
                                    });
                                    let ann = DraftAnnotation::new(
                                        id,
                                        pop_quote.row_key.item.clone(),
                                        pop_quote.source_range.clone(),
                                        pop_quote.quote.clone(),
                                        String::new(),
                                    );
                                    cx_quote.dispatch(UiIntent::MutateDraft {
                                        target_owner: None,
                                        expected_version: None,
                                        mutation: DraftMutation::UpsertAnnotation(ann),
                                    });
                                    let _ = close_annotation_popover(&cx_quote.store, &ctrl_quote);
                                })
                                .child(
                                    text("仅加摘录 (Q)")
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
                                cx_btw.dispatch(UiIntent::OpenRightRoute(
                                    RightPanelRoute::Session(SessionSubTab::Btw),
                                ));
                                cx_btw.dispatch(UiIntent::Custom {
                                    domain: "auxiliary",
                                    action: "send_selection_to_btw".to_owned(),
                                    payload: Some(btw_quote.clone()),
                                });
                                let _ = close_annotation_popover(&cx_btw.store, &ctrl_btw);
                            })
                            .child(
                                text("侧栏 /btw 解释")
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
                        cx_del.dispatch(UiIntent::MutateDraft {
                            target_owner: None,
                            expected_version: None,
                            mutation: DraftMutation::RemoveAnnotation(id_to_del.clone()),
                        });
                        let _ = close_annotation_popover(&cx_del.store, &ctrl_del);
                    })
                    .child(
                        text("删除")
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
                .child(text("关闭").text_size(ui_font).text_color(theme.text_muted)),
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
                        let note = note_sig.get_untracked().trim().to_owned();
                        let id = pop_save.annotation_id.clone().unwrap_or_else(|| {
                            format!("ann-{}", cx_save.store.next_reveal_request_id())
                        });
                        let ann = DraftAnnotation::new(
                            id,
                            pop_save.row_key.item.clone(),
                            pop_save.source_range.clone(),
                            pop_save.quote.clone(),
                            note,
                        );
                        cx_save.dispatch(UiIntent::MutateDraft {
                            target_owner: None,
                            expected_version: None,
                            mutation: DraftMutation::UpsertAnnotation(ann),
                        });
                        let _ = close_annotation_popover(&cx_save.store, &ctrl_save);
                    })
                    .child(
                        text("保存批注")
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

/// Parses the payload emitted by `207`'s `UnfocusedSelectionAction::Annotate` (`"<item_id>|<quote>"`)
/// and opens the in-place annotation popover on the active thread's matching row.
pub fn open_popover_from_selection_payload(
    ui: &UiStore,
    ctrl: &MessageExtrasController,
    payload: Option<&str>,
) -> bool {
    let Some(raw) = payload.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let (item_id, quote) = match raw.split_once('|') {
        Some((id, q)) if !id.trim().is_empty() => (id.trim().to_owned(), q.trim().to_owned()),
        _ => return false,
    };
    if quote.is_empty() {
        return false;
    }

    let (row_key, source_range) = {
        let model = ui.model.borrow();
        let (origin, thread_id, transcript) = if let Some(r) = model.active_remote_thread.as_ref() {
            (
                Origin::Remote {
                    host: r.host_id.clone(),
                },
                r.summary.thread_id.clone(),
                r.thread.transcript.as_slice(),
            )
        } else if let Some(t) = model.active_thread() {
            (Origin::Local, t.id.clone(), t.transcript.as_slice())
        } else {
            return false;
        };

        let item = transcript.iter().find(|it| it.id() == item_id);
        let range = item
            .and_then(|it| match it {
                TranscriptItem::UserMessage { content, .. }
                | TranscriptItem::AssistantMessage {
                    content,
                    is_streaming: false,
                    ..
                } => content
                    .find(&quote)
                    .map(|s| s..(s + quote.len()))
                    .or_else(|| {
                        if content.is_empty() {
                            return None;
                        }
                        let mut end = content.len().min(quote.len());
                        while end > 0 && !content.is_char_boundary(end) {
                            end -= 1;
                        }
                        (end > 0).then_some(0..end)
                    }),
                _ => None,
            })
            .unwrap_or(0..quote.len());

        let rk = match origin {
            Origin::Local => RowKey::local(thread_id, item_id),
            Origin::Remote { host } => RowKey::remote(host, thread_id, item_id),
        };
        (rk, range)
    };

    let restore_focus = ctrl.lookup_row_restore_focus(&row_key);
    open_annotation_popover(
        ui,
        ctrl,
        AnnotationPopoverState {
            row_key,
            annotation_id: None,
            source_range,
            quote,
            draft_note: String::new(),
            is_submitted_readonly: false,
        },
        restore_focus,
    );
    true
}
