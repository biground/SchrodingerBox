# 独立审查裁决 · R-203（Round 1）

## 1. Conclusion

**`request_changes`**

存在 2 项 P1 阻塞缺陷：一是 §2.2 在默认选项下会产出错误源码锚点，二是 §2.1、§2.2、§2.3 的脚注块基址过期。其余为 P2 改进项。

---

## 2. Checked Scope & SHA

- **审查 SHA**：`wo/203-nsh-textview-patches` @ `a2a080380ece4b6fc9eb89cab8afa5d7d8b724b5`（基准 `e96e25fb10bb58456249210c78d93ae5516c30a9`）；工作树干净，无未跟踪或被忽略的残留产物。
- **冻结 Diff 核对**：`.workorders/203/REVIEW_DIFF.patch` 与 `git diff e96e25f..a2a0803` **内容逐行一致**（6873 行；patch 文件仅多 BOM 和 CRLF 换行，非内容差异）。
- **白名单合规**：变更集仅 12 个文件，全部落在允许范围：
  - `third_party/nsh/PATCHES_BASE.md`（A）
  - `third_party/nsh/nsh-base/Cargo.toml`（M，仅末尾新增 `[workspace]`）
  - `third_party/nsh/nsh-base/src/lib.rs`（M，仅追加 Rust 导出）
  - `third_party/nsh/nsh-base/src/text_view/{mod.rs, extension.rs, search.rs, view.rs, annotations.rs(A), source_map.rs(A)}`
  - `third_party/nsh/nsh-base/src/text_view/markdown/{mod.rs, incremental.rs, latex.rs}`
  - 未触碰 `crates/**`、`nsh-core`、`nsh-platform-*`、`tests/base`、JS 声明或 `#[methods] impl TextViewApi`；`search::block_at` 降为 `#[cfg(test)]`，`block_starts/block_target_at` 为 `pub(crate)`，未破坏上游公开 `TextView`/`search`/`selection` API。
  - `[workspace]` 仅让 `nsh-base` 可独立测试，作为主仓 `[patch."https://github.com/longbridge/nsh.git"]` 的 path 依赖仍纳入主 workspace 解析，未见功能或锁文件副作用（但见 P2-20）。
- **已核查文件清单**：上述 12 文件全部；并对照 `nsh-core` 的 `TextGeometry`（`core/text.rs::collect_text`、`text.rs:4183–4320`）、`ElementRef::measure/reveal`、`Measurement.page`、`RevealOptions` 默认值、`computed` 的 `PartialEq` 去重语义。

---

## 3. P0 / P1 Findings

### P1-1 §2.2 `SourceMap`：`\[...\]` 展示公式重写**变长**时，用“重写前长度”裁剪“重写后节点偏移”，导致后续块源码区间被截断或丢失

**证据（行号）**
- `markdown/mod.rs:155–180`：`prepare_with_map` 在 `latex::rewrite_with_map` **之前**取 `valid_len = source.len()`（仅在 streaming repair 时更新），重写改变长度后 `valid_len` 仍是重写前长度。
- `markdown/mod.rs:112–128, 138`：`tree_valid_lens = seg_bases.iter().map(|r| valid_len.saturating_sub(r.start).min(r.len()))`，`r.start`/`r.len` 是**重写后**坐标，`valid_len` 是**重写前**坐标。
- `markdown/mod.rs:1754–1764, 1789, 2147, 2156, 2161`：`build_block_map` / `map_inline_nodes` 用 `p.start.offset.min(valid_len)`、`p.end.offset.min(valid_len)` 裁剪重写后 mdast 偏移。
- `markdown/incremental.rs:1591`：`unchanged` 在 `repaired`（重写前）上计算；`:1604–1615` 产出 `tail_rewrite`；`:1715, 1788` 把 `unchanged` 作为 `enable_maps` 的 `valid_len` 传给基于**重写后** `tree.source` 的转换器。
- `markdown/latex.rs:105–110` 记录 `display_formula` 替换；`:207–245` `display_formula` 会**改变长度**（如 `\[x^2\]` 7 字节 → `$$\nx^2\n$$` 9 字节；`\[ x \]` 7 → 8）。
- 默认 `MarkdownOptions::math = true`（`extension.rs:89–92, 136–138`），`view.rs:527–537` 每个带 `TextViewAnnotations` 的 Markdown 都走 `parse_with_map`，故默认路径即命中。

**触发路径（实测推演）**
`Parser::markdown_with_source_map("\\[x^2\\]\n\nAfter")`（或 streaming `Prefix::settle` 同构）：
- 重写前长 14，重写后 `$$\nx^2\n$$\n\nAfter` 长 16；`valid_len = 14`。
- 段落 `After` 节点重写后位置 `11..16`，被裁成 `11..14` → `raw = "Aft"`、`val = "After"` → `map_text_lockstep` 产出 `Literal 11..14` + `Synthetic 2`。
- `apply_rewrite_map`（edit `orig 0..8 → rew 0..10`）映射为 `9..12`，实际 `After` 在重写前是 `9..14` → **源码区间被截断 2 字节**，`source_ranges` / `plain_ranges` 均错。
- 更严重：多段容器文档（`extensions` 含 `container`）若在某段发生**扩张**重写，后续段 `valid_len.saturating_sub(r.start)` 归零 → 该段所有块退化为 `Synthetic`，完全失去可写锚点。

**最小修复建议**
- 让 `valid_len` 与 `tree.source` 同坐标系：在 `prepare_with_map` 完成 rewrite 后再换算（无 streaming repair 时直接取重写后 `source.len()`；有 repair 时把 repaired 前缀边界经 `RewriteMap` 映射到重写后坐标，或在 `RewriteMap` 增加“orig→rewritten”正向映射求前缀长度）。
- `incremental.rs::settle` 同理：把 `unchanged`（repaired 坐标）经 `tail_rewrite` 换算成 `source` 坐标后再传给 `enable_maps`。
- 补一条 `\[x^2\]\n\nAfter` 的 `markdown_with_source_map` 与增量 append 等价性单测（当前测试无任何 `\[...\]` 用例）。

---

### P1-2 §2.1/§2.2/§2.3 脚注叶块基址在正文变化后**过期**（`plain_base` 不随主块长度变化更新）

**证据（行号）**
- `view.rs:638–649`：`footnotes` computed 返回 `Footnotes(Rc<[Footnote]>)`，其 `PartialEq` 为 `Rc::ptr_eq`（`view.rs:4231–4237`），脚注内容未变时 memo 不通知下游。
- `view.rs:853–870`：脚注渲染 `dynamic` 只读 `footnotes.get()` 与 `tasks.get()`（`tasks` 仅在任务数变化时变，`view.rs:632–637`），而 `note_bases = document.with_untracked(|d| document_block_bases(d).1)`（`:868`）显式 **untracked**。
- 结果：主块文本增长或编辑（包括每个 streaming token）会改变 `Document::plain_text` 中脚注块的 UTF-16 基址，但脚注 `dynamic` 不重跑，`with_plain_base(base, ...)`（`:900–906`）仍用旧基址注册叶区间与 `blocks` map；主块通过 `Row::eq` 含 `plain_base`（`view.rs:4218–4221`）会重建，脚注不会。

**触发路径**
带脚注的消息（如 `Body[^1]\n\n[^1]: Note`）在流式追加或编辑正文后：
- 脚注叶 `MountedLeaf.plain` 仍为旧区间；`set_highlights` 重算的 `segments`、`hit_test_point` 的 `offset`、`bounds_for_offset` / `page_bounds_for_offset` / `page_bounds_for_range` 全部以旧区间参与，导致脚注区域高亮错位/漏命中、锚点定位返回 `None` 或落到错误叶；`source_map` 已是新基址，`P↔D` 与叶几何不一致。

**最小修复建议**
- 让脚注 `dynamic` 真正订阅基址变化：把 `note_bases` 计算成 tracked（例如在 dynamic 内用 `document.with(|d| document_block_bases(d).1)` 读取，或新增 `computed` 返回 `(Footnotes, Vec<Vec<u32>>)` 并让脚注渲染依赖它）；注意避免 `document_block_bases` 每次全量扫描（可与 P2-8 一并优化为按块缓存）。
- 补一条“主块文本增长后脚注叶 `plain_base` 同步更新”的回归断言。

---

## 4. P2 Notes（非阻塞）

1. **`SourceMap::plain_at` 尾部隐藏语法内 Downstream 回跳块首**：`source_map.rs:880–885` 在“块内无 `src.start >= rel` 的可见片”时返回 `None`，外层 `:799–806` 的 Downstream 回退从 `by_source[pos..]`（**包含当前块**）取 `first_visible_plain(block)`，于是 `plain_at` 对 `"**中**"` 第 6 字节（闭合 `**` 内部）返回 `0` 而非 `1`。建议 Downstream 无后继可见片时返回 `last_visible_plain(block)`，或在回退循环中跳过当前块。
2. **`reveal_precise` 表格横滚附带纵向 `Start` 跳动**：`annotations.rs:958–962` 用 `RevealOptions::default().horizontal(Nearest)`，而 `RevealOptions::default().vertical = Start`（`nsh-core ops.rs:3189–3202`），会先把目标纵向滚到顶部（且 `animated=true`），与 200 §2.3 “先横滚单元格，再按可见正文区中心计算 Δy”冲突，host 再居中会出现二次动画。建议只用 `horizontal_scroll` 的 `scroll_by`/`scroll_to` 做横向滚动，或为纵向提供不滚动的处理。
3. **卸载后仍向 host 回传旧 `LeafAnchor`**：`annotations.rs:972–981` 在 `measure().await` 期间叶卸载/重排时 `page_bounds` 为 `None`，但 `anchor: current_anchor.or(Some(anchor))` 仍把旧 `ElementRef`/revision 交给回调，违背 200 §2.3 “卸载后不残留旧 ref”。建议改为 `current_anchor`（仅在一致时给出）。
4. **`block_reveal` 在 `RefCell` 借用未释放时调用 `el.reveal`**：`view.rs:662–666` 的 let-chain 中 `fb_blocks.borrow()` 临时量跨过 `el.reveal(...)`（`ElementRef::reveal` 目前仅入队 `Action::Command`，不重入；仍建议先 `let el = ...` 释放借用，避免后续改动触发 runtime panic）。
5. **`deferred_list` 在存在 `TextViewAnnotations` 时恒被禁用**：`view.rs:1948–1950`。按 200 §2.1 每条消息都会注入 annotations，即使 0 条高亮，长列表也会一次性全量挂载，失去上游延迟分块渲染。建议仅在“确有高亮/需要几何”时才绕过。
6. **`rows` 每次文档变化全量重算块基址**：`view.rs:585–587` 调用 `document_block_bases(d)` 遍历全部块内联内容；streaming 下每个 token 都会 O(总文本) 重扫，建议按 `SharedBlock` 指针/长度缓存块 `block_units`。
7. **`LocalMap` 未覆盖原生排版公式**：`annotations.rs:289–302` 仅用 `has_custom_math = render_math.is_some()`；若启用 `math` feature 且 `formula()` 就绪，`view.rs:3283–3312` 会把非终端公式渲染为 1 单位 attachment，而 `LocalMap` 仍按 `units(tex)` 计算，导致公式后所有本地偏移错位（当前工作区未开 `math` feature，属潜在缺陷）。
8. **`LocalMap` 对 `Inline::Custom` 的“必为 1 单位”假设**：`annotations.rs:304–312` + `view.rs:1179` 把 `!plugins.is_empty()` 视为自定义渲染；但 `view.rs:3343–3359` 在插件未命中且无 `render_custom` 时回退为 `text(node.text)`（`plain_len` 单位），偏移会错。建议按实际渲染分支传入每节点 `local_len` 或按 `plugins.render(node)` 结果判定。
9. **`streaming_grid` 传 `content_width: None`**：`view.rs:2796–2801`；210 在流式表格阶段拿不到列宽保底宽度（§5.1 要求传“内容宽度”）。另 `streaming_grid/streaming_list` 置 `cx.annotations = None`（`view.rs:2738, 2866`），流式期间表格/列表/代码叶不注册（与“流式可展示、完成前禁新建批注”大致一致，但已有批注在流式期间也不绘制，建议在 203/210 接口说明中明示）。
10. **每次渲染新建 `signal`**：`view.rs:1120`（每叶 `paint_sig`）与 `view.rs:1214`（每表 `viewport_width`）。依赖 region 重跑时 owner 回收信号；如 NSH 语义不是按次回收，会在 streaming 下累积。建议改为 `stored`/按 key 复用或确认回收语义。
11. **`inset` 硬编码**：`view.rs:2290–2306` 仅对代码块写死 `14/16`；段落/标题/单元格/代码块若由应用通过 `TextViewStyles` 给 `Part::Paragraph`/`Part::Heading`/`Part::TableCell`/`Part::CodeBlockCode` 加 padding，`geometry.caret_rect` 的内容盒偏移与 `LeafAnchor.local`/命中矩形不一致（P2，坐标偏移）。
12. **`handle_mouse_up` 无按压候选回退可误触发**：`annotations.rs:1229–1235` 的 `(Some(hit), None)` 分支在无 `PressCandidate`（按下点不在本叶/未产生带键 move）时仅凭 hover 相同即回调 `on_press`，可能在叶外按下、移入高亮后抬起时触发。
13. **跨叶同 ID 悬停闪断**：`annotations.rs:1173–1208` + `:1211` 中，指针从一个叶移到同一高亮 ID 的相邻叶时，先 `handle_mouse_leave` 发 `None` 再 `handle_mouse_move` 发 `Some`（跨叶 ID 未变仍回调两次）。
14. **空 alt 图片未进 `excluded`**：`annotations.rs:255–263` 仅 `plain_len > 0` 才加入排除区间，空 alt 图片 attachment 位置不被排除，命中测试可穿过图片。
15. **`plain_at(source_len)` 在尾部换行时为 `None`**：`source_map.rs:778–840` 对 `"text\n"` 的 `source_len` 字节（换行后）无块满足 `byte == block.source_end()`，返回 `None`，与 `source_at(plain_len)` 不对称（P2 边界）。
16. **容器多段 + 追加定义的脚注来源偏移**：`markdown/mod.rs:372–389, 94–108` 把全部定义复制到每个段并重新解析，`Converter::collect` 取第一个 tree 的定义（`mod.rs:735–741`），脚注块位置落在被 `valid_len` 裁剪的追加副本区间，来源范围退化为 `Synthetic`/错误位置（仅当 `extensions` 含 container 且文档含脚注定义）。
17. **`rustfmt --check --edition 2024` 格式差异**：实测变更文件共 **150 处** `Diff in`（`annotations.rs`、`source_map.rs`、`view.rs`、`search.rs`、`markdown/{mod,incremental,latex}.rs` 等）。纯风格项，不阻塞功能，但建议合并前 `rustfmt` 一次以降低后续 205/210 合并噪声。
18. **测试质量**：`annotations.rs:1414–1416` 的 `parse_count` 从未递增，`assert_eq!(parse_count.get(), 0)` 为空洞断言（“零 parse”未被真正验证）；且缺少 `\[x^2\]` 重写变长、脚注基址随主块变化、`plain_at` 尾部隐藏/EOF 边界、`handle_mouse_up` 拖选冲突的用例。
19. **`Cargo.toml [workspace]` 附带产物风险**：独立执行 `cargo test --manifest-path third_party/nsh/nsh-base/Cargo.toml` 会在 `third_party/nsh/nsh-base/` 生成未跟踪 `Cargo.lock`（当前 `.gitignore` 只忽略 `/target/`）。当前工作树无该文件；合并前需确认 S 的验证不把 `Cargo.lock` 带入白名单目录（或补 `.gitignore` / 使用 `--target-dir` 与临时 lock）。
20. **`register_leaf` O(L·H)**：`annotations.rs:1045` 每叶全量 `candidate_highlights_for_range`；1000 块 × 100 高亮挂载时约 10⁵ 次 `clip_range`，可接受，但可复用 `bucket_highlights_by_block` 做二分分桶。

---

## 5. Parity Assessment against 200 Memo

### §2.1 多色持久 `RangeHighlight`
| 要求 | 结论 | 证据/缺口 |
|---|---|---|
| 接口 `RangeHighlight / HighlightHit / TextViewAnnotations::{set_highlights,set_active,on_hover,on_press}` | **满足** | `annotations.rs:31–89, 772–857`；`mod.rs:26–45`、`lib.rs:259–271` 纯 Rust 导出，未动 JS 声明与 `TextViewApi` |
| 优先级 `active > hover > priority > id`，保留全部重叠 ID，同色异 ID 删一留一 | **满足** | `annotations.rs:467–568`（`sweep_leaf_segments`），单测 `overlapping_multi_id_precedence_same_color_delete_one_keep_one` |
| 按块分桶、脏叶定向刷新、零 Markdown 重排 | **基本满足** | `annotations.rs:1329–1430`；`set_active` 仅脏旧/新命中叶（单测 120/2/3 叶断言）；`set_highlights` 全叶重扫但仅变更叶发信号。P2-6 的 `document_block_bases` 全量重扫除外 |
| 叶登记（段落/标题/列表/单元格/代码/Details/Custom/脚注）、代码区内绘制、无几何媒体不伪造 | **满足** | `view.rs:1465–1516, 2177–2330, 2476–2490, 2943–2955, 3041–3115`；图像列/公式仅整体，不登记叶 |
| 命中测试与原生拖选冲突、unmount 清理、跨实例隔离 | **满足（含 P2 边缘）** | `view.rs:702–708` 选区状态；`annotations.rs:1211–1244, 1125–1209, 1077–1101`；单测 `leaf_unmount_cleanup_and_cross_instance_isolation`；P2-12/13/14 |
| **脚注叶基址随主块变化** | **不满足（P1-2）** | `view.rs:853–870` |

### §2.2 双向 `SourceMap`
| 要求 | 结论 | 证据/缺口 |
|---|---|---|
| `MapKind/Piece/BlockMap/SourceMap::{plain_at,source_at,plain_ranges,source_ranges}` 半开区间、`Affinity` | **满足** | `source_map.rs:23–115, 778–1160` |
| `A😀中` 边界、`**中**` 不吞外层、CRLF/CR、转义/实体、重复词、链接、围栏、表格、空块、脚注重排 | **满足** | 5 项 `source_map::tests` 全覆盖；`apply_line_endings`/`apply_rewrite_map`/`map_code_block`/`map_text_lockstep` 与 `Document::plain_text` 的 `block_units` 对齐（`search.rs:218–311`） |
| 非法字节/越界/半代理对拒绝或外扩 | **满足** | `source_map.rs:764–776, 883–893, 964–1000` 与测试 |
| 增量 `Prefix::read_with_map` / `Edit::apply` 与全量一致、`Parsed` 相等仍更新源位、`need_map=false` 零额外开销 | **基本满足（P1-1 例外）** | `incremental.rs:439–450, 1500–1560, 1906–2275`；`need_map=false` 路径无新分配、仅多几个 bool 分支；`Edit::apply` 在 rewrite/streaming 时保守回退；单测 `incremental_append_and_syntax_replacement_match_whole_parse`。**但 `\[...\]` 变长重写 + 预重写 `valid_len` 裁剪破坏一致性（P1-1）** |
| 流式 repair 追加定义无来源 → `Synthetic/Object` | **满足（P2-16 容器脚注）** | `build_block_map`/`finish` 回退合成 |
| 隐藏边界就近、两端不吞外层 | **部分** | 起/终点通常正确；P2-1 尾部隐藏内部 Downstream 回跳块首 |

### §2.3 精确几何与滚动定位
| 要求 | 结论 | 证据/缺口 |
|---|---|---|
| `Leaf { plain, local_map, element, geometry, inset, layout_revision }`、仅 engine 线程克隆几何、cleanup 按实例移除 | **满足** | `annotations.rs:579–706, 1032–1101`；`view.rs:1106–1167` |
| `bounds_for_offset -> LeafAnchor`、`async page_bounds_for_offset/for_range`、`measurement.page + local.origin`、`revision` 复核 | **满足** | `annotations.rs:854–932`；`nsh-core core/measure.rs:43–51` 已计滚动/缩放未计 transform；内容 inset 见 P2-11 |
| 表格横滚容器单元格坐标修正、先横滚再测 | **基本满足（P2-2）** | `measurement.page` 已含横滚；`RevealTarget.horizontal_scroll` 传出；但 `element.reveal(horizontal Nearest)` 附带 `vertical=Start` |
| `reveal_range` 保持原签名、优先 `reveal_precise`、无效锚不跳第 0 字、无精确坐标回退块级 | **满足（P2-3）** | `view.rs:367–400, 646–674`；`annotations.rs:935–1010`；`block_reveal` 对 `range.start > total` 返回 `None` |
| 支撑 210 选区气泡定位与跳转 | **基本满足** | `HighlightHit.page_bounds`、`bounds_for_offset`、`page_bounds_for_*`、`on_reveal` 可满足；P1-2/P2-2/P2-3 需先修 |

### §5.1 表格横滚钩子
| 要求 | 结论 | 证据/缺口 |
|---|---|---|
| 两处 `Part::TableScroll` 统一 Rust 包装入口、默认恒等 | **满足** | `view.rs:1196–1229, 2514–2521, 3023–3029`（`table_frame` 与 `table_cells` 均走 `wrap_table_scroll`，无 hook 时仅挂 ref 返回原 `Scroll`） |
| 传稳定块 key、内容宽度、viewport、滚动 ref | **基本满足（P2-9）** | `TableScrollContext`（`annotations.rs:96–108`）；`block_key` 为块 index key、`viewport_width` 由 `on_layout` 去重写入、`scroll_ref` 挂 `Scroll`；`streaming_grid` 的 `content_width=None` |
| 无副作用接入点（210/216 可绑定外观与行为、不二次滚动条） | **满足** | hook 接收已带 `scrollbar(self.table_scrollbar)` 的 `Scroll`，不新增滚动条；未改平台输入链 |

**总评**：整体实现质量高、边界与单测覆盖扎实、白名单与 API 兼容性干净；但 P1-1（默认 `math: true` 下 `\[...\]` 变长重写截断后续块源码映射）与 P1-2（脚注叶基址过期）会静默产出错误锚点/几何，需修复并补对应回归用例后再进入二审。
