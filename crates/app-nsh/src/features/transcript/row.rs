//! Transcript display projection (`WO-005` consecutive tool grouping + `WO-006` turn process
//! auto-folding), prepend expansion migration, edit/fork/Pi-login guards, and fine-grained
//! per-row NSH reactive host (`WO-207`, `R2 §四`).

use std::collections::BTreeSet;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;

use nsh_base::{MarkdownOptions, TextViewAnnotations, TextViewLinkPressEvent, text_view};
use nsh_core::element::{input, try_os};
use nsh_core::prelude::*;
use workbench_core::harness::pi::PI_NOT_SIGNED_IN_PREFIX;
use workbench_core::model::{
    DraftAnnotation, HarnessKind, ThreadRunState, ThreadSummary, ToolCallRecord, ToolStatus,
    TranscriptItem, WorkbenchStore, is_child_stall_check_user_message,
    is_system_watch_wake_message, is_watch_wake_user_message, split_trailing_file_paths,
};
use workbench_core::theme::{SignalPriority, ThemeMode, ToolCategory};

use crate::contracts::{
    CardTargetContext, FeatureCtx, LightboxOpenRequest, LightboxTargetKind, MessageHostContext,
    RollbackEditPayload, UiIntent, wrap_table_scroll_with_viewport_hook,
};
use crate::platform_open::launch_pi_login_terminal;
use crate::store::{DirtyFlags, Origin, RowKey};
use crate::theme::{NshTheme, TOAST_DEFAULT_DURATION, ToastTone, current_theme};

use super::coords::{format_user_message_markdown, resolve_display_user_message_annotations};
use super::links::dispatch_transcript_link;
use super::watch_notice::{
    append_live_branches, current_wake_item_id, effective_entries_collapsed,
    parse_watch_wake_notice, project_branches, render_child_stall_check, render_watch_wake_notice,
};

const AGY_BACKGROUND_SETTLEMENT_ID_PREFIX: &str = "agy-bg-settled-";
const USER_MSG_FOLD_MAX_LINES: usize = 16;
const USER_MSG_FOLD_MAX_CHARS: usize = 1200;

/// Sub-row rendered inside an expanded [`TranscriptDisplayRow::TurnProcess`] container (`WO-006`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessDisplayItem {
    Single {
        transcript_index: usize,
    },
    ToolGroup {
        group_key: String,
        range: Range<usize>,
    },
}

/// Logical display row rendered by the virtualized transcript list (`WO-005` / `WO-006`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscriptDisplayRow {
    Single {
        transcript_index: usize,
    },
    ToolGroup {
        group_key: String,
        range: Range<usize>,
    },
    TurnProcess {
        turn_key: String,
        range: Range<usize>,
        items: Vec<ProcessDisplayItem>,
    },
}

impl TranscriptDisplayRow {
    pub fn first_transcript_index(&self) -> usize {
        match self {
            Self::Single { transcript_index } => *transcript_index,
            Self::ToolGroup { range, .. } => range.start,
            Self::TurnProcess { range, items, .. } => items
                .first()
                .map(|sub| match sub {
                    ProcessDisplayItem::Single { transcript_index } => *transcript_index,
                    ProcessDisplayItem::ToolGroup { range, .. } => range.start,
                })
                .unwrap_or(range.start),
        }
    }

    pub fn item_count(&self) -> usize {
        match self {
            Self::Single { .. } => 1,
            Self::ToolGroup { range, .. } | Self::TurnProcess { range, .. } => range.len(),
        }
    }

    fn structural_signature(&self) -> (u8, usize, usize) {
        match self {
            Self::Single { .. } => (0, 1, 0),
            Self::ToolGroup { range, .. } => (1, range.len(), 0),
            Self::TurnProcess { range, items, .. } => (2, range.len(), items.len()),
        }
    }
}

/// Complete projection between raw `thread.transcript` indices and virtualized display rows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TranscriptDisplayProjection {
    pub rows: Vec<TranscriptDisplayRow>,
    pub row_keys: Vec<String>,
    /// Structural keys encoding row kind, raw range, member count, and tail item ID (`P0-1`)
    /// so NSH's `List::key_at` reliably detects same-count `Single -> ToolGroup` merges,
    /// same-count page replacements, and prepend index shifts while preserving cell identity
    /// across streaming token updates to a `Single` row.
    pub structural_keys: Vec<String>,
    pub item_to_row: Vec<usize>,
}

/// Computes the deterministic structural key for a display row (`P0-1`).
pub fn structural_row_key(row: &TranscriptDisplayRow, items: &[TranscriptItem]) -> String {
    match row {
        TranscriptDisplayRow::Single { transcript_index } => {
            let id = items
                .get(*transcript_index)
                .map(TranscriptItem::id)
                .unwrap_or("");
            format!("S:{id}")
        }
        TranscriptDisplayRow::ToolGroup { group_key, range } => {
            let last_id = range
                .end
                .checked_sub(1)
                .and_then(|ix| items.get(ix))
                .map(TranscriptItem::id)
                .unwrap_or("");
            format!("G:{group_key}:{}:{}:{last_id}", range.start, range.len())
        }
        TranscriptDisplayRow::TurnProcess {
            turn_key,
            range,
            items: sub_items,
        } => {
            let last_id = range
                .end
                .checked_sub(1)
                .and_then(|ix| items.get(ix))
                .map(TranscriptItem::id)
                .unwrap_or("");
            format!(
                "T:{turn_key}:{}:{}:{}:{last_id}",
                range.start,
                range.len(),
                sub_items.len()
            )
        }
    }
}

/// Estimates the vertical intra-row pixel offset (in points) for a target `raw_index` inside an
/// expanded `ToolGroup` or `TurnProcess` display row so reveal jumps bring the exact subitem into
/// view rather than stopping at the top header of a tall process container (`P1-6`).
pub fn estimate_intra_row_offset_for_display_row(
    proj: &TranscriptDisplayProjection,
    display_ix: usize,
    raw_index: usize,
) -> f32 {
    const GROUP_HEADER_PX: f32 = 42.0;
    const SUB_ITEM_STRIDE_PX: f32 = 64.0;
    match proj.rows.get(display_ix) {
        Some(TranscriptDisplayRow::ToolGroup { range, .. }) => {
            let rel = raw_index.saturating_sub(range.start);
            GROUP_HEADER_PX + (rel as f32) * SUB_ITEM_STRIDE_PX
        }
        Some(TranscriptDisplayRow::TurnProcess { range, items, .. }) => {
            let mut offset = GROUP_HEADER_PX;
            for sub in items {
                match sub {
                    ProcessDisplayItem::Single { transcript_index } => {
                        if *transcript_index == raw_index {
                            return offset;
                        }
                        offset += SUB_ITEM_STRIDE_PX;
                    }
                    ProcessDisplayItem::ToolGroup { range: g_range, .. } => {
                        if g_range.contains(&raw_index) {
                            let rel = raw_index.saturating_sub(g_range.start);
                            return offset + GROUP_HEADER_PX + (rel as f32) * SUB_ITEM_STRIDE_PX;
                        }
                        offset += GROUP_HEADER_PX + (g_range.len() as f32) * 32.0;
                    }
                }
            }
            let rel = raw_index.saturating_sub(range.start);
            GROUP_HEADER_PX + (rel as f32) * SUB_ITEM_STRIDE_PX
        }
        _ => 0.0,
    }
}

impl TranscriptDisplayProjection {
    pub fn display_row_for_transcript_index(&self, raw_index: usize) -> Option<usize> {
        self.item_to_row
            .get(raw_index)
            .copied()
            .filter(|&row_ix| row_ix < self.rows.len())
    }

    pub fn find_tool_group(&self, group_key: &str) -> Option<(usize, Range<usize>)> {
        for (row_ix, row) in self.rows.iter().enumerate() {
            match row {
                TranscriptDisplayRow::ToolGroup {
                    group_key: key,
                    range,
                } if key == group_key => return Some((row_ix, range.clone())),
                TranscriptDisplayRow::TurnProcess { items, .. } => {
                    for sub in items {
                        if let ProcessDisplayItem::ToolGroup {
                            group_key: key,
                            range,
                        } = sub
                            && key == group_key
                        {
                            return Some((row_ix, range.clone()));
                        }
                    }
                }
                _ => {}
            }
        }
        None
    }

    pub fn find_turn_process(&self, turn_key: &str) -> Option<(usize, Range<usize>)> {
        self.rows
            .iter()
            .enumerate()
            .find_map(|(row_ix, row)| match row {
                TranscriptDisplayRow::TurnProcess {
                    turn_key: key,
                    range,
                    ..
                } if key == turn_key => Some((row_ix, range.clone())),
                _ => None,
            })
    }

    /// Resolves `(display_row_index, enclosing_turn_key, enclosing_tool_group_key)` for a raw
    /// transcript index so reveal/search jumps can auto-expand folded parents cleanly.
    pub fn enclosing_groups_for_transcript_index(
        &self,
        raw_index: usize,
    ) -> Option<(usize, Option<String>, Option<String>)> {
        let display_ix = self.display_row_for_transcript_index(raw_index)?;
        match self.rows.get(display_ix)? {
            TranscriptDisplayRow::Single { .. } => Some((display_ix, None, None)),
            TranscriptDisplayRow::ToolGroup { group_key, .. } => {
                Some((display_ix, None, Some(group_key.clone())))
            }
            TranscriptDisplayRow::TurnProcess {
                turn_key, items, ..
            } => {
                let inner_group = items.iter().find_map(|sub| match sub {
                    ProcessDisplayItem::ToolGroup { group_key, range }
                        if range.contains(&raw_index) =>
                    {
                        Some(group_key.clone())
                    }
                    _ => None,
                });
                Some((display_ix, Some(turn_key.clone()), inner_group))
            }
        }
    }

    /// Collects visible raw transcript item IDs covered by `display_range` (`first..=last`),
    /// respecting collapsed `ToolGroup` / `TurnProcess` expansion state so hidden collapsed children
    /// are NEVER signed as painted, and safely guarding against out-of-bounds `first` (`P2-2`).
    pub fn collect_visible_item_ids_with_expansion(
        &self,
        items: &[TranscriptItem],
        display_range: Option<(usize, usize)>,
        thread_id: &str,
        expanded_tool_groups: &BTreeSet<String>,
        expanded_turn_processes: &BTreeSet<String>,
    ) -> Vec<String> {
        let Some((first, last)) = display_range else {
            return Vec::new();
        };
        if self.rows.is_empty() || first > last || first >= self.rows.len() {
            return Vec::new();
        }
        let end = last.min(self.rows.len().saturating_sub(1));
        let mut out = Vec::new();
        for row in &self.rows[first..=end] {
            match row {
                TranscriptDisplayRow::Single { transcript_index } => {
                    if let Some(it) = items.get(*transcript_index) {
                        out.push(it.id().to_string());
                    }
                }
                TranscriptDisplayRow::ToolGroup { group_key, range } => {
                    let expanded =
                        expanded_tool_groups.contains(&tool_group_state_key(thread_id, group_key));
                    if expanded {
                        for idx in range.clone() {
                            if let Some(it) = items.get(idx)
                                && !is_hidden_background_task_settlement_notice(it)
                            {
                                out.push(it.id().to_string());
                            }
                        }
                    } else if let Some(lead) = range
                        .clone()
                        .filter_map(|idx| items.get(idx))
                        .find(|it| !is_hidden_background_task_settlement_notice(it))
                    {
                        out.push(lead.id().to_string());
                    }
                }
                TranscriptDisplayRow::TurnProcess {
                    turn_key,
                    range,
                    items: sub_items,
                } => {
                    let expanded = expanded_turn_processes
                        .contains(&turn_process_state_key(thread_id, turn_key));
                    if expanded {
                        for sub in sub_items {
                            match sub {
                                ProcessDisplayItem::Single { transcript_index } => {
                                    if let Some(it) = items.get(*transcript_index)
                                        && !is_hidden_background_task_settlement_notice(it)
                                    {
                                        out.push(it.id().to_string());
                                    }
                                }
                                ProcessDisplayItem::ToolGroup {
                                    group_key,
                                    range: g_range,
                                } => {
                                    let g_expanded = expanded_tool_groups
                                        .contains(&tool_group_state_key(thread_id, group_key));
                                    if g_expanded {
                                        for idx in g_range.clone() {
                                            if let Some(it) = items.get(idx)
                                                && !is_hidden_background_task_settlement_notice(it)
                                            {
                                                out.push(it.id().to_string());
                                            }
                                        }
                                    } else if let Some(lead) = g_range
                                        .clone()
                                        .filter_map(|idx| items.get(idx))
                                        .find(|it| !is_hidden_background_task_settlement_notice(it))
                                    {
                                        out.push(lead.id().to_string());
                                    }
                                }
                            }
                        }
                    } else if let Some(lead) = range
                        .clone()
                        .filter_map(|idx| items.get(idx))
                        .find(|it| !is_hidden_background_task_settlement_notice(it))
                    {
                        out.push(lead.id().to_string());
                    }
                }
            }
        }
        out
    }

    /// Collects visible raw transcript item IDs covered by `display_range` (`first..=last`) assuming
    /// collapsed defaults for folded groups/processes (`P2-2`: bounds-safe against `first >= len`).
    pub fn collect_visible_item_ids(
        &self,
        items: &[TranscriptItem],
        display_range: Option<(usize, usize)>,
    ) -> Vec<String> {
        let empty = BTreeSet::new();
        self.collect_visible_item_ids_with_expansion(items, display_range, "", &empty, &empty)
    }
}

/// Returns `true` when `item` is an `agy` background-task settlement `SystemNotice` that should
/// stay hidden from the conversation stream (`WO-103`) while remaining persisted in storage.
pub fn is_hidden_background_task_settlement_notice(item: &TranscriptItem) -> bool {
    let TranscriptItem::SystemNotice { id, content, .. } = item else {
        return false;
    };
    if id.starts_with(AGY_BACKGROUND_SETTLEMENT_ID_PREFIX) {
        return true;
    }
    let trimmed = content.trim_start();
    trimmed.starts_with("后台任务") && (trimmed.contains("已结清") || trimmed.contains("已取消"))
}

fn find_turn_final_reply_with_process(
    items: &[TranscriptItem],
    body_start: usize,
    turn_end: usize,
) -> Option<usize> {
    if body_start >= turn_end {
        return None;
    }
    let mut effective_end = turn_end;
    while effective_end > body_start
        && matches!(
            items[effective_end - 1],
            TranscriptItem::SystemNotice { .. }
        )
    {
        effective_end -= 1;
    }
    if effective_end <= body_start {
        return None;
    }
    let final_reply_idx = effective_end - 1;
    if !matches!(
        items[final_reply_idx],
        TranscriptItem::AssistantMessage { .. }
    ) {
        return None;
    }
    if final_reply_idx <= body_start {
        return None;
    }
    let has_visible_process_item = items[body_start..final_reply_idx]
        .iter()
        .any(|item| !is_hidden_background_task_settlement_notice(item));
    if !has_visible_process_item {
        return None;
    }
    let has_pending_interaction = items[body_start..final_reply_idx]
        .iter()
        .any(|item| matches!(item, TranscriptItem::Interaction { card, .. } if card.is_pending()));
    if has_pending_interaction {
        return None;
    }
    Some(final_reply_idx)
}

fn build_process_sub_items(
    items: &[TranscriptItem],
    range: Range<usize>,
) -> Vec<ProcessDisplayItem> {
    let mut sub_items = Vec::with_capacity(range.len());
    let mut i = range.start;
    while i < range.end {
        if is_hidden_background_task_settlement_notice(&items[i]) {
            i += 1;
            continue;
        }
        if matches!(items[i], TranscriptItem::ToolCall(_)) {
            let start = i;
            let mut end = i + 1;
            while end < range.end && matches!(items[end], TranscriptItem::ToolCall(_)) {
                end += 1;
            }
            if end - start >= 2 {
                sub_items.push(ProcessDisplayItem::ToolGroup {
                    group_key: items[start].id().to_string(),
                    range: start..end,
                });
            } else {
                sub_items.push(ProcessDisplayItem::Single {
                    transcript_index: start,
                });
            }
            i = end;
        } else {
            sub_items.push(ProcessDisplayItem::Single {
                transcript_index: i,
            });
            i += 1;
        }
    }
    sub_items
}

fn push_live_slice_rows(
    items: &[TranscriptItem],
    range: Range<usize>,
    rows: &mut Vec<TranscriptDisplayRow>,
    row_keys: &mut Vec<String>,
    item_to_row: &mut [usize],
) {
    let mut i = range.start;
    while i < range.end {
        if is_hidden_background_task_settlement_notice(&items[i]) {
            i += 1;
            continue;
        }
        let row_idx = rows.len();
        if matches!(items[i], TranscriptItem::ToolCall(_)) {
            let start = i;
            let mut end = i + 1;
            while end < range.end && matches!(items[end], TranscriptItem::ToolCall(_)) {
                end += 1;
            }
            if end - start >= 2 {
                let group_key = items[start].id().to_string();
                rows.push(TranscriptDisplayRow::ToolGroup {
                    group_key: group_key.clone(),
                    range: start..end,
                });
                row_keys.push(group_key);
                for slot in &mut item_to_row[start..end] {
                    *slot = row_idx;
                }
            } else {
                rows.push(TranscriptDisplayRow::Single {
                    transcript_index: start,
                });
                row_keys.push(items[start].id().to_string());
                item_to_row[start] = row_idx;
            }
            i = end;
        } else {
            rows.push(TranscriptDisplayRow::Single {
                transcript_index: i,
            });
            row_keys.push(items[i].id().to_string());
            item_to_row[i] = row_idx;
            i += 1;
        }
    }
}

/// Projects a raw transcript slice into virtualized display rows (`WO-005` + `WO-006`).
pub fn build_transcript_display_projection(
    items: &[TranscriptItem],
) -> TranscriptDisplayProjection {
    let mut rows = Vec::with_capacity(items.len());
    let mut row_keys = Vec::with_capacity(items.len());
    let mut item_to_row = vec![usize::MAX; items.len()];

    let mut turn_start = 0usize;
    while turn_start < items.len() {
        let body_start = if matches!(items[turn_start], TranscriptItem::UserMessage { .. }) {
            let row_idx = rows.len();
            rows.push(TranscriptDisplayRow::Single {
                transcript_index: turn_start,
            });
            row_keys.push(items[turn_start].id().to_string());
            item_to_row[turn_start] = row_idx;
            turn_start + 1
        } else {
            turn_start
        };

        let mut turn_end = body_start;
        while turn_end < items.len()
            && !matches!(items[turn_end], TranscriptItem::UserMessage { .. })
        {
            turn_end += 1;
        }

        if let Some(final_reply_idx) =
            find_turn_final_reply_with_process(items, body_start, turn_end)
        {
            let process_range = body_start..final_reply_idx;
            let turn_key = format!("turn:{}", items[turn_start].id());
            let sub_items = build_process_sub_items(items, process_range.clone());
            let process_row_idx = rows.len();
            rows.push(TranscriptDisplayRow::TurnProcess {
                turn_key: turn_key.clone(),
                range: process_range.clone(),
                items: sub_items,
            });
            row_keys.push(turn_key);
            for idx in process_range {
                if !is_hidden_background_task_settlement_notice(&items[idx]) {
                    item_to_row[idx] = process_row_idx;
                }
            }

            for idx in final_reply_idx..turn_end {
                if is_hidden_background_task_settlement_notice(&items[idx]) {
                    continue;
                }
                let row_idx = rows.len();
                rows.push(TranscriptDisplayRow::Single {
                    transcript_index: idx,
                });
                row_keys.push(items[idx].id().to_string());
                item_to_row[idx] = row_idx;
            }
        } else {
            push_live_slice_rows(
                items,
                body_start..turn_end,
                &mut rows,
                &mut row_keys,
                &mut item_to_row,
            );
        }

        turn_start = turn_end;
    }

    let structural_keys = rows
        .iter()
        .map(|row| structural_row_key(row, items))
        .collect();

    TranscriptDisplayProjection {
        rows,
        row_keys,
        structural_keys,
        item_to_row,
    }
}

/// Minimal virtual-list mutation needed to transform `old_rows` into `new_rows`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisplayListPatch {
    None,
    Reset(usize),
    Splice {
        old_range: Range<usize>,
        new_count: usize,
    },
}

pub fn compute_display_list_patch(
    old_rows: &[TranscriptDisplayRow],
    old_keys: &[String],
    old_list_count: usize,
    new_rows: &[TranscriptDisplayRow],
    new_keys: &[String],
    same_thread: bool,
) -> DisplayListPatch {
    if !same_thread || old_list_count != old_rows.len() {
        return DisplayListPatch::Reset(new_rows.len());
    }
    let old_len = old_rows.len();
    let new_len = new_rows.len();
    let min_len = old_len.min(new_len);

    let mut prefix = 0usize;
    while prefix < min_len
        && old_keys[prefix] == new_keys[prefix]
        && old_rows[prefix].structural_signature() == new_rows[prefix].structural_signature()
    {
        prefix += 1;
    }
    if prefix == old_len && prefix == new_len {
        return DisplayListPatch::None;
    }

    let mut suffix = 0usize;
    let remaining_old = old_len - prefix;
    let remaining_new = new_len - prefix;
    let max_suffix = remaining_old.min(remaining_new);
    while suffix < max_suffix
        && old_keys[old_len - 1 - suffix] == new_keys[new_len - 1 - suffix]
        && old_rows[old_len - 1 - suffix].structural_signature()
            == new_rows[new_len - 1 - suffix].structural_signature()
    {
        suffix += 1;
    }

    let old_end = old_len - suffix;
    let new_end = new_len - suffix;
    DisplayListPatch::Splice {
        old_range: prefix..old_end,
        new_count: new_end - prefix,
    }
}

/// Thread-scoped state key preventing tool group expansion collisions across threads.
pub fn tool_group_state_key(thread_id: &str, group_key: &str) -> String {
    format!("{thread_id}\0{group_key}")
}

/// Thread-scoped state key persisting user manual expansion of a folded turn process (`WO-006`).
pub fn turn_process_state_key(thread_id: &str, turn_key: &str) -> String {
    format!("{thread_id}\0turn\0{turn_key}")
}

fn migrate_one_tool_group_for_prepend(
    expanded: &mut BTreeSet<String>,
    thread_id: &str,
    items: &[TranscriptItem],
    group_key: &str,
    range: &Range<usize>,
) {
    let canonical = tool_group_state_key(thread_id, group_key);
    let mut stale_member_keys = Vec::new();
    for idx in range.clone().skip(1) {
        if let Some(it) = items.get(idx) {
            let member_key = tool_group_state_key(thread_id, it.id());
            if expanded.contains(&member_key) {
                stale_member_keys.push(member_key);
            }
        }
    }
    if !stale_member_keys.is_empty() {
        for stale in stale_member_keys {
            expanded.remove(&stale);
        }
        expanded.insert(canonical);
    }
}

/// Migrates expanded tool group keys when older history prepends and merges a trailing tool call
/// ahead of an already-expanded group (`P2-2`).
pub fn migrate_expanded_tool_groups_for_prepend(
    expanded: &mut BTreeSet<String>,
    thread_id: &str,
    items: &[TranscriptItem],
    rows: &[TranscriptDisplayRow],
) {
    for row in rows {
        match row {
            TranscriptDisplayRow::ToolGroup { group_key, range } => {
                migrate_one_tool_group_for_prepend(expanded, thread_id, items, group_key, range);
            }
            TranscriptDisplayRow::TurnProcess {
                items: sub_items, ..
            } => {
                for sub in sub_items {
                    if let ProcessDisplayItem::ToolGroup { group_key, range } = sub {
                        migrate_one_tool_group_for_prepend(
                            expanded, thread_id, items, group_key, range,
                        );
                    }
                }
            }
            TranscriptDisplayRow::Single { .. } => {}
        }
    }
}

/// Migrates expanded turn process keys when older history prepends ahead of a leading turn (`WO-006`).
pub fn migrate_expanded_turn_processes_for_prepend(
    expanded_turns: &mut BTreeSet<String>,
    thread_id: &str,
    items: &[TranscriptItem],
    rows: &[TranscriptDisplayRow],
) {
    for row in rows {
        let TranscriptDisplayRow::TurnProcess {
            turn_key, range, ..
        } = row
        else {
            continue;
        };
        let canonical = turn_process_state_key(thread_id, turn_key);
        let mut stale_member_keys = Vec::new();
        for idx in range.clone() {
            if let Some(it) = items.get(idx) {
                let candidate_turn_key = format!("turn:{}", it.id());
                let member_key = turn_process_state_key(thread_id, &candidate_turn_key);
                if member_key != canonical && expanded_turns.contains(&member_key) {
                    stale_member_keys.push(member_key);
                }
            }
        }
        if !stale_member_keys.is_empty() {
            for stale in stale_member_keys {
                expanded_turns.remove(&stale);
            }
            expanded_turns.insert(canonical);
        }
    }
}

/// Classification used when summarizing tool calls in a group or turn process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolGroupKind {
    Reasoning,
    Read,
    Edit,
    Exec,
    Web,
    Agent,
}

impl ToolGroupKind {
    pub fn from_record(record: &ToolCallRecord) -> Self {
        let lower = record.tool_name.to_ascii_lowercase();
        if lower.contains("reason") || lower.contains("think") || lower.contains("thought") {
            return Self::Reasoning;
        }
        match record.category {
            ToolCategory::Read => Self::Read,
            ToolCategory::Edit => Self::Edit,
            ToolCategory::Exec => Self::Exec,
            ToolCategory::Web => Self::Web,
            ToolCategory::Agent => Self::Agent,
        }
    }

    pub const fn count_noun(self) -> &'static str {
        match self {
            Self::Reasoning => "次思考",
            Self::Read => "次读取",
            Self::Edit => "次编辑",
            Self::Exec => "次执行",
            Self::Web => "次检索",
            Self::Agent => "次协作",
        }
    }
}

/// Aggregated summary of one folded [`TranscriptDisplayRow::TurnProcess`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnProcessSummary {
    pub total_steps: usize,
    pub reasoning_count: usize,
    pub tool_count: usize,
    pub intermediate_text_count: usize,
    pub interaction_count: usize,
    pub notice_count: usize,
    pub failed_count: usize,
    pub succeeded_count: usize,
    pub running_count: usize,
    pub breakdown: String,
    pub diff_stats: Option<(usize, usize)>,
    pub total_duration_label: Option<String>,
}

pub fn format_group_duration_ms(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else if ms.is_multiple_of(1000) {
        format!("{}s", ms / 1000)
    } else {
        format!("{:.1}s", ms as f64 / 1000.0)
    }
}

pub fn summarize_turn_process(items: &[TranscriptItem]) -> TurnProcessSummary {
    let mut total_steps = 0usize;
    let mut reasoning_count = 0usize;
    let mut tool_count = 0usize;
    let mut intermediate_text_count = 0usize;
    let mut interaction_count = 0usize;
    let mut notice_count = 0usize;
    let mut failed_count = 0usize;
    let mut succeeded_count = 0usize;
    let mut running_count = 0usize;
    let mut kind_counts: Vec<(ToolGroupKind, usize)> = Vec::new();
    let mut total_add = 0usize;
    let mut total_del = 0usize;
    let mut has_diff = false;
    let mut total_duration_ms = 0u64;
    let mut has_duration = false;

    for item in items {
        if is_hidden_background_task_settlement_notice(item) {
            continue;
        }
        total_steps += 1;
        match item {
            TranscriptItem::ToolCall(record) => {
                match record.status {
                    ToolStatus::Failed => failed_count += 1,
                    ToolStatus::Running => running_count += 1,
                    ToolStatus::Succeeded => succeeded_count += 1,
                }
                let kind = ToolGroupKind::from_record(record);
                if kind == ToolGroupKind::Reasoning {
                    reasoning_count += 1;
                } else {
                    tool_count += 1;
                }
                if let Some((_, count)) = kind_counts.iter_mut().find(|(k, _)| *k == kind) {
                    *count += 1;
                } else {
                    kind_counts.push((kind, 1));
                }
                if let Some((add, del)) = record.diff_stats() {
                    has_diff = true;
                    total_add += add;
                    total_del += del;
                }
                if let Some(ms) = record.duration_ms {
                    has_duration = true;
                    total_duration_ms = total_duration_ms.saturating_add(ms);
                }
            }
            TranscriptItem::AssistantMessage { .. } => intermediate_text_count += 1,
            TranscriptItem::Interaction { .. } => interaction_count += 1,
            TranscriptItem::SystemNotice { .. } => notice_count += 1,
            TranscriptItem::UserMessage { .. } => {}
        }
    }

    let mut parts: Vec<String> = kind_counts
        .iter()
        .map(|(kind, count)| format!("{count} {}", kind.count_noun()))
        .collect();
    if intermediate_text_count > 0 {
        parts.push(format!("{intermediate_text_count} 条过程说明"));
    }
    if interaction_count > 0 {
        parts.push(format!("{interaction_count} 次交互"));
    }
    if notice_count > 0 {
        parts.push(format!("{notice_count} 条状态提示"));
    }

    TurnProcessSummary {
        total_steps,
        reasoning_count,
        tool_count,
        intermediate_text_count,
        interaction_count,
        notice_count,
        failed_count,
        succeeded_count,
        running_count,
        breakdown: parts.join(" · "),
        diff_stats: has_diff.then_some((total_add, total_del)),
        total_duration_label: has_duration.then(|| format_group_duration_ms(total_duration_ms)),
    }
}

/// Returns `true` when the「编辑重跑」action button should be rendered on a user message card (`WO-029`).
pub fn can_show_user_message_edit_button(
    thread_id: &str,
    harness: HarnessKind,
    is_remote: bool,
    is_archived: bool,
    is_idle: bool,
    content: &str,
) -> bool {
    harness == HarnessKind::Agy
        && !is_remote
        && !is_archived
        && is_idle
        && !WorkbenchStore::is_optimistic_thread_id(thread_id)
        && !is_system_watch_wake_message(content)
}

/// Detects WO-090's `[pi-not-signed-in]` diagnostic marker inside a `SystemNotice` and returns
/// the cleaned human-readable message with the raw protocol prefix stripped (`WO-091`).
pub fn parse_pi_not_signed_in_notice(content: &str) -> Option<String> {
    let marker_pos = content.find(PI_NOT_SIGNED_IN_PREFIX)?;
    let before = content[..marker_pos].trim_end();
    let after = content[marker_pos + PI_NOT_SIGNED_IN_PREFIX.len()..].trim_start();
    let cleaned = match (before.is_empty(), after.is_empty()) {
        (true, true) => {
            "Pi 尚未登录或未配置可用模型提供方，请点击右侧按钮打开终端运行 pi 完成登录。"
                .to_string()
        }
        (true, false) => after.to_string(),
        (false, true) => before.to_string(),
        (false, false) => {
            if before.ends_with('：') || before.ends_with(':') {
                format!("{before}{after}")
            } else {
                format!("{before} {after}")
            }
        }
    };
    Some(cleaned)
}

pub fn user_message_fold_stats(body: &str) -> Option<(usize, usize)> {
    if body.is_empty() {
        return None;
    }
    let line_count = body.lines().count();
    let char_count = body.chars().count();
    if line_count > USER_MSG_FOLD_MAX_LINES || char_count > USER_MSG_FOLD_MAX_CHARS {
        Some((line_count, char_count))
    } else {
        None
    }
}

pub fn format_user_message_expand_label(line_count: usize, char_count: usize) -> String {
    if line_count > USER_MSG_FOLD_MAX_LINES {
        format!("展开全部 · 共 {line_count} 行")
    } else {
        format!("展开全部 · 共 {char_count} 字")
    }
}

pub fn is_thread_turn_active(thread: &ThreadSummary) -> bool {
    let is_agy_bg_listening_only = thread.harness == HarnessKind::Agy
        && !thread.has_pending_interactions()
        && thread
            .state
            .running_summary()
            .is_some_and(|s| s.starts_with("后台监听中"));
    (thread.state.is_running() && !is_agy_bg_listening_only)
        || thread.state == ThreadRunState::NeedsAttention
        || thread.has_pending_interactions()
}

pub fn is_thread_waiting_user(thread: &ThreadSummary) -> bool {
    thread.has_pending_interactions() || thread.state == ThreadRunState::NeedsAttention
}

pub fn is_process_range_in_live_turn(
    thread_active: bool,
    transcript: &[TranscriptItem],
    range_end: usize,
) -> bool {
    if !thread_active {
        return false;
    }
    let tail = transcript.get(range_end..).unwrap_or(&[]);
    !tail.iter().any(|item| {
        matches!(
            item,
            TranscriptItem::UserMessage { .. }
                | TranscriptItem::AssistantMessage {
                    is_streaming: false,
                    ..
                }
                | TranscriptItem::ToolCall(_)
        )
    })
}

/// Running footer summary shown below the last transcript row while a turn is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunningFooterState {
    pub elapsed_secs: u64,
    pub waiting_user: bool,
}

pub fn resolve_running_footer_state(thread: &ThreadSummary) -> Option<RunningFooterState> {
    let show = thread.state.is_running()
        || thread.state == ThreadRunState::NeedsAttention
        || thread.has_pending_interactions();
    if !show {
        return None;
    }
    Some(RunningFooterState {
        elapsed_secs: thread.turn_metrics.elapsed_secs.unwrap_or(0),
        waiting_user: is_thread_waiting_user(thread),
    })
}

pub fn format_running_footer_elapsed(elapsed_secs: u64) -> String {
    let hours = elapsed_secs / 3600;
    let minutes = (elapsed_secs % 3600) / 60;
    let seconds = elapsed_secs % 60;
    match (hours > 0, minutes > 0) {
        (true, true) => format!("{hours}时{minutes}分{seconds}秒"),
        (true, false) => format!("{hours}时{seconds}秒"),
        (false, true) => format!("{minutes}分{seconds}秒"),
        (false, false) => format!("{seconds}秒"),
    }
}

pub fn format_running_footer_text(elapsed_secs: u64) -> String {
    format!("工作中… {}", format_running_footer_elapsed(elapsed_secs))
}

/// Builds the exact [`CardTargetContext`] passed to `209` (`CardRenderPort`) for either a local
/// or remote transcript item (`R2 §四`).
pub fn build_card_target_context(
    origin: &Origin,
    shared_workspace_id: Option<String>,
    thread_id: &str,
) -> CardTargetContext {
    match origin {
        Origin::Local => CardTargetContext::local(thread_id.to_owned()),
        Origin::Remote { host } => {
            CardTargetContext::remote(host.clone(), shared_workspace_id, thread_id.to_owned())
        }
    }
}

/// Constructs a [`RowKey`] from `(origin, thread_id, item_id)`.
pub fn make_row_key(origin: &Origin, thread_id: &str, item_id: &str) -> RowKey {
    match origin {
        Origin::Local => RowKey::local(thread_id.to_owned(), item_id.to_owned()),
        Origin::Remote { host } => {
            RowKey::remote(host.clone(), thread_id.to_owned(), item_id.to_owned())
        }
    }
}

/// Inline rollback-edit session active on at most one user message card (`WO-029`).
#[derive(Debug, Clone)]
pub struct InlineEditSession {
    pub thread_id: String,
    pub item_id: String,
    pub original_content: String,
    pub draft_text: Signal<String>,
    pub submitting: Signal<bool>,
}

/// Callbacks injected by `stream.rs` into each mounted row so rows remain decoupled and fast.
#[derive(Clone)]
pub struct RowCallbacks {
    pub on_copy_text: Rc<dyn Fn(String, String)>,
    pub on_begin_edit: Rc<dyn Fn(String, String, String)>,
    pub on_cancel_edit: Rc<dyn Fn()>,
    pub on_submit_edit: Rc<dyn Fn()>,
    pub on_toggle_user_fold: Rc<dyn Fn(String)>,
    pub on_toggle_tool_group: Rc<dyn Fn(String)>,
    pub on_toggle_turn_process: Rc<dyn Fn(String)>,
    pub on_toggle_watch_entries: Rc<dyn Fn(String)>,
    pub on_toggle_watch_raw: Rc<dyn Fn(String)>,
    pub on_open_lightbox: Rc<dyn Fn(LightboxOpenRequest)>,
    pub on_restore_focus: Rc<dyn Fn()>,
    pub on_register_annotations: Rc<dyn Fn(RowKey, TextViewAnnotations)>,
    pub on_unregister_annotations: Rc<dyn Fn(RowKey)>,
}

/// Live volatile thread metadata read dynamically inside mounted row `dynamic` scopes so
/// `Idle <-> Running`, archival, optimistic-to-persisted promotion, and `ThreadConfigUpdated`
/// model changes immediately reflect on already-mounted cells without stale caches (`P1-2`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolatileThreadMeta {
    pub harness: HarnessKind,
    pub model_label: String,
    pub remote_host_label: Option<String>,
    pub is_remote: bool,
    pub is_archived: bool,
    pub is_idle: bool,
    pub allow_fork: bool,
    pub thread_active: bool,
    pub thread_waiting_user: bool,
}

/// Reads the live [`VolatileThreadMeta`] for `(origin, thread_id)` from `UiStore::model` (`P1-2`).
pub fn snapshot_volatile_thread_meta(
    ui: &crate::store::UiStore,
    origin: &Origin,
    thread_id: &str,
) -> VolatileThreadMeta {
    let model = ui.model.borrow();
    match origin {
        Origin::Remote { host } => {
            let remote = model
                .active_remote_thread
                .as_ref()
                .filter(|r| r.host_id == *host && r.summary.thread_id == thread_id);
            let harness = remote
                .map(|r| r.thread.harness)
                .unwrap_or(HarnessKind::Codex);
            let model_label = remote
                .and_then(|r| r.thread.model_id.clone())
                .unwrap_or_else(|| harness.label().to_string());
            let remote_host_label = remote
                .map(|r| format!("@{}", r.host_display_name))
                .or_else(|| Some(format!("@{host}")));
            let thread_active = remote.is_some_and(|r| is_thread_turn_active(&r.thread));
            let thread_waiting_user = remote.is_some_and(|r| is_thread_waiting_user(&r.thread));
            VolatileThreadMeta {
                harness,
                model_label,
                remote_host_label,
                is_remote: true,
                is_archived: false,
                is_idle: false,
                allow_fork: true,
                thread_active,
                thread_waiting_user,
            }
        }
        Origin::Local => {
            let is_archived = model.is_thread_archived(thread_id)
                || model
                    .viewing_archived_thread
                    .as_ref()
                    .is_some_and(|t| t.id == thread_id);
            let thread = model
                .threads
                .iter()
                .find(|t| t.id == thread_id)
                .or_else(|| {
                    model
                        .viewing_archived_thread
                        .as_ref()
                        .filter(|t| t.id == thread_id)
                });
            let harness = thread.map(|t| t.harness).unwrap_or(HarnessKind::Codex);
            let model_label = thread
                .and_then(|t| t.model_id.clone())
                .unwrap_or_else(|| harness.label().to_string());
            let thread_active = thread.is_some_and(is_thread_turn_active);
            let thread_waiting_user = thread.is_some_and(is_thread_waiting_user);
            let is_idle = thread.is_some_and(|t| !thread_active && !t.has_pending_interactions());
            let allow_fork = !is_archived && !WorkbenchStore::is_optimistic_thread_id(thread_id);
            VolatileThreadMeta {
                harness,
                model_label,
                remote_host_label: None,
                is_remote: false,
                is_archived,
                is_idle,
                allow_fork,
                thread_active,
                thread_waiting_user,
            }
        }
    }
}

/// Per-row context passed into [`render_display_row_host`].
///
/// Static row identity (`origin`, `shared_workspace_id`, `thread_id`) lives directly on the
/// struct, while volatile thread state (`is_idle`, `is_archived`, `allow_fork`, `model_label`,
/// `thread_active`) is refreshed reactively via [`Self::thread_meta_rev`] +
/// [`snapshot_volatile_thread_meta`] (`P1-2`).
#[derive(Clone)]
pub struct RowHostMeta {
    pub origin: Origin,
    pub shared_workspace_id: Option<String>,
    pub thread_id: String,
    pub harness: HarnessKind,
    pub model_label: String,
    pub remote_host_label: Option<String>,
    pub is_remote: bool,
    pub is_archived: bool,
    pub is_idle: bool,
    pub allow_fork: bool,
    pub thread_active: bool,
    pub thread_meta_rev: Signal<u64>,
    pub copied_key: Signal<Option<String>>,
    pub edit_session: Rc<std::cell::RefCell<Option<InlineEditSession>>>,
    pub edit_rev: Signal<u64>,
    pub expand_rev: Signal<u64>,
    pub expanded_tool_groups: Rc<std::cell::RefCell<BTreeSet<String>>>,
    pub expanded_turn_processes: Rc<std::cell::RefCell<BTreeSet<String>>>,
    pub expanded_user_messages: Rc<std::cell::RefCell<BTreeSet<String>>>,
    pub toggled_watch_entries: Rc<std::cell::RefCell<BTreeSet<String>>>,
    pub expanded_watch_raw: Rc<std::cell::RefCell<BTreeSet<String>>>,
    pub active_reveal: Rc<std::cell::RefCell<Option<super::coords::RevealHandle>>>,
    pub reveal_cancelled: Signal<bool>,
    pub callbacks: RowCallbacks,
}

fn resolve_live_reveal_request_id(
    cx: &FeatureCtx,
    meta: &RowHostMeta,
    row_key: &RowKey,
) -> Option<u64> {
    let cancelled = untracked(|| meta.reveal_cancelled.try_get()).unwrap_or(true);
    if cancelled {
        return None;
    }
    if let Some(req) = cx.store.signals.pending_reveal_annotation.get_untracked() {
        let origin_matches = match (&req.host_id, &row_key.origin) {
            (None, Origin::Local) => true,
            (Some(h), Origin::Remote { host }) => h == host,
            _ => false,
        };
        if origin_matches && req.thread_id == row_key.thread && req.item_id == row_key.item {
            return Some(req.request_id);
        }
        return None;
    }
    meta.active_reveal
        .borrow()
        .as_ref()
        .filter(|r| r.row_key == *row_key && !r.is_cancelled())
        .map(|r| r.request_id)
}

fn harness_accent_color(theme: &NshTheme, harness: HarnessKind) -> Hsla {
    match (theme.mode, harness) {
        (ThemeMode::Dark, HarnessKind::Codex) => Hsla::from(rgb(0x90b5ff)),
        (ThemeMode::Dark, HarnessKind::Agy) => Hsla::from(rgb(0xaaa7f4)),
        (ThemeMode::Dark, HarnessKind::Pi) => Hsla::from(rgb(0x77cbb9)),
        (ThemeMode::Light, HarnessKind::Codex) => Hsla::from(rgb(0x33598d)),
        (ThemeMode::Light, HarnessKind::Agy) => Hsla::from(rgb(0x564993)),
        (ThemeMode::Light, HarnessKind::Pi) => Hsla::from(rgb(0x186153)),
    }
}

/// Creates ONE [`TextViewAnnotations`] handle for a mounted message row, wires
/// [`wrap_table_scroll_with_viewport_hook`] (`TableScrollContext`-preserving), invokes `210`'s
/// `render_message_extras(&cx, &host, item)` with that exact handle, and mounts `nsh_base::TextView`
/// with `provide_context(annotations)` inside its own isolated scope (`R2 §四`).
#[allow(clippy::too_many_arguments)]
pub fn build_annotated_message_view(
    cx: &FeatureCtx,
    row_key: RowKey,
    content_rev: u64,
    item: &TranscriptItem,
    display_markdown: String,
    is_streaming: bool,
    preserve_line_breaks: bool,
    allow_anchor_links: bool,
    annotations: TextViewAnnotations,
    reveal_request_id: Option<u64>,
    reveal_cancelled: Signal<bool>,
    open_lightbox: Rc<dyn Fn(LightboxOpenRequest)>,
    restore_focus: Rc<dyn Fn()>,
) -> (AnyElement, Option<AnyElement>) {
    // Wire the frozen TableScrollContext-preserving viewport hook as the base table customizer.
    annotations.on_table_scroll(wrap_table_scroll_with_viewport_hook);

    let host = MessageHostContext {
        row_key: row_key.clone(),
        content_rev,
        annotations: annotations.clone(),
        table_viewport_wrap: wrap_table_scroll_with_viewport_hook,
        open_lightbox: Rc::clone(&open_lightbox),
        restore_focus,
        reveal_request_id,
        reveal_cancelled,
    };
    let extras_el = cx
        .ports
        .message_extras
        .render_message_extras(cx, &host, item);

    let link_cx = cx.clone();
    let img_lightbox = open_lightbox;
    let img_row_key = row_key;
    let tv_ann = annotations;
    let md_options = MarkdownOptions {
        preserve_line_breaks,
        streaming: is_streaming,
        ..MarkdownOptions::default()
    };

    // Provide `TextViewAnnotations` inside a child reactive scope so sibling rows never share or
    // overwrite each other's `TextViewAnnotations` context.
    let tv_el = dynamic(move || {
        provide_context(tv_ann.clone());
        let lcx = link_cx.clone();
        let lb = Rc::clone(&img_lightbox);
        let rk = img_row_key.clone();
        text_view()
            .markdown(SharedString::from(display_markdown.clone()))
            .options(md_options)
            .selectable(true)
            .on_link_press(move |event: &TextViewLinkPressEvent| {
                let _ = dispatch_transcript_link(&lcx, event.url.as_ref(), allow_anchor_links);
            })
            .on_image_press(move |image: &nsh_base::text_view::Image| {
                lb(LightboxOpenRequest {
                    row_key: rk.clone(),
                    kind: LightboxTargetKind::Image,
                    source_id: image.src.to_string(),
                    title: image.title.as_ref().map(|t| t.to_string()),
                });
            })
            .into_element()
    })
    .into_element();

    (tv_el, extras_el)
}

/// Mounts a single fine-grained reactive row slot for `(origin, thread_id, item_id)` (`R2 §四`).
///
/// Guarantees:
/// - Calls `store.rows.borrow_mut().ensure_slot(row_key)` on mount;
/// - Subscribes strictly to `slot.content_rev` & `slot.meta_rev` (NEVER `sidebar_rev`/`workspace_rev`);
/// - Protects streaming rows while `is_streaming == true` and releases protection on finish or `cleanup`;
/// - Reuses the exact same `TextViewAnnotations` instance across `content_rev` updates on the same row.
pub fn render_single_item_slot(
    cx: FeatureCtx,
    meta: RowHostMeta,
    item_id: String,
    transcript_index: usize,
) -> AnyElement {
    render_single_item_slot_with_flags(cx, meta, item_id, transcript_index, false)
}

/// Inner implementation shared by top-level single rows and expanded `TurnProcess` subitems
/// (`P1-1`: gives every expanded subitem its own stable `RowSlot`, real `content_rev`, streaming
/// protection, and registered `TextViewAnnotations`).
pub fn render_single_item_slot_with_flags(
    cx: FeatureCtx,
    meta: RowHostMeta,
    item_id: String,
    transcript_index: usize,
    inside_turn_process: bool,
) -> AnyElement {
    let row_key = make_row_key(&meta.origin, &meta.thread_id, &item_id);
    let slot = cx.store.rows.borrow_mut().ensure_slot(row_key.clone());
    let annotations = TextViewAnnotations::new();
    (meta.callbacks.on_register_annotations)(row_key.clone(), annotations.clone());

    let clean_store = Rc::clone(&cx.store);
    let clean_key = row_key.clone();
    let clean_unreg = Rc::clone(&meta.callbacks.on_unregister_annotations);
    cleanup(move || {
        clean_store.rows.borrow_mut().unprotect_row(&clean_key);
        clean_unreg(clean_key);
    });

    // Protect an already-streaming row immediately on mount (even inside an outer reactive batch),
    // and keep streaming-row eviction protection synchronized via `effect` on `slot.content_rev`.
    if lookup_transcript_item(&cx, &meta.origin, &meta.thread_id, &item_id).is_some_and(|item| {
        matches!(
            item,
            TranscriptItem::AssistantMessage {
                is_streaming: true,
                ..
            }
        )
    }) {
        cx.store.rows.borrow_mut().protect_row(row_key.clone());
    }
    {
        let eff_cx = cx.clone();
        let eff_origin = meta.origin.clone();
        let eff_thread = meta.thread_id.clone();
        let eff_item = item_id.clone();
        let eff_key = row_key.clone();
        let eff_reveal = Rc::clone(&meta.active_reveal);
        effect(move || {
            let _ = slot.content_rev.try_get();
            let is_streaming = lookup_transcript_item(&eff_cx, &eff_origin, &eff_thread, &eff_item)
                .is_some_and(|item| {
                    matches!(
                        item,
                        TranscriptItem::AssistantMessage {
                            is_streaming: true,
                            ..
                        }
                    )
                });
            if let Ok(mut rows) = eff_cx.store.rows.try_borrow_mut() {
                if is_streaming {
                    rows.protect_row(eff_key.clone());
                } else {
                    let keep_for_reveal = eff_reveal
                        .borrow()
                        .as_ref()
                        .is_some_and(|r| r.row_key == eff_key && !r.is_cancelled());
                    if !keep_for_reveal {
                        rows.unprotect_row(&eff_key);
                    }
                }
            }
        });
    }

    let key_for_dyn = row_key;
    dynamic(move || {
        let content_rev = slot.content_rev.try_get().unwrap_or(0);
        let _meta_rev = slot.meta_rev.try_get().unwrap_or(0);
        let _ = meta.thread_meta_rev.get();
        let _ = cx.store.signals.theme_mode.get();
        let _ = meta.edit_rev.get();
        let _ = meta.expand_rev.get();
        let copied = meta.copied_key.get();
        let theme = current_theme();

        let item_opt = lookup_transcript_item(&cx, &meta.origin, &meta.thread_id, &item_id);
        let Some(item) = item_opt else {
            return view().w_full().into_element();
        };

        render_transcript_item_body(
            &cx,
            &theme,
            &meta,
            &key_for_dyn,
            content_rev,
            &item,
            transcript_index,
            &annotations,
            copied.as_deref(),
            inside_turn_process,
        )
    })
    .into_element()
}

/// Renders one display row (`Single`, `ToolGroup`, or `TurnProcess`).
pub fn render_display_row_host(
    cx: FeatureCtx,
    meta: RowHostMeta,
    display_row: TranscriptDisplayRow,
) -> AnyElement {
    match display_row {
        TranscriptDisplayRow::Single { transcript_index } => {
            let item_id = lookup_item_id_at(&cx, &meta.origin, &meta.thread_id, transcript_index)
                .unwrap_or_else(|| format!("row-{transcript_index}"));
            render_single_item_slot(cx, meta, item_id, transcript_index)
        }
        TranscriptDisplayRow::ToolGroup { group_key, range } => {
            render_tool_group_row(cx, meta, group_key, range)
        }
        TranscriptDisplayRow::TurnProcess {
            turn_key,
            range,
            items,
        } => render_turn_process_row(cx, meta, turn_key, range, items),
    }
}

pub(crate) fn ensure_range_member_slots(
    cx: &FeatureCtx,
    origin: &Origin,
    thread_id: &str,
    range: &Range<usize>,
    fallback_key: &str,
) -> Vec<crate::store::RowSlot> {
    let items = slice_transcript_items(cx, origin, thread_id, range.clone());
    let mut rows = cx.store.rows.borrow_mut();
    let mut slots = Vec::with_capacity(items.len().max(1));
    for item in &items {
        if !is_hidden_background_task_settlement_notice(item) {
            let rk = make_row_key(origin, thread_id, item.id());
            slots.push(rows.ensure_slot(rk));
        }
    }
    if slots.is_empty() {
        let rk = make_row_key(origin, thread_id, fallback_key);
        slots.push(rows.ensure_slot(rk));
    }
    slots
}

fn render_tool_group_row(
    cx: FeatureCtx,
    meta: RowHostMeta,
    group_key: String,
    range: Range<usize>,
) -> AnyElement {
    // Subscribe to ALL member `RowSlot`s in `range` (`P1-1`) so incremental status/output updates
    // on the 2nd+ tool call immediately refresh the group header and expanded cards.
    let member_slots =
        ensure_range_member_slots(&cx, &meta.origin, &meta.thread_id, &range, &group_key);

    dynamic(move || {
        for slot in &member_slots {
            let _ = slot.content_rev.try_get();
            let _ = slot.meta_rev.try_get();
        }
        let _ = meta.thread_meta_rev.get();
        let _ = cx.store.signals.theme_mode.get();
        let _ = meta.expand_rev.get();
        let theme = current_theme();
        let ui_font = px(theme.typo.ui_sm_size.max(15.0));
        let hover_bg = theme.hover;

        let state_key = tool_group_state_key(&meta.thread_id, &group_key);
        let expanded = meta.expanded_tool_groups.borrow().contains(&state_key);
        let items = slice_transcript_items(&cx, &meta.origin, &meta.thread_id, range.clone());
        let summary = summarize_turn_process(&items);

        let status_dot = if summary.failed_count > 0 {
            theme.signal_error
        } else if summary.running_count > 0 {
            theme.signal_running
        } else {
            theme.signal_success
        };
        let label = if summary.breakdown.is_empty() {
            format!("工具调用组 · {} 项", items.len())
        } else {
            format!("工具调用组 · {}", summary.breakdown)
        };
        let toggle_cb = Rc::clone(&meta.callbacks.on_toggle_tool_group);
        let toggle_key = group_key.clone();

        let mut container = view()
            .test_id(&format!("tool-group-{group_key}"))
            .select_none()
            .w_full()
            .border_l(px(2.))
            .border_color(theme.line_strong)
            .pl(px(12.))
            .py(px(4.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                view()
                    .test_id(&format!("btn-toggle-tool-group-{group_key}"))
                    .w_full()
                    .px(px(8.))
                    .py(px(4.))
                    .rounded(theme.r_control)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_press(move || toggle_cb(toggle_key.clone()))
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
                            .child(view().size(px(7.)).rounded_full().bg(status_dot))
                            .child(
                                text(SharedString::from(label))
                                    .select_none()
                                    .text_size(ui_font)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text),
                            )
                            .when_some(summary.total_duration_label.clone(), |r, dur| {
                                r.child(
                                    text(SharedString::from(dur))
                                        .select_none()
                                        .text_size(ui_font)
                                        .text_color(theme.text_faint),
                                )
                            }),
                    )
                    .child(
                        text(if expanded { "收起" } else { "展开" })
                            .select_none()
                            .text_size(ui_font)
                            .text_color(theme.text_muted),
                    ),
            );

        if expanded {
            let target = build_card_target_context(
                &meta.origin,
                meta.shared_workspace_id.clone(),
                &meta.thread_id,
            );
            for item in &items {
                let card_el = cx
                    .ports
                    .cards
                    .render_transcript_card(&cx, &target, item)
                    .unwrap_or_else(|| render_fallback_transcript_card(&theme, item));
                container = container.child(card_el);
            }
        }

        container.into_element()
    })
    .into_element()
}

fn render_turn_process_row(
    cx: FeatureCtx,
    meta: RowHostMeta,
    turn_key: String,
    range: Range<usize>,
    sub_items: Vec<ProcessDisplayItem>,
) -> AnyElement {
    // Subscribe to ALL member `RowSlot`s in `range` (`P1-1`) so any reasoning/tool/interaction
    // update inside the turn immediately updates the collapsed summary and expanded view.
    let member_slots =
        ensure_range_member_slots(&cx, &meta.origin, &meta.thread_id, &range, &turn_key);

    dynamic(move || {
        for slot in &member_slots {
            let _ = slot.content_rev.try_get();
            let _ = slot.meta_rev.try_get();
        }
        let _ = meta.thread_meta_rev.get();
        let _ = cx.store.signals.theme_mode.get();
        let _ = meta.expand_rev.get();
        let theme = current_theme();
        let ui_font = px(theme.typo.ui_sm_size.max(15.0));
        let hover_bg = theme.hover;

        let state_key = turn_process_state_key(&meta.thread_id, &turn_key);
        let expanded = meta.expanded_turn_processes.borrow().contains(&state_key);
        let items = slice_transcript_items(&cx, &meta.origin, &meta.thread_id, range.clone());
        let summary = summarize_turn_process(&items);

        let status_prefix = if summary.running_count > 0 {
            "思考与执行过程 · 进行中"
        } else if summary.failed_count > 0 {
            "思考与执行过程 · 含异常"
        } else {
            "思考与执行过程 · 已结束"
        };
        let sentence = if summary.breakdown.is_empty() {
            format!("{status_prefix}（{} 步）", summary.total_steps)
        } else {
            format!("{status_prefix} · {}", summary.breakdown)
        };
        let dot_color = if summary.failed_count > 0 {
            theme.signal_error
        } else if summary.running_count > 0 {
            theme.signal_running
        } else {
            theme.text_faint
        };
        let toggle_cb = Rc::clone(&meta.callbacks.on_toggle_turn_process);
        let toggle_key = turn_key.clone();

        let mut container = view()
            .test_id(&format!("turn-process-{turn_key}"))
            .select_none()
            .w_full()
            .border_l(px(2.))
            .border_color(if summary.failed_count > 0 {
                theme.signal_error.opacity(0.45)
            } else {
                theme.line_strong
            })
            .pl(px(12.))
            .py(px(4.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                view()
                    .test_id(&format!("btn-toggle-turn-process-{turn_key}"))
                    .w_full()
                    .px(px(8.))
                    .py(px(4.))
                    .rounded(theme.r_control)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_press(move || toggle_cb(toggle_key.clone()))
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
                            .child(view().size(px(7.)).rounded_full().bg(dot_color))
                            .child(
                                text(SharedString::from(sentence))
                                    .select_none()
                                    .text_size(ui_font)
                                    .text_color(theme.text_muted),
                            )
                            .when_some(summary.diff_stats, |r, (add, del)| {
                                r.child(
                                    text(SharedString::from(format!("+{add} -{del}")))
                                        .select_none()
                                        .text_size(ui_font)
                                        .text_color(theme.good_ink),
                                )
                            })
                            .when_some(summary.total_duration_label.clone(), |r, dur| {
                                r.child(
                                    text(SharedString::from(dur))
                                        .select_none()
                                        .text_size(ui_font)
                                        .text_color(theme.text_faint),
                                )
                            }),
                    )
                    .child(
                        text(if expanded {
                            "收起过程"
                        } else {
                            "展开过程"
                        })
                        .select_none()
                        .text_size(ui_font)
                        .text_color(theme.text_faint),
                    ),
            );

        if expanded {
            for sub in &sub_items {
                match sub {
                    ProcessDisplayItem::Single { transcript_index } => {
                        if let Some(sub_id) =
                            lookup_item_id_at(&cx, &meta.origin, &meta.thread_id, *transcript_index)
                        {
                            // Each expanded subitem gets its own stable `RowSlot`, real
                            // `content_rev`, streaming protection, and registered
                            // `TextViewAnnotations` (`P1-1`).
                            container = container.child(render_single_item_slot_with_flags(
                                cx.clone(),
                                meta.clone(),
                                sub_id,
                                *transcript_index,
                                true,
                            ));
                        }
                    }
                    ProcessDisplayItem::ToolGroup {
                        group_key: inner_key,
                        range: inner_range,
                    } => {
                        container = container.child(render_tool_group_row(
                            cx.clone(),
                            meta.clone(),
                            inner_key.clone(),
                            inner_range.clone(),
                        ));
                    }
                }
            }
        }

        container.into_element()
    })
    .into_element()
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_transcript_item_body(
    cx: &FeatureCtx,
    theme: &NshTheme,
    meta: &RowHostMeta,
    row_key: &RowKey,
    content_rev: u64,
    item: &TranscriptItem,
    _transcript_index: usize,
    annotations: &TextViewAnnotations,
    copied_key: Option<&str>,
    inside_turn_process: bool,
) -> AnyElement {
    let target = build_card_target_context(
        &meta.origin,
        meta.shared_workspace_id.clone(),
        &meta.thread_id,
    );

    match item {
        TranscriptItem::UserMessage {
            id,
            content,
            timestamp,
            references,
            annotations: stored_annotations,
            images,
        } => {
            if is_child_stall_check_user_message(content) {
                return render_child_stall_check(cx, theme, id, content);
            }
            if is_watch_wake_user_message(content)
                && let Some(notice) = parse_watch_wake_notice(content)
            {
                let branches = {
                    let model = cx.store.model.borrow();
                    let mut list = project_branches(&model, &meta.thread_id, &notice);
                    // Only append live child branches to the active current wake card (`P1-7`),
                    // never to historical older wake notices.
                    let is_current_wake =
                        lookup_thread_items_ref(&model, &meta.origin, &meta.thread_id)
                            .and_then(current_wake_item_id)
                            == Some(id.as_str());
                    if is_current_wake {
                        append_live_branches(&model, &meta.thread_id, &mut list);
                    }
                    list
                };
                let toggled = meta.toggled_watch_entries.borrow().contains(id);
                let entries_collapsed = effective_entries_collapsed(&branches, toggled);
                let raw_expanded = meta.expanded_watch_raw.borrow().contains(id);
                let toggle_entries_cb = Rc::clone(&meta.callbacks.on_toggle_watch_entries);
                let toggle_raw_cb = Rc::clone(&meta.callbacks.on_toggle_watch_raw);
                let id_entries = id.clone();
                let id_raw = id.clone();
                return render_watch_wake_notice(
                    cx,
                    theme,
                    id,
                    content,
                    timestamp,
                    &branches,
                    entries_collapsed,
                    raw_expanded,
                    move || toggle_entries_cb(id_entries.clone()),
                    move || toggle_raw_cb(id_raw.clone()),
                );
            }
            render_user_message_card(
                cx,
                theme,
                meta,
                row_key,
                content_rev,
                item,
                id,
                content,
                timestamp,
                references,
                stored_annotations,
                images,
                annotations,
                copied_key,
            )
        }
        TranscriptItem::AssistantMessage {
            id,
            content,
            timestamp,
            is_streaming,
            ..
        } => render_assistant_message_card(
            cx,
            theme,
            meta,
            row_key,
            content_rev,
            item,
            id,
            content,
            timestamp,
            *is_streaming,
            annotations,
            copied_key,
            inside_turn_process,
        ),
        TranscriptItem::ToolCall(_) => cx
            .ports
            .cards
            .render_transcript_card(cx, &target, item)
            .unwrap_or_else(|| render_fallback_transcript_card(theme, item)),
        TranscriptItem::Interaction { card, .. } => {
            cx.ports.cards.render_interaction_card(cx, &target, card)
        }
        TranscriptItem::SystemNotice {
            id,
            content,
            timestamp,
        } => render_system_notice_card(cx, theme, id, content, timestamp),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_user_message_card(
    cx: &FeatureCtx,
    theme: &NshTheme,
    meta: &RowHostMeta,
    row_key: &RowKey,
    content_rev: u64,
    item: &TranscriptItem,
    item_id: &str,
    content: &str,
    timestamp: &str,
    references: &[workbench_core::model::ThreadReference],
    stored_annotations: &[DraftAnnotation],
    images: &[workbench_core::model::ImageAttachment],
    annotations: &TextViewAnnotations,
    copied_key: Option<&str>,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.0));
    let body_font = px(theme.typo.prose_size.max(15.0));
    let slip = theme.wish_slip_colors();
    let hover_bg = theme.hover;
    let feedback_key = format!("msg:{item_id}");
    let copied = copied_key == Some(feedback_key.as_str());

    let (display_content, effective_annotations) =
        resolve_display_user_message_annotations(content, stored_annotations);
    let (body, trailing_files) = split_trailing_file_paths(&display_content);
    let has_attachments = !references.is_empty()
        || !effective_annotations.is_empty()
        || !images.is_empty()
        || !trailing_files.is_empty();

    let editing_this = meta
        .edit_session
        .borrow()
        .as_ref()
        .filter(|s| s.thread_id == meta.thread_id && s.item_id == item_id)
        .cloned();

    if let Some(session) = editing_this {
        let draft_sig = session.draft_text;
        let sub_sig = session.submitting;
        let cancel_cb = Rc::clone(&meta.callbacks.on_cancel_edit);
        let cancel_key_cb = Rc::clone(&meta.callbacks.on_cancel_edit);
        let submit_cb = Rc::clone(&meta.callbacks.on_submit_edit);
        let submit_key_cb = Rc::clone(&meta.callbacks.on_submit_edit);
        let can_submit = !draft_sig.get().trim().is_empty() && !sub_sig.get();
        let submitting = sub_sig.get();

        return view()
            .test_id(&format!("user-msg-editing-{item_id}"))
            .w_full()
            .flex()
            .flex_col()
            .items_end()
            .child(
                view()
                    .w_full()
                    .min_w(px(280.))
                    .px(px(16.))
                    .py(px(12.))
                    .rounded_tl(px(12.))
                    .rounded_tr(px(12.))
                    .rounded_br(px(4.))
                    .rounded_bl(px(12.))
                    .bg(slip.bg)
                    .border_1()
                    .border_color(slip.border_focus)
                    .shadow(theme.sh_xs.clone())
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(
                        input()
                            .test_id(&format!("input-edit-user-msg-{item_id}"))
                            .w_full()
                            .min_h(px(78.))
                            .multiline(true)
                            .auto_focus(true)
                            .text_size(body_font)
                            .text_color(theme.text)
                            .value(move || draft_sig.get())
                            .on_change(move |next: &str| {
                                draft_sig.set(next.to_owned());
                            })
                            .on_key_down(move |ev: &KeyEvent| {
                                if ev.key.eq_ignore_ascii_case("escape") {
                                    cancel_key_cb();
                                } else if ev.key.eq_ignore_ascii_case("enter")
                                    && (ev.modifiers.ctrl || ev.modifiers.cmd)
                                {
                                    submit_key_cb();
                                }
                            }),
                    )
                    .child(view().w_full().h(px(1.)).bg(slip.divider))
                    .child(
                        view()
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
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(8.))
                                    .when(has_attachments, |r| {
                                        r.child(
                                            text("只改文字 · 引用与附件不在此处修改")
                                                .select_none()
                                                .text_size(ui_font)
                                                .text_color(theme.text_faint),
                                        )
                                    })
                                    .child(
                                        text("Esc 取消 · Ctrl+Enter 回退并重跑")
                                            .select_none()
                                            .text_size(ui_font)
                                            .text_color(theme.text_faint),
                                    ),
                            )
                            .child(
                                view()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(
                                        view()
                                            .test_id(&format!("btn-cancel-edit-msg-{item_id}"))
                                            .px(px(12.))
                                            .py(px(6.))
                                            .rounded(theme.r_control)
                                            .border_1()
                                            .border_color(theme.line)
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(hover_bg))
                                            .on_press(move || cancel_cb())
                                            .child(
                                                text("取消")
                                                    .select_none()
                                                    .text_size(ui_font)
                                                    .text_color(theme.text_muted),
                                            ),
                                    )
                                    .child(
                                        view()
                                            .test_id(&format!("btn-submit-edit-msg-{item_id}"))
                                            .px(px(12.))
                                            .py(px(6.))
                                            .rounded(theme.r_control)
                                            .bg(if can_submit { theme.brand } else { theme.inset })
                                            .border_1()
                                            .border_color(if can_submit {
                                                theme.brand
                                            } else {
                                                theme.line
                                            })
                                            .when(can_submit, |el| {
                                                el.cursor_pointer().on_press(move || submit_cb())
                                            })
                                            .child(
                                                text(if submitting {
                                                    "回退重跑中…"
                                                } else {
                                                    "回退并重跑"
                                                })
                                                .select_none()
                                                .text_size(ui_font)
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(if can_submit {
                                                    theme.brand_fg
                                                } else {
                                                    theme.text_faint
                                                }),
                                            ),
                                    ),
                            ),
                    ),
            )
            .into_element();
    }

    let formatted = format_user_message_markdown(body);
    let reveal_request_id = resolve_live_reveal_request_id(cx, meta, row_key);
    let (tv_el, extras_el) = build_annotated_message_view(
        cx,
        row_key.clone(),
        content_rev,
        item,
        formatted.display,
        false,
        true,
        false,
        annotations.clone(),
        reveal_request_id,
        meta.reveal_cancelled,
        Rc::clone(&meta.callbacks.on_open_lightbox),
        Rc::clone(&meta.callbacks.on_restore_focus),
    );

    let fold_stats = user_message_fold_stats(body);
    let user_expanded = meta.expanded_user_messages.borrow().contains(item_id);
    let is_folded = fold_stats.is_some() && !user_expanded;

    let live_meta = snapshot_volatile_thread_meta(&cx.store, &meta.origin, &meta.thread_id);
    let show_edit = can_show_user_message_edit_button(
        &meta.thread_id,
        live_meta.harness,
        live_meta.is_remote,
        live_meta.is_archived,
        live_meta.is_idle,
        content,
    );

    let copy_cb = Rc::clone(&meta.callbacks.on_copy_text);
    let copy_payload = content.to_string();
    let copy_key = feedback_key;

    let edit_cb = Rc::clone(&meta.callbacks.on_begin_edit);
    let edit_tid = meta.thread_id.clone();
    let edit_mid = item_id.to_string();
    let edit_orig = content.to_string();

    let fold_cb = Rc::clone(&meta.callbacks.on_toggle_user_fold);
    let fold_mid = item_id.to_string();

    let mut card = view()
        .test_id(&format!("user-msg-card-{item_id}"))
        .relative()
        .max_w(px(640.))
        .min_w(px(0.))
        .px(px(16.))
        .py(px(12.))
        .rounded_tl(px(12.))
        .rounded_tr(px(12.))
        .rounded_br(px(4.))
        .rounded_bl(px(12.))
        .bg(slip.bg)
        .border_1()
        .border_color(slip.border)
        .shadow(theme.sh_xs.clone())
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            view()
                .w_full()
                .min_w(px(0.))
                .text_size(body_font)
                .text_color(theme.text)
                .when(is_folded, |el| el.max_h(px(240.)).overflow_hidden())
                .child(tv_el),
        );

    if let Some((line_count, char_count)) = fold_stats {
        let fold_label = if user_expanded {
            "收起".to_string()
        } else {
            format_user_message_expand_label(line_count, char_count)
        };
        card = card.child(
            view()
                .test_id(&format!("btn-fold-user-msg-{item_id}"))
                .px(px(6.))
                .py(px(2.))
                .rounded(theme.r_control)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || fold_cb(fold_mid.clone()))
                .child(
                    text(SharedString::from(fold_label))
                        .select_none()
                        .text_size(ui_font)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.accent_ink),
                ),
        );
    }

    if let Some(extras) = extras_el {
        card = card.child(extras);
    }

    if has_attachments {
        let mut chips = view()
            .w_full()
            .pt(px(6.))
            .border_t_1()
            .border_color(slip.divider)
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(6.));
        for reference in references {
            chips = chips.child(
                view()
                    .px(px(8.))
                    .py(px(2.))
                    .rounded(theme.r_chip)
                    .bg(slip.chip_bg)
                    .border_1()
                    .border_color(slip.chip_border)
                    .child(
                        text(SharedString::from(format!("引用 · {}", reference.title)))
                            .select_none()
                            .text_size(ui_font)
                            .text_color(theme.text_muted),
                    ),
            );
        }
        for ann in &effective_annotations {
            let label = if ann.is_quote_only() {
                "引用摘录".to_string()
            } else {
                format!("批注 · {}", ann.note)
            };
            chips = chips.child(
                view()
                    .px(px(8.))
                    .py(px(2.))
                    .rounded(theme.r_chip)
                    .bg(slip.chip_bg)
                    .border_1()
                    .border_color(slip.chip_border)
                    .child(
                        text(SharedString::from(label))
                            .select_none()
                            .text_size(ui_font)
                            .text_color(theme.accent_ink),
                    ),
            );
        }
        for file in &trailing_files {
            chips = chips.child(
                view()
                    .px(px(8.))
                    .py(px(2.))
                    .rounded(theme.r_chip)
                    .bg(slip.chip_bg)
                    .border_1()
                    .border_color(slip.chip_border)
                    .child(
                        text(SharedString::from(file.display_name()))
                            .select_none()
                            .text_size(ui_font)
                            .text_color(theme.text_muted),
                    ),
            );
        }
        for img in images {
            let lb = Rc::clone(&meta.callbacks.on_open_lightbox);
            let rk = row_key.clone();
            let src = img.sha256.clone();
            let img_label = img
                .file_name
                .clone()
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| img.rel_path.clone());
            let title = Some(img_label.clone());
            chips = chips.child(
                view()
                    .px(px(8.))
                    .py(px(2.))
                    .rounded(theme.r_chip)
                    .bg(slip.chip_bg)
                    .border_1()
                    .border_color(slip.chip_border)
                    .cursor_pointer()
                    .on_press(move || {
                        lb(LightboxOpenRequest {
                            row_key: rk.clone(),
                            kind: LightboxTargetKind::Image,
                            source_id: src.clone(),
                            title: title.clone(),
                        });
                    })
                    .child(
                        text(SharedString::from(format!("图片 · {img_label}")))
                            .select_none()
                            .text_size(ui_font)
                            .text_color(theme.accent_ink),
                    ),
            );
        }
        card = card.child(chips);
    }

    // External footer below Wish Slip: Copy + conditional Edit-Rerun (NEVER Fork per WO-019!).
    let mut footer = view()
        .w_full()
        .mt(px(4.))
        .flex()
        .flex_row()
        .items_center()
        .justify_end()
        .gap(px(8.))
        .child(
            view()
                .test_id(&format!("btn-copy-msg-{item_id}"))
                .px(px(8.))
                .py(px(2.))
                .rounded(theme.r_control)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || copy_cb(copy_key.clone(), copy_payload.clone()))
                .child(
                    text(if copied { "已复制" } else { "复制" })
                        .select_none()
                        .text_size(ui_font)
                        .text_color(if copied {
                            theme.good_ink
                        } else {
                            theme.text_faint
                        }),
                ),
        );

    if show_edit {
        footer = footer.child(
            view()
                .test_id(&format!("btn-edit-msg-{item_id}"))
                .px(px(8.))
                .py(px(2.))
                .rounded(theme.r_control)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || edit_cb(edit_tid.clone(), edit_mid.clone(), edit_orig.clone()))
                .child(
                    text("编辑重跑")
                        .select_none()
                        .text_size(ui_font)
                        .text_color(theme.text_faint),
                ),
        );
    }

    if !timestamp.trim().is_empty() {
        footer = footer.child(
            text(SharedString::from(timestamp.to_owned()))
                .select_none()
                .text_size(ui_font)
                .text_color(theme.text_faint),
        );
    }

    view()
        .test_id(&format!("row-user-{item_id}"))
        .w_full()
        .flex()
        .flex_col()
        .items_end()
        .child(card)
        .child(footer)
        .into_element()
}

#[allow(clippy::too_many_arguments)]
fn render_assistant_message_card(
    cx: &FeatureCtx,
    theme: &NshTheme,
    meta: &RowHostMeta,
    row_key: &RowKey,
    content_rev: u64,
    item: &TranscriptItem,
    item_id: &str,
    raw_content: &str,
    timestamp: &str,
    is_streaming: bool,
    annotations: &TextViewAnnotations,
    copied_key: Option<&str>,
    inside_turn_process: bool,
) -> AnyElement {
    let live_meta = snapshot_volatile_thread_meta(&cx.store, &meta.origin, &meta.thread_id);
    let ui_font = px(theme.typo.ui_sm_size.max(15.0));
    let body_font = px(theme.typo.prose_size.max(15.0));
    let hover_bg = theme.hover;
    let feedback_key = format!("msg:{item_id}");
    let copied = copied_key == Some(feedback_key.as_str());
    let accent = harness_accent_color(theme, live_meta.harness);

    let reveal_request_id = resolve_live_reveal_request_id(cx, meta, row_key);

    let (tv_el, extras_el) = build_annotated_message_view(
        cx,
        row_key.clone(),
        content_rev,
        item,
        raw_content.to_string(),
        is_streaming,
        false,
        true,
        annotations.clone(),
        reveal_request_id,
        meta.reveal_cancelled,
        Rc::clone(&meta.callbacks.on_open_lightbox),
        Rc::clone(&meta.callbacks.on_restore_focus),
    );

    let copy_cb = Rc::clone(&meta.callbacks.on_copy_text);
    let copy_payload = raw_content.to_string();
    let copy_key = feedback_key;

    let fork_cx = cx.clone();
    let fork_tid = meta.thread_id.clone();
    let fork_mid = item_id.to_string();
    let fork_remote_host = match &meta.origin {
        Origin::Local => None,
        Origin::Remote { host } => Some(host.clone()),
    };

    let mut header = view()
        .w_full()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.))
        .child(
            view()
                .px(px(6.))
                .py(px(2.))
                .rounded(theme.r_chip)
                .bg(theme.raised)
                .border_1()
                .border_color(theme.line)
                .child(
                    text(SharedString::from(if inside_turn_process {
                        "过程说明".to_string()
                    } else {
                        live_meta.harness.label().to_string()
                    }))
                    .select_none()
                    .text_size(ui_font)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(accent),
                ),
        )
        .when(!inside_turn_process, |row| {
            row.child(
                text(SharedString::from(live_meta.model_label.clone()))
                    .select_none()
                    .text_size(ui_font)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text),
            )
        });

    if !timestamp.trim().is_empty() {
        header = header.child(
            text(SharedString::from(timestamp.to_owned()))
                .select_none()
                .text_size(ui_font)
                .text_color(theme.text_faint),
        );
    }

    if let Some(host_label) = live_meta.remote_host_label.as_deref() {
        header = header.child(
            view()
                .px(px(8.))
                .py(px(2.))
                .rounded(theme.r_chip)
                .bg(theme.accent_soft)
                .child(
                    text(SharedString::from(host_label.to_owned()))
                        .select_none()
                        .text_size(ui_font)
                        .text_color(theme.accent_ink),
                ),
        );
    }

    if is_streaming {
        header = header.child(
            view()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.))
                .child(view().size(px(7.)).rounded_full().bg(theme.signal_running))
                .child(
                    text("流式输出中")
                        .select_none()
                        .text_size(ui_font)
                        .text_color(theme.signal_running_ink),
                ),
        );
    }

    let mut actions = view()
        .w_full()
        .pt(px(4.))
        .flex()
        .flex_row()
        .items_center()
        .justify_start()
        .gap(px(8.))
        .child(
            view()
                .test_id(&format!("btn-copy-msg-{item_id}"))
                .px(px(8.))
                .py(px(2.))
                .rounded(theme.r_control)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || copy_cb(copy_key.clone(), copy_payload.clone()))
                .child(
                    text(if copied { "已复制" } else { "复制" })
                        .select_none()
                        .text_size(ui_font)
                        .text_color(if copied {
                            theme.good_ink
                        } else {
                            theme.text_faint
                        }),
                ),
        );

    // Strictly assistant-only "从此分叉" action (WO-019) using live volatile thread state (`P1-2`).
    if !inside_turn_process && !is_streaming && live_meta.allow_fork {
        actions = actions.child(
            view()
                .test_id(&format!("btn-fork-from-msg-{item_id}"))
                .px(px(8.))
                .py(px(2.))
                .rounded(theme.r_control)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(move || {
                    fork_cx.dispatch(UiIntent::ForkFromMessage {
                        source_thread_id: fork_tid.clone(),
                        fork_from_item_seq: None,
                        fork_from_item_id: Some(fork_mid.clone()),
                        remote_host_id: fork_remote_host.clone(),
                    });
                })
                .child(
                    text("从此分叉")
                        .select_none()
                        .text_size(ui_font)
                        .text_color(theme.text_faint),
                ),
        );
    }

    view()
        .test_id(&format!("row-assistant-{item_id}"))
        .w_full()
        .flex()
        .flex_col()
        .gap(px(8.))
        .when(inside_turn_process, |el| {
            el.p(px(12.))
                .rounded(theme.r_control)
                .bg(theme.panel)
                .border_1()
                .border_color(theme.line)
        })
        .child(header)
        .child(
            view()
                .w_full()
                .min_w(px(0.))
                .pl(px(if inside_turn_process { 0. } else { 12. }))
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    view()
                        .w_full()
                        .min_w(px(0.))
                        .text_size(body_font)
                        .text_color(if inside_turn_process {
                            theme.text_muted
                        } else {
                            theme.text
                        })
                        .child(tv_el),
                )
                .when_some(extras_el, |col, ex| col.child(ex))
                .child(actions),
        )
        .into_element()
}

fn render_system_notice_card(
    cx: &FeatureCtx,
    theme: &NshTheme,
    item_id: &str,
    content: &str,
    timestamp: &str,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.0));
    let pi_login_text = parse_pi_not_signed_in_notice(content);
    let is_pi_not_signed_in = pi_login_text.is_some();
    let display_text = pi_login_text.unwrap_or_else(|| content.to_string());
    let pending_sig = theme.signal(SignalPriority::Pending);
    let hover_bg = theme.hover;
    let pi_cx = cx.clone();

    view()
        .test_id(&format!("row-system-notice-{item_id}"))
        .w_full()
        .px(px(12.))
        .py(px(8.))
        .rounded(theme.r_control)
        .bg(if is_pi_not_signed_in {
            pending_sig.bg
        } else {
            theme.inset
        })
        .border_1()
        .border_color(if is_pi_not_signed_in {
            pending_sig.border
        } else {
            theme.line
        })
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(10.))
        .child(
            text(SharedString::from(display_text))
                .text_size(ui_font)
                .text_color(if is_pi_not_signed_in {
                    theme.text
                } else {
                    theme.text_muted
                }),
        )
        .child(
            view()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .when(is_pi_not_signed_in, |right| {
                    right.child(
                        view()
                            .test_id(&format!("btn-pi-login-terminal-{item_id}"))
                            .px(px(12.))
                            .py(px(6.))
                            .rounded(theme.r_control)
                            .bg(theme.panel)
                            .border_1()
                            .border_color(theme.line_strong)
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_press(move || {
                                let pi_bin = pi_cx
                                    .store
                                    .preferences
                                    .get_untracked()
                                    .pi_path
                                    .map(PathBuf::from);
                                let cwd = {
                                    let model = pi_cx.store.model.borrow();
                                    model
                                        .active_thread_workspace()
                                        .or_else(|| model.active_workspace())
                                        .map(|ws| PathBuf::from(ws.path.clone()))
                                };
                                if let Err(err) =
                                    launch_pi_login_terminal(pi_bin.as_deref(), cwd.as_deref())
                                {
                                    let id =
                                        pi_cx.store.toast.borrow_mut().show(ToastTone::Error, err);
                                    pi_cx.store.signals.toast_action.set(None);
                                    pi_cx
                                        .store
                                        .schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
                                    let mut dirty = DirtyFlags::default();
                                    dirty.toast = true;
                                    pi_cx.store.commit_dirty(&dirty);
                                }
                            })
                            .child(
                                text("打开终端登录 Pi")
                                    .select_none()
                                    .text_size(ui_font)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text),
                            ),
                    )
                })
                .when(!timestamp.trim().is_empty(), |right| {
                    right.child(
                        text(SharedString::from(timestamp.to_owned()))
                            .select_none()
                            .text_size(ui_font)
                            .text_color(theme.text_faint),
                    )
                }),
        )
        .into_element()
}

fn render_fallback_transcript_card(theme: &NshTheme, item: &TranscriptItem) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.0));
    match item {
        TranscriptItem::ToolCall(rec) => {
            let dot = match rec.status {
                ToolStatus::Failed => theme.signal_error,
                ToolStatus::Running => theme.signal_running,
                ToolStatus::Succeeded => theme.signal_success,
            };
            view()
                .test_id(&format!("fallback-tool-card-{}", rec.id))
                .w_full()
                .px(px(12.))
                .py(px(8.))
                .rounded(theme.r_control)
                .bg(theme.panel)
                .border_1()
                .border_color(theme.line)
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
                        .child(view().size(px(7.)).rounded_full().bg(dot))
                        .child(
                            text(SharedString::from(rec.tool_name.clone()))
                                .select_none()
                                .text_size(ui_font)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text),
                        )
                        .child(
                            text(SharedString::from(rec.summary.clone()))
                                .select_none()
                                .text_size(ui_font)
                                .text_color(theme.text_muted),
                        ),
                )
                .child(
                    text(rec.status.label())
                        .select_none()
                        .text_size(ui_font)
                        .text_color(theme.text_faint),
                )
                .into_element()
        }
        _ => view().w_full().into_element(),
    }
}

/// Copies `text` to the platform clipboard when running inside a live NSH engine.
pub fn copy_text_safe(payload: &str) {
    if try_os().is_some() {
        let _ = set_clipboard_text(payload.to_owned());
    }
}

/// Dispatches `UiIntent::SubmitRollbackEdit` for an active inline user-message edit.
pub fn submit_inline_edit_intent(cx: &FeatureCtx, session: &InlineEditSession) -> bool {
    let next = session.draft_text.get_untracked();
    if next.trim().is_empty() || session.submitting.get_untracked() {
        return false;
    }
    session.submitting.set(true);
    cx.dispatch(UiIntent::SubmitRollbackEdit(RollbackEditPayload {
        thread_id: session.thread_id.clone(),
        item_id: session.item_id.clone(),
        new_content: next,
    }));
    true
}

fn lookup_transcript_item(
    cx: &FeatureCtx,
    origin: &Origin,
    thread_id: &str,
    item_id: &str,
) -> Option<TranscriptItem> {
    let model = cx.store.model.borrow();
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
            .and_then(|t| t.transcript.iter().find(|it| it.id() == item_id).cloned()),
        Origin::Remote { host } => model
            .active_remote_thread
            .as_ref()
            .filter(|r| r.host_id == *host && r.summary.thread_id == thread_id)
            .and_then(|r| {
                r.thread
                    .transcript
                    .iter()
                    .find(|it| it.id() == item_id)
                    .cloned()
            }),
    }
}

fn lookup_item_id_at(
    cx: &FeatureCtx,
    origin: &Origin,
    thread_id: &str,
    index: usize,
) -> Option<String> {
    let model = cx.store.model.borrow();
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
            .and_then(|t| t.transcript.get(index))
            .map(|it| it.id().to_string()),
        Origin::Remote { host } => model
            .active_remote_thread
            .as_ref()
            .filter(|r| r.host_id == *host && r.summary.thread_id == thread_id)
            .and_then(|r| r.thread.transcript.get(index))
            .map(|it| it.id().to_string()),
    }
}

fn lookup_thread_items_ref<'a>(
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

fn slice_transcript_items(
    cx: &FeatureCtx,
    origin: &Origin,
    thread_id: &str,
    range: Range<usize>,
) -> Vec<TranscriptItem> {
    let model = cx.store.model.borrow();
    lookup_thread_items_ref(&model, origin, thread_id)
        .and_then(|slice| slice.get(range))
        .map(|s| s.to_vec())
        .unwrap_or_default()
}
