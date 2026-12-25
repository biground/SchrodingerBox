//! Frozen transcript coordinate projection, line-break-preserving user Markdown mapping,
//! outer selection snapshot, viewport visibility snapshot, and cancellable reveal handle
//! shared with `WO-210` (`features/message_extras/**`).

use std::ops::Range;

use nsh_base::{Affinity, SourceMap, TextViewRange};
use nsh_core::prelude::{
    Bounds, Points, Signal, TextSelectionEndpoint, TextSelectionEvent, untracked,
};
use workbench_core::model::{DraftAnnotation, TranscriptItem};

use crate::store::{Origin, RowKey};

/// One non-identity replacement `(raw_range -> display_range)` recorded while transforming a
/// user message into line-break-preserving Markdown (`WO-013`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayReplacement {
    pub raw_start: usize,
    pub raw_end: usize,
    pub display_start: usize,
    pub display_end: usize,
}

/// Line-break-preserving Markdown projection for a `TranscriptItem::UserMessage`, retaining exact
/// bidirectional UTF-8 byte-offset mapping between the original `raw` user text and the `display`
/// Markdown passed to `TextView` (`WO-013`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserMessageMarkdown {
    pub display: String,
    replacements: Vec<DisplayReplacement>,
}

impl UserMessageMarkdown {
    pub fn unchanged(raw: &str) -> Self {
        Self {
            display: raw.to_string(),
            replacements: Vec::new(),
        }
    }

    pub fn replacements(&self) -> &[DisplayReplacement] {
        &self.replacements
    }

    fn raw_to_display_offset_inner(&self, raw_offset: usize, prefer_end: bool) -> usize {
        let mut last_raw_end = 0usize;
        let mut last_display_end = 0usize;
        for rep in &self.replacements {
            if raw_offset <= rep.raw_start {
                return (last_display_end + (raw_offset - last_raw_end)).min(self.display.len());
            }
            if raw_offset < rep.raw_end {
                let target = if prefer_end {
                    rep.display_end
                } else {
                    rep.display_start
                };
                return target.min(self.display.len());
            }
            last_raw_end = rep.raw_end;
            last_display_end = rep.display_end;
        }
        (last_display_end + raw_offset.saturating_sub(last_raw_end)).min(self.display.len())
    }

    /// Maps a UTF-8 byte offset in the original raw user message to the corresponding byte offset
    /// in `display`.
    pub fn raw_to_display_offset(&self, raw_offset: usize) -> usize {
        self.raw_to_display_offset_inner(raw_offset, false)
    }

    fn display_to_raw_offset_inner(
        &self,
        display_offset: usize,
        raw_len: usize,
        prefer_end: bool,
    ) -> usize {
        let mut last_raw_end = 0usize;
        let mut last_display_end = 0usize;
        for rep in &self.replacements {
            if display_offset <= rep.display_start {
                return (last_raw_end + (display_offset - last_display_end)).min(raw_len);
            }
            if display_offset < rep.display_end {
                let target = if prefer_end {
                    rep.raw_end
                } else {
                    rep.raw_start
                };
                return target.min(raw_len);
            }
            last_raw_end = rep.raw_end;
            last_display_end = rep.display_end;
        }
        (last_raw_end + display_offset.saturating_sub(last_display_end)).min(raw_len)
    }

    /// Maps a UTF-8 byte offset in `display` back to the corresponding byte offset in `raw`.
    pub fn display_to_raw_offset(&self, display_offset: usize, raw_len: usize) -> usize {
        self.display_to_raw_offset_inner(display_offset, raw_len, false)
    }

    /// Maps a raw UTF-8 byte range into the corresponding `display` UTF-8 byte range.
    pub fn raw_to_display_range(&self, raw_range: Range<usize>) -> Range<usize> {
        let start = self.raw_to_display_offset_inner(raw_range.start, false);
        let end = self.raw_to_display_offset_inner(raw_range.end, true);
        start..end.max(start)
    }

    /// Maps a `display` UTF-8 byte range back into the corresponding raw UTF-8 byte range.
    pub fn display_to_raw_range(
        &self,
        display_range: Range<usize>,
        raw_len: usize,
    ) -> Range<usize> {
        let start = self.display_to_raw_offset_inner(display_range.start, raw_len, false);
        let end = self.display_to_raw_offset_inner(display_range.end, raw_len, true);
        start..end.max(start)
    }
}

#[derive(Debug, Clone, Copy)]
struct RawLineSpan {
    content_start: usize,
    content_end: usize,
    eol_start: usize,
    eol_end: usize,
}

fn split_raw_lines(raw: &str) -> Vec<RawLineSpan> {
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut lines = Vec::new();
    let mut i = 0usize;
    let mut line_start = 0usize;

    while i < len {
        if bytes[i] == b'\r' {
            let eol_end = if i + 1 < len && bytes[i + 1] == b'\n' {
                i + 2
            } else {
                i + 1
            };
            lines.push(RawLineSpan {
                content_start: line_start,
                content_end: i,
                eol_start: i,
                eol_end,
            });
            i = eol_end;
            line_start = i;
        } else if bytes[i] == b'\n' {
            lines.push(RawLineSpan {
                content_start: line_start,
                content_end: i,
                eol_start: i,
                eol_end: i + 1,
            });
            i += 1;
            line_start = i;
        } else {
            i += 1;
        }
    }

    if line_start < len {
        lines.push(RawLineSpan {
            content_start: line_start,
            content_end: len,
            eol_start: len,
            eol_end: len,
        });
    }

    lines
}

fn is_blank_line(line: &str) -> bool {
    line.bytes().all(|b| matches!(b, b' ' | b'\t'))
}

fn leading_indent_columns(line: &str) -> usize {
    let mut cols = 0usize;
    for b in line.bytes() {
        match b {
            b' ' => cols += 1,
            b'\t' => cols = (cols / 4 + 1) * 4,
            _ => break,
        }
    }
    cols
}

fn strip_up_to_3_spaces(line: &str) -> Option<&str> {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && bytes[i] == b' ' && i < 3 {
        i += 1;
    }
    if i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        return None;
    }
    Some(&line[i..])
}

fn strip_blockquote_markers(mut line: &str) -> (usize, &str) {
    let mut depth = 0usize;
    loop {
        let Some(rest) = strip_up_to_3_spaces(line) else {
            break;
        };
        let Some(after_gt) = rest.strip_prefix('>') else {
            break;
        };
        depth += 1;
        line = after_gt.strip_prefix(' ').unwrap_or(after_gt);
    }
    (depth, line)
}

fn parse_fence_open(line: &str) -> Option<(u8, usize)> {
    let rest = strip_up_to_3_spaces(line)?;
    let bytes = rest.as_bytes();
    let ch = *bytes.first()?;
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let count = bytes.iter().take_while(|&&b| b == ch).count();
    if count < 3 {
        return None;
    }
    let info = &rest[count..];
    if ch == b'`' && info.contains('`') {
        return None;
    }
    Some((ch, count))
}

fn is_fence_close(line: &str, fence_ch: u8, fence_len: usize) -> bool {
    let Some(rest) = strip_up_to_3_spaces(line) else {
        return false;
    };
    let bytes = rest.as_bytes();
    let count = bytes.iter().take_while(|&&b| b == fence_ch).count();
    if count < fence_len {
        return false;
    }
    rest[count..].bytes().all(|b| matches!(b, b' ' | b'\t'))
}

fn is_atx_heading(line: &str) -> bool {
    let Some(rest) = strip_up_to_3_spaces(line) else {
        return false;
    };
    let bytes = rest.as_bytes();
    let hashes = bytes.iter().take_while(|&&b| b == b'#').count();
    if hashes == 0 || hashes > 6 {
        return false;
    }
    hashes == bytes.len() || matches!(bytes[hashes], b' ' | b'\t')
}

fn is_thematic_break(line: &str) -> bool {
    let Some(rest) = strip_up_to_3_spaces(line) else {
        return false;
    };
    let Some(&ch) = rest.as_bytes().first() else {
        return false;
    };
    if !matches!(ch, b'-' | b'_' | b'*') {
        return false;
    }
    let mut count = 0usize;
    for b in rest.bytes() {
        if b == ch {
            count += 1;
        } else if !matches!(b, b' ' | b'\t') {
            return false;
        }
    }
    count >= 3
}

fn is_setext_underline(line: &str) -> bool {
    let Some(rest) = strip_up_to_3_spaces(line) else {
        return false;
    };
    let trimmed = rest.trim_end_matches([' ', '\t']);
    let Some(&first) = trimmed.as_bytes().first() else {
        return false;
    };
    matches!(first, b'=' | b'-') && trimmed.bytes().all(|b| b == first)
}

fn is_list_item_start(line: &str) -> bool {
    let Some(rest) = strip_up_to_3_spaces(line) else {
        return false;
    };
    let bytes = rest.as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    if matches!(first, b'-' | b'+' | b'*') {
        return bytes.len() == 1 || matches!(bytes[1], b' ' | b'\t');
    }
    let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    if (1..=9).contains(&digits) && digits < bytes.len() && matches!(bytes[digits], b'.' | b')') {
        return digits + 1 == bytes.len() || matches!(bytes[digits + 1], b' ' | b'\t');
    }
    false
}

fn is_blockquote_line(line: &str) -> bool {
    strip_up_to_3_spaces(line).is_some_and(|rest| rest.starts_with('>'))
}

fn is_blank_blockquote_line(line: &str) -> bool {
    strip_up_to_3_spaces(line).is_some_and(|rest| {
        rest.starts_with('>') && rest.bytes().all(|b| matches!(b, b'>' | b' ' | b'\t'))
    })
}

fn is_table_delimiter_row(line: &str) -> bool {
    let trimmed = line.trim_matches([' ', '\t']);
    if trimmed.is_empty() || !trimmed.contains('|') || !trimmed.contains('-') {
        return false;
    }
    trimmed
        .bytes()
        .all(|b| matches!(b, b'|' | b'-' | b':' | b' ' | b'\t'))
}

fn is_link_reference_definition(line: &str) -> bool {
    let Some(rest) = strip_up_to_3_spaces(line) else {
        return false;
    };
    let Some(after_open) = rest.strip_prefix('[') else {
        return false;
    };
    let bytes = after_open.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == b']' {
            return i > 0 && bytes.get(i + 1) == Some(&b':');
        }
        i += 1;
    }
    false
}

fn is_html_block_line(line: &str) -> bool {
    strip_up_to_3_spaces(line).is_some_and(|rest| rest.starts_with('<'))
}

fn is_non_paragraph_line(line: &str) -> bool {
    is_atx_heading(line)
        || is_thematic_break(line)
        || is_link_reference_definition(line)
        || is_html_block_line(line)
}

fn starts_markdown_block(line: &str) -> bool {
    parse_fence_open(line).is_some()
        || is_atx_heading(line)
        || is_thematic_break(line)
        || is_setext_underline(line)
        || is_list_item_start(line)
        || is_blockquote_line(line)
        || is_link_reference_definition(line)
        || is_html_block_line(line)
        || leading_indent_columns(line) >= 4
}

fn hard_break_spaces(line: &str) -> &'static str {
    let trailing_spaces = line.bytes().rev().take_while(|&b| b == b' ').count();
    match trailing_spaces {
        0 => "  ",
        1 => " ",
        _ => "",
    }
}

fn has_matching_inline_code_close(
    lines: &[RawLineSpan],
    raw: &str,
    start_idx: usize,
    start_offset_in_line: usize,
    ticks: usize,
) -> bool {
    for (rel, line) in lines[start_idx..].iter().enumerate() {
        let text = &raw[line.content_start..line.content_end];
        if rel > 0 && (is_blank_line(text) || parse_fence_open(text).is_some()) {
            return false;
        }
        let bytes = text.as_bytes();
        let mut j = if rel == 0 { start_offset_in_line } else { 0 };
        while j < bytes.len() {
            if bytes[j] == b'`' {
                let run = bytes[j..].iter().take_while(|&&b| b == b'`').count();
                if run == ticks {
                    return true;
                }
                j += run;
            } else {
                j += 1;
            }
        }
    }
    false
}

fn update_inline_code_ticks(
    lines: &[RawLineSpan],
    raw: &str,
    idx: usize,
    open_ticks: &mut Option<usize>,
) {
    let text = &raw[lines[idx].content_start..lines[idx].content_end];
    let bytes = text.as_bytes();
    let mut j = 0usize;
    while j < bytes.len() {
        if bytes[j] == b'`' {
            let run = bytes[j..].iter().take_while(|&&b| b == b'`').count();
            j += run;
            match *open_ticks {
                Some(expected) if run == expected => {
                    *open_ticks = None;
                }
                None if has_matching_inline_code_close(lines, raw, idx, j, run) => {
                    *open_ticks = Some(run);
                }
                _ => {}
            }
        } else {
            j += 1;
        }
    }
}

fn emit_replacement(
    display: &mut String,
    replacements: &mut Vec<DisplayReplacement>,
    raw: &str,
    raw_start: usize,
    raw_end: usize,
    replacement: &str,
) {
    let display_start = display.len();
    display.push_str(replacement);
    let display_end = display.len();
    if &raw[raw_start..raw_end] != replacement {
        replacements.push(DisplayReplacement {
            raw_start,
            raw_end,
            display_start,
            display_end,
        });
    }
}

/// Formats a user message for `nsh_base::TextView` so single `\n` line breaks, empty lines,
/// and CRLF endings render faithfully as typed while preserving fenced/indented code blocks,
/// lists, tables, links, inline code, and exact bidirectional offset mapping (`WO-013`).
pub fn format_user_message_markdown(raw: &str) -> UserMessageMarkdown {
    if raw.is_empty() || !raw.bytes().any(|b| matches!(b, b'\n' | b'\r')) {
        return UserMessageMarkdown::unchanged(raw);
    }

    let lines = split_raw_lines(raw);
    if lines.is_empty() {
        return UserMessageMarkdown::unchanged(raw);
    }

    let mut display = String::with_capacity(raw.len() + lines.len() * 3);
    let mut replacements = Vec::new();
    let mut active_fence: Option<(usize, u8, usize)> = None;
    let mut in_indented_code = false;
    let mut in_table = false;
    let mut in_list_context = false;
    let mut can_start_indented_code = true;
    let mut inline_code_ticks: Option<usize> = None;

    let is_table_header_at = |line_ix: usize| -> bool {
        let cur = &raw[lines[line_ix].content_start..lines[line_ix].content_end];
        cur.contains('|')
            && line_ix + 1 < lines.len()
            && is_table_delimiter_row(
                &raw[lines[line_ix + 1].content_start..lines[line_ix + 1].content_end],
            )
    };

    let mut idx = 0usize;
    while idx < lines.len() {
        let line = lines[idx];
        let text = &raw[line.content_start..line.content_end];
        let has_eol = line.eol_start < line.eol_end;

        if let Some((fence_bq_depth, fch, flen)) = active_fence {
            let (cur_bq_depth, inner) = strip_blockquote_markers(text);
            if fence_bq_depth > 0 && cur_bq_depth < fence_bq_depth {
                active_fence = None;
                can_start_indented_code = true;
                continue;
            }
            display.push_str(text);
            if has_eol {
                emit_replacement(
                    &mut display,
                    &mut replacements,
                    raw,
                    line.eol_start,
                    line.eol_end,
                    "\n",
                );
            }
            if is_fence_close(inner, fch, flen) {
                active_fence = None;
                can_start_indented_code = true;
            }
            idx += 1;
            continue;
        }

        if is_blank_line(text) {
            if !in_indented_code && idx > 0 {
                let mut next_non_blank = idx + 1;
                while next_non_blank < lines.len()
                    && is_blank_line(
                        &raw[lines[next_non_blank].content_start
                            ..lines[next_non_blank].content_end],
                    )
                {
                    next_non_blank += 1;
                }
                let blank_count = next_non_blank - idx;
                if blank_count >= 2 && next_non_blank < lines.len() {
                    let next_text = &raw
                        [lines[next_non_blank].content_start..lines[next_non_blank].content_end];
                    if !starts_markdown_block(next_text) && !is_table_header_at(next_non_blank) {
                        let sep_start = line.content_start;
                        let sep_end = lines[next_non_blank - 1].eol_end;
                        let extra = blank_count - 1;
                        let mut rep = String::with_capacity(1 + extra * 4);
                        rep.push('\n');
                        for _ in 0..extra {
                            rep.push_str("<br>");
                        }
                        emit_replacement(
                            &mut display,
                            &mut replacements,
                            raw,
                            sep_start,
                            sep_end,
                            &rep,
                        );
                        inline_code_ticks = None;
                        in_table = false;
                        in_list_context = false;
                        can_start_indented_code = true;
                        idx = next_non_blank;
                        continue;
                    }
                }
            }
            display.push_str(text);
            if has_eol {
                emit_replacement(
                    &mut display,
                    &mut replacements,
                    raw,
                    line.eol_start,
                    line.eol_end,
                    "\n",
                );
            }
            inline_code_ticks = None;
            in_table = false;
            if !in_indented_code {
                in_list_context = false;
                can_start_indented_code = true;
            }
            idx += 1;
            continue;
        }

        if leading_indent_columns(text) >= 4 && (in_indented_code || can_start_indented_code) {
            in_indented_code = true;
            in_table = false;
            in_list_context = false;
            inline_code_ticks = None;
            display.push_str(text);
            if has_eol {
                emit_replacement(
                    &mut display,
                    &mut replacements,
                    raw,
                    line.eol_start,
                    line.eol_end,
                    "\n",
                );
            }
            idx += 1;
            continue;
        }
        in_indented_code = false;

        let (bq_depth, bq_inner) = strip_blockquote_markers(text);
        if let Some((fch, flen)) = parse_fence_open(bq_inner) {
            active_fence = Some((bq_depth, fch, flen));
            in_table = false;
            in_list_context = false;
            inline_code_ticks = None;
            can_start_indented_code = false;
            display.push_str(text);
            if has_eol {
                emit_replacement(
                    &mut display,
                    &mut replacements,
                    raw,
                    line.eol_start,
                    line.eol_end,
                    "\n",
                );
            }
            idx += 1;
            continue;
        }

        if !in_table && is_table_header_at(idx) {
            in_table = true;
            in_list_context = false;
            inline_code_ticks = None;
        } else if in_table && !text.contains('|') {
            in_table = false;
        }

        let line_is_list_start = !in_table && is_list_item_start(text);
        if line_is_list_start {
            in_list_context = true;
        }
        let line_is_blockquote = !in_table && is_blockquote_line(text);
        let line_is_non_paragraph = in_table || is_non_paragraph_line(text);
        let line_is_plain_paragraph = !line_is_non_paragraph
            && !line_is_blockquote
            && !in_list_context
            && !is_setext_underline(text);

        if !in_table && !line_is_non_paragraph {
            update_inline_code_ticks(&lines, raw, idx, &mut inline_code_ticks);
        } else {
            inline_code_ticks = None;
        }

        display.push_str(text);

        let mut next_non_blank = idx + 1;
        while next_non_blank < lines.len()
            && is_blank_line(
                &raw[lines[next_non_blank].content_start..lines[next_non_blank].content_end],
            )
        {
            next_non_blank += 1;
        }
        let blank_count = next_non_blank - (idx + 1);

        if blank_count > 0 {
            let sep_start = line.eol_start;
            let sep_end = lines[next_non_blank - 1].eol_end;
            inline_code_ticks = None;
            in_table = false;

            if next_non_blank == lines.len() {
                let mut normalized = String::with_capacity(blank_count + 1);
                for span in &lines[idx..next_non_blank] {
                    if span.eol_start < span.eol_end {
                        normalized.push('\n');
                    }
                }
                emit_replacement(
                    &mut display,
                    &mut replacements,
                    raw,
                    sep_start,
                    sep_end,
                    &normalized,
                );
                idx = next_non_blank;
                continue;
            }

            let next_text =
                &raw[lines[next_non_blank].content_start..lines[next_non_blank].content_end];
            let next_is_plain_paragraph =
                !starts_markdown_block(next_text) && !is_table_header_at(next_non_blank);

            if line_is_plain_paragraph && next_is_plain_paragraph {
                let spaces = hard_break_spaces(text);
                let mut rep = String::with_capacity(spaces.len() + 1 + blank_count * 5);
                rep.push_str(spaces);
                rep.push('\n');
                for _ in 0..blank_count {
                    rep.push_str("<br>\n");
                }
                emit_replacement(
                    &mut display,
                    &mut replacements,
                    raw,
                    sep_start,
                    sep_end,
                    &rep,
                );
                in_list_context = false;
                can_start_indented_code = false;
            } else if blank_count == 1 {
                emit_replacement(
                    &mut display,
                    &mut replacements,
                    raw,
                    sep_start,
                    sep_end,
                    "\n\n",
                );
                in_list_context = false;
                can_start_indented_code = true;
            } else if next_is_plain_paragraph {
                let extra = blank_count - 1;
                let mut rep = String::with_capacity(2 + extra * 4);
                rep.push_str("\n\n");
                for _ in 0..extra {
                    rep.push_str("<br>");
                }
                emit_replacement(
                    &mut display,
                    &mut replacements,
                    raw,
                    sep_start,
                    sep_end,
                    &rep,
                );
                in_list_context = false;
                can_start_indented_code = true;
            } else if line_is_plain_paragraph && !text.ends_with('\\') {
                let extra = blank_count - 1;
                let mut rep = String::with_capacity(extra * 4 + 2);
                for _ in 0..extra {
                    rep.push_str("<br>");
                }
                rep.push_str("\n\n");
                emit_replacement(
                    &mut display,
                    &mut replacements,
                    raw,
                    sep_start,
                    sep_end,
                    &rep,
                );
                in_list_context = false;
                can_start_indented_code = true;
            } else {
                let normalized = "\n".repeat(blank_count + 1);
                emit_replacement(
                    &mut display,
                    &mut replacements,
                    raw,
                    sep_start,
                    sep_end,
                    &normalized,
                );
                in_list_context = false;
                can_start_indented_code = true;
            }

            idx = next_non_blank;
            continue;
        }

        if has_eol && idx + 1 < lines.len() {
            let next_text = &raw[lines[idx + 1].content_start..lines[idx + 1].content_end];
            let (_, next_bq_inner) = strip_blockquote_markers(next_text);
            let next_opens_fence = parse_fence_open(next_bq_inner).is_some();
            let next_is_blockquote = is_blockquote_line(next_text);
            let should_hard_break = inline_code_ticks.is_none()
                && !in_table
                && !line_is_non_paragraph
                && !is_blank_blockquote_line(text)
                && !next_opens_fence
                && !is_atx_heading(next_text)
                && !is_thematic_break(next_text)
                && !is_setext_underline(next_text)
                && !is_list_item_start(next_text)
                && !is_link_reference_definition(next_text)
                && !is_html_block_line(next_text)
                && !is_blank_blockquote_line(next_text)
                && !is_table_header_at(idx + 1)
                && (line_is_blockquote || !next_is_blockquote);

            if should_hard_break {
                let rep = match hard_break_spaces(text) {
                    "" => "\n",
                    " " => " \n",
                    _ => "  \n",
                };
                emit_replacement(
                    &mut display,
                    &mut replacements,
                    raw,
                    line.eol_start,
                    line.eol_end,
                    rep,
                );
            } else {
                emit_replacement(
                    &mut display,
                    &mut replacements,
                    raw,
                    line.eol_start,
                    line.eol_end,
                    "\n",
                );
            }
        } else if has_eol {
            emit_replacement(
                &mut display,
                &mut replacements,
                raw,
                line.eol_start,
                line.eol_end,
                "\n",
            );
        }

        can_start_indented_code = line_is_non_paragraph;
        idx += 1;
    }

    UserMessageMarkdown {
        display,
        replacements,
    }
}

/// Converts a UTF-8 byte offset in `s` to its UTF-16 code-unit offset (clamping to char boundary).
pub fn utf8_byte_to_utf16_unit(s: &str, byte_offset: usize) -> u32 {
    let clamped = byte_offset.min(s.len());
    let mut valid = clamped;
    while valid > 0 && !s.is_char_boundary(valid) {
        valid -= 1;
    }
    s[..valid].encode_utf16().count() as u32
}

/// Converts a UTF-16 code-unit offset in `s` to its UTF-8 byte offset (expanding surrogate pairs
/// cleanly according to `affinity`).
pub fn utf16_unit_to_utf8_byte(s: &str, utf16_offset: u32, affinity: Affinity) -> usize {
    let mut u16_acc = 0u32;
    for (byte_idx, ch) in s.char_indices() {
        if u16_acc >= utf16_offset {
            return byte_idx;
        }
        let next_u16 = u16_acc + ch.len_utf16() as u32;
        if utf16_offset < next_u16 {
            return match affinity {
                Affinity::Downstream => byte_idx,
                Affinity::Upstream => byte_idx + ch.len_utf8(),
            };
        }
        u16_acc = next_u16;
    }
    s.len()
}

/// Projects a raw Markdown UTF-8 byte range into `TextView`'s plain-text UTF-16 [`TextViewRange`]
/// through `SourceMap` (and optional `UserMessageMarkdown` display projection).
pub fn plain_utf16_range_from_raw(
    source_map: &SourceMap,
    user_projection: Option<&UserMessageMarkdown>,
    raw_range: Range<usize>,
) -> Option<TextViewRange> {
    let display_range = match user_projection {
        Some(proj) => proj.raw_to_display_range(raw_range),
        None => raw_range,
    };
    let start = source_map.plain_at(display_range.start, Affinity::Downstream)?;
    let end = source_map.plain_at(display_range.end, Affinity::Upstream)?;
    if end > start {
        Some(TextViewRange::new(start, end))
    } else {
        Some(TextViewRange::new(start, start))
    }
}

/// One selection span frozen at the exact moment [`super::stream::TranscriptController::parse_selection_event`]
/// captures a live NSH [`TextSelectionEvent`] (`B07`).
///
/// Binds the selection strictly to a stable message [`RowKey`], its capture-time `content_version`
/// (`RowSlot::content_rev`), a deterministic raw-Markdown content fingerprint, and (when inside an
/// expanded `TurnProcess`) the `turn_process_state_key` so subsequent pagination prepends, row
/// re-indexing, message revisions, or fold/unfold toggles can NEVER silently rebind `Q`/`A`/`B`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrozenSelectionSpan {
    pub row_key: RowKey,
    pub start_utf16: u32,
    pub end_utf16: u32,
    pub content_version: u64,
    pub raw_content_fingerprint: u64,
    pub turn_process_state_key: Option<String>,
}

/// Normalized outer text selection state captured from the virtualized transcript list container
/// and exported for `210` (`features/message_extras`) and unfocused `Ctrl+C`/`Q`/`A`/`B` actions.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OuterTranscriptSelection {
    pub text: String,
    pub start_utf16: Option<u32>,
    pub anchor: Option<TextSelectionEndpoint>,
    pub focus: Option<TextSelectionEndpoint>,
    pub bounds: Option<Bounds<Points>>,
    pub page_bounds: Option<Bounds<Points>>,
    pub dragging: bool,
    pub row_key: Option<RowKey>,
    pub display_row_index: Option<usize>,
    /// True when captured via `TranscriptController::parse_selection_event` so `Q`/`A`/`B` MUST
    /// strictly validate against `frozen_spans` and NEVER re-resolve numeric row indices (`B07`).
    pub frozen_from_live_event: bool,
    pub frozen_origin: Option<Origin>,
    pub frozen_thread_id: Option<String>,
    pub frozen_spans: Vec<FrozenSelectionSpan>,
}

impl OuterTranscriptSelection {
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty()
    }

    pub fn from_selection_event(
        event: &TextSelectionEvent,
        resolve_row: impl Fn(&str) -> Option<(RowKey, usize)>,
    ) -> Self {
        let resolved = event
            .anchor
            .as_ref()
            .and_then(|ep| resolve_row(&ep.key))
            .or_else(|| event.focus.as_ref().and_then(|ep| resolve_row(&ep.key)));
        let (row_key, display_row_index) = match resolved {
            Some((k, idx)) => (Some(k), Some(idx)),
            None => (None, None),
        };
        Self {
            text: event.text.clone(),
            start_utf16: event.start,
            anchor: event.anchor.clone(),
            focus: event.focus.clone(),
            bounds: event.bounds,
            page_bounds: event.page_bounds,
            dragging: event.dragging,
            row_key,
            display_row_index,
            frozen_from_live_event: false,
            frozen_origin: None,
            frozen_thread_id: None,
            frozen_spans: Vec::new(),
        }
    }

    /// Returns ordered `(start_offset_utf16, end_offset_utf16)` when both selection endpoints lie
    /// inside the same list row.
    pub fn intra_row_utf16_range(&self) -> Option<TextViewRange> {
        let anchor = self.anchor.as_ref()?;
        let focus = self.focus.as_ref()?;
        if anchor.key != focus.key {
            return None;
        }
        let start = anchor.offset.min(focus.offset);
        let end = anchor.offset.max(focus.offset);
        (end > start).then_some(TextViewRange::new(start, end))
    }
}

/// One plain-text UTF-16 selection span bound to an exact [`RowKey`] and its live `content_version`
/// (`P1-03`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionPlainSpan {
    pub row_key: RowKey,
    pub content_version: u64,
    pub start_utf16: u32,
    pub end_utf16: u32,
}

impl SelectionPlainSpan {
    fn encode_row_key(rk: &RowKey) -> serde_json::Value {
        let host_id = match &rk.origin {
            Origin::Local => None,
            Origin::Remote { host } => Some(host.as_str()),
        };
        serde_json::json!({
            "host_id": host_id,
            "thread": rk.thread,
            "item": rk.item,
        })
    }

    fn decode_row_key(val: &serde_json::Value) -> Option<RowKey> {
        let obj = val.as_object()?;
        let host_id = match obj.get("host_id") {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::String(s)) => Some(s.clone()),
            _ => return None,
        };
        let thread = obj.get("thread")?.as_str()?.to_owned();
        let item = obj.get("item")?.as_str()?.to_owned();
        if item.trim().is_empty() {
            return None;
        }
        Some(match host_id {
            Some(host) => RowKey::remote(host, thread, item),
            None => RowKey::local(thread, item),
        })
    }

    pub fn to_json_value(&self) -> serde_json::Value {
        serde_json::json!({
            "row_key": Self::encode_row_key(&self.row_key),
            "content_version": self.content_version,
            "start_utf16": self.start_utf16,
            "end_utf16": self.end_utf16,
        })
    }

    pub fn from_json_value(val: &serde_json::Value) -> Option<Self> {
        let obj = val.as_object()?;
        let row_key = Self::decode_row_key(obj.get("row_key")?)?;
        let content_version = obj.get("content_version")?.as_u64()?;
        let start_utf16 = u32::try_from(obj.get("start_utf16")?.as_u64()?).ok()?;
        let end_utf16 = u32::try_from(obj.get("end_utf16")?.as_u64()?).ok()?;
        (start_utf16 < end_utf16).then_some(Self {
            row_key,
            content_version,
            start_utf16,
            end_utf16,
        })
    }
}

/// Structured JSON payload passed from `207` (`transcript/stream.rs`) to `210`
/// (`message_extras/annotations.rs`) carrying the real [`RowKey`], `content_version`, UTF-16
/// endpoints, selected text, and multi-row/multi-span list so reverse mapping ALWAYS runs through
/// authoritative `SourceMap::source_ranges` without `find` or `0..len` guessing (`P1-03`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructuredAnnotationSelectionPayload {
    pub row_key: RowKey,
    pub content_version: u64,
    pub start_utf16: u32,
    pub end_utf16: u32,
    pub selected_text: String,
    pub spans: Vec<SelectionPlainSpan>,
}

impl StructuredAnnotationSelectionPayload {
    pub fn to_json_value(&self) -> serde_json::Value {
        let spans_json: Vec<serde_json::Value> = self
            .spans
            .iter()
            .map(SelectionPlainSpan::to_json_value)
            .collect();
        serde_json::json!({
            "row_key": SelectionPlainSpan::encode_row_key(&self.row_key),
            "content_version": self.content_version,
            "start_utf16": self.start_utf16,
            "end_utf16": self.end_utf16,
            "selected_text": self.selected_text,
            "spans": spans_json,
        })
    }

    pub fn from_json_value(val: &serde_json::Value) -> Option<Self> {
        let obj = val.as_object()?;
        let row_key = SelectionPlainSpan::decode_row_key(obj.get("row_key")?)?;
        let content_version = obj.get("content_version")?.as_u64()?;
        let start_utf16 = u32::try_from(obj.get("start_utf16")?.as_u64()?).ok()?;
        let end_utf16 = u32::try_from(obj.get("end_utf16")?.as_u64()?).ok()?;
        let selected_text = obj.get("selected_text")?.as_str()?.to_owned();
        if selected_text.trim().is_empty() || start_utf16 >= end_utf16 {
            return None;
        }
        let spans = match obj.get("spans") {
            None | Some(serde_json::Value::Null) => Vec::new(),
            Some(serde_json::Value::Array(arr)) => {
                let mut out = Vec::with_capacity(arr.len());
                for item in arr {
                    out.push(SelectionPlainSpan::from_json_value(item)?);
                }
                out
            }
            _ => return None,
        };
        Some(Self {
            row_key,
            content_version,
            start_utf16,
            end_utf16,
            selected_text,
            spans,
        })
    }

    pub fn encode(&self) -> Option<String> {
        serde_json::to_string(&self.to_json_value()).ok()
    }

    pub fn decode(raw: &str) -> Option<Self> {
        let val: serde_json::Value = serde_json::from_str(raw).ok()?;
        Self::from_json_value(&val)
    }
}

/// Snapshot of the transcript list's visible range and scroll geometry (`207 -> 210` & `R2-07`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TranscriptViewportSnapshot {
    /// First and last currently viewable display-row indices (`None` when zero rows visible).
    pub visible_display_rows: Option<(usize, usize)>,
    /// Underlying raw transcript `item_id`s painted inside the current visible display rows.
    pub visible_item_ids: Vec<String>,
    pub scroll_offset_y: f32,
    pub content_height: f32,
    pub viewport_height: f32,
    pub is_at_top: bool,
    pub is_at_bottom: bool,
}

impl TranscriptViewportSnapshot {
    pub fn has_visible_items(&self) -> bool {
        !self.visible_item_ids.is_empty()
    }
}

/// Cancellable reveal handle shared between `207` (list scroll + row protection) and `210`
/// (`MessageHostContext::reveal_request_id` / `reveal_cancelled`).
#[derive(Debug, Clone, PartialEq)]
pub struct RevealHandle {
    pub request_id: u64,
    pub row_key: RowKey,
    pub annotation_id: String,
    pub cancelled: Signal<bool>,
}

impl RevealHandle {
    pub fn is_cancelled(&self) -> bool {
        untracked(|| self.cancelled.try_get()).unwrap_or(true)
    }

    pub fn cancel(&self) {
        if untracked(|| self.cancelled.try_get()) == Some(false) {
            self.cancelled.set(true);
        }
    }
}

/// Resolves the effective display `(clean_body, annotations)` for a `UserMessage`.
pub fn resolve_display_user_message_annotations(
    content: &str,
    stored_annotations: &[DraftAnnotation],
) -> (String, Vec<DraftAnnotation>) {
    if !stored_annotations.is_empty() {
        return (content.to_string(), stored_annotations.to_vec());
    }
    (content.to_string(), Vec::new())
}

/// Resolves the 1-based numbered noted annotations preceding `assistant_item_id`, skipping pure
/// quote-only references (`WO-120A`).
pub fn resolve_numbered_assistant_annotations(
    transcript: &[TranscriptItem],
    assistant_item_id: &str,
) -> Vec<DraftAnnotation> {
    let Some(assistant_idx) = transcript
        .iter()
        .rposition(|item| item.id() == assistant_item_id)
    else {
        return Vec::new();
    };
    for item in transcript[..assistant_idx].iter().rev() {
        if let TranscriptItem::UserMessage {
            content,
            annotations,
            ..
        } = item
        {
            let (_, effective) = resolve_display_user_message_annotations(content, annotations);
            return effective
                .into_iter()
                .filter(|ann| !ann.is_quote_only())
                .collect();
        }
    }
    Vec::new()
}
