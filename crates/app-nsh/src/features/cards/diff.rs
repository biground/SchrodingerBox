//! Real Myers O(ND) multi-hunk unified Diff computation & NSH renderer (`WO-011` / `M0-08`).
//!
//! Features:
//! - True Myers O(ND) shortest edit script with bounded `MYERS_MAX_EDIT_DISTANCE` guard,
//!   3 context lines, automatic adjacent/overlapping hunk merging, and `\r\n` normalization
//! - Large Diff rendering protection via [`plan_diff_render_lines`] (`DEFAULT_DIFF_MAX_RENDER_LINES = 400`)
//! - Interactive expand-all / collapse toggle, high-contrast added/removed tinting with line numbers,
//!   and one-click Diff copy backed by `cx.store.toast` (global single-slot Toast)
//! - Typography floor strictly enforced: UI headers/buttons `>= 15px`, Diff code lines `>= 13px`.

use std::borrow::Cow;
use std::fmt::Write as _;
use std::rc::Rc;

use nsh_core::prelude::*;
use workbench_core::model::{DiffLineKind, UnifiedDiffFile};
use workbench_core::theme::ThemeMode;

use crate::store::UiStore;
use crate::theme::{NshTheme, with_neutral_focus};

use super::{CardIcon, card_code_font_px, card_ui_font_px, copy_text_with_toast, render_card_svg};

/// Context lines retained before and after each change run in multi-hunk unified Diff output.
pub const UNIFIED_DIFF_CONTEXT_LINES: usize = 3;

/// Caps Myers O(ND) search depth so pathological full-file rewrites degrade safely without
/// unbounded trace memory allocation (`WO-011`).
pub const MYERS_MAX_EDIT_DISTANCE: usize = 2048;

/// Default per-file rendered diff line cap to keep layout responsive on large diffs (`WO-011`).
pub const DEFAULT_DIFF_MAX_RENDER_LINES: usize = 400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineDiffOp {
    Equal,
    Delete,
    Insert,
}

enum DiffEntry<'a> {
    Equal {
        old_idx: usize,
        new_idx: usize,
        text: &'a str,
    },
    Delete {
        old_idx: usize,
        text: &'a str,
    },
    Insert {
        new_idx: usize,
        text: &'a str,
    },
}

fn normalize_diff_newlines(text: &str) -> Cow<'_, str> {
    if !text.contains('\r') {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                let _ = chars.next();
            }
            out.push('\n');
        } else {
            out.push(ch);
        }
    }
    Cow::Owned(out)
}

/// Computes a shortest line-level edit script via Myers O(ND) algorithm with a bounded
/// edit-distance guard (`MYERS_MAX_EDIT_DISTANCE`).
fn compute_myers_line_ops(old_lines: &[&str], new_lines: &[&str]) -> Vec<LineDiffOp> {
    let n = old_lines.len();
    let m = new_lines.len();
    if n == 0 {
        return vec![LineDiffOp::Insert; m];
    }
    if m == 0 {
        return vec![LineDiffOp::Delete; n];
    }

    let max_d = (n + m).min(MYERS_MAX_EDIT_DISTANCE);
    let offset = max_d as isize;
    let mut v = vec![0usize; 2 * max_d + 1];
    let mut trace: Vec<Vec<usize>> = Vec::new();
    let mut found_d: Option<usize> = None;

    for d in 0..=max_d {
        let d_isize = d as isize;
        let mut hit = false;
        let mut k = -d_isize;
        while k <= d_isize {
            let mut x = if d == 0 {
                0
            } else if k == -d_isize
                || (k != d_isize && v[(offset + k - 1) as usize] < v[(offset + k + 1) as usize])
            {
                v[(offset + k + 1) as usize]
            } else {
                v[(offset + k - 1) as usize] + 1
            };
            let mut y = (x as isize - k) as usize;
            while x < n && y < m && old_lines[x] == new_lines[y] {
                x += 1;
                y += 1;
            }
            v[(offset + k) as usize] = x;
            if x == n && y == m {
                hit = true;
                break;
            }
            k += 2;
        }

        if hit {
            found_d = Some(d);
            break;
        }

        let mut snapshot = Vec::with_capacity(d + 1);
        let mut sk = -d_isize;
        while sk <= d_isize {
            snapshot.push(v[(offset + sk) as usize]);
            sk += 2;
        }
        trace.push(snapshot);
    }

    let Some(final_d) = found_d else {
        let mut fallback = Vec::with_capacity(n + m);
        fallback.resize(n, LineDiffOp::Delete);
        fallback.resize(n + m, LineDiffOp::Insert);
        return fallback;
    };

    let mut ops_rev = Vec::with_capacity(n + m);
    let mut x = n;
    let mut y = m;

    for step in (1..=final_d).rev() {
        let prev = &trace[step - 1];
        let prev_d = (step - 1) as isize;
        let get_prev = |diag: isize| -> usize { prev[((diag + prev_d) / 2) as usize] };

        let k = x as isize - y as isize;
        let step_isize = step as isize;
        let prev_k = if k == -step_isize || (k != step_isize && get_prev(k - 1) < get_prev(k + 1)) {
            k + 1
        } else {
            k - 1
        };
        let prev_x = get_prev(prev_k);
        let prev_y = (prev_x as isize - prev_k) as usize;

        while x > prev_x && y > prev_y {
            ops_rev.push(LineDiffOp::Equal);
            x -= 1;
            y -= 1;
        }
        if x == prev_x {
            ops_rev.push(LineDiffOp::Insert);
        } else {
            ops_rev.push(LineDiffOp::Delete);
        }
        x = prev_x;
        y = prev_y;
    }

    while x > 0 && y > 0 {
        ops_rev.push(LineDiffOp::Equal);
        x -= 1;
        y -= 1;
    }
    debug_assert_eq!(x, 0);
    debug_assert_eq!(y, 0);

    ops_rev.reverse();
    ops_rev
}

/// Builds a real Myers multi-hunk unified diff with 3 context lines (merging adjacent or
/// overlapping hunks) after normalizing `\r\n` / `\r` line endings.
/// Returns an empty string when `old_text` and `new_text` have identical line contents.
pub fn build_myers_unified_diff(old_text: &str, new_text: &str) -> String {
    let old_norm = normalize_diff_newlines(old_text);
    let new_norm = normalize_diff_newlines(new_text);
    let old_lines: Vec<&str> = old_norm.lines().collect();
    let new_lines: Vec<&str> = new_norm.lines().collect();

    let mut prefix = 0usize;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }

    let mut old_end = old_lines.len();
    let mut new_end = new_lines.len();
    while old_end > prefix && new_end > prefix && old_lines[old_end - 1] == new_lines[new_end - 1] {
        old_end -= 1;
        new_end -= 1;
    }

    if old_end == prefix && new_end == prefix {
        return String::new();
    }

    let mid_ops = compute_myers_line_ops(&old_lines[prefix..old_end], &new_lines[prefix..new_end]);
    let suffix_len = old_lines.len() - old_end;

    let mut entries: Vec<DiffEntry<'_>> = Vec::with_capacity(prefix + mid_ops.len() + suffix_len);
    for (idx, &text) in old_lines.iter().enumerate().take(prefix) {
        entries.push(DiffEntry::Equal {
            old_idx: idx,
            new_idx: idx,
            text,
        });
    }

    let mut old_cursor = prefix;
    let mut new_cursor = prefix;
    let mut pending_deletes: Vec<DiffEntry<'_>> = Vec::new();
    let mut pending_inserts: Vec<DiffEntry<'_>> = Vec::new();

    fn flush_pending<'a>(
        entries: &mut Vec<DiffEntry<'a>>,
        deletes: &mut Vec<DiffEntry<'a>>,
        inserts: &mut Vec<DiffEntry<'a>>,
    ) {
        entries.append(deletes);
        entries.append(inserts);
    }

    for op in mid_ops {
        match op {
            LineDiffOp::Equal => {
                flush_pending(&mut entries, &mut pending_deletes, &mut pending_inserts);
                entries.push(DiffEntry::Equal {
                    old_idx: old_cursor,
                    new_idx: new_cursor,
                    text: old_lines[old_cursor],
                });
                old_cursor += 1;
                new_cursor += 1;
            }
            LineDiffOp::Delete => {
                pending_deletes.push(DiffEntry::Delete {
                    old_idx: old_cursor,
                    text: old_lines[old_cursor],
                });
                old_cursor += 1;
            }
            LineDiffOp::Insert => {
                pending_inserts.push(DiffEntry::Insert {
                    new_idx: new_cursor,
                    text: new_lines[new_cursor],
                });
                new_cursor += 1;
            }
        }
    }
    flush_pending(&mut entries, &mut pending_deletes, &mut pending_inserts);

    for (offset_idx, &text) in old_lines[old_end..].iter().enumerate() {
        entries.push(DiffEntry::Equal {
            old_idx: old_end + offset_idx,
            new_idx: new_end + offset_idx,
            text,
        });
    }

    let mut hunk_ranges: Vec<(usize, usize)> = Vec::new();
    let mut idx = 0usize;
    while idx < entries.len() {
        if matches!(entries[idx], DiffEntry::Equal { .. }) {
            idx += 1;
            continue;
        }
        let change_start = idx;
        while idx < entries.len() && !matches!(entries[idx], DiffEntry::Equal { .. }) {
            idx += 1;
        }
        let change_end = idx;
        let win_start = change_start.saturating_sub(UNIFIED_DIFF_CONTEXT_LINES);
        let win_end = (change_end + UNIFIED_DIFF_CONTEXT_LINES).min(entries.len());

        if let Some(last) = hunk_ranges.last_mut()
            && win_start <= last.1
        {
            last.1 = last.1.max(win_end);
        } else {
            hunk_ranges.push((win_start, win_end));
        }
    }

    if hunk_ranges.is_empty() {
        return String::new();
    }

    let mut out = String::new();
    for (hunk_ix, (win_start, win_end)) in hunk_ranges.into_iter().enumerate() {
        let slice = &entries[win_start..win_end];
        let mut old_count = 0usize;
        let mut new_count = 0usize;
        let mut first_old: Option<usize> = None;
        let mut first_new: Option<usize> = None;

        for entry in slice {
            match *entry {
                DiffEntry::Equal {
                    old_idx, new_idx, ..
                } => {
                    if first_old.is_none() {
                        first_old = Some(old_idx + 1);
                    }
                    if first_new.is_none() {
                        first_new = Some(new_idx + 1);
                    }
                    old_count += 1;
                    new_count += 1;
                }
                DiffEntry::Delete { old_idx, .. } => {
                    if first_old.is_none() {
                        first_old = Some(old_idx + 1);
                    }
                    old_count += 1;
                }
                DiffEntry::Insert { new_idx, .. } => {
                    if first_new.is_none() {
                        first_new = Some(new_idx + 1);
                    }
                    new_count += 1;
                }
            }
        }

        let old_start = first_old.unwrap_or(0);
        let new_start = first_new.unwrap_or(0);
        if hunk_ix > 0 {
            out.push('\n');
        }
        let _ = write!(
            out,
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@"
        );
        for entry in slice {
            out.push('\n');
            match *entry {
                DiffEntry::Equal { text, .. } => {
                    out.push(' ');
                    out.push_str(text);
                }
                DiffEntry::Delete { text, .. } => {
                    out.push('-');
                    out.push_str(text);
                }
                DiffEntry::Insert { text, .. } => {
                    out.push('+');
                    out.push_str(text);
                }
            }
        }
    }

    out
}

/// Computes a structured multi-hunk [`UnifiedDiffFile`] directly from `old_text` and `new_text`
/// using the Myers O(ND) diff engine (`WO-011`).
pub fn compute_myers_unified_diff_file(
    path: impl Into<String>,
    old_text: &str,
    new_text: &str,
    confirmed: bool,
) -> UnifiedDiffFile {
    let raw = build_myers_unified_diff(old_text, new_text);
    UnifiedDiffFile::from_unified_diff(path, &raw, confirmed)
}

/// Serializes a [`UnifiedDiffFile`] back into clean unified diff text for one-click copy.
pub fn format_unified_diff_for_copy(file: &UnifiedDiffFile) -> String {
    let mut out = format!("--- a/{0}\n+++ b/{0}", file.path);
    for hunk in &file.hunks {
        out.push('\n');
        out.push_str(&hunk.header);
        for line in &hunk.lines {
            out.push('\n');
            match line.kind {
                DiffLineKind::Added => out.push('+'),
                DiffLineKind::Removed => out.push('-'),
                DiffLineKind::Context => out.push(' '),
            }
            out.push_str(&line.content);
        }
    }
    out
}

/// Line-budget rendering plan for a single [`UnifiedDiffFile`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffRenderPlan {
    /// Ordered `(hunk_index, visible_line_count)` pairs included within the line budget.
    pub visible_hunks: Vec<(usize, usize)>,
    pub total_lines: usize,
    pub shown_lines: usize,
    pub omitted_lines: usize,
}

/// Computes which hunks and how many lines of each hunk should be rendered within `max_lines`.
pub fn plan_diff_render_lines(file: &UnifiedDiffFile, max_lines: Option<usize>) -> DiffRenderPlan {
    let total_lines: usize = file.hunks.iter().map(|h| h.lines.len()).sum();
    let limit = max_lines.unwrap_or(usize::MAX);
    let mut remaining = limit;
    let mut visible_hunks = Vec::new();
    let mut shown_lines = 0usize;

    for (hunk_ix, hunk) in file.hunks.iter().enumerate() {
        if remaining == 0 {
            break;
        }
        let take = hunk.lines.len().min(remaining);
        visible_hunks.push((hunk_ix, take));
        shown_lines += take;
        remaining -= take;
    }

    DiffRenderPlan {
        visible_hunks,
        total_lines,
        shown_lines,
        omitted_lines: total_lines.saturating_sub(shown_lines),
    }
}

/// Renders compact green `+N` and red `-M` badges for tool card & diff headers (`>= 15px` UI).
pub fn render_diff_stat_pair(theme: &NshTheme, additions: usize, deletions: usize) -> AnyElement {
    let ui_px = card_ui_font_px(theme);
    let mono = theme.fonts.mono_stack.clone();
    view()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.))
        .flex_shrink_0()
        .child(
            text(SharedString::from(format!("+{additions}")))
                .font_family(mono.clone())
                .text_size(px(ui_px))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.good_ink),
        )
        .child(
            text(SharedString::from(format!("-{deletions}")))
                .font_family(mono)
                .text_size(px(ui_px))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.bad_ink),
        )
        .into_element()
}

/// Subdued diff stats pair for de-emphasized process trajectory summary rows (`>= 15px` UI).
pub fn render_muted_diff_stat_pair(
    theme: &NshTheme,
    additions: usize,
    deletions: usize,
) -> AnyElement {
    let ui_px = card_ui_font_px(theme);
    let mono = theme.fonts.mono_stack.clone();
    view()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.))
        .flex_shrink_0()
        .child(
            text(SharedString::from(format!("+{additions}")))
                .font_family(mono.clone())
                .text_size(px(ui_px))
                .font_weight(FontWeight::NORMAL)
                .text_color(theme.good_ink.opacity(0.85)),
        )
        .child(
            text(SharedString::from(format!("-{deletions}")))
                .font_family(mono)
                .text_size(px(ui_px))
                .font_weight(FontWeight::NORMAL)
                .text_color(theme.bad_ink.opacity(0.85)),
        )
        .into_element()
}

/// Shared read-only inline unified Diff file block reused by edit tool cards, file-change
/// approval previews, and right-panel diff review (`WO-011` / `M0-08` / `M0-11`).
#[allow(clippy::too_many_arguments)]
pub fn render_unified_diff_file(
    theme: &NshTheme,
    store: &Rc<UiStore>,
    element_id: &str,
    file: &UnifiedDiffFile,
    collapsed: bool,
    on_toggle_collapse: Option<Rc<dyn Fn()>>,
    compact: bool,
    show_all_lines: bool,
    on_toggle_full_expand: Option<Rc<dyn Fn()>>,
) -> AnyElement {
    let added_bg = match theme.mode {
        ThemeMode::Light => theme.good.opacity(0.14),
        ThemeMode::Dark => theme.good.opacity(0.20),
    };
    let removed_bg = match theme.mode {
        ThemeMode::Light => theme.bad.opacity(0.14),
        ThemeMode::Dark => theme.bad.opacity(0.20),
    };
    let code_px = card_code_font_px(theme);
    let code_lh = theme.typo.code_line_height.max(code_px + 6.0);
    let ui_px = card_ui_font_px(theme);
    let ui_lh = theme.typo.ui_line_height.max(ui_px + 5.0);
    let mono = theme.fonts.mono_stack.clone();

    let path_display = match file.first_line_hint() {
        Some(line) if !compact => format!("{}:{line}", file.path),
        _ => file.path.clone(),
    };
    let is_clickable = on_toggle_collapse.is_some();
    let hover_bg = theme.hover;
    let active_bg = theme.active;

    let copy_store = Rc::clone(store);
    let copy_key = format!("diff-copy:{element_id}");
    let copy_payload = format_unified_diff_for_copy(file);
    let copy_label_path = file.path.clone();

    let copy_btn = with_neutral_focus(
        view()
            .test_id(&format!("{element_id}-copy"))
            .h(px(28.))
            .px(px(8.))
            .rounded(theme.r_chip)
            .bg(theme.panel)
            .border_1()
            .border_color(theme.line)
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .active(move |s| s.bg(active_bg))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.))
            .flex_shrink_0()
            .on_press(move || {
                copy_text_with_toast(
                    &copy_store,
                    &copy_key,
                    &copy_payload,
                    &format!("已复制 Diff：{copy_label_path}"),
                );
            })
            .child(render_card_svg(CardIcon::Copy, 14.0, theme.text_muted))
            .child(
                text("复制")
                    .text_size(px(ui_px))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text_muted),
            ),
        theme,
    );

    let header_title_row = view()
        .flex_1()
        .min_w(px(0.))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.))
        .when(is_clickable, |row| {
            row.child(render_card_svg(
                if collapsed {
                    CardIcon::ChevronRight
                } else {
                    CardIcon::ChevronDown
                },
                14.0,
                theme.text_faint,
            ))
        })
        .child(render_card_svg(CardIcon::FileDiff, 14.0, theme.text_muted))
        .child(
            text(SharedString::from(path_display))
                .flex_1()
                .min_w(px(0.))
                .font_family(mono.clone())
                .text_size(px(ui_px))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text)
                .truncate(),
        );

    let header_left = if let Some(toggle) = on_toggle_collapse {
        with_neutral_focus(
            header_title_row
                .test_id(&format!("{element_id}-hdr-toggle"))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .active(move |s| s.bg(active_bg))
                .rounded(theme.r_chip)
                .px(px(4.))
                .py(px(2.))
                .on_press(move || toggle()),
            theme,
        )
        .into_element()
    } else {
        header_title_row.into_element()
    };

    let header = view()
        .test_id(&format!("{element_id}-hdr"))
        .min_h(px(36.))
        .px(px(10.))
        .py(px(4.))
        .bg(theme.raised)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .child(header_left)
        .child(render_diff_stat_pair(theme, file.additions, file.deletions))
        .child(copy_btn);

    let body = if collapsed {
        None
    } else {
        let plan = plan_diff_render_lines(
            file,
            (!show_all_lines).then_some(DEFAULT_DIFF_MAX_RENDER_LINES),
        );

        let truncation_footer: Option<AnyElement> = if plan.omitted_lines > 0 {
            let summary_text = format!(
                "已默认仅显示前 {} 行，剩余 {} 行已折叠（共 {} 行）",
                plan.shown_lines, plan.omitted_lines, plan.total_lines
            );
            let expand_label = format!("展开全部 {} 行", plan.total_lines);
            Some(
                view()
                    .test_id(&format!("{element_id}-trunc-footer"))
                    .w_full()
                    .px(px(10.))
                    .py(px(8.))
                    .border_t_1()
                    .border_color(theme.line)
                    .bg(theme.raised.opacity(0.75))
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        text(SharedString::from(summary_text))
                            .text_size(px(ui_px))
                            .line_height(px(ui_lh))
                            .text_color(theme.text_muted),
                    )
                    .when_some(on_toggle_full_expand, |row, toggle| {
                        row.child(with_neutral_focus(
                            view()
                                .test_id(&format!("{element_id}-expand-toggle"))
                                .min_h(px(30.))
                                .px(px(10.))
                                .py(px(4.))
                                .rounded(theme.r_control)
                                .bg(theme.panel)
                                .border_1()
                                .border_color(theme.line_strong)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .active(move |s| s.bg(active_bg))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .on_press(move || toggle())
                                .child(
                                    text(SharedString::from(expand_label))
                                        .text_size(px(ui_px))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.text),
                                ),
                            theme,
                        ))
                    })
                    .into_element(),
            )
        } else if show_all_lines && plan.total_lines > DEFAULT_DIFF_MAX_RENDER_LINES {
            on_toggle_full_expand.map(|toggle| {
                let summary_text = format!("已展开全部 {} 行", plan.total_lines);
                let collapse_label = format!("收起至前 {} 行", DEFAULT_DIFF_MAX_RENDER_LINES);
                view()
                    .test_id(&format!("{element_id}-collapse-footer"))
                    .w_full()
                    .px(px(10.))
                    .py(px(8.))
                    .border_t_1()
                    .border_color(theme.line)
                    .bg(theme.raised.opacity(0.75))
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        text(SharedString::from(summary_text))
                            .text_size(px(ui_px))
                            .line_height(px(ui_lh))
                            .text_color(theme.text_muted),
                    )
                    .child(with_neutral_focus(
                        view()
                            .test_id(&format!("{element_id}-expand-toggle"))
                            .min_h(px(30.))
                            .px(px(10.))
                            .py(px(4.))
                            .rounded(theme.r_control)
                            .bg(theme.panel)
                            .border_1()
                            .border_color(theme.line_strong)
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .active(move |s| s.bg(active_bg))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .on_press(move || toggle())
                            .child(
                                text(SharedString::from(collapse_label))
                                    .text_size(px(ui_px))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text),
                            ),
                        theme,
                    ))
                    .into_element()
            })
        } else {
            None
        };

        let hunk_views: Vec<AnyElement> = plan
            .visible_hunks
            .into_iter()
            .enumerate()
            .map(|(vis_ix, (hunk_ix, line_limit))| {
                let hunk = &file.hunks[hunk_ix];
                let line_views: Vec<AnyElement> = hunk
                    .lines
                    .iter()
                    .take(line_limit)
                    .map(|line| {
                        let (row_bg, marker, marker_color, text_color, num_color) = match line.kind
                        {
                            DiffLineKind::Added => (
                                Some(added_bg),
                                "+",
                                theme.good_ink,
                                theme.text,
                                theme.good_ink.opacity(0.85),
                            ),
                            DiffLineKind::Removed => (
                                Some(removed_bg),
                                "-",
                                theme.bad_ink,
                                theme.text,
                                theme.bad_ink.opacity(0.85),
                            ),
                            DiffLineKind::Context => (
                                None,
                                " ",
                                theme.text_ghost,
                                theme.text_muted,
                                theme.text_faint,
                            ),
                        };
                        let old_no = line
                            .old_line
                            .map(|n| format!("{n:>4}"))
                            .unwrap_or_else(|| "    ".to_string());
                        let new_no = line
                            .new_line
                            .map(|n| format!("{n:>4}"))
                            .unwrap_or_else(|| "    ".to_string());
                        let code_text = if line.content.is_empty() {
                            " ".to_string()
                        } else {
                            line.content.clone()
                        };

                        view()
                            .w_full()
                            .px(px(8.))
                            .py(px(1.))
                            .when_some(row_bg, |r, bg| r.bg(bg))
                            .flex()
                            .flex_row()
                            .items_start()
                            .gap(px(6.))
                            .child(
                                text(SharedString::from(old_no))
                                    .w(px(38.))
                                    .flex_shrink_0()
                                    .font_family(mono.clone())
                                    .text_size(px(code_px))
                                    .line_height(px(code_lh))
                                    .text_color(num_color),
                            )
                            .child(
                                text(SharedString::from(new_no))
                                    .w(px(38.))
                                    .flex_shrink_0()
                                    .font_family(mono.clone())
                                    .text_size(px(code_px))
                                    .line_height(px(code_lh))
                                    .text_color(num_color),
                            )
                            .child(
                                text(marker)
                                    .w(px(12.))
                                    .flex_shrink_0()
                                    .font_family(mono.clone())
                                    .text_size(px(code_px))
                                    .line_height(px(code_lh))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(marker_color),
                            )
                            .child(
                                text(SharedString::from(code_text))
                                    .flex_1()
                                    .min_w(px(0.))
                                    .font_family(mono.clone())
                                    .text_size(px(code_px))
                                    .line_height(px(code_lh))
                                    .text_color(text_color),
                            )
                            .into_element()
                    })
                    .collect();

                view()
                    .w_full()
                    .flex()
                    .flex_col()
                    .when(vis_ix > 0, |el| el.border_t_1().border_color(theme.line))
                    .child(
                        view()
                            .w_full()
                            .px(px(10.))
                            .py(px(3.))
                            .bg(theme.raised.opacity(0.65))
                            .child(
                                text(SharedString::from(hunk.header.clone()))
                                    .font_family(mono.clone())
                                    .text_size(px(code_px))
                                    .line_height(px(code_lh))
                                    .text_color(theme.text_faint)
                                    .truncate(),
                            ),
                    )
                    .children(line_views)
                    .into_element()
            })
            .collect();

        Some(
            view()
                .w_full()
                .border_t_1()
                .border_color(theme.line)
                .bg(theme.inset)
                .flex()
                .flex_col()
                .child(
                    scroll()
                        .horizontal()
                        .w_full()
                        .child(view().w_full().flex().flex_col().children(hunk_views)),
                )
                .when_some(truncation_footer, |el, footer| el.child(footer))
                .into_element(),
        )
    };

    view()
        .test_id(element_id)
        .w_full()
        .rounded(theme.r_control)
        .bg(theme.inset)
        .border_1()
        .border_color(theme.line)
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(header)
        .when_some(body, |card, b| card.child(b))
        .into_element()
}
