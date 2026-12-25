//! Markdown table detection, CJK-aware preferred track width estimation,
//! non-hijacking horizontal wheel decision, deterministic top-level block mapping, and
//! `TableScrollContext`-preserving inline table viewport customization
//! (`WO-210`, `WO-200 §5.1`, GPUI `table.rs` 1:1).

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use nsh_base::{ScrollbarMode, ScrollbarTheme, TableScrollContext};
use nsh_core::element::Scroll;
use nsh_core::prelude::*;

use crate::contracts::{LightboxOpenRequest, LightboxTargetKind, MessageHostContext};
use crate::theme::current_theme;

use super::extras_ui_font_px;

/// Parsed GFM table snapshot carried from a Markdown message into inline table headers
/// and fullscreen [`super::lightbox::TableLightboxState`].
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedTableBlock {
    /// Original GFM Markdown source for this table.
    pub markdown: SharedString,
    /// Tab-delimited plain-text representation (`\t` cells, `\n` rows).
    pub plain_text: SharedString,
    /// Header cell plain text.
    pub headers: Vec<String>,
    /// Body rows as plain text cells.
    pub rows: Vec<Vec<String>>,
    /// Number of columns across header and body rows.
    pub col_count: usize,
    /// Number of body rows (excluding header row).
    pub body_row_count: usize,
    /// Preferred minimum track width in DIP for inline conversation rendering.
    pub inline_preferred_width_px: f32,
    /// Preferred minimum track width in DIP for fullscreen lightbox rendering.
    pub fullscreen_preferred_width_px: f32,
    /// Optional UTF-8 byte span inside the parent Markdown document.
    pub span: Option<Range<usize>>,
    /// Deterministic 0-based top-level Markdown block index matching `TextView`'s `row.index`
    /// (`P1-4`: distinguishes `段落(0) + 表A(1) + 段落(2) + 表B(3)` accurately).
    pub block_index: Option<usize>,
}

impl ParsedTableBlock {
    /// Compact dimension label (e.g. `"6 列 · 14 行"`).
    pub fn dimensions_label(&self) -> String {
        format!("{} 列 · {} 行", self.col_count, self.body_row_count)
    }
}

/// Conservative check for whether a Markdown string may contain a GFM table.
pub fn text_may_contain_table(text: &str) -> bool {
    text.contains('|') && text.contains('\n')
}

/// Estimates visual single-line width (in DIP) of cell text at `font_px` with CJK awareness.
fn estimate_text_width_px(text: &str, font_px: f32) -> f32 {
    let mut units = 0.0_f32;
    for ch in text.chars() {
        units += if ch.is_ascii() {
            if ch.is_ascii_uppercase() || matches!(ch, 'm' | 'w' | 'M' | 'W' | '@' | '%' | '#') {
                0.68
            } else if ch == ' ' || matches!(ch, 'i' | 'l' | 'I' | '1' | '.' | ',' | ':' | ';') {
                0.42
            } else {
                0.58
            }
        } else {
            1.02
        };
    }
    units * font_px
}

/// Computes preferred table track width in DIP from column contents (1:1 GPUI `table.rs`).
pub fn estimate_table_preferred_width_px(
    headers: &[String],
    rows: &[Vec<String>],
    cell_font_px: f32,
    wrap_lines: f32,
    min_wrap_col_px: f32,
    max_col_px: f32,
) -> f32 {
    const CELL_PAD_X: f32 = 24.0;
    const CELL_BORDER_PX: f32 = 1.0;
    const TABLE_BORDER_PX: f32 = 2.0;
    const MIN_SHORT_COL_PX: f32 = 72.0;

    let col_count = headers
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(0));
    if col_count == 0 {
        return 0.0;
    }

    let safe_wrap = if wrap_lines.is_finite() && wrap_lines > 0.1 {
        wrap_lines
    } else {
        1.0
    };
    let mut total = TABLE_BORDER_PX;
    for col in 0..col_count {
        let mut max_text_px = headers
            .get(col)
            .map(|h| estimate_text_width_px(h.trim(), cell_font_px) * 1.06)
            .unwrap_or(0.0);
        for row in rows {
            if let Some(cell) = row.get(col) {
                let w = estimate_text_width_px(cell.trim(), cell_font_px);
                if w > max_text_px {
                    max_text_px = w;
                }
            }
        }
        let divider = if col + 1 < col_count {
            CELL_BORDER_PX
        } else {
            0.0
        };
        let content_w = (max_text_px + CELL_PAD_X + divider).max(MIN_SHORT_COL_PX);
        let col_w = if content_w <= min_wrap_col_px {
            content_w
        } else {
            (content_w / safe_wrap)
                .clamp(min_wrap_col_px, max_col_px)
                .min(content_w)
        };
        total += col_w.ceil();
    }
    total
}

/// Formats table header and body rows into tab-delimited plain text.
pub fn format_table_plain_text(headers: &[String], rows: &[Vec<String>]) -> String {
    let mut lines = Vec::with_capacity(rows.len() + 1);
    let header_line = headers
        .iter()
        .map(|cell| cell.trim().replace('\n', " "))
        .collect::<Vec<_>>()
        .join("\t");
    if !header_line.trim().is_empty() {
        lines.push(header_line);
    }
    for row in rows {
        let row_line = row
            .iter()
            .map(|cell| cell.trim().replace('\n', " "))
            .collect::<Vec<_>>()
            .join("\t");
        if !row_line.trim().is_empty() {
            lines.push(row_line);
        }
    }
    lines.join("\n")
}

fn is_gfm_table_delimiter_row(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() || !trimmed.contains('-') || !trimmed.contains('|') {
        return false;
    }
    let cells = split_gfm_table_cells(trimmed);
    if cells.is_empty() {
        return false;
    }
    cells.iter().all(|cell| {
        let c = cell.trim();
        !c.is_empty()
            && c.contains('-')
            && c.bytes().all(|b| matches!(b, b'-' | b':' | b' ' | b'\t'))
    })
}

fn split_gfm_table_cells(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let inner = trimmed
        .strip_prefix('|')
        .unwrap_or(trimmed)
        .strip_suffix('|')
        .unwrap_or(trimmed.strip_prefix('|').unwrap_or(trimmed));
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '|' {
            cells.push(current.trim().to_owned());
            current.clear();
        } else {
            current.push(ch);
        }
    }
    if escaped {
        current.push('\\');
    }
    cells.push(current.trim().to_owned());
    cells
}

fn strip_inline_md_for_width(cell: &str) -> String {
    cell.replace("**", "")
        .replace("__", "")
        .replace('`', "")
        .replace("~~", "")
        .trim()
        .to_owned()
}

fn is_atx_heading_line(trimmed: &str) -> bool {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    (1..=6).contains(&hashes)
        && (hashes == trimmed.len() || matches!(trimmed.as_bytes()[hashes], b' ' | b'\t'))
}

fn is_thematic_break_line(trimmed: &str) -> bool {
    let Some(&ch) = trimmed.as_bytes().first() else {
        return false;
    };
    if !matches!(ch, b'-' | b'_' | b'*') {
        return false;
    }
    let mut count = 0usize;
    for b in trimmed.bytes() {
        if b == ch {
            count += 1;
        } else if !matches!(b, b' ' | b'\t') {
            return false;
        }
    }
    count >= 3
}

fn is_list_marker_line(trimmed: &str) -> bool {
    let bytes = trimmed.as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    if matches!(first, b'-' | b'+' | b'*') {
        return bytes.len() == 1 || matches!(bytes[1], b' ' | b'\t');
    }
    let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    (1..=9).contains(&digits)
        && digits < bytes.len()
        && matches!(bytes[digits], b'.' | b')')
        && (digits + 1 == bytes.len() || matches!(bytes[digits + 1], b' ' | b'\t'))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TopLevelBlockKind {
    None,
    Paragraph,
    Blockquote,
    List,
}

/// Extracts GFM tables in document order from Markdown prose while skipping fenced code blocks
/// and recording each table's deterministic 0-based top-level Markdown `block_index` (`P1-4`).
pub fn extract_markdown_tables(markdown: &str) -> Vec<ParsedTableBlock> {
    if !text_may_contain_table(markdown) {
        return Vec::new();
    }

    let mut line_spans: Vec<(usize, usize)> = Vec::new();
    let mut start = 0usize;
    for (idx, ch) in markdown.char_indices() {
        if ch == '\n' {
            let end = if idx > start && markdown.as_bytes().get(idx - 1) == Some(&b'\r') {
                idx - 1
            } else {
                idx
            };
            line_spans.push((start, end));
            start = idx + 1;
        }
    }
    if start < markdown.len() {
        line_spans.push((start, markdown.len()));
    }

    let mut tables = Vec::new();
    let mut active_fence: Option<(u8, usize)> = None;
    let mut block_count = 0usize;
    let mut cur_kind = TopLevelBlockKind::None;
    let mut i = 0usize;

    while i < line_spans.len() {
        let (ls, le) = line_spans[i];
        let line = &markdown[ls..le];
        let trimmed = line.trim_start();

        if let Some((fch, flen)) = active_fence {
            let count = trimmed.bytes().take_while(|&b| b == fch).count();
            if count >= flen && trimmed[count..].trim().is_empty() {
                active_fence = None;
            }
            i += 1;
            continue;
        }

        if trimmed.is_empty() {
            cur_kind = TopLevelBlockKind::None;
            i += 1;
            continue;
        }

        // Fenced code block starts a distinct top-level block.
        if let Some(&first) = trimmed.as_bytes().first()
            && (first == b'`' || first == b'~')
        {
            let count = trimmed.bytes().take_while(|&b| b == first).count();
            if count >= 3 && (first == b'~' || !trimmed[count..].contains('`')) {
                block_count += 1;
                cur_kind = TopLevelBlockKind::None;
                active_fence = Some((first, count));
                i += 1;
                continue;
            }
        }

        // GFM table starts its own top-level block (even immediately following a paragraph).
        if i + 1 < line_spans.len() && line.contains('|') {
            let (ns, ne) = line_spans[i + 1];
            let next_line = &markdown[ns..ne];
            if is_gfm_table_delimiter_row(next_line) {
                let table_block_index = block_count;
                block_count += 1;
                cur_kind = TopLevelBlockKind::None;

                let headers: Vec<String> = split_gfm_table_cells(line)
                    .into_iter()
                    .map(|c| strip_inline_md_for_width(&c))
                    .collect();
                let mut rows: Vec<Vec<String>> = Vec::new();
                let mut end_idx = i + 1;
                let mut j = i + 2;
                while j < line_spans.len() {
                    let (rs, re) = line_spans[j];
                    let row_line = &markdown[rs..re];
                    if row_line.trim().is_empty() || !row_line.contains('|') {
                        break;
                    }
                    let row_cells: Vec<String> = split_gfm_table_cells(row_line)
                        .into_iter()
                        .map(|c| strip_inline_md_for_width(&c))
                        .collect();
                    rows.push(row_cells);
                    end_idx = j;
                    j += 1;
                }

                let col_count = headers
                    .len()
                    .max(rows.iter().map(Vec::len).max().unwrap_or(0));
                if col_count > 0 {
                    let span_start = ls;
                    let span_end = line_spans[end_idx].1;
                    let raw_md = &markdown[span_start..span_end];
                    let plain_text = format_table_plain_text(&headers, &rows);
                    let inline_w = estimate_table_preferred_width_px(
                        &headers, &rows, 15.0, 1.85, 148.0, 380.0,
                    );
                    let full_w = estimate_table_preferred_width_px(
                        &headers, &rows, 15.0, 1.30, 172.0, 560.0,
                    );
                    tables.push(ParsedTableBlock {
                        markdown: SharedString::from(raw_md.to_owned()),
                        plain_text: SharedString::from(plain_text),
                        body_row_count: rows.len(),
                        headers,
                        rows,
                        col_count,
                        inline_preferred_width_px: inline_w,
                        fullscreen_preferred_width_px: full_w,
                        span: Some(span_start..span_end),
                        block_index: Some(table_block_index),
                    });
                }
                i = end_idx + 1;
                continue;
            }
        }

        // Track non-table top-level blocks so `block_count` matches `TextView`'s `row.index`.
        if is_atx_heading_line(trimmed) || is_thematic_break_line(trimmed) {
            block_count += 1;
            cur_kind = TopLevelBlockKind::None;
        } else if trimmed.starts_with('>') {
            if cur_kind != TopLevelBlockKind::Blockquote {
                block_count += 1;
                cur_kind = TopLevelBlockKind::Blockquote;
            }
        } else if is_list_marker_line(trimmed) {
            if cur_kind != TopLevelBlockKind::List {
                block_count += 1;
                cur_kind = TopLevelBlockKind::List;
            }
        } else if cur_kind == TopLevelBlockKind::None {
            block_count += 1;
            cur_kind = TopLevelBlockKind::Paragraph;
        }
        i += 1;
    }

    tables
}

/// Pure routing decision for horizontal wheel / `Shift + wheel` events over an inline table
/// in NSH's positive-right / positive-down coordinate space (`WO-200 §5.1`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HorizontalWheelDecision {
    /// Do not consume; let the parent vertical transcript stream scroll normally.
    Pass,
    /// Scroll the horizontal table viewport to the clamped target `x` offset (in DIP).
    MoveTo(f32),
    /// Event was an explicit horizontal scroll or `Shift + wheel` over an overflowing table
    /// already at its edge; consume so it never triggers an accidental parent scroll.
    ConsumeEdge,
}

/// Evaluates the exact `WO-200 §5.1` horizontal-wheel contract in NSH coordinates (`0..=max_x`).
pub fn decide_table_horizontal_wheel(
    dx: f32,
    dy: f32,
    shift: bool,
    max_x: f32,
    current_x: f32,
) -> HorizontalWheelDecision {
    if !dx.is_finite()
        || !dy.is_finite()
        || !max_x.is_finite()
        || !current_x.is_finite()
        || max_x <= 0.5
    {
        return HorizontalWheelDecision::Pass;
    }

    let effective = if shift && dx.abs() < 0.01 && dy.abs() >= 0.01 {
        dy
    } else if dx.abs() >= 0.01 && dx.abs() >= dy.abs() {
        dx
    } else {
        return HorizontalWheelDecision::Pass;
    };

    let x = current_x.clamp(0.0, max_x);
    let next = (x + effective).clamp(0.0, max_x);
    if (next - x).abs() < 0.01 {
        HorizontalWheelDecision::ConsumeEdge
    } else {
        HorizontalWheelDecision::MoveTo(next)
    }
}

/// Builds the always-visible horizontal scrollbar theme for overflowing Markdown tables.
pub fn table_scrollbar_theme() -> ScrollbarTheme {
    let mut theme = ScrollbarTheme::default();
    theme.mode = ScrollbarMode::Always;
    theme.min_thumb_length = px(48.0);
    theme
}

/// Returns `true` when measured table content width overflows the viewport by `> 0.5 DIP`.
pub fn is_table_overflowing(content_width: Option<Points>, viewport_width: Option<Points>) -> bool {
    match (content_width, viewport_width) {
        (Some(cw), Some(vw)) => (cw.0 - vw.0) > 0.5,
        _ => false,
    }
}

/// Resolves the exact [`ParsedTableBlock`] for `TextView`'s `block_key` (`P1-4`):
/// 1. Reuses any previously cached `block_key -> table_idx` binding (zero drift across re-renders).
/// 2. For top-level numeric `block_key` (e.g. `"1"` or `"3"` from `row.index.to_string()`), matches
///    strictly by `ParsedTableBlock::block_index == Some(parsed_idx)` — NEVER by `tables.get(parsed_idx)`!
/// 3. For nested tables (composite keys like `"2-0"`), allocates the next unallocated table in
///    document order and caches the binding stably for all future re-renders.
pub fn resolve_table_for_block_key<'a>(
    tables: &'a [ParsedTableBlock],
    block_key: &str,
    cache: &mut HashMap<String, usize>,
) -> Option<&'a ParsedTableBlock> {
    if tables.is_empty() {
        return None;
    }
    if let Some(&cached_idx) = cache.get(block_key) {
        return tables.get(cached_idx);
    }

    if let Ok(top_level_idx) = block_key.parse::<usize>()
        && let Some(pos) = tables
            .iter()
            .position(|t| t.block_index == Some(top_level_idx))
    {
        cache.insert(block_key.to_owned(), pos);
        return tables.get(pos);
    }

    let next_unassigned = (0..tables.len())
        .find(|idx| !cache.values().any(|&used| used == *idx))
        .unwrap_or(0);
    cache.insert(block_key.to_owned(), next_unassigned);
    tables.get(next_unassigned)
}

/// Installs WO-210's table scroll viewport customizer on `host.annotations` (the exact same
/// `TextViewAnnotations` owned by `207`), strictly delegating `(scroll, ctx)` through
/// `host.table_viewport_wrap` so `TableScrollContext` (`block_key`, `content_width`,
/// `viewport_width`, `scroll_ref`) reaches `216`'s platform `horizontal_wheel` hook intact.
pub fn install_table_viewport_hook(
    host: &MessageHostContext,
    parsed_tables: Rc<Vec<ParsedTableBlock>>,
    on_open_table_lightbox: Rc<dyn Fn(ParsedTableBlock)>,
) {
    let wrap_fn = host.table_viewport_wrap;
    let open_lb = Rc::clone(&host.open_lightbox);
    let row_key = host.row_key.clone();
    let key_cache: Rc<RefCell<HashMap<String, usize>>> = Rc::new(RefCell::new(HashMap::new()));

    host.annotations
        .on_table_scroll(move |scroll: Scroll, ctx: TableScrollContext| {
            let content_w = ctx.content_width;
            let viewport_sig = ctx.viewport_width;
            let block_key = ctx.block_key.clone();

            // Apply visible scrollbar theme and pass `(scroll, ctx)` verbatim into `207`/`216`'s
            // context-preserving hook — NEVER add a redundant second horizontal Scroll wrapper.
            let configured_scroll = scroll.horizontal().scrollbar(table_scrollbar_theme());
            let wrapped_viewport = (wrap_fn)(configured_scroll, ctx);

            let matched = resolve_table_for_block_key(
                &parsed_tables,
                block_key.as_ref(),
                &mut key_cache.borrow_mut(),
            )
            .cloned();
            let Some(table_block) = matched else {
                return wrapped_viewport;
            };

            let dims_label = table_block.dimensions_label();
            let block_for_btn = table_block.clone();
            let open_table_cb = Rc::clone(&on_open_table_lightbox);
            let open_lb_cb = Rc::clone(&open_lb);
            let rk = row_key.clone();
            let src_id = block_key.to_string();
            let title_label = format!("表格全屏视图 · {dims_label}");
            let card_key = block_key.clone();

            let header = dynamic(move || {
                let theme = current_theme();
                let ui_font = px(extras_ui_font_px(&theme));
                let hover_bg = theme.hover;
                let vw = viewport_sig.get();
                let overflowing = is_table_overflowing(
                    content_w.or(Some(px(block_for_btn.inline_preferred_width_px))),
                    vw,
                );
                let tb_click = block_for_btn.clone();
                let open_t = Rc::clone(&open_table_cb);
                let open_l = Rc::clone(&open_lb_cb);
                let rk_click = rk.clone();
                let src_click = src_id.clone();
                let title_click = title_label.clone();

                view()
                    .test_id(&format!("table-header-{}", block_key))
                    .w_full()
                    .px(px(6.))
                    .py(px(4.))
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
                            .child(
                                text(SharedString::from(dims_label.clone()))
                                    .text_size(ui_font)
                                    .text_color(theme.text_muted),
                            )
                            .when(overflowing, |row| {
                                row.child(
                                    text("· Shift+滚轮或拖动滚动条横向查看")
                                        .text_size(ui_font)
                                        .text_color(theme.text_faint),
                                )
                            }),
                    )
                    .child(
                        view()
                            .test_id(&format!("btn-table-fullscreen-{}", block_key))
                            .px(px(10.))
                            .py(px(4.))
                            .rounded(theme.r_control)
                            .bg(theme.panel)
                            .border_1()
                            .border_color(theme.line)
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_press(move || {
                                open_t(tb_click.clone());
                                open_l(LightboxOpenRequest {
                                    row_key: rk_click.clone(),
                                    kind: LightboxTargetKind::Table,
                                    source_id: src_click.clone(),
                                    title: Some(title_click.clone()),
                                });
                            })
                            .child(
                                text("全屏查看")
                                    .text_size(ui_font)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text_muted),
                            ),
                    )
                    .into_element()
            });

            view()
                .test_id(&format!("msg-table-card-{}", card_key))
                .w_full()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(header)
                .child(wrapped_viewport)
                .into_element()
        });
}
