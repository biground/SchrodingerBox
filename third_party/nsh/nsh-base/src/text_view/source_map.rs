//! Bidirectional projection between display Markdown UTF-8 byte offsets and
//! [`super::Document::plain_text`] UTF-16 code-unit offsets.
//!
//! Each block keeps a shareable [`BlockMap`] whose [`Piece`]s store offsets
//! relative to [`BlockMap::source_base`] and [`BlockMap::plain_base`], so
//! incremental parses and edits reuse untouched blocks by updating only their
//! bases. Because footnote definitions can appear in a different order in the
//! Markdown source than in the rendered document (where footnotes follow first
//! reference), [`SourceMap`] keeps separate sorted indices for display order
//! and source order.

use std::{ops::Range, rc::Rc};

pub use nsh_core::Affinity;
use nsh_core::element::SharedString;

use super::search::TextViewRange;

/// How a mapped segment relates Markdown source bytes to plain-text UTF-16 code units.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MapKind {
    /// Source characters appear verbatim in plain text (character-for-character).
    Literal,
    /// Source syntax decodes to different plain text (HTML entities, backslash
    /// escapes, soft line breaks folded to spaces, or CRLF normalized to LF).
    Decoded,
    /// Markdown syntax or invisible markup present in source that emits no plain text.
    Hidden,
    /// Synthetic plain-text characters with no writable Markdown source span
    /// (block separators, table tabs, streaming repair closers).
    Synthetic,
    /// Opaque atomic object (formula, image alt, footnote reference, plugin/extension node)
    /// mapped as a single unit.
    Object,
}

/// A single mapping piece relating a Markdown source UTF-8 byte range to a
/// plain-text UTF-16 range, both relative to the owning [`BlockMap`]'s bases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    /// Half-open UTF-8 byte range relative to [`BlockMap::source_base`].
    pub src: Range<usize>,
    /// Half-open UTF-16 range relative to [`BlockMap::plain_base`].
    pub plain: Range<u32>,
    /// Mapping semantics of this piece.
    pub kind: MapKind,
}

/// Non-ASCII character boundary inside a [`MapKind::Literal`] piece of a [`BlockMap`],
/// stored relative to [`BlockMap::source_base`] and [`BlockMap::plain_base`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NonAsciiChar {
    pub(crate) rel_src: usize,
    pub(crate) rel_plain: u32,
    pub(crate) utf8_len: u8,
    pub(crate) utf16_len: u8,
}

/// Local source-to-plain mapping for a single rendered block (main block or
/// footnote child block).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockMap {
    /// Absolute UTF-8 byte base of this block in the display Markdown source.
    pub source_base: usize,
    /// Absolute UTF-16 code-unit base of this block in [`super::Document::plain_text`].
    pub plain_base: u32,
    /// Ordered pieces covering this block's plain text and local Markdown syntax.
    pub pieces: Rc<[Piece]>,
    /// Sorted non-ASCII character boundaries inside [`MapKind::Literal`] pieces.
    pub(crate) non_ascii: Rc<[NonAsciiChar]>,
    /// Total UTF-16 length of this block in `Document::plain_text`.
    pub(crate) plain_len: u32,
    /// Total UTF-8 byte span covered by this block relative to `source_base`.
    pub(crate) source_len: usize,
}

impl BlockMap {
    /// Creates a [`BlockMap`] directly from pieces (useful for tests and custom builders).
    ///
    /// For [`MapKind::Literal`] pieces containing non-ASCII text, prefer constructing
    /// via [`SourceMap`] parsing or providing the corresponding source text so exact
    /// UTF-8/UTF-16 character boundaries are recorded.
    pub fn new(source_base: usize, plain_base: u32, pieces: Rc<[Piece]>) -> Self {
        let plain_len = pieces.iter().map(|p| p.plain.end).max().unwrap_or(0);
        let source_len = pieces.iter().map(|p| p.src.end).max().unwrap_or(0);
        Self {
            source_base,
            plain_base,
            pieces,
            non_ascii: Rc::from([]),
            plain_len,
            source_len,
        }
    }

    /// Absolute UTF-8 byte end of this block's source span.
    pub fn source_end(&self) -> usize {
        self.source_base.saturating_add(self.source_len)
    }

    /// Absolute UTF-16 end of this block's plain-text span.
    pub fn plain_end(&self) -> u32 {
        self.plain_base.saturating_add(self.plain_len)
    }

    /// Returns a shallow clone with its [`Self::source_base`] shifted by `delta`.
    pub(crate) fn shifted_source(&self, delta: isize) -> Self {
        let mut copy = self.clone();
        copy.source_base = copy.source_base.saturating_add_signed(delta);
        copy
    }

    /// Returns a shallow clone with [`Self::plain_base`] set to `plain_base`.
    pub(crate) fn with_plain_base(&self, plain_base: u32) -> Self {
        let mut copy = self.clone();
        copy.plain_base = plain_base;
        copy
    }

    /// Converts a block-relative UTF-8 byte offset inside a [`MapKind::Literal`]
    /// piece to a block-relative UTF-16 offset. Returns `None` if `rel_src` falls
    /// strictly inside a multi-byte UTF-8 character.
    fn literal_src_to_plain(&self, piece: &Piece, rel_src: usize) -> Option<u32> {
        if rel_src <= piece.src.start {
            return Some(piece.plain.start);
        }
        if rel_src >= piece.src.end {
            return Some(piece.plain.end);
        }
        if piece.src.len() == (piece.plain.end - piece.plain.start) as usize {
            return Some(piece.plain.start + (rel_src - piece.src.start) as u32);
        }
        let entries = self.non_ascii.as_ref();
        let start_idx = entries.partition_point(|c| c.rel_src < piece.src.start);
        let slice = &entries[start_idx..];
        let idx = slice.partition_point(|c| c.rel_src < rel_src);
        if idx > 0 {
            let prev = slice[idx - 1];
            let prev_src_end = prev.rel_src + usize::from(prev.utf8_len);
            if rel_src < prev_src_end {
                // Strictly inside a multi-byte UTF-8 character: invalid byte boundary.
                return None;
            }
            if prev.rel_src >= piece.src.start && prev_src_end <= piece.src.end {
                let prev_plain_end = prev.rel_plain + u32::from(prev.utf16_len);
                return Some(prev_plain_end + (rel_src - prev_src_end) as u32);
            }
        }
        Some(piece.plain.start + (rel_src - piece.src.start) as u32)
    }

    /// Converts a block-relative UTF-16 offset inside a [`MapKind::Literal`] piece
    /// to a block-relative UTF-8 byte offset. When `rel_plain` falls inside a UTF-16
    /// surrogate pair, expands outward to the character's start for
    /// [`Affinity::Downstream`] or end for [`Affinity::Upstream`].
    fn literal_plain_to_src(&self, piece: &Piece, rel_plain: u32, side: Affinity) -> usize {
        if rel_plain <= piece.plain.start {
            return piece.src.start;
        }
        if rel_plain >= piece.plain.end {
            return piece.src.end;
        }
        if piece.src.len() == (piece.plain.end - piece.plain.start) as usize {
            return piece.src.start + (rel_plain - piece.plain.start) as usize;
        }
        let entries = self.non_ascii.as_ref();
        let start_idx = entries.partition_point(|c| c.rel_plain < piece.plain.start);
        let slice = &entries[start_idx..];
        let idx = slice.partition_point(|c| c.rel_plain < rel_plain);
        if idx > 0 {
            let prev = slice[idx - 1];
            let prev_plain_end = prev.rel_plain + u32::from(prev.utf16_len);
            if rel_plain < prev_plain_end {
                // Strictly inside a UTF-16 surrogate pair: expand to whole character.
                return match side {
                    Affinity::Downstream => prev.rel_src,
                    Affinity::Upstream => prev.rel_src + usize::from(prev.utf8_len),
                };
            }
            if prev.rel_plain >= piece.plain.start && prev_plain_end <= piece.plain.end {
                let prev_src_end = prev.rel_src + usize::from(prev.utf8_len);
                return prev_src_end + (rel_plain - prev_plain_end) as usize;
            }
        }
        piece.src.start + (rel_plain - piece.plain.start) as usize
    }
}

/// Sparse record of CRLF (`\r\n`) positions removed when normalizing display
/// Markdown (`D`) to `\n`-only parser input (`N_lf`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LineEndingMap {
    /// Sorted byte offsets in `N_lf` where each `\r\n` collapsed to `\n`.
    crlf_n_offsets: Vec<usize>,
}

impl LineEndingMap {
    /// Normalizes `raw` (`\r\n` and `\r` -> `\n`) while recording every `\r\n`
    /// collapse so offsets can be mapped back to `raw` exactly.
    pub(crate) fn normalize<'a>(raw: &'a str) -> (std::borrow::Cow<'a, str>, Self) {
        if !raw.contains('\r') {
            return (std::borrow::Cow::Borrowed(raw), Self::default());
        }
        let bytes = raw.as_bytes();
        let mut out = String::with_capacity(raw.len());
        let mut crlf_n_offsets = Vec::new();
        let mut i = 0;
        let mut copy_from = 0;
        while i < bytes.len() {
            if bytes[i] == b'\r' {
                out.push_str(&raw[copy_from..i]);
                if bytes.get(i + 1) == Some(&b'\n') {
                    crlf_n_offsets.push(out.len());
                    out.push('\n');
                    i += 2;
                } else {
                    out.push('\n');
                    i += 1;
                }
                copy_from = i;
            } else {
                i += 1;
            }
        }
        out.push_str(&raw[copy_from..]);
        (std::borrow::Cow::Owned(out), Self { crlf_n_offsets })
    }

    /// Returns `true` when `D` had no `\r\n` sequences (byte offsets match `N_lf`).
    pub(crate) fn is_identity(&self) -> bool {
        self.crlf_n_offsets.is_empty()
    }

    /// Maps an `N_lf` byte offset to its corresponding `D` byte offset.
    ///
    /// At a collapsed `\n` position `n`, `after_crlf == false` returns the `\r`
    /// byte offset (start of `\r\n`), and `after_crlf == true` returns the byte
    /// offset right after `\n`.
    pub(crate) fn n_to_d(&self, n: usize, after_crlf: bool) -> usize {
        if self.crlf_n_offsets.is_empty() {
            return n;
        }
        let count = if after_crlf {
            self.crlf_n_offsets.partition_point(|&pos| pos <= n)
        } else {
            self.crlf_n_offsets.partition_point(|&pos| pos < n)
        };
        n + count
    }

    /// Returns the slice of `N_lf` CRLF positions strictly inside `start..end`.
    fn crlfs_in(&self, range: Range<usize>) -> &[usize] {
        let a = self.crlf_n_offsets.partition_point(|&pos| pos < range.start);
        let b = self.crlf_n_offsets.partition_point(|&pos| pos < range.end);
        &self.crlf_n_offsets[a..b]
    }
}

/// Sparse record of edits performed by pre-parse rewrites (such as `latex::rewrite`),
/// mapping byte offsets from the rewritten text back to normalized `N_lf` source.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RewriteMap {
    /// Sorted disjoint replacements `(orig_range_in_n_lf, rewritten_range)`.
    edits: Vec<(Range<usize>, Range<usize>)>,
}

impl RewriteMap {
    /// Records one replacement of `orig` in `N_lf` with `rewritten` in the rewritten text.
    pub(crate) fn push(&mut self, orig: Range<usize>, rewritten: Range<usize>) {
        if orig == rewritten && self.edits.is_empty() {
            return;
        }
        self.edits.push((orig, rewritten));
    }

    /// Whether no rewrites shifted any offsets.
    pub(crate) fn is_identity(&self) -> bool {
        self.edits.is_empty()
    }

    /// Maps a byte range in the rewritten string back to `N_lf`.
    pub(crate) fn to_orig_range(&self, rewritten: Range<usize>) -> Range<usize> {
        if self.edits.is_empty() {
            return rewritten;
        }
        let start = self.to_orig(rewritten.start, false);
        let end = self.to_orig(rewritten.end, true);
        start..end.max(start)
    }

    /// Maps a single byte offset in the rewritten string back to `N_lf`.
    pub(crate) fn to_orig(&self, pos: usize, end: bool) -> usize {
        if self.edits.is_empty() {
            return pos;
        }
        let idx = self.edits.partition_point(|(_, r)| r.end <= pos);
        if let Some((orig, rew)) = self.edits.get(idx)
            && pos >= rew.start
            && pos < rew.end
        {
            return if end { orig.end } else { orig.start };
        }
        if idx == 0 {
            return pos;
        }
        let (prev_orig, prev_rew) = &self.edits[idx - 1];
        prev_orig.end + (pos - prev_rew.end)
    }

    /// Maps a single byte offset in `N_lf` (pre-rewrite) forward into the
    /// rewritten text's coordinate space (used to project streaming `valid_len`).
    pub(crate) fn to_rewritten(&self, orig_pos: usize) -> usize {
        if self.edits.is_empty() {
            return orig_pos;
        }
        let idx = self.edits.partition_point(|(orig, _)| orig.end <= orig_pos);
        if let Some((orig, rew)) = self.edits.get(idx)
            && orig_pos >= orig.start
            && orig_pos < orig.end
        {
            return rew.start;
        }
        if idx == 0 {
            return orig_pos;
        }
        let (prev_orig, prev_rew) = &self.edits[idx - 1];
        prev_rew.end + (orig_pos - prev_orig.end)
    }
}

/// Builder for one [`BlockMap`]'s relative pieces and non-ASCII character index.
pub(crate) struct BlockMapBuilder {
    source_base: usize,
    plain_cursor: u32,
    source_max: usize,
    pieces: Vec<Piece>,
    non_ascii: Vec<NonAsciiChar>,
}

impl BlockMapBuilder {
    /// Starts a new builder rooted at `source_base` in `N_lf`.
    pub(crate) fn new(source_base: usize) -> Self {
        Self {
            source_base,
            plain_cursor: 0,
            source_max: 0,
            pieces: Vec::new(),
            non_ascii: Vec::new(),
        }
    }

    /// Pushes a [`MapKind::Literal`] piece for verbatim text `text` at absolute `N_lf` range `src`.
    pub(crate) fn push_literal(&mut self, src: Range<usize>, text: &str) {
        if text.is_empty() {
            if src.start < src.end {
                self.push_hidden(src);
            }
            return;
        }
        let rel_src_start = src.start.saturating_sub(self.source_base);
        let rel_src_end = src.end.saturating_sub(self.source_base);
        let plain_start = self.plain_cursor;
        let u16_len = if text.is_ascii() {
            text.len() as u32
        } else {
            let mut u16_cursor = plain_start;
            for (byte_idx, ch) in text.char_indices() {
                let c_u8 = ch.len_utf8() as u8;
                let c_u16 = ch.len_utf16() as u8;
                if c_u8 > 1 {
                    self.non_ascii.push(NonAsciiChar {
                        rel_src: rel_src_start + byte_idx,
                        rel_plain: u16_cursor,
                        utf8_len: c_u8,
                        utf16_len: c_u16,
                    });
                }
                u16_cursor += u32::from(c_u16);
            }
            u16_cursor - plain_start
        };
        let plain_end = plain_start + u16_len;
        self.plain_cursor = plain_end;
        self.source_max = self.source_max.max(rel_src_end);
        // Coalesce adjacent contiguous Literal pieces when both src and plain touch.
        if let Some(last) = self.pieces.last_mut()
            && last.kind == MapKind::Literal
            && last.src.end == rel_src_start
            && last.plain.end == plain_start
        {
            last.src.end = rel_src_end;
            last.plain.end = plain_end;
            return;
        }
        self.pieces.push(Piece {
            src: rel_src_start..rel_src_end,
            plain: plain_start..plain_end,
            kind: MapKind::Literal,
        });
    }

    /// Pushes a [`MapKind::Decoded`] piece mapping absolute `src` to `u16_len` UTF-16 units.
    pub(crate) fn push_decoded(&mut self, src: Range<usize>, u16_len: u32) {
        if u16_len == 0 {
            self.push_hidden(src);
            return;
        }
        let rel_src_start = src.start.saturating_sub(self.source_base);
        let rel_src_end = src.end.saturating_sub(self.source_base);
        let plain_start = self.plain_cursor;
        let plain_end = plain_start + u16_len;
        self.plain_cursor = plain_end;
        self.source_max = self.source_max.max(rel_src_end);
        self.pieces.push(Piece {
            src: rel_src_start..rel_src_end,
            plain: plain_start..plain_end,
            kind: MapKind::Decoded,
        });
    }

    /// Pushes a [`MapKind::Object`] piece mapping absolute `src` to `u16_len` UTF-16 units.
    pub(crate) fn push_object(&mut self, src: Range<usize>, u16_len: u32) {
        if u16_len == 0 {
            self.push_hidden(src);
            return;
        }
        let rel_src_start = src.start.saturating_sub(self.source_base);
        let rel_src_end = src.end.saturating_sub(self.source_base);
        let plain_start = self.plain_cursor;
        let plain_end = plain_start + u16_len;
        self.plain_cursor = plain_end;
        self.source_max = self.source_max.max(rel_src_end);
        self.pieces.push(Piece {
            src: rel_src_start..rel_src_end,
            plain: plain_start..plain_end,
            kind: MapKind::Object,
        });
    }

    /// Pushes a [`MapKind::Hidden`] piece covering Markdown syntax `src` with zero plain length.
    pub(crate) fn push_hidden(&mut self, src: Range<usize>) {
        if src.start >= src.end {
            return;
        }
        let rel_src_start = src.start.saturating_sub(self.source_base);
        let rel_src_end = src.end.saturating_sub(self.source_base);
        let p = self.plain_cursor;
        self.source_max = self.source_max.max(rel_src_end);
        if let Some(last) = self.pieces.last_mut()
            && last.kind == MapKind::Hidden
            && last.src.end == rel_src_start
            && last.plain.start == p
        {
            last.src.end = rel_src_end;
            return;
        }
        self.pieces.push(Piece {
            src: rel_src_start..rel_src_end,
            plain: p..p,
            kind: MapKind::Hidden,
        });
    }

    /// Pushes a [`MapKind::Synthetic`] piece of `u16_len` UTF-16 units with no writable source.
    pub(crate) fn push_synthetic(&mut self, u16_len: u32) {
        if u16_len == 0 {
            return;
        }
        let plain_start = self.plain_cursor;
        let plain_end = plain_start + u16_len;
        self.plain_cursor = plain_end;
        if let Some(last) = self.pieces.last_mut()
            && last.kind == MapKind::Synthetic
            && last.plain.end == plain_start
        {
            last.plain.end = plain_end;
            return;
        }
        self.pieces.push(Piece {
            src: 0..0,
            plain: plain_start..plain_end,
            kind: MapKind::Synthetic,
        });
    }

    /// Ensures the finished [`BlockMap`]'s plain length matches `expected_plain_len`.
    pub(crate) fn finish(mut self, expected_plain_len: u32, fallback_src: Range<usize>) -> BlockMap {
        if self.plain_cursor != expected_plain_len {
            if self.pieces.is_empty() && expected_plain_len > 0 && fallback_src.start < fallback_src.end {
                self.push_object(fallback_src, expected_plain_len);
            } else if self.plain_cursor < expected_plain_len {
                self.push_synthetic(expected_plain_len - self.plain_cursor);
            } else {
                // Trim trailing overflow cleanly to guarantee plain_len invariant.
                let mut rebuilt = BlockMapBuilder::new(self.source_base);
                if expected_plain_len > 0 {
                    if fallback_src.start < fallback_src.end {
                        rebuilt.push_object(fallback_src, expected_plain_len);
                    } else {
                        rebuilt.push_synthetic(expected_plain_len);
                    }
                }
                self = rebuilt;
            }
        }
        self.non_ascii.sort_unstable_by_key(|c| c.rel_src);
        BlockMap {
            source_base: self.source_base,
            plain_base: 0,
            pieces: self.pieces.into(),
            non_ascii: self.non_ascii.into(),
            plain_len: self.plain_cursor,
            source_len: self.source_max,
        }
    }
}

/// Applies `crlf` normalization offsets to a [`BlockMap`] built in `N_lf`,
/// producing exact UTF-8 byte offsets in the raw display Markdown `D`.
pub(crate) fn apply_line_endings(block: &BlockMap, crlf: &LineEndingMap) -> BlockMap {
    if crlf.is_identity() {
        return block.clone();
    }
    let d_base = crlf.n_to_d(block.source_base, false);
    let mut new_pieces = Vec::with_capacity(block.pieces.len());
    let mut new_non_ascii = Vec::with_capacity(block.non_ascii.len());
    let mut max_d_rel = 0usize;

    let map_non_ascii = |block: &BlockMap,
                         n_range: Range<usize>,
                         crlf: &LineEndingMap,
                         d_base: usize,
                         out: &mut Vec<NonAsciiChar>| {
        let start = block.non_ascii.partition_point(|c| {
            block.source_base + c.rel_src < n_range.start
        });
        for c in &block.non_ascii[start..] {
            let n_pos = block.source_base + c.rel_src;
            if n_pos >= n_range.end {
                break;
            }
            let d_pos = crlf.n_to_d(n_pos, false);
            out.push(NonAsciiChar {
                rel_src: d_pos - d_base,
                rel_plain: c.rel_plain,
                utf8_len: c.utf8_len,
                utf16_len: c.utf16_len,
            });
        }
    };

    for piece in block.pieces.iter() {
        if piece.kind == MapKind::Synthetic {
            new_pieces.push(piece.clone());
            continue;
        }
        let n_start = block.source_base + piece.src.start;
        let n_end = block.source_base + piece.src.end;
        let inner_crlfs = crlf.crlfs_in(n_start..n_end);
        if piece.kind != MapKind::Literal || inner_crlfs.is_empty() {
            let d_start = crlf.n_to_d(n_start, false) - d_base;
            let d_end = crlf.n_to_d(n_end, false) - d_base;
            max_d_rel = max_d_rel.max(d_end);
            if piece.kind == MapKind::Literal {
                map_non_ascii(block, n_start..n_end, crlf, d_base, &mut new_non_ascii);
            }
            new_pieces.push(Piece {
                src: d_start..d_end,
                plain: piece.plain.clone(),
                kind: piece.kind,
            });
            continue;
        }
        // A Literal piece containing one or more `\n` that came from `\r\n`:
        // split around each `\r\n` so every Literal piece stays 1:1 and every
        // `\r\n` becomes a Decoded piece (`2 bytes -> 1 UTF-16 unit`).
        let mut cur_n = n_start;
        let mut cur_plain = piece.plain.start;
        for &crlf_n in inner_crlfs {
            if crlf_n > cur_n {
                let p_at = block
                    .literal_src_to_plain(piece, crlf_n - block.source_base)
                    .unwrap_or(cur_plain);
                let d_a = crlf.n_to_d(cur_n, false) - d_base;
                let d_b = crlf.n_to_d(crlf_n, false) - d_base;
                max_d_rel = max_d_rel.max(d_b);
                map_non_ascii(block, cur_n..crlf_n, crlf, d_base, &mut new_non_ascii);
                new_pieces.push(Piece {
                    src: d_a..d_b,
                    plain: cur_plain..p_at,
                    kind: MapKind::Literal,
                });
                cur_plain = p_at;
            }
            // The `\r\n` itself: 2 bytes in D (`d_cr .. d_cr + 2`), 1 UTF-16 unit (`\n`).
            let d_cr = crlf.n_to_d(crlf_n, false) - d_base;
            let d_after = d_cr + 2;
            max_d_rel = max_d_rel.max(d_after);
            let p_next = (cur_plain + 1).min(piece.plain.end);
            new_pieces.push(Piece {
                src: d_cr..d_after,
                plain: cur_plain..p_next,
                kind: MapKind::Decoded,
            });
            cur_n = crlf_n + 1;
            cur_plain = p_next;
        }
        if cur_n < n_end {
            let d_a = crlf.n_to_d(cur_n, false) - d_base;
            let d_b = crlf.n_to_d(n_end, false) - d_base;
            max_d_rel = max_d_rel.max(d_b);
            map_non_ascii(block, cur_n..n_end, crlf, d_base, &mut new_non_ascii);
            new_pieces.push(Piece {
                src: d_a..d_b,
                plain: cur_plain..piece.plain.end,
                kind: MapKind::Literal,
            });
        }
    }

    BlockMap {
        source_base: d_base,
        plain_base: block.plain_base,
        pieces: new_pieces.into(),
        non_ascii: new_non_ascii.into(),
        plain_len: block.plain_len,
        source_len: max_d_rel,
    }
}

/// Applies a [`RewriteMap`] to a [`BlockMap`] built in rewritten coordinates,
/// mapping offsets back to `N_lf`.
pub(crate) fn apply_rewrite_map(block: &BlockMap, rewrite: &RewriteMap) -> BlockMap {
    if rewrite.is_identity() {
        return block.clone();
    }
    let orig_base = rewrite.to_orig(block.source_base, false);
    let mut pieces = Vec::with_capacity(block.pieces.len());
    let mut non_ascii = Vec::with_capacity(block.non_ascii.len());
    let mut max_rel = 0usize;
    for piece in block.pieces.iter() {
        if piece.kind == MapKind::Synthetic {
            pieces.push(piece.clone());
            continue;
        }
        let abs = (block.source_base + piece.src.start)..(block.source_base + piece.src.end);
        let mapped = rewrite.to_orig_range(abs.clone());
        let rel = mapped.start.saturating_sub(orig_base)..mapped.end.saturating_sub(orig_base);
        max_rel = max_rel.max(rel.end);
        let kind = if piece.kind == MapKind::Literal && rel.len() != piece.src.len() {
            MapKind::Decoded
        } else {
            piece.kind
        };
        if kind == MapKind::Literal {
            let idx = block
                .non_ascii
                .partition_point(|c| block.source_base + c.rel_src < abs.start);
            for c in &block.non_ascii[idx..] {
                let p = block.source_base + c.rel_src;
                if p >= abs.end {
                    break;
                }
                let orig_p = rewrite.to_orig(p, false);
                non_ascii.push(NonAsciiChar {
                    rel_src: orig_p.saturating_sub(orig_base),
                    rel_plain: c.rel_plain,
                    utf8_len: c.utf8_len,
                    utf16_len: c.utf16_len,
                });
            }
        }
        pieces.push(Piece {
            src: rel,
            plain: piece.plain.clone(),
            kind,
        });
    }
    BlockMap {
        source_base: orig_base,
        plain_base: block.plain_base,
        pieces: pieces.into(),
        non_ascii: non_ascii.into(),
        plain_len: block.plain_len,
        source_len: max_rel,
    }
}

/// Bidirectional source-to-plain coordinate index for a parsed Markdown document.
///
/// Maps between UTF-8 byte offsets in the display Markdown source (`D`) and
/// UTF-16 code-unit offsets in [`super::Document::plain_text`] (`P`).
#[derive(Debug, Clone)]
pub struct SourceMap {
    revision: u64,
    /// Blocks in display (`Document::plain_text`) order, monotonically ordered by `plain_base`.
    blocks: Vec<BlockMap>,
    /// Indices into `blocks` sorted by `(source_base, source_end)` for source-order queries.
    by_source: Vec<usize>,
    /// Total UTF-8 byte length of the display Markdown source.
    source_len: usize,
    /// Total UTF-16 code-unit length of `Document::plain_text`.
    plain_len: u32,
    /// Optional shared display Markdown source for exact UTF-8 character-boundary validation.
    source: Option<SharedString>,
}

impl SourceMap {
    /// Assembles a [`SourceMap`] from block maps in display order, assigning
    /// `plain_base` offsets matching [`super::Document::plain_text`] and applying
    /// `crlf` normalization offsets.
    pub(crate) fn assemble(
        revision: u64,
        raw_source: SharedString,
        n_lf_blocks: &[BlockMap],
        crlf: &LineEndingMap,
    ) -> Self {
        let mut blocks = Vec::with_capacity(n_lf_blocks.len());
        let mut cursor = 0u32;
        for b in n_lf_blocks {
            if cursor > 0 {
                cursor = cursor.saturating_add(2);
            }
            let with_plain = b.with_plain_base(cursor);
            cursor = cursor.saturating_add(b.plain_len);
            blocks.push(apply_line_endings(&with_plain, crlf));
        }
        let mut by_source: Vec<usize> = (0..blocks.len()).collect();
        by_source.sort_by_key(|&i| (blocks[i].source_base, blocks[i].source_end(), i));
        let source_len = raw_source.len();
        Self {
            revision,
            blocks,
            by_source,
            source_len,
            plain_len: cursor,
            source: Some(raw_source),
        }
    }

    /// Constructs a [`SourceMap`] from pre-built [`BlockMap`]s (primarily for tests).
    pub fn from_blocks(
        revision: u64,
        source_len: usize,
        plain_len: u32,
        blocks: Vec<BlockMap>,
    ) -> Self {
        let mut by_source: Vec<usize> = (0..blocks.len()).collect();
        by_source.sort_by_key(|&i| (blocks[i].source_base, blocks[i].source_end(), i));
        Self {
            revision,
            blocks,
            by_source,
            source_len,
            plain_len,
            source: None,
        }
    }

    /// The revision identifier associated with this map.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// The block maps in display (`Document::plain_text`) order.
    pub fn blocks(&self) -> &[BlockMap] {
        &self.blocks
    }

    /// Total UTF-8 byte length of the mapped display Markdown source.
    pub fn source_len(&self) -> usize {
        self.source_len
    }

    /// Total UTF-16 code-unit length of the mapped plain text.
    pub fn plain_len(&self) -> u32 {
        self.plain_len
    }

    /// Returns `true` if `byte` is within `0..=self.source_len` and on a valid UTF-8 boundary.
    fn is_valid_source_byte(&self, byte: usize) -> bool {
        if byte > self.source_len {
            return false;
        }
        if let Some(src) = &self.source {
            return src.is_char_boundary(byte);
        }
        true
    }

    /// Projects a display Markdown UTF-8 byte offset `byte` to a plain-text UTF-16 offset.
    ///
    /// Returns `None` if `byte` is out of bounds, not on a valid UTF-8 character
    /// boundary, or the document has no visible plain text near `byte`.
    /// When `byte` falls inside a [`MapKind::Decoded`] or [`MapKind::Object`] piece
    /// (such as an HTML entity or CRLF), [`Affinity::Downstream`] resolves to the
    /// piece's plain start and [`Affinity::Upstream`] to its plain end.
    pub fn plain_at(&self, byte: usize, side: Affinity) -> Option<u32> {
        if !self.is_valid_source_byte(byte) {
            return None;
        }
        if self.blocks.is_empty() {
            return None;
        }
        // Locate candidate block(s) in source order.
        let pos = self
            .by_source
            .partition_point(|&i| self.blocks[i].source_end() <= byte);
        let mut inside_pos = false;
        if let Some(&idx) = self.by_source.get(pos) {
            let block = &self.blocks[idx];
            if byte >= block.source_base && byte <= block.source_end() {
                inside_pos = true;
                if let Some(p) = self.plain_at_in_block(block, byte, side) {
                    return Some(p);
                }
                // `byte` lies in leading or trailing Hidden syntax of `block`
                // with no visible piece in `side`'s direction inside `block`:
                // clamp to this block's own visible boundary rather than jumping
                // backward to the start of `block` on trailing syntax.
                match side {
                    Affinity::Downstream => {
                        if let Some(p) = last_visible_plain(block) {
                            return Some(p);
                        }
                    }
                    Affinity::Upstream => {
                        if let Some(p) = first_visible_plain(block) {
                            return Some(p);
                        }
                    }
                }
            }
        }
        // Check adjacent blocks when `byte` sits on a boundary or in inter-block markup.
        match side {
            Affinity::Downstream => {
                let start = if inside_pos {
                    (pos + 1).min(self.by_source.len())
                } else {
                    pos
                };
                for &idx in &self.by_source[start..] {
                    let block = &self.blocks[idx];
                    if let Some(p) = first_visible_plain(block) {
                        return Some(p);
                    }
                }
                // Trailing whitespace / EOF after the last block: resolve to the last visible plain offset.
                for &idx in self.by_source[..pos].iter().rev() {
                    let block = &self.blocks[idx];
                    if let Some(p) = last_visible_plain(block) {
                        return Some(p);
                    }
                }
                None
            }
            Affinity::Upstream => {
                for &idx in self.by_source[..pos].iter().rev() {
                    let block = &self.blocks[idx];
                    if let Some(p) = last_visible_plain(block) {
                        return Some(p);
                    }
                }
                let start = if inside_pos {
                    (pos + 1).min(self.by_source.len())
                } else {
                    pos
                };
                for &idx in &self.by_source[start..] {
                    let block = &self.blocks[idx];
                    if byte == block.source_base
                        && let Some(p) = first_visible_plain(block)
                    {
                        return Some(p);
                    }
                }
                None
            }
        }
    }

    fn plain_at_in_block(&self, block: &BlockMap, byte: usize, side: Affinity) -> Option<u32> {
        let rel = byte.checked_sub(block.source_base)?;
        // First check visible pieces (`Literal`, `Decoded`, `Object`) that directly contain `rel`.
        for piece in block.pieces.iter() {
            if !is_visible_source_piece(piece) {
                continue;
            }
            if rel > piece.src.start && rel < piece.src.end {
                return match piece.kind {
                    MapKind::Literal => block
                        .literal_src_to_plain(piece, rel)
                        .map(|p| block.plain_base + p),
                    MapKind::Decoded | MapKind::Object => Some(match side {
                        Affinity::Downstream => block.plain_base + piece.plain.start,
                        Affinity::Upstream => block.plain_base + piece.plain.end,
                    }),
                    MapKind::Hidden | MapKind::Synthetic => None,
                };
            }
            if rel == piece.src.start && side == Affinity::Downstream {
                return Some(block.plain_base + piece.plain.start);
            }
            if rel == piece.src.end && side == Affinity::Upstream {
                return Some(block.plain_base + piece.plain.end);
            }
        }
        // Check exact endpoints with opposite affinity (e.g. start of block with Upstream).
        for piece in block.pieces.iter() {
            if !is_visible_source_piece(piece) {
                continue;
            }
            if rel == piece.src.start {
                return Some(block.plain_base + piece.plain.start);
            }
            if rel == piece.src.end {
                return Some(block.plain_base + piece.plain.end);
            }
        }
        // `rel` fell inside Hidden syntax inside this block: snap inward to nearest visible boundary.
        match side {
            Affinity::Downstream => block
                .pieces
                .iter()
                .filter(|p| is_visible_source_piece(p) && p.src.start >= rel)
                .map(|p| block.plain_base + p.plain.start)
                .min(),
            Affinity::Upstream => block
                .pieces
                .iter()
                .filter(|p| is_visible_source_piece(p) && p.src.end <= rel)
                .map(|p| block.plain_base + p.plain.end)
                .max(),
        }
    }

    /// Projects a plain-text UTF-16 code-unit offset `unit` to a display Markdown
    /// UTF-8 byte offset.
    ///
    /// Returns `None` if `unit > self.plain_len` or if `unit` lies strictly inside
    /// synthetic text with no writable source anchor. When `unit` splits a UTF-16
    /// surrogate pair or lies inside a [`MapKind::Decoded`] / [`MapKind::Object`] piece,
    /// [`Affinity::Downstream`] resolves to the start byte and [`Affinity::Upstream`]
    /// resolves to the end byte.
    pub fn source_at(&self, unit: u32, side: Affinity) -> Option<usize> {
        if unit > self.plain_len || self.blocks.is_empty() {
            return None;
        }
        let pos = self.blocks.partition_point(|b| b.plain_end() <= unit);
        // Check block starting at or containing `unit`.
        if let Some(block) = self.blocks.get(pos) {
            if unit >= block.plain_base && unit <= block.plain_end() {
                if let Some(b) = self.source_at_in_block(block, unit, side) {
                    return Some(b);
                }
            }
        }
        // If `unit` equals the end of the previous block (`blocks[pos - 1]`).
        if pos > 0 {
            let prev = &self.blocks[pos - 1];
            if unit == prev.plain_end() {
                if let Some(b) = self.source_at_in_block(prev, unit, side) {
                    return Some(b);
                }
            }
        }
        None
    }

    fn source_at_in_block(&self, block: &BlockMap, unit: u32, side: Affinity) -> Option<usize> {
        let rel = unit.checked_sub(block.plain_base)?;
        for piece in block.pieces.iter() {
            if !is_visible_source_piece(piece) {
                continue;
            }
            if rel > piece.plain.start && rel < piece.plain.end {
                return Some(match piece.kind {
                    MapKind::Literal => {
                        block.source_base + block.literal_plain_to_src(piece, rel, side)
                    }
                    MapKind::Decoded | MapKind::Object => match side {
                        Affinity::Downstream => block.source_base + piece.src.start,
                        Affinity::Upstream => block.source_base + piece.src.end,
                    },
                    MapKind::Hidden | MapKind::Synthetic => unreachable!(),
                });
            }
            if rel == piece.plain.start && side == Affinity::Downstream {
                return Some(block.source_base + piece.src.start);
            }
            if rel == piece.plain.end && side == Affinity::Upstream {
                return Some(block.source_base + piece.src.end);
            }
        }
        // Exact boundary with opposite affinity.
        for piece in block.pieces.iter() {
            if !is_visible_source_piece(piece) {
                continue;
            }
            if rel == piece.plain.start {
                return Some(block.source_base + piece.src.start);
            }
            if rel == piece.plain.end {
                return Some(block.source_base + piece.src.end);
            }
        }
        None
    }

    /// Projects a half-open display Markdown UTF-8 byte range `src` to one or more
    /// half-open plain-text UTF-16 ranges in display order.
    ///
    /// Purely hidden ranges (such as `**` delimiters or link definitions), empty
    /// ranges, out-of-bounds ranges, and ranges with invalid UTF-8 boundaries return
    /// an empty `Vec`. Ranges that land inside an entity, escape, CRLF, or atomic
    /// object expand outward to the whole piece.
    pub fn plain_ranges(&self, src: Range<usize>) -> Vec<TextViewRange> {
        if src.start >= src.end
            || !self.is_valid_source_byte(src.start)
            || !self.is_valid_source_byte(src.end)
        {
            return Vec::new();
        }
        let mut raw_hits: Vec<TextViewRange> = Vec::new();
        let start_idx = self
            .by_source
            .partition_point(|&i| self.blocks[i].source_end() <= src.start);
        for &idx in &self.by_source[start_idx..] {
            let block = &self.blocks[idx];
            if block.source_base >= src.end {
                break;
            }
            for piece in block.pieces.iter() {
                if !is_visible_source_piece(piece) {
                    continue;
                }
                let p_src_start = block.source_base + piece.src.start;
                let p_src_end = block.source_base + piece.src.end;
                let ov_start = src.start.max(p_src_start);
                let ov_end = src.end.min(p_src_end);
                if ov_start >= ov_end {
                    continue;
                }
                let (pl_a, pl_b) = match piece.kind {
                    MapKind::Literal => {
                        let Some(a) =
                            block.literal_src_to_plain(piece, ov_start - block.source_base)
                        else {
                            continue;
                        };
                        let Some(b) = block.literal_src_to_plain(piece, ov_end - block.source_base)
                        else {
                            continue;
                        };
                        (block.plain_base + a, block.plain_base + b)
                    }
                    MapKind::Decoded | MapKind::Object => (
                        block.plain_base + piece.plain.start,
                        block.plain_base + piece.plain.end,
                    ),
                    MapKind::Hidden | MapKind::Synthetic => continue,
                };
                if pl_a < pl_b {
                    raw_hits.push(TextViewRange::new(pl_a, pl_b));
                }
            }
        }
        if raw_hits.is_empty() {
            return raw_hits;
        }
        raw_hits.sort_unstable_by_key(|r| (r.start, r.end));
        // Merge overlapping/adjacent ranges, and merge across synthetic-only gaps
        // (such as block `\n\n` or table `\t`) when no visible plain piece lies between them.
        let mut merged: Vec<TextViewRange> = Vec::with_capacity(raw_hits.len());
        for r in raw_hits {
            if let Some(last) = merged.last_mut()
                && (r.start <= last.end || !self.has_visible_plain_between(last.end, r.start))
            {
                last.end = last.end.max(r.end);
            } else {
                merged.push(r);
            }
        }
        merged
    }

    /// Projects a half-open plain-text UTF-16 range `plain` to one or more half-open
    /// display Markdown UTF-8 byte ranges in display order.
    ///
    /// Purely synthetic ranges (such as inter-block `\n\n` separators), empty ranges,
    /// and out-of-bounds ranges return an empty `Vec`. Outer Markdown syntax (such as
    /// `**` around `**word**`) is never swallowed at the endpoints, while internal
    /// syntax between contiguous visible pieces is included. Non-contiguous source
    /// order (e.g. reordered footnotes) yields multiple segments.
    pub fn source_ranges(&self, plain: TextViewRange) -> Vec<Range<usize>> {
        if plain.start >= plain.end || plain.end > self.plain_len {
            return Vec::new();
        }
        let mut raw_hits: Vec<Range<usize>> = Vec::new();
        let start_idx = self
            .blocks
            .partition_point(|b| b.plain_end() <= plain.start);
        for block in &self.blocks[start_idx..] {
            if block.plain_base >= plain.end {
                break;
            }
            for piece in block.pieces.iter() {
                if !is_visible_source_piece(piece) {
                    continue;
                }
                let p_plain_start = block.plain_base + piece.plain.start;
                let p_plain_end = block.plain_base + piece.plain.end;
                let ov_start = plain.start.max(p_plain_start);
                let ov_end = plain.end.min(p_plain_end);
                if ov_start >= ov_end {
                    continue;
                }
                let (s_a, s_b) = match piece.kind {
                    MapKind::Literal => (
                        block.source_base
                            + block.literal_plain_to_src(
                                piece,
                                ov_start - block.plain_base,
                                Affinity::Downstream,
                            ),
                        block.source_base
                            + block.literal_plain_to_src(
                                piece,
                                ov_end - block.plain_base,
                                Affinity::Upstream,
                            ),
                    ),
                    MapKind::Decoded | MapKind::Object => (
                        block.source_base + piece.src.start,
                        block.source_base + piece.src.end,
                    ),
                    MapKind::Hidden | MapKind::Synthetic => continue,
                };
                if s_a < s_b {
                    raw_hits.push(s_a..s_b);
                }
            }
        }
        if raw_hits.is_empty() {
            return raw_hits;
        }
        // Merge consecutive display-order source segments only when monotonically
        // non-decreasing in source order and separated by zero visible pieces in source.
        let mut merged: Vec<Range<usize>> = Vec::with_capacity(raw_hits.len());
        for seg in raw_hits {
            if let Some(last) = merged.last_mut()
                && seg.start >= last.start
                && (seg.start <= last.end || !self.has_visible_source_between(last.end, seg.start))
            {
                last.end = last.end.max(seg.end);
            } else {
                merged.push(seg);
            }
        }
        merged
    }

    /// Returns `true` if any visible source-backed piece overlaps `from..to` in plain text.
    fn has_visible_plain_between(&self, from: u32, to: u32) -> bool {
        if from >= to {
            return false;
        }
        let start_idx = self.blocks.partition_point(|b| b.plain_end() <= from);
        for block in &self.blocks[start_idx..] {
            if block.plain_base >= to {
                break;
            }
            for piece in block.pieces.iter() {
                if !is_visible_source_piece(piece) {
                    continue;
                }
                let a = block.plain_base + piece.plain.start;
                let b = block.plain_base + piece.plain.end;
                if a < to && b > from {
                    return true;
                }
            }
        }
        false
    }

    /// Returns `true` if any visible source-backed piece overlaps `from..to` in display Markdown.
    fn has_visible_source_between(&self, from: usize, to: usize) -> bool {
        if from >= to {
            return false;
        }
        let start_idx = self
            .by_source
            .partition_point(|&i| self.blocks[i].source_end() <= from);
        for &idx in &self.by_source[start_idx..] {
            let block = &self.blocks[idx];
            if block.source_base >= to {
                break;
            }
            for piece in block.pieces.iter() {
                if !is_visible_source_piece(piece) {
                    continue;
                }
                let a = block.source_base + piece.src.start;
                let b = block.source_base + piece.src.end;
                if a < to && b > from {
                    return true;
                }
            }
        }
        false
    }
}

fn is_visible_source_piece(piece: &Piece) -> bool {
    matches!(piece.kind, MapKind::Literal | MapKind::Decoded | MapKind::Object)
        && piece.plain.start < piece.plain.end
        && piece.src.start < piece.src.end
}

fn first_visible_plain(block: &BlockMap) -> Option<u32> {
    block
        .pieces
        .iter()
        .find(|p| is_visible_source_piece(p))
        .map(|p| block.plain_base + p.plain.start)
}

fn last_visible_plain(block: &BlockMap) -> Option<u32> {
    block
        .pieces
        .iter()
        .rev()
        .find(|p| is_visible_source_piece(p))
        .map(|p| block.plain_base + p.plain.end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text_view::{MarkdownOptions, Parser, markdown::Incremental};

    fn parse_map(md: &str) -> (crate::text_view::Document, SourceMap) {
        Parser::new().markdown_with_source_map(md)
    }

    #[test]
    fn ascii_emoji_cjk_exact_boundaries_and_surrogate_expansion() {
        // "A😀中":
        // UTF-8 bytes:  A=[0..1), 😀=[1..5), 中=[5..8) -> boundaries [0, 1, 5, 8]
        // UTF-16 units: A=[0..1), 😀=[1..3), 中=[3..4) -> boundaries [0, 1, 3, 4]
        let md = "A😀中";
        let (doc, map) = parse_map(md);
        assert_eq!(doc.plain_text(), "A😀中");
        assert_eq!(map.source_len(), 8);
        assert_eq!(map.plain_len(), 4);

        let expected = [(0usize, 0u32), (1, 1), (5, 3), (8, 4)];
        for (b, u) in expected {
            assert_eq!(map.plain_at(b, Affinity::Downstream), Some(u), "byte {b}");
            assert_eq!(map.plain_at(b, Affinity::Upstream), Some(u), "byte {b}");
            assert_eq!(map.source_at(u, Affinity::Downstream), Some(b), "unit {u}");
            assert_eq!(map.source_at(u, Affinity::Upstream), Some(b), "unit {u}");
        }

        // Invalid UTF-8 interior bytes must be rejected.
        for bad in [2usize, 3, 4, 6, 7, 9, 100] {
            assert_eq!(map.plain_at(bad, Affinity::Downstream), None, "bad {bad}");
            assert_eq!(map.plain_at(bad, Affinity::Upstream), None, "bad {bad}");
        }
        assert!(map.plain_ranges(2..5).is_empty());
        assert!(map.plain_ranges(0..6).is_empty());
        assert!(map.plain_ranges(0..9).is_empty());

        // Mid-surrogate UTF-16 offset (unit 2 inside 😀=[1..3)) expands outward.
        assert_eq!(map.source_at(2, Affinity::Downstream), Some(1));
        assert_eq!(map.source_at(2, Affinity::Upstream), Some(5));
        assert_eq!(map.source_ranges(TextViewRange::new(2, 4)), vec![1..8]);
        assert_eq!(map.source_ranges(TextViewRange::new(0, 2)), vec![0..5]);

        // Out-of-bounds UTF-16 offset rejected.
        assert_eq!(map.source_at(5, Affinity::Downstream), None);
        assert!(map.source_ranges(TextViewRange::new(0, 5)).is_empty());
    }

    #[test]
    fn bold_cjk_maps_inner_text_without_swallowing_outer_markers() {
        // "**中**": **=[0..2), 中=[2..5), **=[5..7)
        let md = "**中**";
        let (doc, map) = parse_map(md);
        assert_eq!(doc.plain_text(), "中");
        assert_eq!(map.plain_ranges(2..5), vec![TextViewRange::new(0, 1)]);
        assert_eq!(map.source_ranges(TextViewRange::new(0, 1)), vec![2..5]);
        assert_eq!(&md[2..5], "中");
        // Purely hidden delimiter ranges yield no anchor.
        assert!(map.plain_ranges(0..2).is_empty());
        assert!(map.plain_ranges(5..7).is_empty());
        // Surrounding hidden markers trim inward to visible text.
        assert_eq!(map.plain_ranges(0..7), vec![TextViewRange::new(0, 1)]);
    }

    #[test]
    fn crlf_and_cr_normalization_preserve_exact_raw_bytes() {
        let md = "alpha\r\nbeta\rgamma\r\n\r\nsecond";
        let (doc, map) = parse_map(md);
        assert_eq!(doc.plain_text(), "alpha beta gamma\n\nsecond");

        let second_src = md.find("second").unwrap();
        let second_plain = doc.plain_text().find("second").unwrap() as u32;
        assert_eq!(
            map.plain_ranges(second_src..second_src + 6),
            vec![TextViewRange::new(second_plain, second_plain + 6)]
        );
        assert_eq!(
            map.source_ranges(TextViewRange::new(second_plain, second_plain + 6)),
            vec![second_src..second_src + 6]
        );

        // Code block with CRLF: byte between \r and \n expands to the full CRLF.
        let code_md = "```\r\na\r\nb\r\n```";
        let (code_doc, code_map) = parse_map(code_md);
        assert_eq!(code_doc.plain_text(), "a\nb");
        let a_off = code_md.find('a').unwrap();
        let b_off = code_md.find('b').unwrap();
        assert_eq!(code_map.source_ranges(TextViewRange::new(0, 1)), vec![a_off..a_off + 1]);
        assert_eq!(code_map.source_ranges(TextViewRange::new(1, 2)), vec![a_off + 1..b_off]);
        assert_eq!(code_map.source_ranges(TextViewRange::new(2, 3)), vec![b_off..b_off + 1]);
        // Byte inside \r\n (`a_off + 2`, right before `\n`) maps cleanly to the full `\r\n`.
        assert_eq!(code_map.plain_at(a_off + 2, Affinity::Downstream), Some(1));
        assert_eq!(code_map.plain_at(a_off + 2, Affinity::Upstream), Some(2));
    }

    #[test]
    fn escapes_entities_links_repeated_words_and_fenced_code() {
        let md = r#"foo \*bar\* &amp; foo [link](https://example.com)

```rust
let x = 1;
let y = 2;
```"#;
        let (doc, map) = parse_map(md);
        let plain = doc.plain_text();
        assert!(plain.starts_with("foo *bar* & foo link\n\nlet x = 1;\nlet y = 2;"));

        // Repeated word "foo": second occurrence maps to second source offset, never first!
        let second_foo_plain = plain.rfind("foo").unwrap() as u32;
        let second_foo_src = md.rfind("foo").unwrap();
        assert_eq!(
            map.source_ranges(TextViewRange::new(second_foo_plain, second_foo_plain + 3)),
            vec![second_foo_src..second_foo_src + 3]
        );

        // Escaped `*` maps to `\*`.
        let star_plain = plain.find('*').unwrap() as u32;
        let star_src = md.find(r"\*").unwrap();
        assert_eq!(
            map.source_ranges(TextViewRange::new(star_plain, star_plain + 1)),
            vec![star_src..star_src + 2]
        );

        // HTML entity `&amp;` maps to `&amp;` and interior byte expands to `&`.
        let amp_plain = plain.find('&').unwrap() as u32;
        let amp_src = md.find("&amp;").unwrap();
        assert_eq!(
            map.source_ranges(TextViewRange::new(amp_plain, amp_plain + 1)),
            vec![amp_src..amp_src + 5]
        );
        assert_eq!(
            map.plain_ranges(amp_src + 1..amp_src + 4),
            vec![TextViewRange::new(amp_plain, amp_plain + 1)]
        );

        // Link label maps to label bytes; URL bytes are hidden.
        let link_plain = plain.find("link").unwrap() as u32;
        let link_src = md.find("link").unwrap();
        let url_src = md.find("https://").unwrap();
        assert_eq!(
            map.source_ranges(TextViewRange::new(link_plain, link_plain + 4)),
            vec![link_src..link_src + 4]
        );
        assert!(map.plain_ranges(url_src..url_src + 19).is_empty());

        // Code block lines map to exact source bytes, excluding fences.
        let line2_plain = plain.find("let y = 2;").unwrap() as u32;
        let line2_src = md.find("let y = 2;").unwrap();
        assert_eq!(
            map.source_ranges(TextViewRange::new(line2_plain, line2_plain + 10)),
            vec![line2_src..line2_src + 10]
        );
    }

    #[test]
    fn tables_empty_blocks_and_reordered_footnotes() {
        let md = "Second[^b] then first[^a].\n\n---\n\n| h1 | h2 |\n|---|---|\n| c1 | c2 |\n\n[^a]: Alpha\n[^b]: Beta";
        let (doc, map) = parse_map(md);
        let plain = doc.plain_text();
        assert_eq!(map.plain_len(), super::super::search::units(&plain));

        // Table cell "c2" maps accurately, and synthetic tab/newline separator has no anchor.
        let c1_plain = plain.find("c1").unwrap() as u32;
        let c2_plain = plain.find("c2").unwrap() as u32;
        let c2_src = md.find("c2").unwrap();
        assert_eq!(
            map.source_ranges(TextViewRange::new(c2_plain, c2_plain + 2)),
            vec![c2_src..c2_src + 2]
        );
        // Synthetic `\t` between c1 and c2 yields empty source_ranges.
        assert!(map.source_ranges(TextViewRange::new(c1_plain + 2, c2_plain)).is_empty());

        // Footnotes are rendered in reference order: Beta ([^b]) before Alpha ([^a]),
        // opposite to their source order!
        let beta_plain = plain.find("Beta").unwrap() as u32;
        let alpha_plain = plain.find("Alpha").unwrap() as u32;
        assert!(beta_plain < alpha_plain);
        let beta_src = md.find("Beta").unwrap();
        let alpha_src = md.find("Alpha").unwrap();
        assert!(alpha_src < beta_src);

        assert_eq!(
            map.source_ranges(TextViewRange::new(beta_plain, beta_plain + 4)),
            vec![beta_src..beta_src + 4]
        );
        assert_eq!(
            map.source_ranges(TextViewRange::new(alpha_plain, alpha_plain + 5)),
            vec![alpha_src..alpha_src + 5]
        );
        // Spanning across reordered footnotes preserves two disjoint source segments!
        assert_eq!(
            map.source_ranges(TextViewRange::new(beta_plain, alpha_plain + 5)),
            vec![beta_src..beta_src + 4, alpha_src..alpha_src + 5]
        );
    }

    #[test]
    fn incremental_append_and_syntax_replacement_match_whole_parse() {
        let full = "First **bold** paragraph.\n\nSecond paragraph with 😀 and 中.\n\n- item one\n- item two\n\nLast line.";
        let parser = Parser::new();
        let mut inc = Incremental::default();
        let mut last_map = None;
        for (i, _) in full.char_indices() {
            if i == 0 {
                continue;
            }
            let prefix = SharedString::from(full[..i].to_owned());
            let (_, m) = inc.parse_with_map(&parser, &prefix, i as u64);
            last_map = Some(m);
        }
        let (inc_parsed, inc_map) =
            inc.parse_with_map(&parser, &SharedString::from(full), 999);
        let (whole_doc, whole_map) = parser.markdown_with_source_map(full);
        assert_eq!(inc_parsed.document().plain_text(), whole_doc.plain_text());
        assert_eq!(inc_map.plain_len(), whole_map.plain_len());
        assert!(last_map.is_some());

        // Verify every word maps identically between incremental and whole parse.
        let plain = whole_doc.plain_text();
        for needle in ["First", "bold", "😀", "中", "item one", "item two", "Last line."] {
            let p_start = super::super::search::units(&plain[..plain.find(needle).unwrap()]);
            let p_end = p_start + super::super::search::units(needle);
            let r = TextViewRange::new(p_start, p_end);
            assert_eq!(
                inc_map.source_ranges(r),
                whole_map.source_ranges(r),
                "needle `{needle}`"
            );
            let src_ranges = inc_map.source_ranges(r);
            assert_eq!(src_ranges.len(), 1);
            assert_eq!(&full[src_ranges[0].clone()], needle);
        }

        // Syntax-only edit (`**中**` -> `  __中__`) changes source offsets even if
        // Document blocks compare equal!
        let mut inc2 = Incremental::default();
        let (p1, m1) = inc2.parse_with_map(&parser, &SharedString::from("**中**"), 1);
        let (p2, m2) = inc2.parse_with_map(&parser, &SharedString::from("  __中__"), 2);
        assert_eq!(p1, p2);
        assert_eq!(m1.revision(), 1);
        assert_eq!(m2.revision(), 2);
        assert_eq!(m1.source_ranges(TextViewRange::new(0, 1)), vec![2..5]);
        assert_eq!(m2.source_ranges(TextViewRange::new(0, 1)), vec![4..7]);

        // Preserve line breaks option.
        let opts = MarkdownOptions {
            preserve_line_breaks: true,
            ..MarkdownOptions::default()
        };
        let (lb_doc, lb_map) = Parser::new()
            .options(opts)
            .markdown_with_source_map("line1\nline2");
        assert_eq!(lb_doc.plain_text(), "line1\nline2");
        assert_eq!(lb_map.source_ranges(TextViewRange::new(6, 11)), vec![6..11]);
    }

    #[test]
    fn latex_display_formula_expansion_preserves_subsequent_source_offsets() {
        // `\[x^2\]` (7 bytes) rewrites to `$$\nx^2\n$$` (9 bytes, +2 expansion).
        // `valid_len` must live in the rewritten coordinate space so `"After"`
        // is never truncated.
        let md = "\\[x^2\\]\n\nAfter";
        let parser = Parser::new();
        let (doc, map) = parser.markdown_with_source_map(md);
        let plain = doc.plain_text();
        assert_eq!(plain, "x^2\n\nAfter");

        let after_src = md.find("After").unwrap();
        let after_plain = plain.find("After").unwrap() as u32;
        assert_eq!(
            map.source_ranges(TextViewRange::new(after_plain, after_plain + 5)),
            vec![after_src..after_src + 5]
        );
        assert_eq!(
            map.plain_ranges(after_src..after_src + 5),
            vec![TextViewRange::new(after_plain, after_plain + 5)]
        );
        assert_eq!(&md[after_src..after_src + 5], "After");

        // Incremental append with `\[x^2\]` expansion must match whole parse exactly.
        let mut inc = Incremental::default();
        for (i, _) in md.char_indices() {
            if i == 0 {
                continue;
            }
            let _ = inc.parse_with_map(&parser, &SharedString::from(md[..i].to_owned()), i as u64);
        }
        let (inc_parsed, inc_map) = inc.parse_with_map(&parser, &SharedString::from(md), 99);
        assert_eq!(inc_parsed.document().plain_text(), plain);
        assert_eq!(
            inc_map.source_ranges(TextViewRange::new(after_plain, after_plain + 5)),
            vec![after_src..after_src + 5]
        );

        // Multi-segment container document with expanding `\[x^2\]` + footnote before and after.
        let ext_parser = Parser::new().extension(crate::text_view::MarkdownExtension::container(
            "note", "note",
        ));
        let multi = "\\[x^2\\]\n\n:::note\nInside[^1]\n:::\n\nAfter container.\n\n[^1]: Footnote body";
        let (mdoc, mmap) = ext_parser.markdown_with_source_map(multi);
        let mplain = mdoc.plain_text();
        for needle in ["Inside", "After container.", "Footnote body"] {
            let ns = multi.find(needle).unwrap();
            let np = super::super::search::units(&mplain[..mplain.find(needle).unwrap()]);
            let nl = super::super::search::units(needle);
            assert_eq!(
                mmap.source_ranges(TextViewRange::new(np, np + nl)),
                vec![ns..ns + needle.len()],
                "needle `{needle}`"
            );
        }
    }

    #[test]
    fn plain_at_trailing_hidden_syntax_and_trailing_newline_eof() {
        // "**中**": **=[0..2), 中=[2..5), **=[5..7)
        // Byte 6 is inside trailing `**`: Downstream must stay at 1 (not jump back to 0!).
        let (_, bold_map) = parse_map("**中**");
        assert_eq!(bold_map.plain_at(0, Affinity::Downstream), Some(0));
        assert_eq!(bold_map.plain_at(6, Affinity::Downstream), Some(1));
        assert_eq!(bold_map.plain_at(6, Affinity::Upstream), Some(1));
        assert_eq!(bold_map.plain_at(7, Affinity::Downstream), Some(1));
        assert_eq!(bold_map.plain_at(7, Affinity::Upstream), Some(1));

        // Trailing newline at EOF: `plain_at(source_len)` is symmetric with `source_at(plain_len)`.
        let md = "text\n";
        let (_, nl_map) = parse_map(md);
        assert_eq!(nl_map.plain_len(), 4);
        assert_eq!(nl_map.plain_at(md.len(), Affinity::Downstream), Some(4));
        assert_eq!(nl_map.plain_at(md.len(), Affinity::Upstream), Some(4));
        assert_eq!(nl_map.source_at(4, Affinity::Upstream), Some(4));
    }
}
