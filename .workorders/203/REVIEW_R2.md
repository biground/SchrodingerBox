# Round 2 独立审查裁决 · R-203

## 1. Conclusion

**`approve_with_notes`**

R1 的两项 P1（P1-1 变长重写 `valid_len` 错位、P1-2 脚注叶基址过期）均已**根治并有回归单测覆盖**；R1 高价值 P2 返修项（P2-1/P2-2/P2-3/P2-4/P2-6/P2-12/P2-15/P2-16）全部落实且未发现新 P0/P1。剩余均为非阻塞 P2 改进项。

---

## 2. Checked Scope & SHA

- **审查 SHA**：`wo/203-nsh-textview-patches` @ `28d18a58d0c21630506ee87e3064f7e02018c642`（基准 `e96e25fb10bb58456249210c78d93ae5516c30a9`，R1 SHA `a2a0803`）。
- **冻结 Diff 核对**：`.workorders/203/REVIEW_DIFF_R2.patch` 与 `git diff e96e25f..28d18a5` 去 BOM/CRLF 后**逐字节一致**（7204 行）。
- **增量范围（a2a0803..28d18a5）**：6 文件，全部在白名单内：
  - `third_party/nsh/PATCHES_BASE.md`
  - `third_party/nsh/nsh-base/src/text_view/source_map.rs`
  - `third_party/nsh/nsh-base/src/text_view/markdown/{mod.rs, incremental.rs}`
  - `third_party/nsh/nsh-base/src/text_view/{annotations.rs, view.rs}`
- **全量变更集**仍为 12 个白名单文件；工作树 `git status --ignored` 干净，`third_party/nsh/nsh-base/` 下无 `Cargo.lock`/`target` 残留。
- **核查依据**：R2 增量 diff 全文、`source_map.rs:312–330, 798–880`、`markdown/mod.rs:109–200, 695–750`、`markdown/incremental.rs:1695–1725, 1790`、`view.rs:557–640, 654–700, 880–895`、`annotations.rs:950–985, 1125–1160, 1726–1808`，以及 3 个新增单测。

---

## 3. P0 / P1 Findings

**无。**

### R1 P1 复核结论

**P1-1（`\[...\]` 变长重写截断后续块源码映射）— 已根治**
- `source_map.rs:312–330` 新增 `RewriteMap::to_rewritten(orig_pos)`：正确实现 orig→rewritten 正向映射（edits 内取 `rew.start` 保守收敛，区间间按 `prev_rew.end + delta` 平移，空 edits 恒等）。
- `markdown/mod.rs:159–199`：`prepare_with_map` 在重写完成后按 `repaired_changed` 计算 `valid_len`（无 repair 时取重写后 `source.len()`；有 repair 时 `rewrite_map.to_rewritten(valid_len)`），并修正注释语义。
- `markdown/incremental.rs:1698–1704, 1717–1722, 1790–1793`：`Prefix::settle` 新增 `rewritten_valid_len`（`repair_clean` 时取 `source.len()`，否则 `tail_rewrite.to_rewritten(unchanged)`），两处 `enable_maps` 均改用重写后坐标。
- 回归单测 `latex_display_formula_expansion_preserves_subsequent_source_offsets`（`source_map.rs:1495–1556`）覆盖：`\[x^2\]\n\nAfter` 全量解析、逐字符增量 append、以及 `:::note` 多段容器 + 脚注文档，断言 `source_ranges`/`plain_ranges` 精确回原文。
- 额外收益：`markdown/mod.rs:701–750` `rebind_footnote_definitions` 修复了 R1 P2-16（多段容器追加定义副本抢走脚注定义来源的问题），并纳入同一单测（`Footnote body` 断言）。

**P1-2（脚注叶基址过期）— 已根治**
- `view.rs:656–670` 新增 tracked `footnote_bases = computed(move || { if !has_annotations { return Vec::new(); } document.with(|d| { if d.footnotes.is_empty() { return Vec::new(); } document_block_bases(d).1 }) })`，订阅 `document`（非 untracked），值比较为 `Vec<Vec<u32>>` 结构相等，仅在基址真正变化时通知。
- `view.rs:888` 脚注 `dynamic` 改为 `let note_bases = footnote_bases.get();`（tracked 依赖），主块文本变化导致脚注基址漂移时脚注叶会以新 `plain_base` 重新登记（旧叶由既有 `cleanup` 按 leaf id 清理）。
- 回归单测 `footnote_bases_track_main_block_growth_and_mouse_drag_suppresses_press`（`annotations.rs:1729–1740`）断言 `Body[^1]` → `Body extended[^1]` 时脚注基址 `[[9]]` → `[[18]]` 且 `footnotes` 内容相等。

---

## 4. P2 Notes

### R2 已修复的 R1 P2（复核通过）
| R1 项 | 复核结果 |
|---|---|
| P2-1 `plain_at` 尾部隐藏语法 Downstream 回跳块首 | 已修：`source_map.rs:809–834` 对 `inside_pos` 先钳制到本块 `last_visible_plain`/`first_visible_plain`；`:838–855, 865–877` 邻块回退跳过当前块。单测 `plain_at_trailing_hidden_syntax_and_trailing_newline_eof` 覆盖 `**中**` 字节 6/7 与 `"text\n"` EOF |
| P2-2 表格横滚附带纵向 `Start` 跳动 | 已修：`annotations.rs:956–965` 移除 `element.reveal(horizontal Nearest)`，有 `on_reveal` 时只交付 `horizontal_scroll` + 测得 `page_bounds`；无回调分支合并为单次 `vertical(Center).horizontal(Nearest)` |
| P2-3 卸载后回传旧 `LeafAnchor` | 已修：`annotations.rs:976` `anchor: current_anchor`（叶卸载/重排后为 `None`） |
| P2-4 `block_reveal` 跨 `RefCell` 借用调用 `reveal` | 已修：`view.rs:680–684` 先 `let el = target.and_then(|t| fb_blocks.borrow().get(&t).copied());` 释放借用后再 `reveal` |
| P2-6 `rows` 每 token 全量 `document_block_bases` | 已修：`view.rs:587–632` 改为 `plain_cursor` + `kept: Vec<(SharedBlock, Option<u32>)>` 按块指针相等复用 `block_units`；主块基址 O(blocks) |
| P2-12 `handle_mouse_up` 无候选回退误触发 | 已修：`annotations.rs:1143–1154` 新增 `entered_while_pressed`，左键带入本叶或跨 ID 进入即标 `dragged`；单测覆盖拖入、>4px 拖动、活动选区、干净点击 4 个场景 |
| P2-15 `plain_at(source_len)` 尾部换行返回 `None` | 已修：`source_map.rs:849–855` Downstream 无后继可见时回退到最近前块 `last_visible_plain`；单测断言 `Some(4)` 且与 `source_at(4, Upstream)` 对称 |
| P2-16 容器追加定义副本抢脚注来源 | 已修：`rebind_footnote_definitions`（见 P1-1） |
| P2-18 `parse_count` 空洞断言 | 已改为 `SourceMap` `Rc::ptr_eq` 稳定性断言（`annotations.rs:1523–1546`），并新增 3 项针对性单测 |

### 仍未处理的 R1 P2（非阻塞，建议后续工单跟进）
1. **P2-5 `deferred_list` 在 annotations 存在时恒禁用**（`view.rs:1948–1950`）：每条消息都会注入 annotations，0 高亮长列表也失去延迟分块渲染。
2. **P2-7 原生排版公式 `LocalMap`**（`annotations.rs:289–302`）：启用 `math` feature 且 `formula()` 就绪时非终端公式实际为 1 单位 attachment，`LocalMap` 仍按 `units(tex)`；当前工作区未开 `math` feature，属潜在项。
3. **P2-8 `Inline::Custom` 假设恒 1 单位**（`annotations.rs:304–312`）：插件未命中且无 `render_custom` 时回退文本，偏移会错。
4. **P2-9 `streaming_grid` 传 `content_width: None`**（`view.rs:2796–2801`）：210 在流式表格阶段缺列宽保底宽度。
5. **P2-10 每次渲染新建 `signal`**（`view.rs:1120` 每叶 `paint_sig`、`view.rs:1214` 每表 `viewport_width`）。
6. **P2-11 `inset` 硬编码**（代码块 14/16、其余 0），应用通过 `TextViewStyles` 给 `Part::*` 加 padding 时 `LeafAnchor.local`/命中矩形偏移。
7. **P2-13 跨叶同 ID 悬停闪断**（`handle_mouse_leave` 先发 `None` 再进入相邻叶发 `Some`）。
8. **P2-14 空 alt 图片未进 `excluded`**（`annotations.rs:255–263` 仅 `plain_len > 0` 才排除）。
9. **P2-20 `register_leaf` O(L·H)**（`annotations.rs:1045`）。

### R2 新引入/新增的 P2 观察（均不阻塞）
10. **流式带脚注时脚注视图每 token 重建**：`footnote_bases` 随主块长度漂移每个 token 变化 → 脚注 `dynamic` 重跑并重建脚注子树/重新登记叶（正确性所需，但相比上游 `footnotes` memo 的稳定性有性能回退）；且 `document_block_bases(d)` 在含脚注文档下仍每 token O(总文本) 扫描（`view.rs:659–670`）。
11. **`plain_at` Upstream 在块首导语隐藏内的返回值变化**：R2 改为返回本块 `first_visible_plain`（此前多为 `None`），与 `byte == block.source_base` 的旧分支语义一致，属良性收敛；如 211 依赖 `None` 区分“无前向可见”需注意（当前调用方按 `Option` 处理）。
12. **`entered_while_pressed` 的边界**：若悬停状态未建立（指针静止时内容滚动/叶重挂后 `hover_*` 被清空），带键移动会被判 `dragged`，首次点击不触发 `on_press`；与 R1 已有的 `hover_leaf` 依赖一致，非新回归。
13. **`rustfmt --check --edition 2024`**：10 个变更文件共 **165 处** `Diff in`（较 R1 的 150 处略增）；纯风格项，建议合并前统一格式化。
14. **`Cargo.toml [workspace]`**：当前工作树无 `Cargo.lock`/`target` 残留；独立测试命令仍可能在 vendor 目录生成未跟踪 `Cargo.lock`（`.gitignore` 未覆盖），合并前需由 S 确认工作树干净。

---

## 5. Parity Assessment against 200 Memo（Round 2 复评）

- **§2.1 多色持久 `RangeHighlight`**：接口、`active > hover > priority > id`、全重叠 ID、同色删一留一、按块分桶与脏叶定向刷新、命中测试与原生选区/拖拽隔离、unmount 清理与跨实例隔离均满足；脚注基址过期已修（P1-2）；剩余 P2-5/10/11/13/14。
- **§2.2 双向 `SourceMap`**：`A😀中`、`**中**`、CRLF/CR、转义/实体、链接、围栏、表格、脚注重排、非法字节/代理对、增量与全量一致性均满足；`\[...\]` 变长重写 + 流式 `valid_len` 坐标对齐已修（P1-1）；多段容器脚注定义重绑定已修（P2-16）；`plain_at` 尾部隐藏与 EOF 边界已修（P2-1/P2-15）；剩余 P2-7/8/11 及容器外推定的边缘项。
- **§2.3 精确几何与滚动定位**：`LeafAnchor`、`bounds_for_offset`、`page_bounds_for_offset/for_range`（`measurement.page + local.origin`、revision/挂载复核）、`reveal_precise`/`on_reveal`、表格横滚上下文与不跳第 0 字回退均满足；表格横滚附带纵向 Start、卸载后旧 anchor 已修（P2-2/P2-3）；`block_reveal` 借用安全已修（P2-4）。
- **§5.1 表格横滚钩子**：两处 `Part::TableScroll` 统一 `wrap_table_scroll`、默认恒等、`TableScrollContext { block_key, content_width, viewport_width, scroll_ref }` 满足；`streaming_grid` `content_width=None` 仍为 P2-9。
- **白名单与兼容性**：变更集 12 文件全在白名单内；`TextViewApi`/JS 声明/`tests/base` 未改；`nsh-base` 独立 `[workspace]` 对主仓 `[patch]` 无副作用；主监督 `cargo check`/273 项 `text_view` 单测通过。

**结论**：R1 阻塞项已全部闭环，未发现新 P0/P1；建议 `approve_with_notes` 放行，剩余 P2 交由后续 207/210/216 或格式化收尾处理。
