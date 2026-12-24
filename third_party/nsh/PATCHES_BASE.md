# `nsh-base` `TextView` Patch Manifest (Workorder 203)

This file records the targeted patches applied to `third_party/nsh/nsh-base/` per `.workorders/200/DECISION-MEMO.md` (§2.1–§2.3, §5.1) and `.workorders/203/DISPATCH.md`.

All patches are **pure Rust**, preserve 100% compatibility with upstream `TextView` behavior, JS declarations, `#[methods] impl TextViewApi`, and `tests/base`, and comply with `nsh-base`'s crate lints (`missing_docs = "warn"`, `unreachable_pub = "deny"`, `private_interfaces = "deny"`).

---

## Modified & Added Files

| File | Summary |
|---|---|
| `third_party/nsh/nsh-base/src/text_view/search.rs` | Extracted shared `pub(crate)` plain-text UTF-16 accounting (`units`, `block_units`, `blocks_units`, `inline_units`, `inlines_units`, `custom_units`, `clip_range`) and added footnote-aware `BlockTarget`, `BlockSpan`, `block_starts`, and `block_target_at`. |
| `third_party/nsh/nsh-base/src/text_view/source_map.rs` *(new)* | Implemented bidirectional display-Markdown UTF-8 byte ↔ `Document::plain_text` UTF-16 code-unit `SourceMap` with `MapKind`, `Piece`, `BlockMap`, `LineEndingMap`, `RewriteMap` (including forward `to_rewritten` projection for streaming `valid_len`), `BlockMapBuilder`, dual display/source sorted indices (supporting reordered footnotes), non-ASCII exact character-boundary index, invalid UTF-8 / out-of-bounds rejection, surrogate-pair / entity / CRLF boundary expansion, and monotonic trailing hidden-syntax / EOF newline clamping in `plain_at`. |
| `third_party/nsh/nsh-base/src/text_view/markdown/latex.rs` | Added `rewrite_with_map` and `rewrite_blanks_with_map` to record display-formula rewrite spans into `RewriteMap` without duplicating rewrite logic. |
| `third_party/nsh/nsh-base/src/text_view/markdown/mod.rs` | Added optional side-channel `BlockMap` projection on `Converter` (zero overhead unless requested), deterministic lockstep text/escape/entity/soft-break/inline-code/fenced-code/table/alert/footnote mapping without `str::find` guessing, rewritten-coordinate `valid_len` projection across `\[...\]` expansion, multi-segment container footnote definition rebinding (`rebind_footnote_definitions`), and `parse_with_source_map` / `parse_whole_with_maps_in`. |
| `third_party/nsh/nsh-base/src/text_view/markdown/incremental.rs` | Propagated `BlockMap`s across `Prefix` settled blocks, tail reads, `Edit::read`, and `Edit::apply` (`Incremental::parse_with_map`), projecting `valid_len` into rewritten coordinates on `\[...\]` expansion, shifting reused blocks' `source_base`, and updating source positions even when `Parsed` blocks compare equal (e.g. `**中**` → `  __中__`). |
| `third_party/nsh/nsh-base/src/text_view/extension.rs` | Added pure-Rust `Parser::markdown_with_source_map(&self, source: &str) -> (Document, SourceMap)`. |
| `third_party/nsh/nsh-base/src/text_view/annotations.rs` *(new)* | Implemented pure-Rust `TextViewAnnotations` context handle, `RangeHighlight`, `HighlightHit`, `LeafAnchor`, `RevealTarget`, `TableScrollContext`, `TableScrollHook`, block-bucketed endpoint sweep-line highlight resolver (`active > hover > priority > stable id`, retaining all overlapping IDs), `LocalMap` (handling inline attachments & footnote references), per-leaf dirty signaling, mounted `TextGeometry` registry with instance-safe cleanup, lightweight mouse hit-testing (yielding to links/images/footnotes/text selection), `bounds_for_offset`, async `page_bounds_for_offset` / `page_bounds_for_range`, and cancellable `reveal_precise`. |
| `third_party/nsh/nsh-base/src/text_view/view.rs` | Bound optional `use_context::<TextViewAnnotations>()` and `use_context::<TableScrollHook>()` in `TextView`: builds `SourceMap` on Markdown parse without making highlights a parse-Memo dependency; wraps mounted text leaves (`Paragraph`, `Heading`, `ListItem`, `TableCell`, `CodeBlock`, `Details`, `Custom`, `Footnotes`) with `Text::on_text_layout`, non-layout `PointerEvents::None` highlight backdrop rects, mouse handlers, and instance cleanup; prefers precise reveal in `TextViewApi::reveal_range` with footnote-aware fallback; routes both `Part::TableScroll` sites through a single `wrap_table_scroll` hook (identity pass-through by default). |
| `third_party/nsh/nsh-base/src/text_view/mod.rs` | Declared `annotations` and `source_map` modules and re-exported public Rust types (`Affinity`, `BlockMap`, `MapKind`, `Piece`, `SourceMap`, `RangeHighlight`, `HighlightHit`, `LeafAnchor`, `RevealTarget`, `TableScrollContext`, `TableScrollHook`, `TextViewAnnotations`). |
| `third_party/nsh/nsh-base/src/lib.rs` | Re-exported the new `text_view` Rust types at crate root without altering JS `registry()` exports. |

---

## Unit Tests Added

- **`text_view::search::tests`**:
  - `block_starts_and_target_at_cover_main_blocks_and_footnotes` — verifies main + footnote UTF-16 ranges, `block_target_at` lookup into multi-block footnotes, and `clip_range`.
- **`text_view::source_map::tests`**:
  - `ascii_emoji_cjk_exact_boundaries_and_surrogate_expansion` — verifies `A😀中` UTF-8 `[0,1,5,8]` ↔ UTF-16 `[0,1,3,4]`, interior UTF-8 byte & out-of-bounds rejection, and mid-surrogate outward expansion.
  - `bold_cjk_maps_inner_text_without_swallowing_outer_markers` — verifies `**中**` maps `2..5` ↔ `0..1`, pure hidden delimiters return empty, and surrounding hidden markers trim inward.
  - `crlf_and_cr_normalization_preserve_exact_raw_bytes` — verifies CRLF/CR paragraphs and fenced code blocks, including bytes between `\r` and `\n`.
  - `escapes_entities_links_repeated_words_and_fenced_code` — verifies `\*` escapes, `&amp;` entities (and interior byte expansion), repeated word disambiguation, link label vs hidden URL, and fenced code line mapping.
  - `tables_empty_blocks_and_reordered_footnotes` — verifies `---` rules, tables + synthetic `\t` rejection, and reordered footnotes (source order opposite to display order, yielding disjoint source segments when spanned).
  - `incremental_append_and_syntax_replacement_match_whole_parse` — verifies character-by-character incremental append matches `markdown_with_source_map`, syntax-only edit (`**中**` → `  __中__`) updates source offsets despite equal `Parsed`, and `preserve_line_breaks`.
  - `latex_display_formula_expansion_preserves_subsequent_source_offsets` — verifies `\[x^2\]\n\nAfter` (+2 byte rewrite expansion) preserves exact offsets for subsequent blocks in whole parse, incremental append, and multi-segment container + footnote documents.
  - `plain_at_trailing_hidden_syntax_and_trailing_newline_eof` — verifies `plain_at` on trailing hidden delimiters (`**中**` byte 6) clamps monotonically to end of visible text and EOF after trailing newline resolves symmetrically.
- **`text_view::annotations::tests`**:
  - `bucketing_1000_blocks_100_highlights_and_dirty_set_isolation` — verifies 1000 mounted leaves + 100 highlights (including cross-block), `SourceMap` identity stability across highlight/active updates (`Rc::ptr_eq`), dirty leaf sets restricted strictly to old + new touched leaves on `set_active`, and empty-vector clearing.
  - `overlapping_multi_id_precedence_same_color_delete_one_keep_one` — verifies overlapping highlights preserve full `ids` list, precedence `active > hover > priority > stable id`, same-color distinct-ID retention, and delete-one-keep-one.
  - `leaf_unmount_cleanup_and_cross_instance_isolation` — verifies instance-safe leaf cleanup on remount/unmount (no leaks) and cross-session `TextViewAnnotations` isolation.
  - `local_map_handles_footnote_references_and_links` — verifies `LocalMap` plain↔local UTF-16 conversion across footnote references and excluded interactive ranges for links/footnotes.
  - `footnote_bases_track_main_block_growth_and_mouse_drag_suppresses_press` — verifies footnote `plain_base` shifts accurately when main body grows while footnote bodies stay unchanged, and drag-in / >4px drag / active selection never misfire `on_press`.

---

## Verification Boundary

Per workorder 203 red lines, `cargo build` / `cargo check` / `cargo test` / `cargo metadata` were **not** executed in this worker session and remain to be verified serially by Supervisor `S`.
