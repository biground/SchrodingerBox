//! Rust-only persistent range highlights, leaf text geometry registration,
//! pointer hit-testing, precise range reveal, and table scroll viewport hooks
//! for [`super::TextView`].
//!
//! [`TextViewAnnotations`] is provided via `provide_context` (one instance per
//! message / `TextView`), keeping closures, `usize`, and [`TextGeometry`]
//! strictly out of `#[methods] impl TextViewApi` and JS declaration macros.
//! When no [`TextViewAnnotations`] context is present, `TextView` takes its
//! unchanged zero-overhead baseline path.

use std::{
    cell::RefCell,
    cmp::Reverse,
    collections::{HashMap, HashSet},
    fmt,
    ops::Range,
    rc::Rc,
};

use nsh_core::{
    Affinity, TextGeometry, TextPosition,
    color::Hsla,
    geometry::{Bounds, Edges, Point, Points},
    prelude::*,
};

use super::{
    document::{Inline, inline_text},
    markdown::Parsed,
    search::{BlockSpan, BlockTarget, TextViewRange, block_starts, block_target_at, clip_range, custom_units, units},
    source_map::SourceMap,
};

/// A persistent annotation highlight over a UTF-16 range of a [`super::TextView`]'s plain text.
#[derive(Debug, Clone, PartialEq)]
pub struct RangeHighlight {
    /// Stable application identifier for this highlight (multiple spans may share an ID).
    pub id: SharedString,
    /// Half-open UTF-16 range in the document's plain text.
    pub range: TextViewRange,
    /// Relative layer priority; higher priority wins when ranges overlap.
    pub priority: u8,
    /// Base fill color.
    pub color: Hsla,
    /// Optional fill color override while hovered.
    pub hover: Option<Hsla>,
    /// Optional fill color override while active/focused.
    pub active: Option<Hsla>,
}

/// Information reported when the pointer hovers or presses a [`RangeHighlight`].
#[derive(Debug, Clone, PartialEq)]
pub struct HighlightHit {
    /// The winning (highest-precedence) highlight ID at the hit position.
    pub id: SharedString,
    /// All highlight IDs covering the hit position, ordered highest-to-lowest precedence.
    pub ids: Vec<SharedString>,
    /// Document plain-text UTF-16 offset at the hit position.
    pub offset: u32,
    /// Bounding rectangle of the hit highlight fragment in root/page coordinates.
    pub page_bounds: Bounds<Points>,
}

/// Resolved mounted leaf element and border-box local rectangle for a plain-text UTF-16 offset.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LeafAnchor {
    /// Mounted text element containing the offset.
    pub element: ElementRef,
    /// Caret or range rectangle in `element`'s border-box local coordinates (content inset applied).
    pub local: Bounds<Points>,
    /// Layout revision of the leaf when this anchor was computed.
    pub revision: u64,
}

/// Payload delivered to an optional host reveal callback registered via
/// [`TextViewAnnotations::on_reveal`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RevealTarget {
    /// Requested plain-text UTF-16 range.
    pub range: TextViewRange,
    /// Caller-assigned request identifier.
    pub request_id: u64,
    /// Resolved leaf anchor if a mounted text leaf covers `range`.
    pub anchor: Option<LeafAnchor>,
    /// Measured target rectangle (first line or union) in root/page coordinates, if available.
    pub page_bounds: Option<Bounds<Points>>,
    /// Enclosing horizontal table scroll container when the leaf lies inside a table.
    pub horizontal_scroll: Option<ElementRef>,
}

/// Metadata passed to a custom [`TableScrollHook`] when [`super::TextView`]
/// builds a Markdown table's horizontal [`Scroll`] viewport.
#[derive(Debug, Clone)]
pub struct TableScrollContext {
    /// Stable block key identifying the table within the [`super::TextView`].
    pub block_key: SharedString,
    /// Estimated minimum content width in points, when known.
    pub content_width: Option<Points>,
    /// Reactive signal reporting the latest measured viewport width in points.
    pub viewport_width: ReadSignal<Option<Points>>,
    /// Element ref attached to the table's horizontal [`Scroll`] element.
    pub scroll_ref: ElementRef,
}

type TableScrollFn = dyn Fn(Scroll, TableScrollContext) -> AnyElement;

/// Rust-only hook provided via `provide_context` (or registered via
/// [`TextViewAnnotations::on_table_scroll`]) to customize each Markdown table's
/// horizontal [`Scroll`] viewport without modifying `nsh-base`.
#[derive(Clone)]
pub struct TableScrollHook(Rc<TableScrollFn>);

impl TableScrollHook {
    /// Creates a new hook wrapping a table's horizontal [`Scroll`] element.
    pub fn new(wrap: impl Fn(Scroll, TableScrollContext) -> AnyElement + 'static) -> Self {
        Self(Rc::new(wrap))
    }

    /// Invokes the hook with `scroll` and `context`.
    pub(crate) fn wrap(&self, scroll: Scroll, context: TableScrollContext) -> AnyElement {
        (self.0)(scroll, context)
    }
}

impl fmt::Debug for TableScrollHook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TableScrollHook")
    }
}

/// A resolved non-overlapping highlight segment within a leaf's UTF-16 range.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ResolvedSegment {
    pub(crate) range: TextViewRange,
    pub(crate) id: SharedString,
    pub(crate) ids: Vec<SharedString>,
    pub(crate) color: Hsla,
}

/// A single painted highlight rectangle in a leaf's border-box local coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PaintRect {
    pub(crate) bounds: Bounds<Points>,
    pub(crate) color: Hsla,
}

#[derive(Debug, Clone, Copy)]
struct HitRect {
    bounds: Bounds<Points>,
    segment_index: usize,
}

/// Mapping between document plain-text UTF-16 offsets and a single mounted `Text`
/// element's local UTF-16 offsets (identity in the common plain/formatted text case;
/// piecewise when inline attachments or footnote references change local unit count).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LocalMap {
    /// Local offset equals `plain - leaf_plain.start`.
    Identity,
    /// Piecewise segments `(plain_rel_range, local_range, atomic)`.
    Pieces(Rc<[(Range<u32>, Range<u32>, bool)]>),
}

impl LocalMap {
    /// Builds a [`LocalMap`] and the list of interactive-child excluded plain ranges
    /// (links, images, footnote references) for a paragraph/heading/cell's inline content.
    pub(crate) fn from_inlines(
        inlines: &[Inline],
        plain_base: u32,
        terminal: bool,
        has_custom_math: bool,
        has_custom_image: bool,
        has_custom_renderer: bool,
    ) -> (Self, Rc<[TextViewRange]>) {
        struct Builder {
            plain: u32,
            local: u32,
            diverged: bool,
            pieces: Vec<(Range<u32>, Range<u32>, bool)>,
            excluded: Vec<TextViewRange>,
            plain_base: u32,
            terminal: bool,
            has_custom_math: bool,
            has_custom_image: bool,
            has_custom_renderer: bool,
        }

        impl Builder {
            fn push_1_to_1(&mut self, len: u32) {
                if len == 0 {
                    return;
                }
                let p = self.plain..(self.plain + len);
                let l = self.local..(self.local + len);
                self.plain += len;
                self.local += len;
                if let Some(last) = self.pieces.last_mut()
                    && !last.2
                    && last.0.end == p.start
                    && last.1.end == l.start
                {
                    last.0.end = p.end;
                    last.1.end = l.end;
                    return;
                }
                self.pieces.push((p, l, false));
            }

            fn push_atomic(&mut self, plain_len: u32, local_len: u32) {
                if plain_len != local_len {
                    self.diverged = true;
                }
                let p = self.plain..(self.plain + plain_len);
                let l = self.local..(self.local + local_len);
                self.plain += plain_len;
                self.local += local_len;
                self.pieces.push((p, l, true));
            }

            fn walk(&mut self, inlines: &[Inline]) {
                for inline in inlines {
                    match inline {
                        Inline::Text { text } | Inline::Keyboard { text } => {
                            self.push_1_to_1(units(text));
                        }
                        Inline::Code { code } => {
                            self.push_1_to_1(units(code));
                        }
                        Inline::Break => {
                            self.push_1_to_1(1);
                        }
                        Inline::Strong { content }
                        | Inline::Emphasis { content }
                        | Inline::Strikethrough { content }
                        | Inline::Underline { content }
                        | Inline::Highlight { content, .. }
                        | Inline::SearchMatch { content, .. }
                        | Inline::TextStyle { content, .. }
                        | Inline::Superscript { content }
                        | Inline::Subscript { content }
                        | Inline::Small { content } => self.walk(content),
                        Inline::Link { content, .. } => {
                            let start = self.plain_base + self.plain;
                            self.walk(content);
                            let end = self.plain_base + self.plain;
                            if start < end {
                                self.excluded.push(TextViewRange::new(start, end));
                            }
                        }
                        Inline::FootnoteReference { index, .. } => {
                            let plain_len = 3 + index.checked_ilog10().unwrap_or(0);
                            let local_len = if self.terminal {
                                plain_len
                            } else {
                                1 + index.checked_ilog10().unwrap_or(0)
                            };
                            let start = self.plain_base + self.plain;
                            self.excluded
                                .push(TextViewRange::new(start, start + plain_len));
                            self.push_atomic(plain_len, local_len);
                        }
                        Inline::Image(img) => {
                            let plain_len = units(&img.alt);
                            let start = self.plain_base + self.plain;
                            if plain_len > 0 {
                                self.excluded
                                    .push(TextViewRange::new(start, start + plain_len));
                            }
                            let loadable = {
                                let scheme = img
                                    .src
                                    .trim_start()
                                    .split_once(':')
                                    .map(|(s, _)| s);
                                !scheme.is_some_and(|s| {
                                    s.eq_ignore_ascii_case("cid")
                                        || s.eq_ignore_ascii_case("mid")
                                })
                            };
                            let local_len = if self.has_custom_image || loadable {
                                1
                            } else if img.alt.trim().is_empty() {
                                1
                            } else {
                                plain_len
                            };
                            self.push_atomic(plain_len, local_len);
                        }
                        Inline::Math { tex } => {
                            let plain_len = units(tex);
                            let local_len = if self.has_custom_math {
                                1
                            } else if self.terminal {
                                units(&super::tex_text::tex_text(tex))
                            } else {
                                plain_len
                            };
                            if local_len == plain_len {
                                self.push_1_to_1(plain_len);
                            } else {
                                self.push_atomic(plain_len, local_len);
                            }
                        }
                        Inline::Custom(node) => {
                            let plain_len = custom_units(node);
                            if self.has_custom_renderer {
                                self.push_atomic(plain_len, 1);
                            } else if !node.content.is_empty() {
                                self.walk(&node.content);
                            } else {
                                let mut s = String::new();
                                inline_text(std::slice::from_ref(inline), &mut s);
                                self.push_1_to_1(units(&s));
                            }
                        }
                    }
                }
            }
        }

        let mut b = Builder {
            plain: 0,
            local: 0,
            diverged: false,
            pieces: Vec::new(),
            excluded: Vec::new(),
            plain_base,
            terminal,
            has_custom_math,
            has_custom_image,
            has_custom_renderer,
        };
        b.walk(inlines);
        let map = if b.diverged {
            LocalMap::Pieces(b.pieces.into())
        } else {
            LocalMap::Identity
        };
        (map, b.excluded.into())
    }

    pub(crate) fn plain_to_local(&self, plain_offset: u32, leaf_plain: TextViewRange) -> u32 {
        let rel = plain_offset
            .saturating_sub(leaf_plain.start)
            .min(leaf_plain.end.saturating_sub(leaf_plain.start));
        match self {
            LocalMap::Identity => rel,
            LocalMap::Pieces(pieces) => {
                for (pr, lr, atomic) in pieces.iter() {
                    if rel <= pr.start {
                        return lr.start;
                    }
                    if rel < pr.end {
                        return if *atomic {
                            lr.start
                        } else {
                            lr.start + (rel - pr.start)
                        };
                    }
                    if rel == pr.end {
                        return lr.end;
                    }
                }
                pieces.last().map_or(rel, |(_, lr, _)| lr.end)
            }
        }
    }

    pub(crate) fn plain_range_to_local(
        &self,
        range: TextViewRange,
        leaf_plain: TextViewRange,
    ) -> Range<u32> {
        let Some(clipped) = clip_range(range, leaf_plain) else {
            return 0..0;
        };
        match self {
            LocalMap::Identity => {
                (clipped.start - leaf_plain.start)..(clipped.end - leaf_plain.start)
            }
            LocalMap::Pieces(pieces) => {
                let a = clipped.start - leaf_plain.start;
                let b = clipped.end - leaf_plain.start;
                let mut l_start = None;
                let mut l_end = 0u32;
                for (pr, lr, atomic) in pieces.iter() {
                    let ov_a = a.max(pr.start);
                    let ov_b = b.min(pr.end);
                    if ov_a >= ov_b {
                        continue;
                    }
                    let (la, lb) = if *atomic {
                        (lr.start, lr.end)
                    } else {
                        (lr.start + (ov_a - pr.start), lr.start + (ov_b - pr.start))
                    };
                    if l_start.is_none() {
                        l_start = Some(la);
                    }
                    l_end = l_end.max(lb);
                }
                match l_start {
                    Some(s) if s < l_end => s..l_end,
                    _ => 0..0,
                }
            }
        }
    }

    pub(crate) fn local_to_plain(&self, local_offset: u32, leaf_plain: TextViewRange) -> u32 {
        match self {
            LocalMap::Identity => (leaf_plain.start + local_offset).min(leaf_plain.end),
            LocalMap::Pieces(pieces) => {
                for (pr, lr, atomic) in pieces.iter() {
                    if local_offset <= lr.start {
                        return leaf_plain.start + pr.start;
                    }
                    if local_offset < lr.end {
                        return leaf_plain.start
                            + if *atomic {
                                pr.start
                            } else {
                                pr.start + (local_offset - lr.start)
                            };
                    }
                    if local_offset == lr.end {
                        return leaf_plain.start + pr.end;
                    }
                }
                leaf_plain.end
            }
        }
    }
}

/// Precedence tuple for highlight resolution: `active > hover > priority > stable id`.
fn highlight_rank<'a>(
    h: &'a RangeHighlight,
    active_id: Option<&str>,
    hover_id: Option<&str>,
) -> (bool, bool, u8, Reverse<&'a str>) {
    (
        active_id == Some(h.id.as_ref()),
        hover_id == Some(h.id.as_ref()),
        h.priority,
        Reverse(h.id.as_ref()),
    )
}

fn resolved_color(h: &RangeHighlight, active_id: Option<&str>, hover_id: Option<&str>) -> Hsla {
    if active_id == Some(h.id.as_ref()) {
        h.active.or(h.hover).unwrap_or(h.color)
    } else if hover_id == Some(h.id.as_ref()) {
        h.hover.unwrap_or(h.color)
    } else {
        h.color
    }
}

/// Buckets `highlights` across sorted `blocks` in `O(H log B + overlaps)` using
/// binary search per highlight, returning `block_index -> [highlight indices]`.
pub(crate) fn bucket_highlights_by_block(
    blocks: &[BlockSpan],
    highlights: &[RangeHighlight],
) -> HashMap<usize, Vec<usize>> {
    let mut buckets: HashMap<usize, Vec<usize>> = HashMap::new();
    if blocks.is_empty() || highlights.is_empty() {
        return buckets;
    }
    for (hi, h) in highlights.iter().enumerate() {
        if h.range.start >= h.range.end {
            continue;
        }
        let first = blocks.partition_point(|b| b.range.end <= h.range.start);
        for (bi, span) in blocks.iter().enumerate().skip(first) {
            if span.range.start >= h.range.end {
                break;
            }
            if clip_range(h.range, span.range).is_some() {
                buckets.entry(bi).or_default().push(hi);
            }
        }
    }
    buckets
}

/// Sweeps endpoints of `highlights` (indexed by `candidates`) intersecting `leaf_range`,
/// producing strictly non-overlapping [`ResolvedSegment`]s that preserve **all**
/// overlapping highlight IDs in precedence order (`active > hover > priority > stable id`).
pub(crate) fn sweep_leaf_segments(
    leaf_range: TextViewRange,
    highlights: &[RangeHighlight],
    candidates: &[usize],
    active_id: Option<&str>,
    hover_id: Option<&str>,
) -> Vec<ResolvedSegment> {
    if leaf_range.start >= leaf_range.end || candidates.is_empty() {
        return Vec::new();
    }
    let mut clipped: Vec<(u32, u32, usize)> = Vec::with_capacity(candidates.len());
    let mut points: Vec<u32> = Vec::with_capacity(candidates.len() * 2);
    for &idx in candidates {
        let Some(h) = highlights.get(idx) else {
            continue;
        };
        if let Some(c) = clip_range(h.range, leaf_range) {
            clipped.push((c.start, c.end, idx));
            points.push(c.start);
            points.push(c.end);
        }
    }
    if clipped.is_empty() {
        return Vec::new();
    }
    points.sort_unstable();
    points.dedup();

    let mut out: Vec<ResolvedSegment> = Vec::new();
    let mut covering: Vec<usize> = Vec::new();
    for win in points.windows(2) {
        let (a, b) = (win[0], win[1]);
        if a >= b {
            continue;
        }
        covering.clear();
        for &(s, e, idx) in &clipped {
            if s <= a && e >= b {
                covering.push(idx);
            }
        }
        if covering.is_empty() {
            continue;
        }
        covering.sort_by(|&i, &j| {
            highlight_rank(&highlights[j], active_id, hover_id)
                .cmp(&highlight_rank(&highlights[i], active_id, hover_id))
        });
        let winner = &highlights[covering[0]];
        let color = resolved_color(winner, active_id, hover_id);
        let mut ids: Vec<SharedString> = Vec::with_capacity(covering.len());
        for &idx in &covering {
            let id = &highlights[idx].id;
            if !ids.iter().any(|existing| existing == id) {
                ids.push(id.clone());
            }
        }
        let id = ids[0].clone();
        if let Some(last) = out.last_mut()
            && last.range.end == a
            && last.id == id
            && last.ids == ids
            && last.color == color
        {
            last.range.end = b;
        } else {
            out.push(ResolvedSegment {
                range: TextViewRange::new(a, b),
                id,
                ids,
                color,
            });
        }
    }
    out
}

/// A mounted text leaf registered with [`TextViewAnnotations`].
struct MountedLeaf {
    id: u64,
    plain: TextViewRange,
    local_map: LocalMap,
    excluded: Rc<[TextViewRange]>,
    element: Option<ElementRef>,
    horizontal_scroll: Option<ElementRef>,
    geometry: Option<TextGeometry>,
    inset: Edges<Points>,
    layout_revision: u64,
    segments: Vec<ResolvedSegment>,
    hit_rects: Vec<HitRect>,
    paint_rects: Vec<PaintRect>,
    paint_sig: Option<Signal<Vec<PaintRect>>>,
}

impl MountedLeaf {
    fn recompute_rects(&mut self) -> bool {
        self.hit_rects.clear();
        let mut next_paint = Vec::new();
        if let Some(geometry) = &self.geometry {
            let shift = Point::new(self.inset.left, self.inset.top);
            for (seg_idx, seg) in self.segments.iter().enumerate() {
                let local = self.local_map.plain_range_to_local(seg.range, self.plain);
                if local.start >= local.end {
                    continue;
                }
                for rect in geometry.range_rects(local) {
                    if rect.is_empty() {
                        continue;
                    }
                    let bounds = rect + shift;
                    self.hit_rects.push(HitRect {
                        bounds,
                        segment_index: seg_idx,
                    });
                    next_paint.push(PaintRect {
                        bounds,
                        color: seg.color,
                    });
                }
            }
        }
        if self.paint_rects != next_paint {
            self.paint_rects = next_paint;
            true
        } else {
            false
        }
    }

    fn hit_test_point(
        &self,
        local_pos: Point<Points>,
        page_pos: Point<Points>,
        respect_excluded: bool,
    ) -> Option<HighlightHit> {
        if self.hit_rects.is_empty() {
            return None;
        }
        // Fast reject: check cached highlight rects first before invoking text engine hit_test.
        let matching_rect = self
            .hit_rects
            .iter()
            .find(|hr| hr.bounds.contains(&local_pos))?;
        let page_origin = page_pos - local_pos;
        let content_pos = local_pos - Point::new(self.inset.left, self.inset.top);
        let offset = if let Some(geometry) = &self.geometry {
            let pos = geometry.hit_test(content_pos);
            self.local_map.local_to_plain(pos.offset, self.plain)
        } else {
            self.segments[matching_rect.segment_index].range.start
        };
        if respect_excluded
            && self
                .excluded
                .iter()
                .any(|ex| offset >= ex.start && offset < ex.end)
        {
            return None;
        }
        // Prefer the segment containing the hit-tested offset, falling back to the rect's segment.
        let seg = self
            .segments
            .iter()
            .find(|s| offset >= s.range.start && offset < s.range.end)
            .unwrap_or(&self.segments[matching_rect.segment_index]);
        Some(HighlightHit {
            id: seg.id.clone(),
            ids: seg.ids.clone(),
            offset: offset.clamp(seg.range.start, seg.range.end.saturating_sub(1).max(seg.range.start)),
            page_bounds: matching_rect.bounds + page_origin,
        })
    }

    fn caret_anchor(&self, unit: u32, affinity: Affinity) -> Option<LeafAnchor> {
        let element = self.element?;
        let geometry = self.geometry.as_ref()?;
        let local_offset = self.local_map.plain_to_local(unit, self.plain);
        let caret = geometry.caret_rect(TextPosition::new(local_offset, affinity))?;
        let shift = Point::new(self.inset.left, self.inset.top);
        Some(LeafAnchor {
            element,
            local: caret + shift,
            revision: self.layout_revision,
        })
    }

    fn range_anchor(&self, range: TextViewRange) -> Option<LeafAnchor> {
        let element = self.element?;
        let geometry = self.geometry.as_ref()?;
        let shift = Point::new(self.inset.left, self.inset.top);
        let local = self.local_map.plain_range_to_local(range, self.plain);
        if local.start < local.end {
            let rects = geometry.range_rects(local);
            if let Some(first) = rects.first().copied() {
                let mut union = first;
                for r in rects.iter().skip(1) {
                    union = union.union(r);
                }
                return Some(LeafAnchor {
                    element,
                    local: union + shift,
                    revision: self.layout_revision,
                });
            }
        }
        self.caret_anchor(range.start, Affinity::Downstream)
    }
}

#[derive(Debug, Clone)]
struct PressCandidate {
    leaf_id: u64,
    id: Option<SharedString>,
    start_page: Point<Points>,
    dragged: bool,
}

type HoverCallback = Rc<dyn Fn(Option<HighlightHit>)>;
type PressCallback = Rc<dyn Fn(HighlightHit)>;
type RevealCallback = Rc<dyn Fn(RevealTarget)>;

struct AnnotationsInner {
    highlight_revision: u64,
    highlights: Vec<RangeHighlight>,
    /// Index of highlights by ID for fast dirty-leaf lookup on hover/active changes.
    by_id: HashMap<SharedString, Vec<usize>>,
    active_id: Option<SharedString>,
    hover_id: Option<SharedString>,
    hover_leaf: Option<u64>,
    press_candidate: Option<PressCandidate>,
    selection_active: bool,
    selection_dragging: bool,
    on_hover: Option<HoverCallback>,
    on_press: Option<PressCallback>,
    on_reveal: Option<RevealCallback>,
    table_scroll_hook: Option<TableScrollHook>,
    source_map: Option<Rc<SourceMap>>,
    next_leaf_id: u64,
    leaves: Vec<MountedLeaf>,
    /// Last set of leaf IDs updated by a highlight/hover/active change (for diagnostics/tests).
    last_dirty_leaves: Vec<u64>,
    /// Current in-flight reveal request ID (used to cancel stale async reveals).
    active_reveal_id: u64,
    /// Optional fallback block-level reveal closure bound by `TextView` on mount.
    block_reveal: Option<Rc<dyn Fn(TextViewRange)>>,
}

impl Default for AnnotationsInner {
    fn default() -> Self {
        Self {
            highlight_revision: 0,
            highlights: Vec::new(),
            by_id: HashMap::new(),
            active_id: None,
            hover_id: None,
            hover_leaf: None,
            press_candidate: None,
            selection_active: false,
            selection_dragging: false,
            on_hover: None,
            on_press: None,
            on_reveal: None,
            table_scroll_hook: None,
            source_map: None,
            next_leaf_id: 1,
            leaves: Vec::new(),
            last_dirty_leaves: Vec::new(),
            active_reveal_id: 0,
            block_reveal: None,
        }
    }
}

/// Rust-only handle binding a [`super::TextView`] instance to persistent
/// [`RangeHighlight`]s, its bidirectional [`SourceMap`], mounted leaf text
/// geometry, pointer hover/press callbacks, precise range reveal, and table
/// scroll customization.
///
/// Provide one unique handle per message via `provide_context(TextViewAnnotations::new())`.
#[derive(Clone, Default)]
pub struct TextViewAnnotations {
    inner: Rc<RefCell<AnnotationsInner>>,
}

impl fmt::Debug for TextViewAnnotations {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let inner = self.inner.borrow();
        f.debug_struct("TextViewAnnotations")
            .field("highlight_revision", &inner.highlight_revision)
            .field("highlights", &inner.highlights.len())
            .field("active_id", &inner.active_id)
            .field("hover_id", &inner.hover_id)
            .field("mounted_leaves", &inner.leaves.len())
            .finish()
    }
}

impl TextViewAnnotations {
    /// Creates a new detached [`TextViewAnnotations`] handle.
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the active highlight set at `revision`. Passing an empty `ranges`
    /// vector clears all highlights.
    ///
    /// Only mounted leaves whose highlight segments actually change have their
    /// backdrop layer signals updated; Markdown parsing and text layout are never triggered.
    pub fn set_highlights(&self, revision: u64, ranges: Vec<RangeHighlight>) {
        let updates = {
            let mut inner = self.inner.borrow_mut();
            inner.highlight_revision = revision;
            inner.by_id.clear();
            for (idx, h) in ranges.iter().enumerate() {
                if h.range.start < h.range.end {
                    inner.by_id.entry(h.id.clone()).or_default().push(idx);
                }
            }
            // Clear hover if the hovered ID no longer exists in the new highlight set.
            if let Some(hid) = &inner.hover_id
                && !inner.by_id.contains_key(hid)
            {
                inner.hover_id = None;
                inner.hover_leaf = None;
            }
            inner.highlights = ranges;
            recompute_all_leaves(&mut inner)
        };
        flush_signal_updates(updates);
    }

    /// Sets or clears the active/focused highlight ID.
    ///
    /// Updates **only** the leaves intersecting the previous and/or new active
    /// highlight ID; zero Markdown parsing and zero text reflow occur.
    pub fn set_active(&self, id: Option<SharedString>) {
        let updates = {
            let mut inner = self.inner.borrow_mut();
            if inner.active_id == id {
                inner.last_dirty_leaves.clear();
                return;
            }
            let old = std::mem::replace(&mut inner.active_id, id.clone());
            recompute_leaves_for_ids(&mut inner, old.as_ref(), id.as_ref())
        };
        flush_signal_updates(updates);
    }

    /// Registers the hover callback, invoked only when the hovered highlight ID
    /// changes (`Some(hit)` on entering/switching a highlight, `None` on leaving).
    pub fn on_hover(&self, f: impl Fn(Option<HighlightHit>) + 'static) {
        self.inner.borrow_mut().on_hover = Some(Rc::new(f));
    }

    /// Registers the press callback, invoked once when the primary pointer presses
    /// and releases on the same highlight ID without dragging or creating a text selection.
    pub fn on_press(&self, f: impl Fn(HighlightHit) + 'static) {
        self.inner.borrow_mut().on_press = Some(Rc::new(f));
    }

    /// Registers an optional host callback for [`Self::reveal_precise`] (for example,
    /// to scroll a virtualized message `List` against a custom visible viewport inset).
    pub fn on_reveal(&self, f: impl Fn(RevealTarget) + 'static) {
        self.inner.borrow_mut().on_reveal = Some(Rc::new(f));
    }

    /// Registers a per-view [`TableScrollHook`] customizing Markdown tables'
    /// horizontal [`Scroll`] viewports.
    pub fn on_table_scroll(&self, f: impl Fn(Scroll, TableScrollContext) -> AnyElement + 'static) {
        self.inner.borrow_mut().table_scroll_hook = Some(TableScrollHook::new(f));
    }

    /// Returns the latest [`SourceMap`] built for the bound `TextView`'s Markdown
    /// document, or `None` for HTML, external `Document`, or unmounted views.
    pub fn source_map(&self) -> Option<Rc<SourceMap>> {
        self.inner.borrow().source_map.clone()
    }

    /// Resolves the mounted text leaf and border-box local caret rectangle for
    /// plain-text UTF-16 `unit` and `affinity` using real platform [`TextGeometry`].
    pub fn bounds_for_offset(&self, unit: u32, affinity: Affinity) -> Option<LeafAnchor> {
        let inner = self.inner.borrow();
        let leaf = find_leaf_for_offset(&inner.leaves, unit, affinity)?;
        leaf.caret_anchor(unit, affinity)
    }

    /// Asynchronously measures the caret rectangle at plain-text UTF-16 `unit`
    /// and `affinity` in root/page coordinates.
    ///
    /// Returns `None` if no mounted leaf covers `unit`, if layout geometry is not
    /// ready, or if the leaf unmounted or re-laid out while measurement was in flight.
    pub async fn page_bounds_for_offset(
        &self,
        unit: u32,
        affinity: Affinity,
    ) -> Option<Bounds<Points>> {
        let anchor = self.bounds_for_offset(unit, affinity)?;
        let measurement = anchor.element.measure().await?;
        let current = self.bounds_for_offset(unit, affinity)?;
        if current.element != anchor.element || current.revision != anchor.revision {
            return None;
        }
        Some(Bounds::new(
            measurement.page + current.local.origin,
            current.local.size,
        ))
    }

    /// Asynchronously measures the bounding rectangle covering `range` (within its
    /// starting mounted leaf) in root/page coordinates.
    pub async fn page_bounds_for_range(&self, range: TextViewRange) -> Option<Bounds<Points>> {
        let anchor = {
            let inner = self.inner.borrow();
            let leaf = find_leaf_for_offset(&inner.leaves, range.start, Affinity::Downstream)?;
            leaf.range_anchor(range)?
        };
        let measurement = anchor.element.measure().await?;
        let current = {
            let inner = self.inner.borrow();
            let leaf = find_leaf_for_offset(&inner.leaves, range.start, Affinity::Downstream)?;
            leaf.range_anchor(range)?
        };
        if current.element != anchor.element || current.revision != anchor.revision {
            return None;
        }
        Some(Bounds::new(
            measurement.page + current.local.origin,
            current.local.size,
        ))
    }

    /// Cancels any in-flight [`Self::reveal_precise`] request.
    pub fn cancel_reveal(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.active_reveal_id = inner.active_reveal_id.wrapping_add(1);
    }

    /// Precisely reveals `range` on the next animation frame under `request_id`.
    ///
    /// A newer `request_id` or [`Self::cancel_reveal`] supersedes prior in-flight
    /// requests. When a mounted leaf with geometry covers `range`, horizontal table
    /// scrolling runs first (when inside a table) and either the host's
    /// [`Self::on_reveal`] callback receives measured page bounds or the leaf element
    /// is centered directly. When no leaf geometry exists yet, falls back to block-level
    /// reveal without jumping invalid offsets to offset 0.
    pub fn reveal_precise(&self, range: TextViewRange, request_id: u64) {
        self.inner.borrow_mut().active_reveal_id = request_id;
        let this = self.clone();
        request_animation_frame(move |_| {
            let (anchor, h_scroll, on_reveal, block_reveal, still_active) = {
                let inner = this.inner.borrow();
                let still_active = inner.active_reveal_id == request_id;
                let leaf = find_leaf_for_offset(&inner.leaves, range.start, Affinity::Downstream);
                let anchor = leaf.and_then(|l| l.range_anchor(range));
                let h_scroll = leaf.and_then(|l| l.horizontal_scroll);
                (
                    anchor,
                    h_scroll,
                    inner.on_reveal.clone(),
                    inner.block_reveal.clone(),
                    still_active,
                )
            };
            if !still_active {
                return;
            }
            if let Some(anchor) = anchor {
                if let Some(cb) = on_reveal {
                    // Hand `horizontal_scroll` + measured `page_bounds` to the host
                    // without invoking `element.reveal(horizontal)` first, since
                    // `RevealOptions::default()` forces `vertical = Start`.
                    let this_async = this.clone();
                    spawn(async move {
                        let page_bounds = this_async.page_bounds_for_range(range).await;
                        let valid = this_async.inner.borrow().active_reveal_id == request_id;
                        if !valid {
                            return;
                        }
                        let current_anchor = {
                            let inner = this_async.inner.borrow();
                            find_leaf_for_offset(&inner.leaves, range.start, Affinity::Downstream)
                                .and_then(|l| l.range_anchor(range))
                        };
                        cb(RevealTarget {
                            range,
                            request_id,
                            anchor: current_anchor,
                            page_bounds,
                            horizontal_scroll: h_scroll,
                        });
                    });
                } else {
                    anchor.element.reveal(
                        RevealOptions::default()
                            .vertical(ScrollAlignment::Center)
                            .horizontal(ScrollAlignment::Nearest),
                    );
                }
            } else if let Some(cb) = on_reveal {
                cb(RevealTarget {
                    range,
                    request_id,
                    anchor: None,
                    page_bounds: None,
                    horizontal_scroll: None,
                });
            } else if let Some(fallback) = block_reveal {
                fallback(range);
            }
        });
    }

    // --- Internal hooks used by `TextView` (`view.rs`) -----------------------

    pub(crate) fn set_source_map(&self, map: Option<Rc<SourceMap>>) {
        self.inner.borrow_mut().source_map = map;
    }

    pub(crate) fn set_block_reveal(&self, fallback: Option<Rc<dyn Fn(TextViewRange)>>) {
        self.inner.borrow_mut().block_reveal = fallback;
    }

    pub(crate) fn table_scroll_hook(&self) -> Option<TableScrollHook> {
        self.inner.borrow().table_scroll_hook.clone()
    }

    pub(crate) fn set_selection_state(&self, active: bool, dragging: bool) {
        let mut inner = self.inner.borrow_mut();
        inner.selection_active = active;
        inner.selection_dragging = dragging;
        if dragging
            && let Some(cand) = &mut inner.press_candidate
        {
            cand.dragged = true;
        }
    }

    /// Registers a mounted text leaf and returns its unique leaf ID.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn register_leaf(
        &self,
        plain: TextViewRange,
        local_map: LocalMap,
        excluded: Rc<[TextViewRange]>,
        element: Option<ElementRef>,
        horizontal_scroll: Option<ElementRef>,
        inset: Edges<Points>,
        paint_sig: Option<Signal<Vec<PaintRect>>>,
    ) -> u64 {
        let mut inner = self.inner.borrow_mut();
        let id = inner.next_leaf_id;
        inner.next_leaf_id = inner.next_leaf_id.wrapping_add(1).max(1);
        let candidates = candidate_highlights_for_range(&inner.highlights, plain);
        let segments = sweep_leaf_segments(
            plain,
            &inner.highlights,
            &candidates,
            inner.active_id.as_deref(),
            inner.hover_id.as_deref(),
        );
        let leaf = MountedLeaf {
            id,
            plain,
            local_map,
            excluded,
            element,
            horizontal_scroll,
            geometry: None,
            inset,
            layout_revision: 0,
            segments,
            hit_rects: Vec::new(),
            paint_rects: Vec::new(),
            paint_sig,
        };
        let pos = inner
            .leaves
            .partition_point(|l| (l.plain.start, l.plain.end, l.id) <= (plain.start, plain.end, id));
        inner.leaves.insert(pos, leaf);
        id
    }

    /// Unregisters the exact mounted leaf instance `leaf_id` on cleanup.
    pub(crate) fn unregister_leaf(&self, leaf_id: u64) {
        let (hover_cleared, on_hover) = {
            let mut inner = self.inner.borrow_mut();
            inner.leaves.retain(|l| l.id != leaf_id);
            let mut hover_cleared = false;
            if inner.hover_leaf == Some(leaf_id) {
                inner.hover_leaf = None;
                if inner.hover_id.take().is_some() {
                    hover_cleared = true;
                }
            }
            if inner
                .press_candidate
                .as_ref()
                .is_some_and(|p| p.leaf_id == leaf_id)
            {
                inner.press_candidate = None;
            }
            (hover_cleared, inner.on_hover.clone())
        };
        if hover_cleared
            && let Some(cb) = on_hover
        {
            cb(None);
        }
    }

    /// Records new [`TextGeometry`] from `Text::on_text_layout` for `leaf_id` and
    /// updates its highlight backdrop rectangles.
    pub(crate) fn update_leaf_geometry(&self, leaf_id: u64, geometry: TextGeometry) {
        let update = {
            let mut inner = self.inner.borrow_mut();
            let Some(leaf) = inner.leaves.iter_mut().find(|l| l.id == leaf_id) else {
                return;
            };
            leaf.geometry = Some(geometry);
            leaf.layout_revision = leaf.layout_revision.wrapping_add(1);
            if leaf.recompute_rects() {
                leaf.paint_sig.map(|sig| (sig, leaf.paint_rects.clone()))
            } else {
                None
            }
        };
        if let Some((sig, rects)) = update {
            sig.set(rects);
        }
    }

    /// Handles pointer movement over `leaf_id`, updating hover state and tracking drags.
    pub(crate) fn handle_mouse_move(&self, leaf_id: u64, e: &MouseEvent) {
        let (updates, emit_hover) = {
            let mut inner = self.inner.borrow_mut();
            let hit = inner
                .leaves
                .iter()
                .find(|l| l.id == leaf_id)
                .and_then(|l| l.hit_test_point(e.position, e.page_position, true));

            if e.pressed_button == Some(MouseButton::Left) {
                match &mut inner.press_candidate {
                    Some(cand) => {
                        let dist = (e.page_position - cand.start_page).magnitude();
                        if dist > 4.0
                            || cand.leaf_id != leaf_id
                            || cand.id != hit.as_ref().map(|h| h.id.clone())
                        {
                            cand.dragged = true;
                        }
                    }
                    None => {
                        let new_id = hit.as_ref().map(|h| h.id.clone());
                        // If left button arrived already held from outside this leaf
                        // or from another highlight, mark as dragged so release cannot
                        // misfire `on_press`.
                        let entered_while_pressed =
                            inner.hover_leaf != Some(leaf_id) || inner.hover_id != new_id;
                        inner.press_candidate = Some(PressCandidate {
                            leaf_id,
                            id: new_id,
                            start_page: e.page_position,
                            dragged: inner.selection_dragging || entered_while_pressed,
                        });
                    }
                }
                (Vec::new(), None)
            } else {
                inner.press_candidate = None;
                let new_id = hit.as_ref().map(|h| h.id.clone());
                if inner.hover_id != new_id {
                    let old_id = std::mem::replace(&mut inner.hover_id, new_id.clone());
                    inner.hover_leaf = new_id.as_ref().map(|_| leaf_id);
                    let updates =
                        recompute_leaves_for_ids(&mut inner, old_id.as_ref(), new_id.as_ref());
                    let cb = inner.on_hover.clone();
                    (updates, cb.map(|cb| (cb, hit)))
                } else {
                    if new_id.is_some() {
                        inner.hover_leaf = Some(leaf_id);
                    }
                    (Vec::new(), None)
                }
            }
        };
        flush_signal_updates(updates);
        if let Some((cb, hit)) = emit_hover {
            cb(hit);
        }
    }

    /// Handles pointer leave on `leaf_id`, clearing hover if owned by this leaf.
    pub(crate) fn handle_mouse_leave(&self, leaf_id: u64) {
        let (updates, emit_hover) = {
            let mut inner = self.inner.borrow_mut();
            if inner
                .press_candidate
                .as_ref()
                .is_some_and(|p| p.leaf_id == leaf_id)
            {
                inner.press_candidate = None;
            }
            if inner.hover_leaf == Some(leaf_id) {
                inner.hover_leaf = None;
                if let Some(old_id) = inner.hover_id.take() {
                    let updates = recompute_leaves_for_ids(&mut inner, Some(&old_id), None);
                    let cb = inner.on_hover.clone();
                    (updates, cb)
                } else {
                    (Vec::new(), None)
                }
            } else {
                (Vec::new(), None)
            }
        };
        flush_signal_updates(updates);
        if let Some(cb) = emit_hover {
            cb(None);
        }
    }

    /// Handles pointer button release on `leaf_id`, firing `on_press` once if
    /// released on the same highlight ID without dragging or creating a text selection.
    pub(crate) fn handle_mouse_up(&self, leaf_id: u64, e: &MouseEvent) {
        if e.button != Some(MouseButton::Left) {
            return;
        }
        let emit_press = {
            let mut inner = self.inner.borrow_mut();
            let cand = inner.press_candidate.take();
            if inner.selection_active || inner.selection_dragging {
                None
            } else {
                let hit = inner
                    .leaves
                    .iter()
                    .find(|l| l.id == leaf_id)
                    .and_then(|l| l.hit_test_point(e.position, e.page_position, true));
                match (hit, cand) {
                    (Some(hit), Some(c)) if !c.dragged && c.leaf_id == leaf_id && c.id.as_ref() == Some(&hit.id) => {
                        inner.on_press.clone().map(|cb| (cb, hit))
                    }
                    (Some(hit), None)
                        if inner.hover_leaf == Some(leaf_id)
                            && inner.hover_id.as_ref() == Some(&hit.id) =>
                    {
                        inner.on_press.clone().map(|cb| (cb, hit))
                    }
                    _ => None,
                }
            }
        };
        if let Some((cb, hit)) = emit_press {
            cb(hit);
        }
    }

    /// Internal helper for `TextViewApi::reveal_range` to prefer precise reveal
    /// when a mounted leaf with geometry covers `range`.
    pub(crate) fn try_reveal_precise_from_api(&self, range: TextViewRange) -> bool {
        let has_leaf = {
            let inner = self.inner.borrow();
            find_leaf_for_offset(&inner.leaves, range.start, Affinity::Downstream)
                .is_some_and(|l| l.geometry.is_some())
        };
        if !has_leaf {
            return false;
        }
        let next_id = {
            let inner = self.inner.borrow();
            inner.active_reveal_id.wrapping_add(1)
        };
        self.reveal_precise(range, next_id);
        true
    }

    /// Convenience helper for `TextView` block-level fallback reveal (covering footnotes).
    pub(crate) fn resolve_block_target(parsed: &Parsed, at: u32) -> Option<BlockTarget> {
        block_target_at(parsed, at)
    }

    #[cfg(test)]
    pub(crate) fn mounted_leaf_count(&self) -> usize {
        self.inner.borrow().leaves.len()
    }

    #[cfg(test)]
    pub(crate) fn last_dirty_leaves(&self) -> Vec<u64> {
        self.inner.borrow().last_dirty_leaves.clone()
    }

    #[cfg(test)]
    pub(crate) fn leaf_segments(&self, leaf_id: u64) -> Vec<ResolvedSegment> {
        self.inner
            .borrow()
            .leaves
            .iter()
            .find(|l| l.id == leaf_id)
            .map(|l| l.segments.clone())
            .unwrap_or_default()
    }
}

fn find_leaf_for_offset(
    leaves: &[MountedLeaf],
    unit: u32,
    affinity: Affinity,
) -> Option<&MountedLeaf> {
    if leaves.is_empty() {
        return None;
    }
    let idx = leaves.partition_point(|l| l.plain.end <= unit);
    if let Some(leaf) = leaves.get(idx) {
        let matches = match affinity {
            Affinity::Downstream => unit >= leaf.plain.start && unit < leaf.plain.end,
            Affinity::Upstream => unit > leaf.plain.start && unit <= leaf.plain.end,
        };
        if matches || (unit == leaf.plain.start && leaf.plain.start == leaf.plain.end) {
            return Some(leaf);
        }
    }
    if idx > 0 {
        let prev = &leaves[idx - 1];
        if unit == prev.plain.end && (affinity == Affinity::Upstream || leaves.get(idx).is_none_or(|n| unit < n.plain.start)) {
            return Some(prev);
        }
    }
    leaves
        .iter()
        .find(|l| unit >= l.plain.start && unit <= l.plain.end)
}

fn candidate_highlights_for_range(highlights: &[RangeHighlight], range: TextViewRange) -> Vec<usize> {
    highlights
        .iter()
        .enumerate()
        .filter(|(_, h)| clip_range(h.range, range).is_some())
        .map(|(i, _)| i)
        .collect()
}

fn recompute_all_leaves(inner: &mut AnnotationsInner) -> Vec<(Signal<Vec<PaintRect>>, Vec<PaintRect>)> {
    inner.last_dirty_leaves.clear();
    let mut updates = Vec::new();
    // Bucket highlights across sorted mounted leaves in O(H log L + overlaps).
    let leaf_spans: Vec<BlockSpan> = inner
        .leaves
        .iter()
        .enumerate()
        .map(|(i, l)| BlockSpan {
            target: BlockTarget::Main(i),
            range: l.plain,
        })
        .collect();
    let buckets = bucket_highlights_by_block(&leaf_spans, &inner.highlights);
    let active_id = inner.active_id.as_deref();
    let hover_id = inner.hover_id.as_deref();
    let highlights = &inner.highlights;
    for (i, leaf) in inner.leaves.iter_mut().enumerate() {
        let next = buckets
            .get(&i)
            .map(|cands| sweep_leaf_segments(leaf.plain, highlights, cands, active_id, hover_id))
            .unwrap_or_default();
        if leaf.segments != next {
            leaf.segments = next;
            inner.last_dirty_leaves.push(leaf.id);
            if leaf.recompute_rects()
                && let Some(sig) = leaf.paint_sig
            {
                updates.push((sig, leaf.paint_rects.clone()));
            }
        }
    }
    updates
}

fn recompute_leaves_for_ids(
    inner: &mut AnnotationsInner,
    old_id: Option<&SharedString>,
    new_id: Option<&SharedString>,
) -> Vec<(Signal<Vec<PaintRect>>, Vec<PaintRect>)> {
    inner.last_dirty_leaves.clear();
    let mut dirty_ranges: Vec<TextViewRange> = Vec::new();
    for id in [old_id, new_id].into_iter().flatten() {
        if let Some(indices) = inner.by_id.get(id) {
            for &idx in indices {
                if let Some(h) = inner.highlights.get(idx) {
                    dirty_ranges.push(h.range);
                }
            }
        }
    }
    if dirty_ranges.is_empty() || inner.leaves.is_empty() {
        return Vec::new();
    }
    let mut dirty_indices: HashSet<usize> = HashSet::new();
    for r in &dirty_ranges {
        let first = inner.leaves.partition_point(|l| l.plain.end <= r.start);
        for (i, leaf) in inner.leaves.iter().enumerate().skip(first) {
            if leaf.plain.start >= r.end {
                break;
            }
            if clip_range(*r, leaf.plain).is_some() {
                dirty_indices.insert(i);
            }
        }
    }
    let mut sorted_dirty: Vec<usize> = dirty_indices.into_iter().collect();
    sorted_dirty.sort_unstable();
    let mut updates = Vec::new();
    let active_id = inner.active_id.as_deref();
    let hover_id = inner.hover_id.as_deref();
    let highlights = &inner.highlights;
    for i in sorted_dirty {
        let leaf = &mut inner.leaves[i];
        let cands = candidate_highlights_for_range(highlights, leaf.plain);
        let next = sweep_leaf_segments(leaf.plain, highlights, &cands, active_id, hover_id);
        if leaf.segments != next {
            leaf.segments = next;
            inner.last_dirty_leaves.push(leaf.id);
            if leaf.recompute_rects()
                && let Some(sig) = leaf.paint_sig
            {
                updates.push((sig, leaf.paint_rects.clone()));
            }
        }
    }
    updates
}

fn flush_signal_updates(updates: Vec<(Signal<Vec<PaintRect>>, Vec<PaintRect>)>) {
    for (sig, rects) in updates {
        sig.set(rects);
    }
}

/// Computes block UTF-16 start offsets for every main block and footnote child
/// block of `parsed`, for passing exact plain-text bases into `TextView` leaves.
pub(crate) fn document_block_bases(parsed: &Parsed) -> (Vec<u32>, Vec<Vec<u32>>) {
    let spans = block_starts(parsed);
    let mut main = vec![0u32; parsed.blocks.len()];
    let mut notes: Vec<Vec<u32>> = parsed
        .footnotes
        .iter()
        .map(|f| vec![0u32; f.children.len()])
        .collect();
    for span in spans {
        match span.target {
            BlockTarget::Main(i) => {
                if let Some(slot) = main.get_mut(i) {
                    *slot = span.range.start;
                }
            }
            BlockTarget::Footnote { footnote, block } => {
                if let Some(slot) = notes.get_mut(footnote).and_then(|v| v.get_mut(block)) {
                    *slot = span.range.start;
                }
            }
        }
    }
    (main, notes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hl(
        id: &str,
        start: u32,
        end: u32,
        priority: u8,
        color: Hsla,
        hover: Option<Hsla>,
        active: Option<Hsla>,
    ) -> RangeHighlight {
        RangeHighlight {
            id: SharedString::from(id.to_owned()),
            range: TextViewRange::new(start, end),
            priority,
            color,
            hover,
            active,
        }
    }

    #[test]
    fn bucketing_1000_blocks_100_highlights_and_dirty_set_isolation() {
        let ann = TextViewAnnotations::new();
        let mut leaf_ids = Vec::with_capacity(1000);
        // 1000 blocks, each 10 UTF-16 units with a 2-unit gap (`\n\n`).
        for i in 0..1000u32 {
            let start = i * 12;
            let leaf_id = ann.register_leaf(
                TextViewRange::new(start, start + 10),
                LocalMap::Identity,
                Rc::from([]),
                None,
                None,
                Edges::<Points>::zero(),
                None,
            );
            leaf_ids.push(leaf_id);
        }
        assert_eq!(ann.mounted_leaf_count(), 1000);

        let base_color: Hsla = rgb(0xfbbf24).into();
        let hover_color: Hsla = rgb(0x60a5fa).into();
        let active_color: Hsla = rgb(0xf43f5e).into();

        // 100 highlights spread across every 10th block, including cross-block spans.
        let mut highlights = Vec::with_capacity(100);
        for k in 0..100u32 {
            let block = k * 10;
            let start = block * 12 + 2;
            let end = if k % 5 == 0 {
                // Cross-block highlight spanning block `block` and `block + 1`.
                (block + 1) * 12 + 4
            } else {
                block * 12 + 8
            };
            highlights.push(hl(
                &format!("ann-{k:03}"),
                start,
                end,
                1,
                base_color,
                Some(hover_color),
                Some(active_color),
            ));
        }

        // Bind a parsed SourceMap and verify highlight/active updates never replace
        // or invalidate the SourceMap (zero Markdown re-parse).
        let (doc, map) = crate::text_view::Parser::new().markdown_with_source_map("hello world");
        let map = Rc::new(map);
        ann.set_source_map(Some(map.clone()));
        assert_eq!(doc.plain_text(), "hello world");

        ann.set_highlights(1, highlights);
        assert!(Rc::ptr_eq(&ann.source_map().unwrap(), &map));
        // Only the 100 + 20 = 120 touched leaves should be dirty, NOT all 1000.
        assert_eq!(ann.last_dirty_leaves().len(), 120);

        // Switching active to `ann-000` (spans leaf 0 and leaf 1): dirty set must be ONLY those 2 leaves!
        ann.set_active(Some("ann-000".into()));
        assert!(Rc::ptr_eq(&ann.source_map().unwrap(), &map));
        assert_eq!(ann.last_dirty_leaves(), vec![leaf_ids[0], leaf_ids[1]]);
        assert_eq!(ann.leaf_segments(leaf_ids[0])[0].color, active_color);
        assert_eq!(ann.leaf_segments(leaf_ids[1])[0].color, active_color);

        // Switching active to `ann-001` (leaf 10 only): dirty set must be old (0, 1) + new (10) = 3 leaves!
        ann.set_active(Some("ann-001".into()));
        assert!(Rc::ptr_eq(&ann.source_map().unwrap(), &map));
        assert_eq!(
            ann.last_dirty_leaves(),
            vec![leaf_ids[0], leaf_ids[1], leaf_ids[10]]
        );
        assert_eq!(ann.leaf_segments(leaf_ids[0])[0].color, base_color);
        assert_eq!(ann.leaf_segments(leaf_ids[10])[0].color, active_color);

        // Empty array clears all highlights cleanly.
        ann.set_highlights(2, Vec::new());
        assert_eq!(ann.last_dirty_leaves().len(), 120);
        assert!(ann.leaf_segments(leaf_ids[0]).is_empty());
        assert!(ann.leaf_segments(leaf_ids[10]).is_empty());
    }

    #[test]
    fn overlapping_multi_id_precedence_same_color_delete_one_keep_one() {
        let c_committed: Hsla = rgb(0xfde047).into();
        let c_draft: Hsla = rgb(0x38bdf8).into();
        let c_hover: Hsla = rgb(0x4ade80).into();
        let c_active: Hsla = rgb(0xf43f5e).into();

        // Two committed highlights with the SAME color but DIFFERENT IDs, plus a higher-priority draft.
        let ranges = vec![
            hl("b-commit", 0, 10, 1, c_committed, Some(c_hover), Some(c_active)),
            hl("a-commit", 4, 14, 1, c_committed, Some(c_hover), Some(c_active)),
            hl("draft-1", 6, 12, 2, c_draft, Some(c_hover), Some(c_active)),
        ];
        let leaf = TextViewRange::new(0, 20);
        let cands = vec![0, 1, 2];

        // 1) Base precedence: draft (priority 2) > a-commit (tie-break "a" < "b") > b-commit.
        let segs = sweep_leaf_segments(leaf, &ranges, &cands, None, None);
        assert_eq!(segs.len(), 5);
        assert_eq!(segs[0].range, TextViewRange::new(0, 4));
        assert_eq!(segs[0].ids, vec![SharedString::from("b-commit")]);

        assert_eq!(segs[1].range, TextViewRange::new(4, 6));
        assert_eq!(segs[1].id, SharedString::from("a-commit"));
        assert_eq!(
            segs[1].ids,
            vec![SharedString::from("a-commit"), SharedString::from("b-commit")]
        );

        assert_eq!(segs[2].range, TextViewRange::new(6, 10));
        assert_eq!(segs[2].id, SharedString::from("draft-1"));
        assert_eq!(segs[2].color, c_draft);
        assert_eq!(
            segs[2].ids,
            vec![
                SharedString::from("draft-1"),
                SharedString::from("a-commit"),
                SharedString::from("b-commit"),
            ]
        );

        assert_eq!(segs[3].range, TextViewRange::new(10, 12));
        assert_eq!(segs[3].id, SharedString::from("draft-1"));
        assert_eq!(
            segs[3].ids,
            vec![SharedString::from("draft-1"), SharedString::from("a-commit")]
        );

        assert_eq!(segs[4].range, TextViewRange::new(12, 14));
        assert_eq!(segs[4].ids, vec![SharedString::from("a-commit")]);

        // 2) Hover on `b-commit` beats `draft-1` where `b-commit` covers `[6..10)`.
        let hovered = sweep_leaf_segments(leaf, &ranges, &cands, None, Some("b-commit"));
        let seg_6_10 = hovered
            .iter()
            .find(|s| s.range == TextViewRange::new(6, 10))
            .unwrap();
        assert_eq!(seg_6_10.id, SharedString::from("b-commit"));
        assert_eq!(seg_6_10.color, c_hover);
        assert_eq!(seg_6_10.ids.len(), 3);

        // 3) Active on `a-commit` beats hover on `b-commit` (`active > hover > draft > committed`)!
        let active_wins =
            sweep_leaf_segments(leaf, &ranges, &cands, Some("a-commit"), Some("b-commit"));
        let seg_6_10 = active_wins
            .iter()
            .find(|s| s.range == TextViewRange::new(6, 10))
            .unwrap();
        assert_eq!(seg_6_10.id, SharedString::from("a-commit"));
        assert_eq!(seg_6_10.color, c_active);
        assert_eq!(
            seg_6_10.ids,
            vec![
                SharedString::from("a-commit"),
                SharedString::from("b-commit"),
                SharedString::from("draft-1"),
            ]
        );

        // 4) Delete-one-keep-one: removing `draft-1` leaves `a-commit` & `b-commit` intact.
        let remaining = vec![ranges[0].clone(), ranges[1].clone()];
        let after_delete = sweep_leaf_segments(leaf, &remaining, &[0, 1], None, None);
        assert_eq!(after_delete.len(), 3);
        assert_eq!(after_delete[1].range, TextViewRange::new(4, 10));
        assert_eq!(
            after_delete[1].ids,
            vec![SharedString::from("a-commit"), SharedString::from("b-commit")]
        );
    }

    #[test]
    fn leaf_unmount_cleanup_and_cross_instance_isolation() {
        let session_a = TextViewAnnotations::new();
        let session_b = TextViewAnnotations::new();
        let c: Hsla = rgb(0xfbbf24).into();

        let a_leaf = session_a.register_leaf(
            TextViewRange::new(0, 10),
            LocalMap::Identity,
            Rc::from([]),
            None,
            None,
            Edges::<Points>::zero(),
            None,
        );
        let b_leaf = session_b.register_leaf(
            TextViewRange::new(0, 10),
            LocalMap::Identity,
            Rc::from([]),
            None,
            None,
            Edges::<Points>::zero(),
            None,
        );

        session_a.set_highlights(1, vec![hl("only-a", 0, 5, 1, c, None, None)]);
        assert_eq!(session_a.leaf_segments(a_leaf).len(), 1);
        assert!(session_b.leaf_segments(b_leaf).is_empty());

        // Remount at the same range: unregistering old leaf ID leaves new leaf intact.
        let a_remounted = session_a.register_leaf(
            TextViewRange::new(0, 10),
            LocalMap::Identity,
            Rc::from([]),
            None,
            None,
            Edges::<Points>::zero(),
            None,
        );
        assert_eq!(session_a.mounted_leaf_count(), 2);
        session_a.unregister_leaf(a_leaf);
        assert_eq!(session_a.mounted_leaf_count(), 1);
        assert_eq!(session_a.leaf_segments(a_remounted).len(), 1);

        session_a.unregister_leaf(a_remounted);
        assert_eq!(session_a.mounted_leaf_count(), 0);
    }

    #[test]
    fn local_map_handles_footnote_references_and_links() {
        let inlines = vec![
            Inline::text("see "),
            Inline::Link {
                url: "https://example.com".into(),
                title: None,
                content: vec![Inline::text("doc")],
            },
            Inline::FootnoteReference {
                label: "1".into(),
                index: 1,
            },
            Inline::text(" end"),
        ];
        // Plain text: "see doc[1] end" (4 + 3 + 3 + 4 = 14 UTF-16 units)
        // Local text (non-terminal): "see doc1 end" (4 + 3 + 1 + 4 = 12 UTF-16 units)
        let (map, excluded) = LocalMap::from_inlines(&inlines, 10, false, false, false, false);
        let leaf_plain = TextViewRange::new(10, 24);
        // Link ("doc" at 14..17) and FootnoteReference ("[1]" at 17..20) are excluded from press theft.
        assert_eq!(
            excluded.as_ref(),
            &[TextViewRange::new(14, 17), TextViewRange::new(17, 20)]
        );
        // "end" starts at plain 21 -> local 9 (non-terminal).
        assert_eq!(map.plain_to_local(21, leaf_plain), 9);
        assert_eq!(map.local_to_plain(9, leaf_plain), 21);
        assert_eq!(
            map.plain_range_to_local(TextViewRange::new(20, 24), leaf_plain),
            8..12
        );
    }

    #[test]
    fn footnote_bases_track_main_block_growth_and_mouse_drag_suppresses_press() {
        // Verify footnote `plain_base` shifts when main body grows while footnote body stays unchanged.
        let p = crate::text_view::Parser::new();
        let before: Parsed = p.markdown("Body[^1]\n\n[^1]: Note").into();
        let after: Parsed = p.markdown("Body extended[^1]\n\n[^1]: Note").into();
        let (_, bases_before) = document_block_bases(&before);
        let (_, bases_after) = document_block_bases(&after);
        assert_eq!(before.footnotes, after.footnotes);
        assert_eq!(bases_before, vec![vec![9]]);
        assert_eq!(bases_after, vec![vec![18]]);

        // Verify drag-selection or entering a leaf with left button already pressed
        // never triggers `on_press`, whereas a clean click on a hovered highlight fires once.
        let ann = TextViewAnnotations::new();
        let c: Hsla = rgb(0xfbbf24).into();
        let leaf_id = ann.register_leaf(
            TextViewRange::new(0, 10),
            LocalMap::Identity,
            Rc::from([]),
            None,
            None,
            Edges::<Points>::zero(),
            None,
        );
        ann.set_highlights(1, vec![hl("h1", 0, 10, 1, c, None, None)]);
        // Seed a hit rect directly on the mounted leaf (no layout engine needed in unit test).
        {
            let mut inner = ann.inner.borrow_mut();
            let leaf = inner.leaves.iter_mut().find(|l| l.id == leaf_id).unwrap();
            leaf.hit_rects.push(HitRect {
                bounds: Bounds::new(Point::new(px(0.0), px(0.0)), Size::new(px(80.0), px(20.0))),
                segment_index: 0,
            });
        }
        let presses = Rc::new(std::cell::Cell::new(0usize));
        let presses_cb = presses.clone();
        ann.on_press(move |_| presses_cb.set(presses_cb.get() + 1));

        let pt = Point::new(px(10.0), px(10.0));
        let mk_mouse = |pos: Point<Points>, pressed: Option<MouseButton>, button: Option<MouseButton>| {
            let mut e = MouseEvent::default();
            e.position = pos;
            e.page_position = pos;
            e.pressed_button = pressed;
            e.button = button;
            e
        };

        // 1) Dragging into the leaf from outside with left button already down: must NOT fire press.
        ann.handle_mouse_move(leaf_id, &mk_mouse(pt, Some(MouseButton::Left), None));
        ann.handle_mouse_up(leaf_id, &mk_mouse(pt, None, Some(MouseButton::Left)));
        assert_eq!(presses.get(), 0);

        // 2) Hovering cleanly, then clicking without moving: fires once.
        ann.handle_mouse_move(leaf_id, &mk_mouse(pt, None, None));
        ann.handle_mouse_up(leaf_id, &mk_mouse(pt, None, Some(MouseButton::Left)));
        assert_eq!(presses.get(), 1);

        // 3) Hovering, then dragging >4px while pressed: must NOT fire press.
        ann.handle_mouse_move(leaf_id, &mk_mouse(pt, None, None));
        ann.handle_mouse_move(leaf_id, &mk_mouse(pt, Some(MouseButton::Left), None));
        ann.handle_mouse_move(
            leaf_id,
            &mk_mouse(Point::new(px(25.0), px(10.0)), Some(MouseButton::Left), None),
        );
        ann.handle_mouse_up(
            leaf_id,
            &mk_mouse(Point::new(px(25.0), px(10.0)), None, Some(MouseButton::Left)),
        );
        assert_eq!(presses.get(), 1);

        // 4) Active text selection suppresses press.
        ann.set_selection_state(true, false);
        ann.handle_mouse_move(leaf_id, &mk_mouse(pt, None, None));
        ann.handle_mouse_up(leaf_id, &mk_mouse(pt, None, Some(MouseButton::Left)));
        assert_eq!(presses.get(), 1);
    }
}
