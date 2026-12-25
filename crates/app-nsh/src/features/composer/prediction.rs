//! Multiline inline ghost-text prediction, cursor-anchored clipping, presentation receipt guard,
//! and single-call atomic `ElementRef::insert_text` adoption (`WO-200 §3`, `R2 §四/五`, `Prep-E`).
//!
//! Architecture & safety invariants:
//! - Prediction caches are strictly isolated per editor owner (`draft_key`), independent of the
//!   persisted draft and native undo buffer.
//! - Candidate existence NEVER grants Tab ownership: Tab adoption requires a confirmed
//!   [`GhostPresentReceipt`] verified by [`GhostPresentTracker::is_presented_for`] on the
//!   expected active, unoccluded workbench window with matching `owner`, `draft_rev`, `round`,
//!   `candidate_index`, `selection_utf16`, `layout_rev`, `frame_id`, and `invalidation_generation`.
//! - Real platform compositor Present producers remain verified on hardware in `202`/`216`; this
//!   module captures `invalidation_generation` when submitting each presentation frame and passes
//!   that exact captured generation back on receipt (NEVER reading a newer generation in a callback).
//! - Preview ellipsis (`"…"`) is strictly visual and NEVER enters `full_suffix` or `insert_text`.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use nsh_core::prelude::*;
use workbench_core::command::CoreEvent;
use workbench_core::model::TranscriptItem;

use crate::contracts::{GhostPresentKey, GhostPresentReceipt, GhostPresentTracker};

/// Delay before displaying the subtle tail-latency hint while next-prompt predictions are pending.
pub const TAIL_DELAY: Duration = Duration::from_millis(400);

/// Conservative maximum UTF-16 length permitted for a single draft after atomic `insert_text`
/// adoption so candidates exceeding native input capacity are rejected cleanly before insertion.
pub const MAX_COMPOSER_DRAFT_UTF16_LEN: usize = 64 * 1024;

/// Minimum horizontal gap (DIP) reserved between first-line ghost text and the `i/n ›` switch pill.
pub const GHOST_SWITCH_GAP_DIP: f32 = 6.0;

/// Visual truncation ellipsis used ONLY on clipped preview rows (NEVER inserted into the draft).
pub const GHOST_PREVIEW_ELLIPSIS: &str = "…";

/// Per-owner prediction cache mirroring `crates/app/src/composer/prediction.rs` 1:1.
#[derive(Default)]
pub struct ComposerPredictions {
    by_thread: HashMap<String, PredictionCache>,
}

#[derive(Default)]
struct PredictionCache {
    round: Option<(i64, String)>,
    round_gen: u64,
    timeline_truncated: bool,
    model_candidates: Vec<String>,
    local_candidates: Vec<String>,
    preferred_model: usize,
    current_model: usize,
    current_local: usize,
    dismissed_text: Option<String>,
    tail_since: Option<Instant>,
}

impl PredictionCache {
    fn clear_model(&mut self) {
        self.model_candidates.clear();
        self.current_model = 0;
        self.preferred_model = 0;
    }
}

/// Active candidate suffix projected for the current draft prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    /// Complete unclipped suffix to insert atomically on Tab (never contains preview ellipsis).
    pub suffix: String,
    pub index: usize,
    pub total: usize,
    /// Monotonic round counter for the owning thread (binds into [`GhostPresentKey::round`]).
    pub round: u64,
}

/// Gate inputs determining whether ghost text may be shown or accepted on Tab.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PredictionInput {
    pub focused: bool,
    pub owner_matches: bool,
    pub composing: bool,
    pub popup: bool,
    pub mention: bool,
    pub slash: bool,
    pub single_caret: bool,
    pub at_end: bool,
}

impl PredictionInput {
    /// Whether ghost text may be projected visually (focus may be false for non-interactive preview).
    pub const fn can_show(self) -> bool {
        self.owner_matches
            && self.single_caret
            && self.at_end
            && !self.composing
            && !self.popup
            && !self.mention
            && !self.slash
    }

    /// Verifies a single collapsed caret (`start == end`).
    pub const fn single_caret_selection(selection: Selection) -> bool {
        selection.start == selection.end
    }

    /// Verifies that `selection` is a single collapsed caret located strictly at the UTF-16 end
    /// of `draft` (`D:157`).
    pub fn is_caret_at_utf16_end(draft: &str, selection: Selection) -> bool {
        if selection.start != selection.end {
            return false;
        }
        let utf16_len = draft.encode_utf16().count();
        usize::try_from(selection.end).ok() == Some(utf16_len)
    }

    /// Whether Tab may accept `suffix` once presentation is genuinely verified (`presented == true`).
    pub fn can_accept(self, suffix: &str, presented: bool) -> bool {
        self.focused && self.can_show() && presented && !suffix.trim().is_empty()
    }
}

/// Maps `Alt+[` / `Alt+]` shortcuts to candidate cycling direction.
pub fn alt_cycle_step(key: &str) -> Option<isize> {
    match key {
        "]" => Some(1),
        "[" => Some(-1),
        _ => None,
    }
}

/// Maps bare `Up` / `Down` arrows to candidate cycling direction ONLY when multiple candidates are
/// currently presented on screen (`DECISION-MEMO.md §3.2`).
pub fn arrow_cycle_step(key: &str, candidate_total: usize, presented: bool) -> Option<isize> {
    if !presented || candidate_total <= 1 {
        return None;
    }
    match key {
        "up" | "ArrowUp" => Some(-1),
        "down" | "ArrowDown" => Some(1),
        _ => None,
    }
}

impl ComposerPredictions {
    /// Observes ordered non-streaming `CoreEvent` lifecycle boundaries without subscribing to
    /// per-token streaming deltas.
    pub fn observe_lifecycle(&mut self, event: &CoreEvent) {
        match event {
            CoreEvent::PromptSubmitted {
                thread,
                user_item,
                origin,
                ..
            } => {
                let cache = self.by_thread.entry(thread.id.clone()).or_default();
                let seq = user_item.item_seq;
                let id = user_item.item.id();
                let can_rewind = cache.timeline_truncated
                    || matches!(
                        origin.user_draft_key_and_version(),
                        Some(("__edit_rerun__", _))
                    );
                if cache
                    .round
                    .as_ref()
                    .is_none_or(|(last, item)| seq > *last || (can_rewind && id != item))
                {
                    cache.round = Some((seq, id.into()));
                    cache.round_gen = cache.round_gen.saturating_add(1);
                    cache.timeline_truncated = false;
                    cache.clear_model();
                    cache.tail_since = None;
                }
            }
            CoreEvent::ThreadTailPageLoaded { thread, tail_page }
                if thread.id == tail_page.thread_id && !tail_page.has_newer =>
            {
                if let Some(cache) = self.by_thread.get_mut(&thread.id)
                    && let Some((seq, id)) = &cache.round
                    && (!tail_page.has_more
                        || tail_page.earliest_seq.is_some_and(|first| first <= *seq))
                    && !tail_page.items.iter().any(|entry| entry.item.id() == id)
                {
                    cache.timeline_truncated = true;
                }
            }
            CoreEvent::ThreadSelected {
                thread, tail_page, ..
            }
            | CoreEvent::ThreadCreated { thread, tail_page }
                if thread.id == tail_page.thread_id && !tail_page.has_newer =>
            {
                let cache = self.by_thread.entry(thread.id.clone()).or_default();
                if cache.round.is_none()
                    && let Some(user) = tail_page
                        .items
                        .iter()
                        .rev()
                        .find(|entry| matches!(&entry.item, TranscriptItem::UserMessage { .. }))
                {
                    cache.round = Some((user.item_seq, user.item.id().into()));
                    cache.round_gen = cache.round_gen.saturating_add(1);
                }
            }
            CoreEvent::ThreadStateUpdated {
                thread_id, state, ..
            } if !state.is_running() => {
                self.set_tail(thread_id, false, Instant::now());
            }
            CoreEvent::TurnStopped { updated_thread, .. } => {
                self.set_tail(&updated_thread.id, false, Instant::now());
            }
            CoreEvent::ThreadArchived {
                archived_thread_ids,
                ..
            } => {
                for id in archived_thread_ids {
                    self.remove(id);
                }
            }
            _ => {}
        }
    }

    pub fn ready(&mut self, key: &str, id: &str, seq: i64, candidates: Vec<String>) {
        if let Some(cache) = self.by_thread.get_mut(key)
            && !cache.timeline_truncated
            && cache
                .round
                .as_ref()
                .is_some_and(|(last, item)| seq == *last && id == item)
        {
            cache.model_candidates = candidates;
        }
    }

    pub fn clear_model_candidates(&mut self) {
        for cache in self.by_thread.values_mut() {
            cache.clear_model();
        }
    }

    pub fn rekey(&mut self, from: &str, to: &str) {
        if let Some(cache) = self.by_thread.remove(from) {
            if let Some(real) = self.by_thread.get_mut(to) {
                real.local_candidates = cache.local_candidates;
                real.current_local = cache.current_local;
                real.dismissed_text = cache.dismissed_text;
            } else {
                self.by_thread.insert(to.into(), cache);
            }
        }
    }

    pub fn remove(&mut self, key: &str) {
        self.by_thread.remove(key);
    }

    pub fn clear_remote_host(&mut self, host: &str) {
        let thread = format!("remote::{}::", host.trim());
        let draft = format!("remote_new::{}::", host.trim());
        self.by_thread
            .retain(|key, _| !key.starts_with(&thread) && !key.starts_with(&draft));
    }

    pub fn set_tail(&mut self, key: &str, pending: bool, now: Instant) {
        if pending {
            self.by_thread
                .entry(key.into())
                .or_default()
                .tail_since
                .get_or_insert(now);
        } else if let Some(cache) = self.by_thread.get_mut(key) {
            cache.tail_since = None;
        }
    }

    pub fn show_tail(&self, key: &str, now: Instant) -> bool {
        self.by_thread
            .get(key)
            .and_then(|c| c.tail_since)
            .is_some_and(|since| now.duration_since(since) >= TAIL_DELAY)
    }

    pub fn dismiss(&mut self, key: &str, draft: &str) {
        if let Some(cache) = self.by_thread.get_mut(key) {
            cache.dismissed_text = Some(draft.into());
        }
    }

    pub fn draft_changed(&mut self, key: &str, draft: &str) {
        if let Some(cache) = self.by_thread.get_mut(key) {
            if cache.dismissed_text.as_deref() != Some(draft) {
                cache.dismissed_text = None;
            }
            if draft.is_empty() {
                cache.current_model = cache.preferred_model;
                cache.current_local = 0;
            }
        }
    }

    /// Refreshes local history & changed-file candidates for `key`.
    pub fn refresh_local<'a>(
        &mut self,
        key: &str,
        history: impl IntoIterator<Item = &'a str>,
        paths: impl IntoIterator<Item = &'a str>,
    ) {
        let mut phrases: Vec<(&str, usize)> = Vec::new();
        for text in history.into_iter().take(24) {
            if text.len() > 256 {
                continue;
            }
            let text = text.trim();
            if text.is_empty() || text.chars().count() > 64 || text.chars().any(char::is_control) {
                continue;
            }
            if let Some((_, count)) = phrases.iter_mut().find(|(s, _)| *s == text) {
                *count += 1;
            } else {
                phrases.push((text, 1));
            }
        }
        phrases.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        let mut local: Vec<_> = phrases.into_iter().map(|(s, _)| s).collect();
        for path in paths.into_iter().take(32) {
            if path.len() > 512 || path.chars().any(char::is_control) {
                continue;
            }
            for value in [path, path.rsplit(['/', '\\']).next().unwrap_or(path)] {
                if !value.is_empty() && !local.contains(&value) {
                    local.push(value);
                }
            }
        }
        let cache = self.by_thread.entry(key.into()).or_default();
        if !cache
            .local_candidates
            .iter()
            .map(String::as_str)
            .eq(local.iter().copied())
        {
            cache.current_local = 0;
            cache.local_candidates = local.into_iter().map(str::to_owned).collect();
        }
    }

    /// Projects the active suggestion for `(key, draft)` after optional cyclic `step`.
    /// Validates UTF-8 prefix boundary strictly before slicing and rejects candidates containing
    /// NUL (`'\0'`) or exceeding safe insertion capacity.
    pub fn suggestion(&mut self, key: &str, draft: &str, step: isize) -> Option<Suggestion> {
        self.draft_changed(key, draft);
        let cache = self.by_thread.get_mut(key)?;
        if cache.dismissed_text.as_deref() == Some(draft) {
            return None;
        }
        let draft_utf16_len = draft.encode_utf16().count();
        let matches = |candidate: &String| {
            candidate.len() > draft.len()
                && candidate.is_char_boundary(draft.len())
                && candidate.starts_with(draft)
                && validate_insertable_suffix(
                    draft_utf16_len,
                    &candidate[draft.len()..],
                    MAX_COMPOSER_DRAFT_UTF16_LEN,
                )
                .is_ok()
        };
        let model = cache.model_candidates.iter().any(matches);
        let (candidates, current) = if model {
            (&cache.model_candidates, &mut cache.current_model)
        } else if !draft.is_empty() {
            (&cache.local_candidates, &mut cache.current_local)
        } else {
            return None;
        };
        let filtered: Vec<_> = candidates
            .iter()
            .enumerate()
            .filter(|(_, value)| matches(value))
            .map(|(index, _)| index)
            .collect();
        let total = filtered.len();
        if total == 0 {
            return None;
        }
        let position = filtered.iter().position(|i| *i == *current).unwrap_or(0);
        let index = (position as isize + step).rem_euclid(total as isize) as usize;
        *current = filtered[index];
        if model && step != 0 && total > 1 {
            cache.preferred_model = *current;
        }
        let suffix = candidates[*current][draft.len()..].to_owned();
        if suffix.trim().is_empty() {
            return None;
        }
        Some(Suggestion {
            suffix,
            index,
            total,
            round: cache.round_gen,
        })
    }
}

/// Validates that `suffix` is safe for one-shot atomic `ElementRef::insert_text`:
/// - non-empty visible content,
/// - zero NUL characters (RichEdit `EM_REPLACESEL` terminates at NUL),
/// - resulting UTF-16 length does not exceed `max_utf16_len`.
pub fn validate_insertable_suffix(
    current_draft_utf16_len: usize,
    suffix: &str,
    max_utf16_len: usize,
) -> Result<(), &'static str> {
    if suffix.trim().is_empty() {
        return Err("候选后缀为空");
    }
    if suffix.contains('\0') {
        return Err("候选后缀包含非法 NUL 字符");
    }
    let added_utf16 = suffix.encode_utf16().count();
    if current_draft_utf16_len.saturating_add(added_utf16) > max_utf16_len {
        return Err("插入候选后缀将超过输入框最大长度限制");
    }
    Ok(())
}

/// One laid-out visual line of the read-only ghost-text preview overlay.
#[derive(Debug, Clone, PartialEq)]
pub struct GhostRow {
    pub x: Points,
    pub y: Points,
    pub text: String,
    pub width: Points,
}

/// Complete clipped visual plan for rendering the multiline ghost-text overlay (`DECISION-MEMO §3.1`).
#[derive(Debug, Clone, PartialEq)]
pub struct GhostPlan {
    pub key: GhostPresentKey,
    /// Full unclipped suffix to insert atomically on Tab (NEVER contains preview ellipsis).
    pub full_suffix: String,
    /// Clipped visual rows drawn inside `clip`.
    pub rows: Vec<GhostRow>,
    /// Clipping rectangle (input visible content area).
    pub clip: Bounds<Points>,
    /// Optional clickable `i/n ›` switcher rect positioned after line 0 when `candidate_total > 1`.
    pub switch_rect: Option<Bounds<Points>>,
    pub candidate_index: usize,
    pub candidate_total: usize,
    /// `true` strictly when at least one non-ellipsis visible character fits inside `clip`.
    pub readable: bool,
}

/// Immutable frame submission token capturing `invalidation_generation` at submit time so late
/// presentation callbacks NEVER overwrite the original generation with a newer one (`Prep-E`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingGhostPresentFrame {
    pub key: GhostPresentKey,
    pub window_id: String,
    pub frame_id: u64,
    pub invalidation_generation: u64,
}

impl PendingGhostPresentFrame {
    /// Converts this captured frame token into a [`GhostPresentReceipt`] preserving the exact
    /// `invalidation_generation` captured when the frame was submitted (`Prep-E`).
    pub fn into_receipt(self, presented_at: Instant) -> GhostPresentReceipt {
        GhostPresentReceipt {
            key: self.key,
            window_id: self.window_id,
            frame_id: self.frame_id,
            invalidation_generation: self.invalidation_generation,
            presented_at,
        }
    }
}

/// Default deterministic text-width estimator used in unit tests and offline measurement fallbacks
/// when no live NSH platform font engine is attached.
pub fn fallback_measure_text_width(text: &str, font_size_px: f32) -> Points {
    let mut width = 0.0_f32;
    for ch in text.chars() {
        let factor = if ch.is_ascii() {
            if ch == ' ' {
                0.30
            } else if ch.is_ascii_punctuation() || ch == 'i' || ch == 'l' || ch == '1' {
                0.38
            } else {
                0.56
            }
        } else if is_wide_glyph(ch) {
            1.0
        } else {
            0.75
        };
        width += font_size_px * factor;
    }
    px(width)
}

fn is_wide_glyph(ch: char) -> bool {
    let cp = ch as u32;
    (0x1100..=0x115F).contains(&cp)
        || (0x2E80..=0xA4CF).contains(&cp)
        || (0xAC00..=0xD7A3).contains(&cp)
        || (0xF900..=0xFAFF).contains(&cp)
        || (0xFE10..=0xFE6F).contains(&cp)
        || (0xFF00..=0xFF60).contains(&cp)
        || (0x1F300..=0x1FAFF).contains(&cp)
}

/// Measures text width using NSH's native `measure_text` when an engine is active, falling back
/// cleanly to [`fallback_measure_text_width`] in headless unit tests.
pub fn measure_ghost_text_width(font_css: &str, font_size_px: f32, text: &str) -> Points {
    if nsh_core::element::try_os().is_some() {
        let measured = measure_text(font_css, text);
        if measured.0.is_finite() && measured.0 >= 0.0 {
            return measured;
        }
    }
    fallback_measure_text_width(text, font_size_px)
}

/// Computes the cursor-anchored multiline ghost-text layout strictly clipped to `clip`
/// (`DECISION-MEMO §3.1`, `D:157–160`).
///
/// - Splits explicit `\n` lines first, then wraps each logical line by Unicode char boundaries
///   using `measure_fn` so CJK and multi-byte emoji are NEVER split mid-scalar.
/// - Line 0 begins at `caret.origin.x + caret.size.width` and reserves `reserved_switch_width`
///   (+ `GHOST_SWITCH_GAP_DIP`) when `candidate_total > 1`.
/// - Continuation lines begin at `clip.origin.x`.
/// - When text overflows the last visible line inside `clip`, truncates that line and appends
///   [`GHOST_PREVIEW_ELLIPSIS`] strictly in the visual row (NEVER mutating `full_suffix`).
/// - Returns `None` when no readable non-ellipsis prefix fits in `clip`.
#[allow(clippy::too_many_arguments)]
pub fn plan_ghost_with_measure<F>(
    key: GhostPresentKey,
    caret: Bounds<Points>,
    clip: Bounds<Points>,
    full_suffix: &str,
    line_height: Points,
    reserved_switch_width: Points,
    candidate_index: usize,
    candidate_total: usize,
    mut measure_fn: F,
) -> Option<GhostPlan>
where
    F: FnMut(&str) -> Points,
{
    if full_suffix.trim().is_empty() || full_suffix.contains('\0') {
        return None;
    }
    let lh = line_height.0.max(15.0);
    if !clip.size.width.0.is_finite()
        || !clip.size.height.0.is_finite()
        || clip.size.width.0 <= 2.0
        || clip.size.height.0 < lh * 0.6
    {
        return None;
    }

    let clip_left = clip.origin.x.0;
    let clip_top = clip.origin.y.0;
    let clip_right = clip_left + clip.size.width.0;
    let clip_bottom = clip_top + clip.size.height.0;

    // Anchor row 0 vertically centered with the caret line and horizontally right of the caret.
    let start_x = (caret.origin.x.0 + caret.size.width.0).max(clip_left);
    let caret_mid_y = caret.origin.y.0 + (caret.size.height.0.max(lh) - lh) * 0.5;
    let start_y = caret_mid_y.max(clip_top);

    if start_y + lh * 0.6 > clip_bottom {
        return None;
    }

    let switch_reserve = if candidate_total > 1 && reserved_switch_width.0 > 0.0 {
        reserved_switch_width.0 + GHOST_SWITCH_GAP_DIP
    } else {
        0.0
    };

    let max_visible_rows = (((clip_bottom - start_y) / lh).floor().max(1.0)) as usize;
    let ellipsis_w = measure_fn(GHOST_PREVIEW_ELLIPSIS).0.max(1.0);

    let normalized = full_suffix.replace("\r\n", "\n").replace('\r', "\n");
    let logical_lines: Vec<&str> = normalized.split('\n').collect();

    let mut rows: Vec<GhostRow> = Vec::new();
    let mut overflowed = false;

    for (line_idx, raw_line) in logical_lines.iter().enumerate() {
        if rows.len() >= max_visible_rows {
            break;
        }
        let mut remaining = *raw_line;
        let mut first_segment_of_logical = true;

        loop {
            if rows.len() >= max_visible_rows {
                overflowed = true;
                break;
            }
            let row_idx = rows.len();
            let row_x = if row_idx == 0 { start_x } else { clip_left };
            let row_y = start_y + (row_idx as f32) * lh;
            let right_limit = if row_idx == 0 {
                (clip_right - switch_reserve).max(row_x)
            } else {
                clip_right
            };
            let avail_w = (right_limit - row_x).max(0.0);

            if remaining.is_empty() {
                if first_segment_of_logical && line_idx + 1 < logical_lines.len() {
                    rows.push(GhostRow {
                        x: px(row_x),
                        y: px(row_y),
                        text: String::new(),
                        width: px(0.),
                    });
                }
                break;
            }

            let is_last_visible_row = row_idx + 1 >= max_visible_rows;
            let has_more_logical = line_idx + 1 < logical_lines.len();
            let full_w = measure_fn(remaining).0;

            if full_w <= avail_w && !(is_last_visible_row && has_more_logical) {
                rows.push(GhostRow {
                    x: px(row_x),
                    y: px(row_y),
                    text: remaining.to_owned(),
                    width: px(full_w),
                });
                break;
            }

            if is_last_visible_row {
                // Truncate with ellipsis on the final visible row.
                let budget = (avail_w - ellipsis_w).max(0.0);
                let cut = fit_prefix_bytes(remaining, budget, &mut measure_fn);
                if cut == 0 {
                    // Nothing readable fits before the ellipsis on this row.
                    if rows.is_empty() {
                        return None;
                    }
                    // Append ellipsis to previous non-empty row if possible.
                    if let Some(prev) = rows.last_mut()
                        && !prev.text.ends_with(GHOST_PREVIEW_ELLIPSIS)
                    {
                        let prev_budget = ((clip_right - prev.x.0) - ellipsis_w).max(0.0);
                        let prev_cut = fit_prefix_bytes(&prev.text, prev_budget, &mut measure_fn);
                        prev.text.truncate(prev_cut);
                        if !prev.text.is_empty() {
                            prev.text.push_str(GHOST_PREVIEW_ELLIPSIS);
                            prev.width = measure_fn(&prev.text);
                        }
                    }
                } else {
                    let mut clipped = remaining[..cut].to_owned();
                    clipped.push_str(GHOST_PREVIEW_ELLIPSIS);
                    let clipped_w = measure_fn(&clipped);
                    rows.push(GhostRow {
                        x: px(row_x),
                        y: px(row_y),
                        text: clipped,
                        width: clipped_w,
                    });
                }
                overflowed = true;
                break;
            }

            let cut = fit_prefix_bytes(remaining, avail_w, &mut measure_fn);
            if cut == 0 {
                // Row 0 had zero remaining width right of caret; push onto next row if space allows.
                if row_idx == 0 && max_visible_rows > 1 {
                    rows.push(GhostRow {
                        x: px(row_x),
                        y: px(row_y),
                        text: String::new(),
                        width: px(0.),
                    });
                    first_segment_of_logical = false;
                    continue;
                }
                overflowed = true;
                break;
            }
            let seg = &remaining[..cut];
            let seg_w = measure_fn(seg);
            rows.push(GhostRow {
                x: px(row_x),
                y: px(row_y),
                text: seg.to_owned(),
                width: seg_w,
            });
            remaining = &remaining[cut..];
            first_segment_of_logical = false;
        }
        if overflowed {
            break;
        }
    }

    // Readable requires at least one non-whitespace character beyond the preview ellipsis itself.
    let readable = rows.iter().any(|row| {
        let stripped = row.text.trim_end_matches(GHOST_PREVIEW_ELLIPSIS);
        !stripped.trim().is_empty()
    });
    if !readable {
        return None;
    }

    let switch_rect = if candidate_total > 1 && reserved_switch_width.0 > 0.0 {
        let row0_right = rows.first().map(|r| r.x.0 + r.width.0).unwrap_or(start_x);
        let pill_x = (row0_right + GHOST_SWITCH_GAP_DIP).min(clip_right - reserved_switch_width.0);
        if pill_x >= clip_left {
            Some(Bounds {
                origin: point(px(pill_x), px(start_y)),
                size: size(reserved_switch_width, px(lh)),
            })
        } else {
            None
        }
    } else {
        None
    };

    Some(GhostPlan {
        key,
        full_suffix: full_suffix.to_owned(),
        rows,
        clip,
        switch_rect,
        candidate_index,
        candidate_total,
        readable: true,
    })
}

/// Finds the largest valid UTF-8 byte boundary prefix of `text` whose measured width <= `max_width`.
fn fit_prefix_bytes<F>(text: &str, max_width: f32, measure_fn: &mut F) -> usize
where
    F: FnMut(&str) -> Points,
{
    if max_width <= 0.0 || text.is_empty() {
        return 0;
    }
    let boundaries: Vec<usize> = text
        .char_indices()
        .map(|(i, _)| i)
        .chain(std::iter::once(text.len()))
        .collect();
    let mut lo = 0usize;
    let mut hi = boundaries.len() - 1;
    let mut best = 0usize;
    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let byte_idx = boundaries[mid];
        let w = measure_fn(&text[..byte_idx]).0;
        if w <= max_width {
            best = byte_idx;
            if mid == boundaries.len() - 1 {
                break;
            }
            lo = mid + 1;
        } else {
            if mid == 0 {
                break;
            }
            hi = mid - 1;
        }
    }
    best
}

/// Registers `plan.key` as **pending** in `tracker` and returns a [`PendingGhostPresentFrame`]
/// that captures the current `invalidation_generation` verbatim (`Prep-E`).
///
/// The caller MUST pass the returned frame token into [`confirm_ghost_frame_presented`] only once
/// the window frame has genuinely presented — never reading a fresher generation in the callback.
pub fn begin_ghost_present_frame(
    tracker: &mut GhostPresentTracker,
    next_frame_id: &mut u64,
    window_id: &str,
    plan: &GhostPlan,
) -> PendingGhostPresentFrame {
    tracker.mark_candidate_pending(plan.key.clone());
    *next_frame_id = next_frame_id
        .saturating_add(1)
        .max(tracker.min_valid_frame_id());
    PendingGhostPresentFrame {
        key: plan.key.clone(),
        window_id: window_id.to_owned(),
        frame_id: *next_frame_id,
        invalidation_generation: tracker.invalidation_generation(),
    }
}

/// Confirms a previously captured [`PendingGhostPresentFrame`] strictly using its captured
/// `invalidation_generation` and emits the shared viewport receipt hook.
pub fn confirm_ghost_frame_presented(
    tracker: &mut GhostPresentTracker,
    frame: PendingGhostPresentFrame,
    presented_at: Instant,
) -> bool {
    let receipt = frame.into_receipt(presented_at);
    let accepted = tracker.confirm_presented(receipt.clone());
    if accepted {
        crate::contracts::ghost_presented_receipt(&receipt);
    }
    accepted
}

/// Verifies every safety invariant required before Tab may adopt the active ghost candidate:
/// - `plan.key.owner == current_owner` (strict cross-thread / owner isolation, `P1-4`),
/// - `plan.key.draft_rev == current_draft_rev` (strict draft version drift guard, `P1-4`),
/// - `plan.key.selection_utf16 == selection.end as usize` (caret position match, `P1-4`),
/// - `input_gate` (`focused`, `owner_matches`, `single_caret`, `at_end`, `!composing`, `!popup`,
///   `!mention`, `!slash`),
/// - `plan.readable`,
/// - `plan.key` has not already been consumed,
/// - `Selection` is strictly at the UTF-16 end of `draft`,
/// - `full_suffix` passes NUL & UTF-16 length preflight,
/// - `tracker.is_presented_for(&plan.key, expected_window_id, min_frame_id)` is `true`!
#[allow(clippy::too_many_arguments)]
pub fn can_accept_ghost_tab(
    tracker: &GhostPresentTracker,
    plan: &GhostPlan,
    consumed_key: Option<&GhostPresentKey>,
    input_gate: PredictionInput,
    current_owner: &str,
    current_draft_rev: u64,
    draft: &str,
    selection: Selection,
    expected_window_id: &str,
    min_frame_id: u64,
) -> bool {
    if !plan.readable || consumed_key == Some(&plan.key) {
        return false;
    }
    if plan.key.owner != current_owner
        || plan.key.draft_rev != current_draft_rev
        || plan.key.selection_utf16 != selection.end as usize
    {
        return false;
    }
    if !PredictionInput::is_caret_at_utf16_end(draft, selection) {
        return false;
    }
    if validate_insertable_suffix(
        draft.encode_utf16().count(),
        &plan.full_suffix,
        MAX_COMPOSER_DRAFT_UTF16_LEN,
    )
    .is_err()
    {
        return false;
    }
    let presented = tracker.is_presented_for(&plan.key, expected_window_id, min_frame_id);
    input_gate.can_accept(&plan.full_suffix, presented)
}

/// Atomically adopts the presented ghost candidate on Tab:
/// 1. Re-verifies every guard via [`can_accept_ghost_tab`];
/// 2. Immediately invalidates `plan.key` inside `tracker` and marks `consumed_key` so rapid
///    repeated Tab presses can NEVER double-insert;
/// 3. Invokes `insert_fn(&full_suffix)` ONCE with the complete unclipped suffix (zero preview
///    ellipsis), backing native single-step `Ctrl+Z` undo (`ElementRef::insert_text`).
#[allow(clippy::too_many_arguments)]
pub fn accept_ghost_tab_with<F>(
    tracker: &mut GhostPresentTracker,
    plan: &GhostPlan,
    consumed_key: &mut Option<GhostPresentKey>,
    input_gate: PredictionInput,
    current_owner: &str,
    current_draft_rev: u64,
    draft: &str,
    selection: Selection,
    expected_window_id: &str,
    min_frame_id: u64,
    insert_fn: F,
) -> Option<String>
where
    F: FnOnce(&str),
{
    if !can_accept_ghost_tab(
        tracker,
        plan,
        consumed_key.as_ref(),
        input_gate,
        current_owner,
        current_draft_rev,
        draft,
        selection,
        expected_window_id,
        min_frame_id,
    ) {
        return None;
    }
    // Invalidate BEFORE calling native `insert_text` so re-entrant events cannot re-adopt.
    *consumed_key = Some(plan.key.clone());
    tracker.invalidate_owner(&plan.key.owner);
    let suffix = plan.full_suffix.clone();
    insert_fn(&suffix);
    Some(suffix)
}

/// Builds a read-only, non-interactive `Painter` drawing the clipped multiline ghost-text rows.
pub fn build_ghost_canvas_painter(plan: &GhostPlan, font_css: &str, ghost_color: Hsla) -> Painter {
    let mut painter = Painter::new()
        .font(font_css)
        .fill_color(ghost_color)
        .text_align(nsh_core::canvas::CanvasTextAlign::Left)
        .text_baseline(nsh_core::canvas::CanvasTextBaseline::Top);
    for row in &plan.rows {
        if !row.text.is_empty() {
            painter = painter.fill_text(&row.text, row.x, row.y);
        }
    }
    painter
}
