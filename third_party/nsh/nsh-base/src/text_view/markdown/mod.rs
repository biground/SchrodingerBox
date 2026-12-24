//! Markdown into a [`Document`]: `markdown-rs`'s syntax tree (CommonMark,
//! GitHub's extensions, math, front matter, MDX) read into the document
//! model, with the parser's options, declared extensions and plugins.
//!
//! The source goes through four steps: the end of a streamed reply is
//! repaired (`streaming.rs`), TeX's `\(…\)` and `\[…\]` are rewritten as
//! dollars (`latex.rs`), declared containers are cut out (`container.rs`)
//! (syntax `markdown-rs` lacks), then each Markdown part is parsed, with
//! bare URLs ending where CJK text starts (`autolink.rs`) and emphasis
//! beside CJK text read as the CJK-friendly rule reads it (`cjk.rs`), and
//! its tree converted. Definitions and footnotes are
//! collected from the trees first, so references resolve wherever they
//! stand and footnotes are numbered by their first reference.
//!
//! A view whose text grows at its end (a reply still arriving) reads it
//! from where it can still change and keeps the blocks before
//! (`incremental.rs`); a long text is read in parts the same way. Both are
//! held to [`parse_whole`], which reads a whole text in one parse.

mod autolink;
mod cjk;
pub(crate) mod container;
mod incremental;
mod latex;
mod offsets;
mod streaming;
#[cfg(test)]
mod tests;

use std::{borrow::Cow, collections::HashMap};

use markdown::{
    ParseOptions,
    mdast::{self, AlignKind, AttributeContent, AttributeValue, Node},
};
use nsh_core::element::SharedString;

pub use self::incremental::MarkdownStream;
use self::{container::Segment, offsets::Inserted};
pub(crate) use self::{
    incremental::{Incremental, Parsed, SharedBlock},
    streaming::repair_streaming,
};
use super::{
    Parser,
    common::{self, Slugger},
    document::{
        Alert, Block, CodeBlock, ColumnAlign, CustomNode, Document, Footnote, Image, Inline,
        ListItem, Table, TableCell, inline_text,
    },
    extension::{ConversionId, ParseContext, ReadChildren},
    html,
    search::{block_units, units},
    source_map::{
        BlockMap, BlockMapBuilder, LineEndingMap, RewriteMap, SourceMap, apply_rewrite_map,
    },
};
use crate::{
    mdast_parse::to_mdast,
    mdast_tree::{Mdast, plain_text},
};

/// How deep blocks and inline content are read: deeper content is text.
const MAX_DEPTH: usize = 32;

/// Markdown `source` read with `parser`'s options, extensions and plugins:
/// the document [`parse_whole`] makes of it, a long text read a part at a
/// time where nothing after a part changes it (`incremental.rs`).
pub(crate) fn parse(parser: &Parser, source: &str) -> Document {
    incremental::parse_long(parser, source).unwrap_or_else(|| parse_whole(parser, source))
}

/// Markdown `source` read in one parse.
pub(crate) fn parse_whole(parser: &Parser, source: &str) -> Document {
    parse_whole_in(parser, source, ConversionId::next())
}

/// Markdown `source` read together with its bidirectional [`SourceMap`].
pub(crate) fn parse_with_source_map(
    parser: &Parser,
    source: &str,
    revision: u64,
) -> (Document, SourceMap) {
    let raw = SharedString::from(source.to_owned());
    let (n_lf, crlf) = LineEndingMap::normalize(source);
    let (doc, n_lf_maps) = parse_whole_with_maps_in(parser, &n_lf, ConversionId::next());
    let map = SourceMap::assemble(revision, raw, &n_lf_maps, &crlf);
    (doc, map)
}

/// [`parse_whole`] producing per-block [`BlockMap`]s in `N_lf` coordinates
/// (main blocks followed by footnote child blocks, matching `Document::plain_text`).
pub(super) fn parse_whole_with_maps_in(
    parser: &Parser,
    n_lf_source: &str,
    conversion: ConversionId,
) -> (Document, Vec<BlockMap>) {
    let (prepared, rewrite_map, valid_len) = prepare_with_map(parser, Cow::Borrowed(n_lf_source));
    let source = prepared.as_ref();

    let segments = if parser.extensions.iter().any(|e| e.container.is_some()) {
        container::split(source, &parser.extensions)
    } else {
        vec![Segment::Markdown(0..source.len())]
    };
    let mut seg_bases = Vec::new();
    markdown_ranges(&segments, &mut seg_bases);

    let with_definitions: Vec<String>;
    let mut trees = Vec::new();
    parse_trees(parser, source, &segments, &mut trees);
    let orig_lens: Vec<usize> = seg_bases.iter().map(|r| r.len()).collect();
    let mut tree_valid_lens: Vec<usize> = seg_bases
        .iter()
        .map(|r| valid_len.saturating_sub(r.start).min(r.len()))
        .collect();
    let mut definitions_appended = false;
    if trees.len() > 1 {
        let definitions = definitions(&trees);
        if !definitions.is_empty() {
            definitions_appended = true;
            with_definitions = seg_bases
                .iter()
                .map(|r| format!("{}\n\n{definitions}", &source[r.clone()]))
                .collect();
            trees = with_definitions
                .iter()
                .zip(&seg_bases)
                .map(|(text, r)| tree(parser, text, r.start == 0))
                .collect();
            tree_valid_lens = seg_bases
                .iter()
                .map(|r| valid_len.saturating_sub(r.start).min(r.len()))
                .collect();
        }
    }

    let mut converter = Converter::new(parser, &trees, conversion);
    if definitions_appended {
        converter.rebind_footnote_definitions(&trees, &orig_lens);
    }
    converter.enable_maps(
        seg_bases.iter().map(|r| r.start).collect(),
        tree_valid_lens,
    );
    let mut blocks = Vec::new();
    let mut next = 0;
    converter.segments(&segments, &trees, &mut next, &mut blocks);
    let footnotes = converter.footnotes();
    let mut maps = converter.take_all_maps();
    if !rewrite_map.is_identity() {
        for bm in &mut maps {
            *bm = apply_rewrite_map(bm, &rewrite_map);
        }
    }
    (Document { blocks, footnotes }, maps)
}

/// [`prepare`] returning the rewritten text, its [`RewriteMap`] back to `source`,
/// and the prefix byte length unchanged by streaming repair (expressed in the
/// rewritten text's coordinate space).
fn prepare_with_map<'s>(
    parser: &Parser,
    mut source: Cow<'s, str>,
) -> (Cow<'s, str>, RewriteMap, usize) {
    let mut valid_len = source.len();
    let mut repaired_changed = false;
    if parser.options.streaming {
        let repaired = match repair_streaming(&source) {
            Cow::Owned(repaired) => Some(repaired),
            Cow::Borrowed(_) => None,
        };
        if let Some(repaired) = repaired {
            valid_len = source
                .bytes()
                .zip(repaired.bytes())
                .take_while(|(a, b)| a == b)
                .count();
            repaired_changed = true;
            source = Cow::Owned(repaired);
        }
    }
    let mut rewrite_map = RewriteMap::default();
    if parser.options.math {
        let (rewritten, map) = latex::rewrite_with_map(&source);
        if !map.is_identity() {
            rewrite_map = map;
        }
        if let Cow::Owned(rewritten) = rewritten {
            source = Cow::Owned(rewritten);
        }
    }
    let valid_len = if repaired_changed {
        rewrite_map.to_rewritten(valid_len)
    } else {
        source.len()
    };
    (source, rewrite_map, valid_len)
}

/// [`parse_whole`] as part of conversion `conversion` (what plugins are
/// told).
fn parse_whole_in(parser: &Parser, source: &str, conversion: ConversionId) -> Document {
    let source = if source.contains('\r') {
        Cow::Owned(source.replace("\r\n", "\n").replace('\r', "\n"))
    } else {
        Cow::Borrowed(source)
    };
    let source = prepare(parser, source);
    let source = source.as_ref();

    let segments = if parser.extensions.iter().any(|e| e.container.is_some()) {
        container::split(source, &parser.extensions)
    } else {
        vec![Segment::Markdown(0..source.len())]
    };
    // Declared before the trees, which may borrow them.
    let with_definitions: Vec<String>;
    let mut trees = Vec::new();
    parse_trees(parser, source, &segments, &mut trees);
    // `markdown-rs` resolves a reference only to a definition of the same
    // parse: parts a container cut apart are read again with the
    // document's definitions after them.
    if trees.len() > 1 {
        let definitions = definitions(&trees);
        if !definitions.is_empty() {
            let mut ranges = Vec::new();
            markdown_ranges(&segments, &mut ranges);
            with_definitions = ranges
                .iter()
                .map(|r| format!("{}\n\n{definitions}", &source[r.clone()]))
                .collect();
            trees = with_definitions
                .iter()
                .zip(&ranges)
                .map(|(text, r)| tree(parser, text, r.start == 0))
                .collect();
        }
    }

    let mut converter = Converter::new(parser, &trees, conversion);
    let mut blocks = Vec::new();
    let mut next = 0;
    converter.segments(&segments, &trees, &mut next, &mut blocks);
    let footnotes = converter.footnotes();
    Document { blocks, footnotes }
}

/// Markdown `source` (its line endings `\n`) as it is parsed: the end of a
/// streamed reply repaired, TeX's delimiters rewritten. Positions in the
/// syntax tree, and so what plugins read, are offsets in it.
fn prepare<'s>(parser: &Parser, mut source: Cow<'s, str>) -> Cow<'s, str> {
    if parser.options.streaming {
        let repaired = match repair_streaming(&source) {
            Cow::Owned(repaired) => Some(repaired),
            Cow::Borrowed(_) => None,
        };
        if let Some(repaired) = repaired {
            source = Cow::Owned(repaired);
        }
    }
    if parser.options.math {
        let rewritten = match latex::rewrite(&source) {
            Cow::Owned(rewritten) => Some(rewritten),
            Cow::Borrowed(_) => None,
        };
        if let Some(rewritten) = rewritten {
            source = Cow::Owned(rewritten);
        }
    }
    source
}

/// A Markdown part of the source and its syntax tree, whose positions are
/// offsets in it.
struct Tree<'s> {
    source: &'s str,
    root: Mdast,
}

fn parse_trees<'s>(
    parser: &Parser,
    source: &'s str,
    segments: &[Segment],
    out: &mut Vec<Tree<'s>>,
) {
    for segment in segments {
        match segment {
            Segment::Markdown(range) => {
                // Front matter is only the document's first lines.
                out.push(tree(parser, &source[range.clone()], range.start == 0));
            }
            Segment::Container(container) => parse_trees(parser, source, &container.children, out),
        }
    }
}

/// Markdown `text` parsed (`first`: the document's start). What is inserted
/// before parsing (ends of bare URLs, marks beside emphasis, escapes of
/// prose `$`) is taken out
/// of the tree again (`offsets.rs`): its positions are offsets in `text`.
fn tree<'s>(parser: &Parser, text: &'s str, first: bool) -> Tree<'s> {
    let mut inserted = Inserted::default();
    let mut ends = Vec::new();
    let ended = if parser.options.mdx {
        // MDX has no autolink literals.
        Cow::Borrowed(text)
    } else {
        autolink::end_urls(text, &mut ends)
    };
    inserted.insert(&ends, autolink::END.len_utf8());
    let mut marks = Vec::new();
    let marked = match cjk::mark(&ended, &mut marks) {
        Cow::Owned(marked) => Some(marked),
        Cow::Borrowed(_) => None,
    };
    let mut source = marked.map_or(ended, Cow::Owned);
    inserted.insert(&marks, cjk::MARK.len_utf8());
    let strip = !ends.is_empty() || !marks.is_empty();
    let mut root = Mdast(parse_tree(parser, &source, first));
    if parser.options.math {
        // Pairs of `$` that are prose: their opening `$` escaped, the text
        // is read again, as a whole (emphasis may span the pair); a
        // closing `$` may pair with a later one, so again until none is.
        // Defer escape validation until no prose `$` remains: intermediate
        // rounds can temporarily place an escaped `$` inside a still-open
        // prose math span, whereas at fixpoint any escape still outside
        // escapable text (inline code, autolink, or real math) is a literal
        // `\` and must be dropped.
        let mut opens = Vec::new();
        prose_math(&root, &source, &mut opens);
        if !opens.is_empty() {
            let base = source.into_owned();
            let mut escaped_dollars = Vec::new();
            let mut current = String::new();
            let mut settled = false;
            for _ in 0..32 {
                if opens.is_empty() {
                    if !retain_escapable_dollars(&root, &current, &mut escaped_dollars) {
                        settled = true;
                        break;
                    }
                } else {
                    let added: Vec<usize> = opens
                        .iter()
                        .map(|&open| to_base_offset(&escaped_dollars, open))
                        .collect();
                    escaped_dollars.extend(added);
                    escaped_dollars.sort_unstable();
                }
                current = with_escaped_dollars(&base, &escaped_dollars);
                root = Mdast(parse_tree(parser, &current, first));
                opens.clear();
                prose_math(&root, &current, &mut opens);
            }
            // Out of rounds: leftover prose may read as math, but never
            // leave a literal `\` inside inline code, autolinks, or math.
            while !settled && retain_escapable_dollars(&root, &current, &mut escaped_dollars) {
                current = with_escaped_dollars(&base, &escaped_dollars);
                root = Mdast(parse_tree(parser, &current, first));
            }
            if !escaped_dollars.is_empty() {
                inserted.insert(&escaped_dollars, 1);
            }
            source = Cow::Owned(current);
        }
    }
    if !inserted.is_empty() {
        offsets::restore(&mut root, &source, &inserted, strip);
    }
    Tree { source: text, root }
}

/// The ranges of the Markdown parts of `segments`, in order.
fn markdown_ranges(segments: &[Segment], out: &mut Vec<std::ops::Range<usize>>) {
    for segment in segments {
        match segment {
            Segment::Markdown(range) => out.push(range.clone()),
            Segment::Container(container) => markdown_ranges(&container.children, out),
        }
    }
}

/// The source of the link and footnote definitions of `trees` (their top
/// level), each on lines of its own.
fn definitions(trees: &[Tree<'_>]) -> String {
    let mut out = String::new();
    for tree in trees {
        let Some(children) = tree.root.children() else {
            continue;
        };
        for node in children {
            if matches!(node, Node::Definition(_) | Node::FootnoteDefinition(_))
                && let Some(p) = node.position()
                && let Some(text) = tree.source.get(p.start.offset..p.end.offset)
            {
                out.push_str(text);
                out.push_str("\n\n");
            }
        }
    }
    out
}

#[cfg(test)]
thread_local! {
    /// The longest text one `markdown-rs` parse read on this thread: a long
    /// text read in parts is never parsed whole.
    static LONGEST_PARSE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many bytes `markdown-rs` parses read on this thread, in all.
    static PARSED_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many texts were shown as their source ([`source_tree`]) on this
    /// thread.
    static SOURCES_SHOWN: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn parse_tree(parser: &Parser, text: &str, first: bool) -> Node {
    #[cfg(test)]
    {
        LONGEST_PARSE.with(|longest| longest.set(longest.get().max(text.len())));
        PARSED_BYTES.with(|bytes| bytes.set(bytes.get() + text.len()));
    }
    let mdx = parser.options.mdx;
    let read = to_mdast(text, &options(parser, first, mdx)).or_else(|error| {
        if !mdx {
            return Err(error);
        }
        // JSX not closed yet or a stray `{`: the text is then read as
        // Markdown.
        log::debug!("TextView: MDX not read ({error}), read as Markdown");
        to_mdast(text, &options(parser, first, false))
    });
    read.unwrap_or_else(|error| {
        log::warn!("TextView: Markdown shown as its source: {error}");
        source_tree(text)
    })
}

/// `text` as one paragraph of it as it is.
fn source_tree(text: &str) -> Node {
    #[cfg(test)]
    SOURCES_SHOWN.with(|shown| shown.set(shown.get() + 1));
    let last = text.rfind('\n').map_or(0, |i| i + 1);
    let position = Some(markdown::unist::Position::new(
        1,
        1,
        0,
        1 + text.bytes().filter(|&b| b == b'\n').count(),
        1 + text.len() - last,
        text.len(),
    ));
    let text = Node::Text(mdast::Text {
        value: text.to_owned(),
        position: position.clone(),
    });
    let paragraph = Node::Paragraph(mdast::Paragraph {
        children: vec![text],
        position: position.clone(),
    });
    Node::Root(mdast::Root {
        children: vec![paragraph],
        position,
    })
}

/// `markdown-rs`'s options for `parser`'s.
fn options(parser: &Parser, frontmatter: bool, mdx: bool) -> ParseOptions {
    let mut options = own_options(parser, frontmatter, mdx);
    for plugin in &parser.plugins.0 {
        plugin.configure(&mut options);
    }
    options
}

/// Whether `parser`'s plugins leave the syntax of a text as its options
/// make it: they turn no construct on or off (what else they configure,
/// as `gfm_strikethrough_single_tilde`, is read inside a paragraph).
fn plugins_keep_constructs(parser: &Parser) -> bool {
    parser.plugins.is_empty()
        || [true, false].into_iter().all(|first| {
            let mdx = parser.options.mdx;
            options(parser, first, mdx).constructs == own_options(parser, first, mdx).constructs
        })
}

/// [`options`] without the plugins'.
fn own_options(parser: &Parser, frontmatter: bool, mdx: bool) -> ParseOptions {
    let opts = &parser.options;
    let mut options = ParseOptions::gfm();
    // Single tildes occur in estimates and ranges, sometimes in the same paragraph.
    options.gfm_strikethrough_single_tilde = false;
    let c = &mut options.constructs;
    c.math_text = opts.math;
    c.math_flow = opts.math;
    c.frontmatter = frontmatter && opts.frontmatter;
    if mdx {
        // As `Constructs::mdx()`, without ESM (no parser for it here).
        c.autolink = false;
        c.code_indented = false;
        c.html_flow = false;
        c.html_text = false;
        c.mdx_expression_flow = true;
        c.mdx_expression_text = true;
        c.mdx_jsx_flow = true;
        c.mdx_jsx_text = true;
    }
    options
}

/// Formulas that are prose: `markdown-rs` pairs any two `$`, so "costs $5
/// and $10" holds a formula `5 and `. As Pandoc decides, a single `$`
/// opens a formula only before a non-space and closes one only after a
/// non-space not followed by a digit: the offsets of the opening `$` of
/// the other pairs go into `opens`, in order.
fn prose_math(node: &Node, source: &str, opens: &mut Vec<usize>) {
    prose_math_at(node, source, opens, 0);
}

fn prose_math_at(node: &Node, source: &str, opens: &mut Vec<usize>, depth: usize) {
    if depth >= MAX_DEPTH * 2 {
        return;
    }
    if let Node::InlineMath(math) = node
        && let Some(position) = &math.position
        && is_prose(source, position.start.offset, position.end.offset)
    {
        opens.push(position.start.offset);
        return;
    }
    for child in node.children().into_iter().flatten() {
        prose_math_at(child, source, opens, depth + 1);
    }
}

fn is_prose(source: &str, start: usize, end: usize) -> bool {
    let Some(literal) = source.get(start..end) else {
        return false;
    };
    if literal.starts_with("$$") {
        return false;
    }
    // Check raw source rather than `math.value`, which has surrounding spaces
    // stripped by `markdown-rs` (so `$ 5 and $` would otherwise look non-prose).
    let Some(raw) = literal.strip_prefix('$').and_then(|s| s.strip_suffix('$')) else {
        return false;
    };
    raw.starts_with(char::is_whitespace)
        || raw.ends_with(char::is_whitespace)
        || source[end..].starts_with(|c: char| c.is_ascii_digit())
}

fn with_escaped_dollars(base: &str, escaped_dollars: &[usize]) -> String {
    let mut out = String::with_capacity(base.len() + escaped_dollars.len());
    let mut at = 0;
    for &open in escaped_dollars {
        out.push_str(&base[at..open]);
        out.push('\\');
        at = open;
    }
    out.push_str(&base[at..]);
    out
}

fn to_base_offset(escaped_dollars: &[usize], offset: usize) -> usize {
    let mut lo = 0;
    let mut hi = escaped_dollars.len();
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if escaped_dollars[mid] + mid < offset {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    offset - lo
}

/// Drops any speculative `\` escape whose `\$` pair does not land inside a
/// `Node::Text` that decodes Markdown backslash escapes (excluding autolinks).
/// Returns `true` if any escape was dropped.
fn retain_escapable_dollars(root: &Node, source: &str, escaped_dollars: &mut Vec<usize>) -> bool {
    if escaped_dollars.is_empty() {
        return false;
    }
    let mut ranges = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node {
            Node::Text(_) => {
                if let Some(pos) = node.position() {
                    ranges.push(pos.start.offset..pos.end.offset);
                }
            }
            // Autolinks (`<https://…>` and GFM autolink literals) keep
            // backslashes literally inside their `Text` child.
            Node::Link(_)
                if node
                    .position()
                    .and_then(|p| source.get(p.start.offset..p.end.offset))
                    .is_none_or(|raw| !raw.starts_with('[')) => {}
            _ => {
                if let Some(children) = node.children() {
                    stack.extend(children.iter().rev());
                }
            }
        }
    }
    ranges.sort_unstable_by_key(|r| r.start);
    let prev_len = escaped_dollars.len();
    let mut idx = 0;
    escaped_dollars.retain(|&base_off| {
        // `markdown-rs` starts a leading escaped `Text` node at `$`, not `\`,
        // so check the `$` byte itself.
        let dollar_off = base_off + idx + 1;
        idx += 1;
        let pos = ranges.partition_point(|r| r.end <= dollar_off);
        ranges.get(pos).is_some_and(|r| r.contains(&dollar_off))
    });
    escaped_dollars.len() != prev_len
}

/// Reads the trees into the document.
struct Converter<'a> {
    parser: &'a Parser,
    /// The conversion it reads for (`ParseContext::conversion_id`).
    conversion: ConversionId,
    /// The source of the tree being read.
    source: &'a str,
    /// Link and image definitions by identifier.
    definitions: HashMap<&'a str, &'a mdast::Definition>,
    /// Footnote definitions by identifier, with the source of their tree.
    footnote_definitions: HashMap<&'a str, (&'a str, usize, usize, &'a mdast::FootnoteDefinition)>,
    /// Identifiers of the footnotes referred to, in the order of their
    /// first reference.
    footnote_order: Vec<&'a str>,
    footnote_index: HashMap<&'a str, u32>,
    slugger: Slugger,
    /// How deep the reading is.
    depth: usize,
    /// Whether single line breaks in the current block are kept as
    /// `Inline::Break` (off inside headings so anchors stay stable).
    preserve_line_breaks: bool,
    /// What the anchors and the footnote numbers of the blocks read depend
    /// on, recorded when set (`incremental::Edit`).
    trace: Option<Trace<'a>>,
    /// Side-channel source-map collector (enabled only when a [`SourceMap`] is requested).
    map_state: Option<MapState>,
}

/// Side-channel state attached to [`Converter`] when collecting [`BlockMap`]s.
struct MapState {
    /// Source base offset in prepared text for each parsed tree segment.
    tree_bases: Vec<usize>,
    /// Valid (non-repaired, non-appended-def) byte length for each parsed tree segment.
    tree_valid_lens: Vec<usize>,
    /// Base offset of the tree currently being converted.
    cur_base: usize,
    /// Valid length of the tree currently being converted.
    cur_valid_len: usize,
    /// Collected block maps for top-level blocks.
    block_maps: Vec<BlockMap>,
    /// Collected block maps for footnote child blocks.
    footnote_maps: Vec<BlockMap>,
    /// Whether we are currently converting footnote blocks (routes maps to `footnote_maps`).
    in_footnotes: bool,
}

/// The texts of the headings read (what their anchors are made of) and the
/// identifiers of the footnotes referred to, each in order.
#[derive(Default)]
struct Trace<'a> {
    headings: Vec<String>,
    notes: Vec<&'a str>,
}

impl<'a> Converter<'a> {
    fn new(parser: &'a Parser, trees: &'a [Tree<'a>], conversion: ConversionId) -> Self {
        let mut converter = Self {
            parser,
            conversion,
            source: "",
            definitions: HashMap::new(),
            footnote_definitions: HashMap::new(),
            footnote_order: Vec::new(),
            footnote_index: HashMap::new(),
            slugger: Slugger::default(),
            depth: 0,
            preserve_line_breaks: parser.options.preserve_line_breaks,
            trace: None,
            map_state: None,
        };
        for (idx, tree) in trees.iter().enumerate() {
            converter.collect(tree.source, idx, &tree.root);
        }
        converter
    }

    /// Rebinds footnote definitions to their original segment trees (ignoring
    /// appended definition copies past `orig_lens[idx]`) when multi-segment
    /// container documents re-parse segments with appended definitions.
    fn rebind_footnote_definitions(&mut self, trees: &'a [Tree<'a>], orig_lens: &[usize]) {
        self.footnote_definitions.clear();
        for (idx, (tree, &orig_len)) in trees.iter().zip(orig_lens).enumerate() {
            self.collect_footnotes_in_limit(tree.source, idx, orig_len, &tree.root, 0);
        }
    }

    fn collect_footnotes_in_limit(
        &mut self,
        source: &'a str,
        tree_idx: usize,
        orig_len: usize,
        node: &'a Node,
        depth: usize,
    ) {
        if depth >= MAX_DEPTH {
            return;
        }
        match node {
            Node::FootnoteDefinition(def) => {
                if def
                    .position
                    .as_ref()
                    .is_some_and(|p| p.start.offset < orig_len)
                {
                    self.footnote_definitions
                        .entry(&def.identifier)
                        .or_insert((source, tree_idx, orig_len, def));
                    for child in &def.children {
                        self.collect_footnotes_in_limit(source, tree_idx, orig_len, child, depth + 1);
                    }
                }
            }
            Node::Root(_)
            | Node::Blockquote(_)
            | Node::List(_)
            | Node::ListItem(_)
            | Node::MdxJsxFlowElement(_) => {
                for child in node.children().into_iter().flatten() {
                    self.collect_footnotes_in_limit(source, tree_idx, orig_len, child, depth + 1);
                }
            }
            _ => {}
        }
    }

    /// Enables side-channel [`BlockMap`] collection for this converter.
    pub(super) fn enable_maps(&mut self, tree_bases: Vec<usize>, tree_valid_lens: Vec<usize>) {
        let cur_base = tree_bases.first().copied().unwrap_or(0);
        let cur_valid_len = tree_valid_lens.first().copied().unwrap_or(usize::MAX);
        self.map_state = Some(MapState {
            tree_bases,
            tree_valid_lens,
            cur_base,
            cur_valid_len,
            block_maps: Vec::new(),
            footnote_maps: Vec::new(),
            in_footnotes: false,
        });
    }

    /// Drains all collected top-level block maps.
    pub(super) fn take_block_maps(&mut self) -> Vec<BlockMap> {
        self.map_state
            .as_mut()
            .map(|ms| std::mem::take(&mut ms.block_maps))
            .unwrap_or_default()
    }

    /// Drains all collected footnote child block maps.
    pub(super) fn take_footnote_maps(&mut self) -> Vec<BlockMap> {
        self.map_state
            .as_mut()
            .map(|ms| std::mem::take(&mut ms.footnote_maps))
            .unwrap_or_default()
    }

    /// Drains all collected block maps in `Document::plain_text` order (main then footnotes).
    pub(super) fn take_all_maps(&mut self) -> Vec<BlockMap> {
        let mut all = self.take_block_maps();
        all.extend(self.take_footnote_maps());
        all
    }

    /// Collects the definitions under `node` (the first of a name wins).
    fn collect(&mut self, source: &'a str, tree_idx: usize, node: &'a Node) {
        self.collect_at(source, tree_idx, node, 0);
    }

    fn collect_at(&mut self, source: &'a str, tree_idx: usize, node: &'a Node, depth: usize) {
        if depth >= MAX_DEPTH {
            return;
        }
        match node {
            Node::Definition(def) => {
                self.definitions.entry(&def.identifier).or_insert(def);
            }
            Node::FootnoteDefinition(def) => {
                self.footnote_definitions
                    .entry(&def.identifier)
                    .or_insert((source, tree_idx, source.len(), def));
                for child in &def.children {
                    self.collect_at(source, tree_idx, child, depth + 1);
                }
            }
            Node::Root(_)
            | Node::Blockquote(_)
            | Node::List(_)
            | Node::ListItem(_)
            | Node::MdxJsxFlowElement(_) => {
                for child in node.children().into_iter().flatten() {
                    self.collect_at(source, tree_idx, child, depth + 1);
                }
            }
            _ => {}
        }
    }

    fn segments(
        &mut self,
        segments: &[Segment],
        trees: &'a [Tree<'a>],
        next: &mut usize,
        out: &mut Vec<Block>,
    ) {
        for segment in segments {
            match segment {
                Segment::Markdown(_) => {
                    let tree_idx = *next;
                    let tree = &trees[tree_idx];
                    *next += 1;
                    self.source = tree.source;
                    if let Some(ms) = &mut self.map_state {
                        ms.cur_base = ms.tree_bases.get(tree_idx).copied().unwrap_or(0);
                        ms.cur_valid_len = ms
                            .tree_valid_lens
                            .get(tree_idx)
                            .copied()
                            .unwrap_or(tree.source.len());
                    }
                    if let Some(children) = tree.root.children() {
                        self.blocks_into(children, out);
                    }
                }
                Segment::Container(container) => {
                    let map_before = self.map_state.as_ref().map(|ms| ms.block_maps.len());
                    let mut children = Vec::new();
                    self.segments(&container.children, trees, next, &mut children);
                    let custom = Block::Custom(CustomNode {
                        name: container.name.clone(),
                        attributes: container.attributes.clone(),
                        children,
                        ..CustomNode::default()
                    });
                    if let (Some(ms), Some(before)) = (&mut self.map_state, map_before) {
                        let child_maps: Vec<BlockMap> = ms.block_maps.drain(before..).collect();
                        let combined = combine_child_block_maps(&child_maps, 2, block_units(&custom));
                        ms.block_maps.push(combined);
                    }
                    out.push(custom);
                }
            }
        }
    }

    /// The footnotes referred to, numbered; those their own text refers to
    /// come after.
    fn footnotes(&mut self) -> Vec<Footnote> {
        let mut footnotes = Vec::new();
        let mut i = 0;
        if let Some(ms) = &mut self.map_state {
            ms.in_footnotes = true;
        }
        while let Some(&id) = self.footnote_order.get(i) {
            i += 1;
            let Some(&(source, tree_idx, _, def)) = self.footnote_definitions.get(id) else {
                continue;
            };
            self.source = source;
            if let Some(ms) = &mut self.map_state {
                ms.cur_base = ms.tree_bases.get(tree_idx).copied().unwrap_or(0);
                ms.cur_valid_len = ms
                    .tree_valid_lens
                    .get(tree_idx)
                    .copied()
                    .unwrap_or(source.len());
            }
            let mut children = Vec::new();
            self.blocks_into(&def.children, &mut children);
            footnotes.push(Footnote {
                label: def.label.clone().unwrap_or_else(|| def.identifier.clone()),
                index: i as u32,
                children,
            });
        }
        if let Some(ms) = &mut self.map_state {
            ms.in_footnotes = false;
        }
        footnotes
    }

    /// A context for plugins reading with this converter.
    fn offer_block(&mut self, node: &Node) -> Option<Block> {
        let parser = self.parser;
        if parser.plugins.is_empty() {
            return None;
        }
        let (source, conversion) = (self.source, self.conversion);
        let mut cx = ParseContext {
            source,
            reader: self,
            conversion,
        };
        parser.plugins.0.iter().find_map(|p| p.block(node, &mut cx))
    }

    fn offer_inline(&mut self, node: &Node) -> Option<Inline> {
        let parser = self.parser;
        if parser.plugins.is_empty() {
            return None;
        }
        let (source, conversion) = (self.source, self.conversion);
        let mut cx = ParseContext {
            source,
            reader: self,
            conversion,
        };
        parser
            .plugins
            .0
            .iter()
            .find_map(|p| p.inline(node, &mut cx))
    }

    // --- Blocks -------------------------------------------------------------

    fn blocks_into(&mut self, nodes: &[Node], out: &mut Vec<Block>) {
        // The tree is read recursively, as it is shown: deeper content is
        // its text, so no input runs the stack out.
        if self.depth >= MAX_DEPTH {
            let text = plain_text(nodes);
            if !text.trim().is_empty() {
                out.push(Block::Paragraph {
                    content: vec![Inline::Text { text }],
                    align: ColumnAlign::None,
                });
            }
            return;
        }
        self.depth += 1;
        self.read_blocks(nodes, out);
        self.depth -= 1;
    }

    fn read_blocks(&mut self, nodes: &[Node], out: &mut Vec<Block>) {
        let collect_top = self.depth == 1 && self.map_state.is_some();
        let mut i = 0;
        while i < nodes.len() {
            let before = out.len();
            let end_idx;
            if let Some(block) = self.offer_block(&nodes[i]) {
                out.push(block);
                end_idx = i;
            } else if let Some(close) = self.html_element(nodes, i, out) {
                end_idx = close;
            } else if let Some(close) = self.aligned_element(nodes, i, out) {
                end_idx = close;
            } else {
                self.convert_block(&nodes[i], out);
                end_idx = i;
            }
            if collect_top && out.len() > before {
                let (cur_base, cur_valid_len, in_footnotes) = {
                    let ms = self.map_state.as_ref().unwrap();
                    (ms.cur_base, ms.cur_valid_len, ms.in_footnotes)
                };
                let new_blocks = &out[before..];
                let mut produced = Vec::with_capacity(new_blocks.len());
                if new_blocks.len() == 1 && end_idx == i {
                    produced.push(self.build_block_map(
                        cur_base,
                        cur_valid_len,
                        &nodes[i],
                        &new_blocks[0],
                    ));
                } else {
                    let start = nodes[i]
                        .position()
                        .map_or(0, |p| p.start.offset.min(cur_valid_len));
                    let end = nodes[end_idx]
                        .position()
                        .map_or(start, |p| p.end.offset.min(cur_valid_len));
                    for b in new_blocks {
                        let base = cur_base + start;
                        let mut builder = BlockMapBuilder::new(base);
                        let len = block_units(b);
                        if len > 0 && end > start {
                            builder.push_object(base..(cur_base + end), len);
                        } else if len > 0 {
                            builder.push_synthetic(len);
                        }
                        produced.push(builder.finish(len, base..(cur_base + end)));
                    }
                }
                if let Some(ms) = &mut self.map_state {
                    if in_footnotes {
                        ms.footnote_maps.extend(produced);
                    } else {
                        ms.block_maps.extend(produced);
                    }
                }
            }
            i = end_idx + 1;
        }
    }

    fn block(&mut self, node: &Node, out: &mut Vec<Block>) {
        self.blocks_into(std::slice::from_ref(node), out);
    }

    fn convert_block(&mut self, node: &Node, out: &mut Vec<Block>) {
        match node {
            Node::Root(root) => self.blocks_into(&root.children, out),
            Node::Paragraph(p) => {
                let content = self.content(&p.children);
                if !is_blank(&content) {
                    out.push(Block::paragraph(content));
                }
            }
            Node::Heading(h) => {
                let preserve = std::mem::replace(&mut self.preserve_line_breaks, false);
                let content = self.content(&h.children);
                self.preserve_line_breaks = preserve;
                let text = inlines_text(&content);
                let slug = self.slugger.slug(&text);
                if let Some(trace) = &mut self.trace {
                    trace.headings.push(text);
                }
                out.push(Block::Heading {
                    level: h.depth.clamp(1, 6),
                    content,
                    anchor: (!slug.is_empty()).then_some(slug),
                    align: ColumnAlign::None,
                });
            }
            Node::Blockquote(quote) => {
                let alert = self
                    .parser
                    .options
                    .alerts
                    .then(|| alert(&quote.children))
                    .flatten();
                let mut children = Vec::new();
                let alert = match alert {
                    Some((alert, first)) => {
                        if let Some(first) = first {
                            self.block(&first, &mut children);
                        }
                        self.blocks_into(&quote.children[1..], &mut children);
                        Some(alert)
                    }
                    None => {
                        self.blocks_into(&quote.children, &mut children);
                        None
                    }
                };
                out.push(Block::Blockquote { children, alert });
            }
            Node::List(list) => {
                let mut loose = list.spread;
                let items = list
                    .children
                    .iter()
                    .filter_map(|item| {
                        let Node::ListItem(item) = item else {
                            return None;
                        };
                        loose |= item.spread;
                        let mut children = Vec::new();
                        self.blocks_into(&item.children, &mut children);
                        Some(ListItem {
                            checked: item.checked,
                            children,
                        })
                    })
                    .collect();
                out.push(Block::List {
                    ordered: list.ordered,
                    start: list.start.unwrap_or(1),
                    loose,
                    items,
                });
            }
            Node::Code(code) => out.push(self.code(code)),
            Node::Math(math) => out.push(Block::Math {
                tex: math.value.clone(),
            }),
            Node::Html(h) => {
                if self.parser.options.html && !self.is_tag(&h.value) {
                    // `<US tech>` alone on its line: the lines it starts are
                    // Markdown, the tag text.
                    if self.depth < MAX_DEPTH {
                        out.extend(
                            self.parser
                                .markdown(&format!("\\{}", h.value.trim_start()))
                                .blocks,
                        );
                    } else {
                        out.push(Block::Paragraph {
                            content: literal_lines(&h.value),
                            align: ColumnAlign::None,
                        });
                    }
                } else if self.parser.options.html {
                    out.extend(html::blocks(self.parser, &h.value));
                } else {
                    out.push(Block::Paragraph {
                        content: literal_lines(&h.value),
                        align: ColumnAlign::None,
                    });
                }
            }
            Node::ThematicBreak(_) => out.push(Block::Rule),
            Node::Table(table) => out.push(self.table(table)),
            Node::Yaml(yaml) => out.push(Block::Custom(
                CustomNode::new("frontmatter").with_text(&yaml.value),
            )),
            Node::Toml(toml) => out.push(Block::Custom(
                CustomNode::new("frontmatter")
                    .with_text(&toml.value)
                    .with_attribute("format", "toml"),
            )),
            Node::MdxJsxFlowElement(el) => {
                let mut children = Vec::new();
                self.blocks_into(&el.children, &mut children);
                match &el.name {
                    Some(name) => {
                        let mut node = self.jsx(name, &el.attributes);
                        node.text = blocks_text(&children);
                        node.children = children;
                        out.push(Block::Custom(node));
                    }
                    // A fragment (`<>…</>`) is its content.
                    None => out.extend(children),
                }
            }
            Node::MdxFlowExpression(expr) => out.push(Block::Custom(
                CustomNode::new("expression").with_text(&expr.value),
            )),
            // Collected beforehand; ESM is not read.
            Node::Definition(_) | Node::FootnoteDefinition(_) | Node::MdxjsEsm(_) => {}
            // Inline nodes where blocks go (from a plugin's reading): a
            // paragraph of them.
            other => {
                let content = self.content(std::slice::from_ref(other));
                if !is_blank(&content) {
                    out.push(Block::paragraph(content));
                }
            }
        }
    }

    fn code(&mut self, code: &mdast::Code) -> Block {
        if let Some(lang) = &code.lang {
            let ext = self.parser.extensions.iter().find(|e| {
                e.language
                    .as_deref()
                    .is_some_and(|l| l.eq_ignore_ascii_case(lang))
            });
            if let Some(ext) = ext {
                let mut node = CustomNode::new(ext.name.as_ref()).with_text(&code.value);
                if let Some(meta) = &code.meta {
                    node = node.with_attribute("meta", meta);
                }
                return Block::Custom(node);
            }
            // GitHub shows fences of `math` as formulas.
            if self.parser.options.math && lang.eq_ignore_ascii_case("math") {
                return Block::Math {
                    tex: code.value.clone(),
                };
            }
        }
        Block::CodeBlock(CodeBlock {
            language: code.lang.clone(),
            meta: code.meta.clone(),
            code: code.value.clone(),
            ..CodeBlock::default()
        })
    }

    fn table(&mut self, table: &mdast::Table) -> Block {
        let mut rows = table.children.iter().filter_map(|row| match row {
            Node::TableRow(row) => Some(row),
            _ => None,
        });
        let head: Vec<TableCell> = rows.next().map(|r| self.row(r)).unwrap_or_default();
        let width = head.len();
        let rows = rows
            .map(|row| {
                let mut cells = self.row(row);
                cells.resize_with(width, TableCell::default);
                cells
            })
            .collect();
        Block::Table(Table {
            align: table
                .align
                .iter()
                .map(|a| match a {
                    AlignKind::Left => ColumnAlign::Left,
                    AlignKind::Center => ColumnAlign::Center,
                    AlignKind::Right => ColumnAlign::Right,
                    AlignKind::None => ColumnAlign::None,
                })
                .collect(),
            head,
            rows,
        })
    }

    fn row(&mut self, row: &mdast::TableRow) -> Vec<TableCell> {
        row.children
            .iter()
            .map(|cell| {
                TableCell::new(self.content(cell.children().map_or(&[][..], Vec::as_slice)))
            })
            .collect()
    }

    /// An HTML element whose opening and closing tags are blocks of their
    /// own with Markdown between them (`<details>`, a blank line, Markdown,
    /// `</details>`): read as one element holding the Markdown's blocks.
    /// Returns the index of its closing tag.
    fn html_element(&mut self, nodes: &[Node], at: usize, out: &mut Vec<Block>) -> Option<usize> {
        if !self.parser.options.html {
            return None;
        }
        let Node::Html(open) = &nodes[at] else {
            return None;
        };
        let name = unclosed_element(&open.value).filter(|name| is_element(self.parser, name))?;
        let close = matching_close(nodes, at, name)?;
        let Node::Html(close_node) = &nodes[close] else {
            return None;
        };
        let mut element = html::blocks(
            self.parser,
            &format!("{}\n{}", open.value, close_node.value.trim()),
        );
        let children = match element.last_mut() {
            Some(Block::Details { children, .. })
            | Some(Block::Blockquote { children, .. })
            | Some(Block::Custom(CustomNode { children, .. })) => children,
            _ => return None,
        };
        let mut inner = Vec::new();
        self.blocks_into(&nodes[at + 1..close], &mut inner);
        children.extend(inner);
        if let Some(Block::Custom(node)) = element.last_mut()
            && node.content.is_empty()
        {
            node.text = blocks_text(&node.children);
        }
        out.extend(element);
        Some(close)
    }

    /// An aligned HTML block whose opening and closing tags are blocks of
    /// their own with Markdown between them (a README's `<div
    /// align="center">`, a blank line, Markdown, `</div>`): the Markdown's
    /// paragraphs and headings take its alignment, as a browser's
    /// inherited `text-align`. Returns the index of its closing tag.
    fn aligned_element(
        &mut self,
        nodes: &[Node],
        at: usize,
        out: &mut Vec<Block>,
    ) -> Option<usize> {
        if !self.parser.options.html {
            return None;
        }
        let Node::Html(open) = &nodes[at] else {
            return None;
        };
        let name = unclosed_element(&open.value).filter(|name| html::is_element(name))?;
        let align = html::opening_align(self.parser, &open.value);
        if align.is_none() {
            return None;
        }
        let close = matching_close(nodes, at, name)?;
        let Node::Html(close_node) = &nodes[close] else {
            return None;
        };
        // What the opening tag's block holds after the tag, aligned by it.
        out.extend(html::blocks(
            self.parser,
            &format!("{}\n</{name}>", open.value),
        ));
        let mut inner = Vec::new();
        self.blocks_into(&nodes[at + 1..close], &mut inner);
        Block::align_all(&mut inner, align);
        out.extend(inner);
        // What follows the closing tag in its block.
        out.extend(html::blocks(self.parser, &close_node.value));
        Some(close)
    }

    // --- Inline content -----------------------------------------------------

    /// The inline content of a block: patterns applied.
    fn content(&mut self, nodes: &[Node]) -> Vec<Inline> {
        let content = self.inlines(nodes);
        common::apply_patterns(&self.parser.extensions, content)
    }

    fn inlines(&mut self, nodes: &[Node]) -> Vec<Inline> {
        if self.depth >= MAX_DEPTH {
            let text = plain_text(nodes);
            return vec![Inline::Text { text }];
        }
        self.depth += 1;
        let out = self.read_inlines(nodes);
        self.depth -= 1;
        common::without_links_and_images(&self.parser.options, out)
    }

    fn read_inlines(&mut self, nodes: &[Node]) -> Vec<Inline> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < nodes.len() {
            let node = &nodes[i];
            if let Some(inline) = self.offer_inline(node) {
                push(&mut out, inline);
            } else if let Some((close, fragment)) = self.inline_element(nodes, i) {
                match self.formatting_element(nodes, i, close) {
                    Some(inline) => out.push(inline),
                    None => extend(&mut out, html::inlines(self.parser, fragment)),
                }
                i = close;
            } else {
                self.convert_inline(node, &mut out);
            }
            i += 1;
        }
        out
    }

    /// An HTML element in text, `<b>x</b>`: its tags are nodes of their
    /// own, so the source from its opening tag to its closing tag is read
    /// as one fragment. Returns the index of the closing tag.
    fn inline_element(&self, nodes: &[Node], at: usize) -> Option<(usize, &'a str)> {
        let Node::Html(open) = &nodes[at] else {
            return None;
        };
        if !self.parser.options.html {
            return None;
        }
        let name = unclosed_element(&open.value).filter(|name| is_element(self.parser, name))?;
        let close = matching_close(nodes, at, name)?;
        let start = nodes[at].position()?.start.offset;
        let end = nodes[close].position()?.end.offset;
        Some((close, self.source.get(start..end)?))
    }

    /// A formatting element in text whose content is Markdown
    /// (`<strong>b *c*</strong>`: `c` is emphasized), as gpui-kit pairs
    /// formatting tags: the element as HTML reads its opening tag (a
    /// `<mark>`'s color, a `<span>`'s text color, a link's URL), holding the
    /// Markdown between its tags. `None` for other elements (and for a
    /// `<span>` or `<font>` without a color), read as HTML.
    fn formatting_element(&mut self, nodes: &[Node], open: usize, close: usize) -> Option<Inline> {
        /// Stands for the content while the opening tag is read.
        const CONTENT: &str = "\u{e000}";
        const FORMATTING: &[&str] = &[
            "a", "b", "cite", "del", "dfn", "em", "font", "i", "ins", "mark", "s", "small", "span",
            "strike", "strong", "sub", "sup", "u", "var",
        ];
        let Node::Html(tag) = &nodes[open] else {
            return None;
        };
        let name = unclosed_element(&tag.value)?.to_ascii_lowercase();
        if !FORMATTING.contains(&name.as_str()) {
            return None;
        }
        let read = html::inlines(self.parser, &format!("{}{CONTENT}</{name}>", tag.value));
        let [mut element] = <[Inline; 1]>::try_from(read).ok()?;
        let slot = match &mut element {
            Inline::Strong { content }
            | Inline::Emphasis { content }
            | Inline::Strikethrough { content }
            | Inline::Underline { content }
            | Inline::Highlight { content, .. }
            | Inline::TextStyle { content, .. }
            | Inline::Superscript { content }
            | Inline::Subscript { content }
            | Inline::Small { content }
            | Inline::Link { content, .. } => content,
            _ => return None,
        };
        if !matches!(slot.as_slice(), [Inline::Text { text }] if text == CONTENT) {
            return None;
        }
        *slot = self.inlines(&nodes[open + 1..close]);
        if let Inline::Link { content, .. } = &mut element {
            *content = unlink(std::mem::take(content));
        }
        Some(element)
    }

    fn push_inline_text(&self, out: &mut Vec<Inline>, text: &str) {
        if self.preserve_line_breaks {
            extend(out, literal_lines(text));
        } else {
            push_text(out, &text.replace('\n', " "));
        }
    }

    fn convert_inline(&mut self, node: &Node, out: &mut Vec<Inline>) {
        match node {
            // A soft line break is a space unless `preserve_line_breaks` is set.
            Node::Text(text) => self.push_inline_text(out, &text.value),
            Node::Emphasis(e) => out.push(Inline::Emphasis {
                content: self.inlines(&e.children),
            }),
            Node::Strong(s) => out.push(Inline::Strong {
                content: self.inlines(&s.children),
            }),
            Node::Delete(d) => out.push(Inline::Strikethrough {
                content: self.inlines(&d.children),
            }),
            Node::InlineCode(code) => out.push(Inline::Code {
                code: code.value.clone(),
            }),
            Node::InlineMath(math) => out.push(Inline::Math {
                tex: math.value.clone(),
            }),
            Node::Break(_) => out.push(Inline::Break),
            Node::Link(link) => out.push(Inline::Link {
                url: link.url.clone(),
                title: link.title.clone(),
                content: unlink(self.inlines(&link.children)),
            }),
            Node::LinkReference(link) => {
                let content = unlink(self.inlines(&link.children));
                match self.definitions.get(link.identifier.as_str()) {
                    Some(def) => out.push(Inline::Link {
                        url: def.url.clone(),
                        title: def.title.clone(),
                        content,
                    }),
                    None => self.literal(node, out),
                }
            }
            Node::Image(image) => out.push(Inline::Image(Image {
                src: image.url.clone(),
                alt: image.alt.clone(),
                title: image.title.clone(),
                ..Image::default()
            })),
            Node::ImageReference(image) => match self.definitions.get(image.identifier.as_str()) {
                Some(def) => out.push(Inline::Image(Image {
                    src: def.url.clone(),
                    alt: image.alt.clone(),
                    title: def.title.clone(),
                    ..Image::default()
                })),
                None => self.literal(node, out),
            },
            Node::FootnoteReference(note) => {
                let Some((&id, _)) = self
                    .footnote_definitions
                    .get_key_value(note.identifier.as_str())
                else {
                    return self.literal(node, out);
                };
                if let Some(trace) = &mut self.trace {
                    trace.notes.push(id);
                }
                let index = match self.footnote_index.get(id) {
                    Some(&index) => index,
                    None => {
                        self.footnote_order.push(id);
                        let index = self.footnote_order.len() as u32;
                        self.footnote_index.insert(id, index);
                        index
                    }
                };
                out.push(Inline::FootnoteReference {
                    label: note
                        .label
                        .clone()
                        .unwrap_or_else(|| note.identifier.clone()),
                    index,
                });
            }
            Node::Html(h) => {
                if self.parser.options.html && self.is_tag(&h.value) {
                    extend(out, html::inlines(self.parser, &h.value));
                } else {
                    self.push_inline_text(out, &h.value);
                }
            }
            Node::MdxJsxTextElement(el) => {
                let content = self.inlines(&el.children);
                match &el.name {
                    Some(name) => {
                        let mut node = self.jsx(name, &el.attributes);
                        node.text = inlines_text(&content);
                        node.content = content;
                        out.push(Inline::Custom(node));
                    }
                    None => extend(out, content),
                }
            }
            Node::MdxTextExpression(expr) => out.push(Inline::Custom(
                CustomNode::new("expression").with_text(&expr.value),
            )),
            // Blocks where inline content goes: their text.
            other => {
                if let Some(children) = other.children() {
                    let content = self.inlines(children);
                    extend(out, content);
                }
            }
        }
    }

    /// Whether HTML `html` is markup: it starts with a tag of an element
    /// ([`is_element`]), a comment, a declaration or an instruction.
    fn is_tag(&self, html: &str) -> bool {
        let inner = html.trim_start().strip_prefix('<').unwrap_or_default();
        let name = inner.strip_prefix('/').unwrap_or(inner);
        let len = name
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-')
            .count();
        len == 0 || is_element(self.parser, &name[..len])
    }

    /// Node `node` as the text it was written as.
    fn literal(&mut self, node: &Node, out: &mut Vec<Inline>) {
        if let Some(s) = node
            .position()
            .and_then(|p| self.source.get(p.start.offset..p.end.offset))
        {
            self.push_inline_text(out, s);
        } else {
            let text = plain_text(std::slice::from_ref(node));
            self.push_inline_text(out, &text);
        }
    }

    /// The custom node of a JSX element `name`: named by the extension
    /// declaring its tag, else by the tag.
    fn jsx(&self, name: &str, attributes: &[AttributeContent]) -> CustomNode {
        let ext = self.parser.extensions.iter().find(|e| {
            e.tag
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case(name))
        });
        let mut node = CustomNode::new(ext.map_or(name, |e| e.name.as_ref()));
        for attribute in attributes {
            // `{...spread}` names no attribute.
            let AttributeContent::Property(property) = attribute else {
                continue;
            };
            let value = match &property.value {
                None => "true".to_owned(),
                Some(AttributeValue::Literal(value)) => value.clone(),
                Some(AttributeValue::Expression(expr)) => expr.value.clone(),
            };
            node.attributes.insert(property.name.clone(), value);
        }
        node
    }
}

/// Whether `name` is an element of HTML or of one of `parser`'s `tag`
/// extensions: a tag of another name (`<US tech>`, `</Foo>`) is text.
fn is_element(parser: &Parser, name: &str) -> bool {
    html::is_element(name)
        || parser.extensions.iter().any(|ext| {
            ext.tag
                .as_deref()
                .is_some_and(|tag| tag.eq_ignore_ascii_case(name))
        })
}

impl ReadChildren for Converter<'_> {
    fn blocks(&mut self, _source: &str, nodes: &[Node]) -> Vec<Block> {
        let mut out = Vec::new();
        self.blocks_into(nodes, &mut out);
        out
    }

    fn inlines(&mut self, _source: &str, nodes: &[Node]) -> Vec<Inline> {
        Converter::inlines(self, nodes)
    }
}

/// The alert a quote's blocks make (GitHub's: the first line of its first
/// paragraph is `[!NOTE]`, ...), and that paragraph without it (`None`
/// when nothing else was in it).
fn alert(children: &[Node]) -> Option<(Alert, Option<Node>)> {
    let Some(Node::Paragraph(paragraph)) = children.first() else {
        return None;
    };
    let Some(Node::Text(text)) = paragraph.children.first() else {
        return None;
    };
    let rest = text.value.strip_prefix("[!")?;
    let end = rest.find(']')?;
    let alert = match rest[..end].to_ascii_uppercase().as_str() {
        "NOTE" => Alert::Note,
        "TIP" => Alert::Tip,
        "IMPORTANT" => Alert::Important,
        "WARNING" => Alert::Warning,
        "CAUTION" => Alert::Caution,
        _ => return None,
    };
    let rest = rest[end + 1..].trim_start_matches([' ', '\t']);
    let mut first = paragraph.clone();
    if rest.is_empty() {
        // The marker's line ends with the text node: the paragraph ends,
        // or a hard break follows.
        match paragraph.children.get(1) {
            None => {
                first.children.remove(0);
            }
            Some(Node::Break(_)) => {
                first.children.drain(..2);
            }
            Some(_) => return None,
        }
    } else {
        let rest = rest.strip_prefix('\n')?;
        if let Some(Node::Text(text)) = first.children.first_mut() {
            text.value = rest.to_owned();
        }
    }
    let first = (!first.children.is_empty()).then_some(Node::Paragraph(first));
    Some((alert, first))
}

/// The name of the element `html` opens and does not close (`<details>`,
/// `<b class="x">`), but not of void elements.
fn unclosed_element(html: &str) -> Option<&str> {
    let inner = html.trim_start().strip_prefix('<')?;
    let len = inner
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-')
        .count();
    if len == 0 || !inner.as_bytes()[0].is_ascii_alphabetic() {
        return None;
    }
    let name = &inner[..len];
    const VOID: &[&str] = &[
        "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source",
        "track", "wbr",
    ];
    if VOID.iter().any(|v| v.eq_ignore_ascii_case(name)) {
        return None;
    }
    let tag_end = inner.find('>')?;
    if inner[..tag_end].ends_with('/') {
        return None;
    }
    let closing = format!("</{}", name.to_ascii_lowercase());
    (!inner.to_ascii_lowercase().contains(&closing)).then_some(name)
}

/// Whether `html` is the closing tag of `name` (`</details>`).
fn is_closing_tag(html: &str, name: &str) -> bool {
    html.trim()
        .strip_prefix("</")
        .and_then(|rest| rest.strip_suffix('>'))
        .is_some_and(|rest| rest.trim().eq_ignore_ascii_case(name))
}

/// The sibling that closes the element `nodes[open]` opens.
fn matching_close(nodes: &[Node], open: usize, name: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (i, node) in nodes.iter().enumerate().skip(open + 1) {
        let Node::Html(html) = node else { continue };
        if unclosed_element(&html.value).is_some_and(|n| n.eq_ignore_ascii_case(name)) {
            depth += 1;
        } else if is_closing_tag(&html.value, name) {
            if depth == 0 {
                return Some(i);
            }
            depth -= 1;
        }
    }
    None
}

/// Text `text` as written, its line breaks kept.
fn literal_lines(text: &str) -> Vec<Inline> {
    let mut out = Vec::new();
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            out.push(Inline::Break);
        }
        push_text(&mut out, line);
    }
    out
}

/// Whether content shows nothing.
fn is_blank(content: &[Inline]) -> bool {
    content
        .iter()
        .all(|i| matches!(i, Inline::Text { text } if text.trim().is_empty()))
}

fn push_text(out: &mut Vec<Inline>, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(Inline::Text { text: last }) = out.last_mut() {
        last.push_str(text);
    } else {
        out.push(Inline::text(text));
    }
}

/// A link's `content` without the links in it, each replaced by its own
/// content: links do not contain links (GFM), and the parser still reads a
/// bare URL in a link's text (`[https://a.dev](https://b.dev)`) as one.
fn unlink(content: Vec<Inline>) -> Vec<Inline> {
    if !content.iter().any(has_link) {
        return content;
    }
    let mut out = Vec::with_capacity(content.len());
    for inline in content {
        match inline {
            Inline::Link { content, .. } => extend(&mut out, unlink(content)),
            mut other => {
                if let Some(content) = formatted_content(&mut other) {
                    *content = unlink(std::mem::take(content));
                }
                push(&mut out, other);
            }
        }
    }
    out
}

fn has_link(inline: &Inline) -> bool {
    match inline {
        Inline::Link { .. } => true,
        Inline::Strong { content }
        | Inline::Emphasis { content }
        | Inline::Strikethrough { content }
        | Inline::Underline { content }
        | Inline::Highlight { content, .. }
        | Inline::TextStyle { content, .. }
        | Inline::Superscript { content }
        | Inline::Subscript { content }
        | Inline::Small { content } => content.iter().any(has_link),
        _ => false,
    }
}

/// The content of a formatting inline (`Strong`, `Emphasis`, ...).
fn formatted_content(inline: &mut Inline) -> Option<&mut Vec<Inline>> {
    match inline {
        Inline::Strong { content }
        | Inline::Emphasis { content }
        | Inline::Strikethrough { content }
        | Inline::Underline { content }
        | Inline::Highlight { content, .. }
        | Inline::TextStyle { content, .. }
        | Inline::Superscript { content }
        | Inline::Subscript { content }
        | Inline::Small { content } => Some(content),
        _ => None,
    }
}

fn push(out: &mut Vec<Inline>, inline: Inline) {
    match inline {
        Inline::Text { text } => push_text(out, &text),
        other => out.push(other),
    }
}

fn extend(out: &mut Vec<Inline>, inlines: Vec<Inline>) {
    for inline in inlines {
        push(out, inline);
    }
}

/// The text of `blocks` ([`Block::plain_text`]), blank lines between.
fn blocks_text(blocks: &[Block]) -> String {
    let mut out = String::new();
    for (i, block) in blocks.iter().enumerate() {
        if i > 0 {
            out.push_str("\n\n");
        }
        out.push_str(&block.plain_text());
    }
    out
}

fn inlines_text(content: &[Inline]) -> String {
    let mut out = String::new();
    inline_text(content, &mut out);
    out
}

// --- SourceMap side-channel projection --------------------------------------

impl<'a> Converter<'a> {
    /// Builds a [`BlockMap`] for one top-level `block` converted from `node`.
    pub(super) fn build_block_map(
        &self,
        seg_base: usize,
        valid_len: usize,
        node: &Node,
        block: &Block,
    ) -> BlockMap {
        let valid_len = valid_len.min(self.source.len());
        let (rel_start, rel_end) = node
            .position()
            .map_or((0, 0), |p| (p.start.offset.min(valid_len), p.end.offset.min(valid_len)));
        let abs_range = (seg_base + rel_start)..(seg_base + rel_end.max(rel_start));
        let mut builder = BlockMapBuilder::new(abs_range.start);
        self.map_block_pieces(
            &mut builder,
            seg_base,
            valid_len,
            node,
            block,
            self.parser.options.preserve_line_breaks,
        );
        builder.finish(block_units(block), abs_range)
    }

    fn map_block_pieces(
        &self,
        builder: &mut BlockMapBuilder,
        seg_base: usize,
        valid_len: usize,
        node: &Node,
        block: &Block,
        preserve_line_breaks: bool,
    ) {
        let (n_start, n_end) = node
            .position()
            .map_or((0, 0), |p| (p.start.offset.min(valid_len), p.end.offset.min(valid_len)));
        match (node, block) {
            (Node::Paragraph(p), Block::Paragraph { .. }) => {
                self.map_inline_nodes(
                    builder,
                    seg_base,
                    valid_len,
                    n_start,
                    n_end,
                    &p.children,
                    preserve_line_breaks,
                );
            }
            (Node::Heading(h), Block::Heading { .. }) => {
                self.map_inline_nodes(
                    builder,
                    seg_base,
                    valid_len,
                    n_start,
                    n_end,
                    &h.children,
                    false,
                );
            }
            (Node::Blockquote(quote), Block::Blockquote { children, alert: block_alert }) => {
                let mut md_children: &[Node] = &quote.children;
                let mut doc_children: &[Block] = children;
                let mut first_done = false;
                if block_alert.is_some()
                    && let Some((_, first)) = alert(&quote.children)
                {
                    if first.is_some()
                        && let (Some(Node::Paragraph(p)), Some(Block::Paragraph { .. })) =
                            (quote.children.first(), children.first())
                    {
                        self.map_alert_first_paragraph(
                            builder,
                            seg_base,
                            valid_len,
                            p,
                            preserve_line_breaks,
                        );
                        md_children = &quote.children[1..];
                        doc_children = &children[1..];
                        first_done = true;
                    } else if first.is_none() {
                        if let Some(first_node) = quote.children.first()
                            && let Some(pos) = first_node.position()
                        {
                            let a = seg_base + pos.start.offset.min(valid_len);
                            let b = seg_base + pos.end.offset.min(valid_len);
                            builder.push_hidden(a..b);
                        }
                        md_children = &quote.children[1..];
                    }
                }
                let mut m_iter = md_children.iter().filter(|n| !is_non_emitting_block(n));
                for (idx, child_block) in doc_children.iter().enumerate() {
                    if first_done || idx > 0 {
                        builder.push_synthetic(2);
                    }
                    if let Some(md_child) = m_iter.next() {
                        self.map_block_pieces(
                            builder,
                            seg_base,
                            valid_len,
                            md_child,
                            child_block,
                            preserve_line_breaks,
                        );
                    } else {
                        builder.push_synthetic(block_units(child_block));
                    }
                }
            }
            (Node::List(list), Block::List { items, .. }) => {
                let mut md_items = list.children.iter().filter_map(|n| match n {
                    Node::ListItem(item) => Some(item),
                    _ => None,
                });
                for (i, doc_item) in items.iter().enumerate() {
                    if i > 0 {
                        builder.push_synthetic(1);
                    }
                    if let Some(md_item) = md_items.next() {
                        let mut md_blocks =
                            md_item.children.iter().filter(|n| !is_non_emitting_block(n));
                        for (j, child_block) in doc_item.children.iter().enumerate() {
                            if j > 0 {
                                builder.push_synthetic(1);
                            }
                            if let Some(md_child) = md_blocks.next() {
                                self.map_block_pieces(
                                    builder,
                                    seg_base,
                                    valid_len,
                                    md_child,
                                    child_block,
                                    preserve_line_breaks,
                                );
                            } else {
                                builder.push_synthetic(block_units(child_block));
                            }
                        }
                    } else {
                        for (j, child_block) in doc_item.children.iter().enumerate() {
                            if j > 0 {
                                builder.push_synthetic(1);
                            }
                            builder.push_synthetic(block_units(child_block));
                        }
                    }
                }
            }
            (Node::Code(_), Block::CodeBlock(code)) => {
                self.map_code_block(builder, seg_base, n_start, n_end, &code.code);
            }
            (Node::Table(md_table), Block::Table(doc_table)) => {
                let mut md_rows = md_table.children.iter().filter_map(|r| match r {
                    Node::TableRow(row) => Some(row),
                    _ => None,
                });
                for (r_idx, doc_row) in doc_table.all_rows().enumerate() {
                    if r_idx > 0 {
                        builder.push_synthetic(1);
                    }
                    let md_row = md_rows.next();
                    for (c_idx, doc_cell) in doc_row.iter().enumerate() {
                        if c_idx > 0 {
                            builder.push_synthetic(1);
                        }
                        if let Some(md_cell) = md_row.and_then(|r| r.children.get(c_idx)) {
                            let (cs, ce) = md_cell.position().map_or((0, 0), |p| {
                                (p.start.offset.min(valid_len), p.end.offset.min(valid_len))
                            });
                            let cell_children = md_cell.children().map_or(&[][..], Vec::as_slice);
                            self.map_inline_nodes(
                                builder,
                                seg_base,
                                valid_len,
                                cs,
                                ce,
                                cell_children,
                                preserve_line_breaks,
                            );
                        } else {
                            let len = super::search::inlines_units(&doc_cell.content);
                            builder.push_synthetic(len);
                        }
                    }
                }
            }
            (Node::ThematicBreak(_), Block::Rule) => {
                builder.push_hidden((seg_base + n_start)..(seg_base + n_end));
            }
            (_, other) => {
                let len = block_units(other);
                if n_end > n_start {
                    builder.push_object((seg_base + n_start)..(seg_base + n_end), len);
                } else {
                    builder.push_synthetic(len);
                }
            }
        }
    }

    fn map_alert_first_paragraph(
        &self,
        builder: &mut BlockMapBuilder,
        seg_base: usize,
        valid_len: usize,
        paragraph: &mdast::Paragraph,
        preserve_line_breaks: bool,
    ) {
        let Some(Node::Text(first_text)) = paragraph.children.first() else {
            return;
        };
        let (ts, te) = first_text
            .position
            .as_ref()
            .map_or((0, 0), |p| (p.start.offset.min(valid_len), p.end.offset.min(valid_len)));
        let raw = self.source.get(ts..te).unwrap_or("");
        let rest_in_val = first_text
            .value
            .find(']')
            .and_then(|end| first_text.value[end + 1..].find('\n').map(|nl| end + 1 + nl + 1));
        if let Some(val_start) = rest_in_val {
            // Skip past the `[!KIND]...\n` line in `raw` as Hidden, then map the rest.
            let raw_body_start = raw
                .find('\n')
                .map(|nl| {
                    let mut i = nl + 1;
                    while i < raw.len() && matches!(raw.as_bytes()[i], b' ' | b'\t') {
                        i += 1;
                    }
                    if raw.as_bytes().get(i) == Some(&b'>') {
                        i += 1;
                        if raw.as_bytes().get(i) == Some(&b' ') {
                            i += 1;
                        }
                    }
                    i
                })
                .unwrap_or(raw.len());
            builder.push_hidden((seg_base + ts)..(seg_base + ts + raw_body_start));
            map_text_lockstep(
                builder,
                &raw[raw_body_start..],
                seg_base + ts + raw_body_start,
                &first_text.value[val_start..],
                preserve_line_breaks,
            );
            let tail_start = te;
            let tail_end = paragraph
                .position
                .as_ref()
                .map_or(te, |p| p.end.offset.min(valid_len));
            if paragraph.children.len() > 1 {
                self.map_inline_nodes(
                    builder,
                    seg_base,
                    valid_len,
                    tail_start,
                    tail_end,
                    &paragraph.children[1..],
                    preserve_line_breaks,
                );
            }
        } else {
            // Marker ended with a hard Break: skip children[0..2].
            let skip = if matches!(paragraph.children.get(1), Some(Node::Break(_))) {
                2
            } else {
                1
            };
            let after_start = paragraph
                .children
                .get(skip)
                .and_then(|n| n.position())
                .map_or(te, |p| p.start.offset.min(valid_len));
            builder.push_hidden((seg_base + ts)..(seg_base + after_start));
            let p_end = paragraph
                .position
                .as_ref()
                .map_or(after_start, |p| p.end.offset.min(valid_len));
            if skip < paragraph.children.len() {
                self.map_inline_nodes(
                    builder,
                    seg_base,
                    valid_len,
                    after_start,
                    p_end,
                    &paragraph.children[skip..],
                    preserve_line_breaks,
                );
            }
        }
    }

    fn map_code_block(
        &self,
        builder: &mut BlockMapBuilder,
        seg_base: usize,
        start: usize,
        end: usize,
        code: &str,
    ) {
        let Some(raw) = self.source.get(start..end) else {
            builder.push_synthetic(units(code.trim_end_matches('\n')));
            return;
        };
        let trimmed = code.trim_end_matches('\n');
        let first_nl = raw.find('\n');
        let first_line = first_nl.map_or(raw, |nl| &raw[..nl]);
        let trimmed_first = first_line.trim_start_matches([' ', '>']);
        let fenced = (trimmed_first.starts_with("```") || trimmed_first.starts_with("~~~"))
            && first_nl.is_some();

        let (mut raw_pos, fence_indent) = if fenced {
            let nl = first_nl.unwrap();
            let indent = first_line
                .bytes()
                .take_while(|&b| b == b' ')
                .count()
                .min(3);
            builder.push_hidden((seg_base + start)..(seg_base + start + nl + 1));
            (nl + 1, indent)
        } else {
            (0, 4)
        };

        if trimmed.is_empty() {
            if raw_pos < raw.len() {
                builder.push_hidden((seg_base + start + raw_pos)..(seg_base + end));
            }
            return;
        }

        let lines: Vec<&str> = trimmed.split('\n').collect();
        for (idx, line) in lines.iter().enumerate() {
            if idx > 0 {
                // Previous raw line's `\n` maps to `\n` in plain text.
                if raw_pos > 0 && raw.as_bytes().get(raw_pos - 1) == Some(&b'\n') {
                    let nl_abs = seg_base + start + raw_pos - 1;
                    builder.push_literal(nl_abs..(nl_abs + 1), "\n");
                } else {
                    builder.push_synthetic(1);
                }
            }
            if raw_pos >= raw.len() {
                builder.push_synthetic(units(line));
                continue;
            }
            let rel_nl = raw[raw_pos..].find('\n');
            let line_end = rel_nl.map_or(raw.len(), |i| raw_pos + i);
            let raw_line = &raw[raw_pos..line_end];

            // Compute exact stripped prefix on this raw line.
            let prefix_len = code_line_prefix_len(raw_line, line, fence_indent, fenced);
            if let Some(strip) = prefix_len {
                if strip > 0 {
                    builder.push_hidden((seg_base + start + raw_pos)..(seg_base + start + raw_pos + strip));
                }
                let body_abs = seg_base + start + raw_pos + strip;
                builder.push_literal(body_abs..(body_abs + line.len()), line);
                let after = raw_pos + strip + line.len();
                if after < line_end {
                    builder.push_hidden((seg_base + start + after)..(seg_base + start + line_end));
                }
            } else {
                builder.push_decoded(
                    (seg_base + start + raw_pos)..(seg_base + start + line_end),
                    units(line),
                );
            }
            raw_pos = rel_nl.map_or(raw.len(), |i| raw_pos + i + 1);
        }
        if raw_pos < raw.len() {
            builder.push_hidden((seg_base + start + raw_pos)..(seg_base + end));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn map_inline_nodes(
        &self,
        builder: &mut BlockMapBuilder,
        seg_base: usize,
        valid_len: usize,
        parent_start: usize,
        parent_end: usize,
        nodes: &[Node],
        preserve_line_breaks: bool,
    ) {
        let mut cursor_src = parent_start;
        let mut i = 0;
        while i < nodes.len() {
            let node = &nodes[i];
            let (ns, ne) = node.position().map_or((cursor_src, cursor_src), |p| {
                (p.start.offset.min(valid_len), p.end.offset.min(valid_len))
            });
            if ns > cursor_src {
                builder.push_hidden((seg_base + cursor_src)..(seg_base + ns));
            }
            // Paired inline HTML formatting element (`<strong>b *c*</strong>`).
            if let Some((close, fragment)) = self.inline_element(nodes, i) {
                let close_end = nodes[close]
                    .position()
                    .map_or(ne, |p| p.end.offset.min(valid_len));
                if is_inline_formatting_open(node) {
                    builder.push_hidden((seg_base + ns)..(seg_base + ne));
                    let inner_end = nodes[close]
                        .position()
                        .map_or(close_end, |p| p.start.offset.min(valid_len));
                    self.map_inline_nodes(
                        builder,
                        seg_base,
                        valid_len,
                        ne,
                        inner_end,
                        &nodes[i + 1..close],
                        preserve_line_breaks,
                    );
                    builder.push_hidden((seg_base + inner_end)..(seg_base + close_end));
                } else {
                    let inlines = html::inlines(self.parser, fragment);
                    let len = super::search::inlines_units(&inlines);
                    builder.push_object((seg_base + ns)..(seg_base + close_end), len);
                }
                cursor_src = close_end.max(cursor_src);
                i = close + 1;
                continue;
            }

            match node {
                Node::Text(t) => {
                    let raw = self.source.get(ns..ne).unwrap_or("");
                    map_text_lockstep(builder, raw, seg_base + ns, &t.value, preserve_line_breaks);
                }
                Node::Emphasis(e) => {
                    self.map_inline_nodes(
                        builder,
                        seg_base,
                        valid_len,
                        ns,
                        ne,
                        &e.children,
                        preserve_line_breaks,
                    );
                }
                Node::Strong(s) => {
                    self.map_inline_nodes(
                        builder,
                        seg_base,
                        valid_len,
                        ns,
                        ne,
                        &s.children,
                        preserve_line_breaks,
                    );
                }
                Node::Delete(d) => {
                    self.map_inline_nodes(
                        builder,
                        seg_base,
                        valid_len,
                        ns,
                        ne,
                        &d.children,
                        preserve_line_breaks,
                    );
                }
                Node::Link(link) => {
                    self.map_inline_nodes(
                        builder,
                        seg_base,
                        valid_len,
                        ns,
                        ne,
                        &link.children,
                        preserve_line_breaks,
                    );
                }
                Node::LinkReference(link) => {
                    if self.definitions.contains_key(link.identifier.as_str()) {
                        self.map_inline_nodes(
                            builder,
                            seg_base,
                            valid_len,
                            ns,
                            ne,
                            &link.children,
                            preserve_line_breaks,
                        );
                    } else if let Some(raw) = self.source.get(ns..ne) {
                        map_text_lockstep(builder, raw, seg_base + ns, raw, preserve_line_breaks);
                    }
                }
                Node::InlineCode(code) => {
                    self.map_inline_code(builder, seg_base, ns, ne, &code.value);
                }
                Node::InlineMath(math) => {
                    builder.push_object((seg_base + ns)..(seg_base + ne), units(&math.value));
                }
                Node::Break(_) => {
                    builder.push_decoded((seg_base + ns)..(seg_base + ne), 1);
                }
                Node::Image(img) => {
                    if img.alt.is_empty() {
                        builder.push_hidden((seg_base + ns)..(seg_base + ne));
                    } else {
                        builder.push_object((seg_base + ns)..(seg_base + ne), units(&img.alt));
                    }
                }
                Node::ImageReference(img) => {
                    if self.definitions.contains_key(img.identifier.as_str()) {
                        if img.alt.is_empty() {
                            builder.push_hidden((seg_base + ns)..(seg_base + ne));
                        } else {
                            builder.push_object((seg_base + ns)..(seg_base + ne), units(&img.alt));
                        }
                    } else if let Some(raw) = self.source.get(ns..ne) {
                        map_text_lockstep(builder, raw, seg_base + ns, raw, preserve_line_breaks);
                    }
                }
                Node::FootnoteReference(note) => {
                    if let Some(&idx) = self.footnote_index.get(note.identifier.as_str()) {
                        let len = 3 + idx.checked_ilog10().unwrap_or(0);
                        builder.push_object((seg_base + ns)..(seg_base + ne), len);
                    } else if let Some(raw) = self.source.get(ns..ne) {
                        map_text_lockstep(builder, raw, seg_base + ns, raw, preserve_line_breaks);
                    }
                }
                Node::Html(h) => {
                    if self.parser.options.html && self.is_tag(&h.value) {
                        let inlines = html::inlines(self.parser, &h.value);
                        let len = super::search::inlines_units(&inlines);
                        if len == 0 {
                            builder.push_hidden((seg_base + ns)..(seg_base + ne));
                        } else {
                            builder.push_object((seg_base + ns)..(seg_base + ne), len);
                        }
                    } else if let Some(raw) = self.source.get(ns..ne) {
                        map_text_lockstep(builder, raw, seg_base + ns, &h.value, preserve_line_breaks);
                    }
                }
                Node::MdxJsxTextElement(el) => {
                    self.map_inline_nodes(
                        builder,
                        seg_base,
                        valid_len,
                        ns,
                        ne,
                        &el.children,
                        preserve_line_breaks,
                    );
                }
                Node::MdxTextExpression(expr) => {
                    builder.push_object((seg_base + ns)..(seg_base + ne), units(&expr.value));
                }
                other => {
                    if let Some(children) = other.children() {
                        self.map_inline_nodes(
                            builder,
                            seg_base,
                            valid_len,
                            ns,
                            ne,
                            children,
                            preserve_line_breaks,
                        );
                    }
                }
            }
            cursor_src = ne.max(cursor_src);
            i += 1;
        }
        if parent_end > cursor_src {
            builder.push_hidden((seg_base + cursor_src)..(seg_base + parent_end));
        }
    }

    fn map_inline_code(
        &self,
        builder: &mut BlockMapBuilder,
        seg_base: usize,
        ns: usize,
        ne: usize,
        value: &str,
    ) {
        let Some(raw) = self.source.get(ns..ne) else {
            builder.push_synthetic(units(value));
            return;
        };
        let ticks = raw.bytes().take_while(|&b| b == b'`').count();
        if ticks == 0 || raw.len() < 2 * ticks || !raw.ends_with(&raw[..ticks]) {
            builder.push_decoded((seg_base + ns)..(seg_base + ne), units(value));
            return;
        }
        let inner = &raw[ticks..raw.len() - ticks];
        let stripped = inner.len() >= 2
            && inner.starts_with([' ', '\n'])
            && inner.ends_with([' ', '\n'])
            && inner.bytes().any(|b| !matches!(b, b' ' | b'\n'));
        let pad = usize::from(stripped);
        let body_start = ticks + pad;
        let body_end = raw.len() - ticks - pad;
        builder.push_hidden((seg_base + ns)..(seg_base + ns + body_start));
        map_text_lockstep(
            builder,
            &raw[body_start..body_end],
            seg_base + ns + body_start,
            value,
            false,
        );
        builder.push_hidden((seg_base + ns + body_end)..(seg_base + ne));
    }
}

fn is_non_emitting_block(node: &Node) -> bool {
    matches!(
        node,
        Node::Definition(_) | Node::FootnoteDefinition(_) | Node::MdxjsEsm(_)
    )
}

fn is_inline_formatting_open(node: &Node) -> bool {
    const FORMATTING: &[&str] = &[
        "a", "b", "cite", "del", "dfn", "em", "font", "i", "ins", "mark", "s", "small", "span",
        "strike", "strong", "sub", "sup", "u", "var",
    ];
    let Node::Html(tag) = node else {
        return false;
    };
    unclosed_element(&tag.value)
        .is_some_and(|name| FORMATTING.contains(&name.to_ascii_lowercase().as_str()))
}

fn code_line_prefix_len(raw_line: &str, line: &str, fence_indent: usize, fenced: bool) -> Option<usize> {
    if fenced {
        let leading_spaces = raw_line.bytes().take_while(|&b| b == b' ').count();
        let strip = fence_indent.min(leading_spaces);
        if &raw_line[strip..] == line {
            return Some(strip);
        }
    }
    if raw_line.ends_with(line) {
        let prefix = &raw_line[..raw_line.len() - line.len()];
        if prefix.bytes().all(|b| matches!(b, b' ' | b'\t' | b'>')) {
            return Some(prefix.len());
        }
    }
    None
}

/// Deterministic lockstep scanner mapping a `Node::Text`'s raw Markdown slice
/// `raw` (at absolute byte offset `abs_start`) to its decoded string `val`
/// (with soft breaks folded to spaces unless `preserve_line_breaks` is set).
fn map_text_lockstep(
    builder: &mut BlockMapBuilder,
    raw: &str,
    abs_start: usize,
    val: &str,
    preserve_line_breaks: bool,
) {
    if raw.is_empty() {
        if !val.is_empty() {
            builder.push_synthetic(units(val));
        }
        return;
    }
    if raw == val && (preserve_line_breaks || !raw.contains('\n')) {
        builder.push_literal(abs_start..(abs_start + raw.len()), raw);
        return;
    }
    let rb = raw.as_bytes();
    let vb = val.as_bytes();
    let mut ri = 0usize;
    let mut vi = 0usize;
    let mut lit_start: Option<usize> = None;

    let flush_lit = |builder: &mut BlockMapBuilder, lit_start: &mut Option<usize>, ri: usize| {
        if let Some(rs) = lit_start.take()
            && rs < ri
        {
            builder.push_literal((abs_start + rs)..(abs_start + ri), &raw[rs..ri]);
        }
    };

    while ri < rb.len() && vi < vb.len() {
        // 1) Soft line break (`\n` in `val`, mapped to space unless `preserve_line_breaks`).
        if vb[vi] == b'\n' {
            let mut s = ri;
            while s < rb.len() && matches!(rb[s], b' ' | b'\t') {
                s += 1;
            }
            if rb.get(s) == Some(&b'\n') {
                flush_lit(builder, &mut lit_start, ri);
                let mut e = s + 1;
                while e < rb.len() && matches!(rb[e], b' ' | b'\t') {
                    e += 1;
                }
                // Continuation inside blockquote (`> `): skip prefix when not present in `val`.
                while e < rb.len() && rb[e] == b'>' && vb.get(vi + 1) != Some(&b'>') {
                    e += 1;
                    if rb.get(e) == Some(&b' ') || rb.get(e) == Some(&b'\t') {
                        e += 1;
                    }
                    while e < rb.len() && matches!(rb[e], b' ' | b'\t') {
                        e += 1;
                    }
                }
                if preserve_line_breaks && ri == s && e == s + 1 {
                    builder.push_literal((abs_start + ri)..(abs_start + e), "\n");
                } else {
                    builder.push_decoded((abs_start + ri)..(abs_start + e), 1);
                }
                ri = e;
                vi += 1;
                continue;
            }
        }
        // 2) Backslash escape (`\` + ASCII punctuation -> punctuation).
        if rb[ri] == b'\\'
            && let Some(&next_b) = rb.get(ri + 1)
            && next_b.is_ascii_punctuation()
            && vb[vi] == next_b
            && (next_b != b'\\' || rb.len() - ri > vb.len() - vi)
        {
            flush_lit(builder, &mut lit_start, ri);
            builder.push_decoded((abs_start + ri)..(abs_start + ri + 2), 1);
            ri += 2;
            vi += 1;
            continue;
        }
        // 3) HTML character reference (`&amp;`, `&#39;`, `&#x1F600;`, ...).
        if rb[ri] == b'&'
            && let Some(semi_rel) = find_entity_end(&raw[ri..])
        {
            let ent_end = ri + semi_rel + 1;
            let entity = &raw[ri..ent_end];
            if entity_matches_value(entity, &val[vi..], rb.len() - ri, vb.len() - vi)
                && let Some(v_bytes) = entity_value_bytes(entity, &val[vi..], &raw[ent_end..])
            {
                flush_lit(builder, &mut lit_start, ri);
                let u16_len = units(&val[vi..vi + v_bytes]);
                builder.push_decoded((abs_start + ri)..(abs_start + ent_end), u16_len);
                ri = ent_end;
                vi += v_bytes;
                continue;
            }
        }
        // 4) Verbatim matching character.
        let rc = raw[ri..].chars().next().unwrap();
        let vc = val[vi..].chars().next().unwrap();
        if rc == vc {
            lit_start.get_or_insert(ri);
            ri += rc.len_utf8();
            vi += vc.len_utf8();
            continue;
        }
        // 5) Fallback: remaining raw -> remaining val as a single Decoded piece.
        flush_lit(builder, &mut lit_start, ri);
        builder.push_decoded((abs_start + ri)..(abs_start + rb.len()), units(&val[vi..]));
        ri = rb.len();
        vi = vb.len();
        break;
    }

    flush_lit(builder, &mut lit_start, ri);
    if vi < vb.len() {
        let rest_u16 = units(&val[vi..]);
        if ri < rb.len() {
            builder.push_decoded((abs_start + ri)..(abs_start + rb.len()), rest_u16);
        } else {
            builder.push_synthetic(rest_u16);
        }
    } else if ri < rb.len() {
        builder.push_hidden((abs_start + ri)..(abs_start + rb.len()));
    }
}

/// Finds the relative offset of `;` ending a valid HTML character reference at the
/// start of `s`, or `None`.
fn find_entity_end(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.first() != Some(&b'&') {
        return None;
    }
    let max = bytes.len().min(34);
    for (i, &b) in bytes.iter().enumerate().take(max).skip(1) {
        if b == b';' {
            return (i >= 2).then_some(i);
        }
        if !(b.is_ascii_alphanumeric() || (i == 1 && b == b'#')) {
            return None;
        }
    }
    None
}

fn entity_matches_value(entity: &str, val_rest: &str, raw_rem: usize, val_rem: usize) -> bool {
    if val_rest.is_empty() {
        return false;
    }
    let first = val_rest.chars().next().unwrap();
    if let Some(num) = entity.strip_prefix("&#").and_then(|s| s.strip_suffix(';')) {
        if val_rest.starts_with(entity) {
            return false;
        }
        let code = if let Some(hex) = num.strip_prefix(['x', 'X']) {
            u32::from_str_radix(hex, 16).ok()
        } else {
            num.parse::<u32>().ok()
        };
        if let Some(cp) = code {
            let expected = char::from_u32(cp).unwrap_or('\u{FFFD}');
            return first == expected || first == '\u{FFFD}';
        }
        return false;
    }
    // Named entity: `&amp;` decodes to `&` (shrinking length by 4 bytes).
    if entity.eq_ignore_ascii_case("&amp;") {
        return first == '&' && raw_rem > val_rem;
    }
    if val_rest.starts_with(entity) {
        return false;
    }
    first != '&'
}

fn entity_value_bytes(entity: &str, val_rest: &str, raw_after: &str) -> Option<usize> {
    let mut chars = val_rest.chars();
    let first = chars.next()?;
    let mut len = first.len_utf8();
    if !entity.starts_with("&#")
        && let Some(second) = chars.next()
        && matches!(second, '\u{0338}' | '\u{FE00}' | '\u{20D2}')
        && !raw_after.starts_with(second)
    {
        len += second.len_utf8();
    }
    Some(len)
}

/// Combines child [`BlockMap`]s (e.g. inside a `:::` container) into one [`BlockMap`].
fn combine_child_block_maps(
    child_maps: &[BlockMap],
    sep_u16: u32,
    expected_plain_len: u32,
) -> BlockMap {
    let source_base = child_maps.iter().map(|m| m.source_base).min().unwrap_or(0);
    let mut pieces = Vec::new();
    let mut non_ascii = Vec::new();
    let mut plain_cursor = 0u32;
    let mut max_src = 0usize;
    for (idx, child) in child_maps.iter().enumerate() {
        if idx > 0 && sep_u16 > 0 {
            pieces.push(super::source_map::Piece {
                src: 0..0,
                plain: plain_cursor..(plain_cursor + sep_u16),
                kind: super::source_map::MapKind::Synthetic,
            });
            plain_cursor += sep_u16;
        }
        let src_shift = child.source_base - source_base;
        for p in child.pieces.iter() {
            let src = if p.kind == super::source_map::MapKind::Synthetic {
                0..0
            } else {
                let s = (p.src.start + src_shift)..(p.src.end + src_shift);
                max_src = max_src.max(s.end);
                s
            };
            pieces.push(super::source_map::Piece {
                src,
                plain: (p.plain.start + plain_cursor)..(p.plain.end + plain_cursor),
                kind: p.kind,
            });
        }
        for c in child.non_ascii.iter() {
            non_ascii.push(super::source_map::NonAsciiChar {
                rel_src: c.rel_src + src_shift,
                rel_plain: c.rel_plain + plain_cursor,
                utf8_len: c.utf8_len,
                utf16_len: c.utf16_len,
            });
        }
        plain_cursor += child.plain_len;
    }
    if plain_cursor < expected_plain_len {
        pieces.push(super::source_map::Piece {
            src: 0..0,
            plain: plain_cursor..expected_plain_len,
            kind: super::source_map::MapKind::Synthetic,
        });
        plain_cursor = expected_plain_len;
    }
    non_ascii.sort_unstable_by_key(|c| c.rel_src);
    BlockMap {
        source_base,
        plain_base: 0,
        pieces: pieces.into(),
        non_ascii: non_ascii.into(),
        plain_len: plain_cursor,
        source_len: max_src,
    }
}
