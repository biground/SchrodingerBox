# WO-210 独立代码审查报告 `R-210`（Round 2 增量复审）

- **审查对象**：`wo/210-feature-message-extras` @ `0b37e200f9417c805086b5c79d4406b76c074e8e`
- **上一轮基线**：`c19f949f9d4d52190c011dc1f1c10048a38bb860`（`REVIEW_R1.md`）
- **增量补丁**：`.workorders/210/REVIEW_DIFF_R2_INCR.patch`（`c19f949f..0b37e200`）
- **改动白名单核验**：`git diff --name-only 2f8c992..0b37e200` 严格为 7 个 `crates/app-nsh/src/features/message_extras/**` 文件（`annotations.rs` / `lightbox.rs` / `mod.rs` / `preflight.rs` / `prompt_rail.rs` / `table_scroll.rs` / `tests.rs`），`git status --short` 干净，零冻结父文件改动。
- **复验方式**：只读代码 / `git diff` / 静态检索；遵守红线未运行任何 `cargo` / `rustc`（采用主监督 S 串行复验：`rustfmt --check` exit 0、`cargo check` 0 告警、3 轮 `198 passed; 0 failed`）。

## 结论

**Verdict: changes_requested**

**P0: 0 / P1: 2 / P2: 9**

R1 的 `P0-1`、`P1-2`、`P1-3`、`P1-5` 及 `P2-4/5/6部分/7/8部分/9` 已实质修复；但 `P1-1` 与 `P1-4` 仍存在可复现的残余缺口（非新引入的基础机制崩溃，但会持续产生错误偏移 / 错误表格绑定），因此本轮仍需返修，不能仅以 `approve_with_notes` 放行。

---

## P0

无（`P0-1` 已修复：`mod.rs:448-478` 的 `dynamic` 真实订阅 `annotations_rev.get()` / `composer_rev.get()` / `theme_mode.get()` / `pending_reveal_annotation.get()`，浮层开/关、chip 增删、聚焦高亮可随信号重绘；新增 `wo210_r1_p0_*` 回归测试覆盖）。

---

## P1（仍阻断）

### P1-A `P1-1` 未完全闭合：`is_plain_unformatted_text` 漏判 `-` / `+` / `=` / 行尾双空格硬换行 / 4 空格缩进代码，仍会伪造偏移且不再触发 RAF 重同步
- **位置**：`annotations.rs:94-112`（`is_plain_unformatted_text` 屏蔽字符集）、`annotations.rs:131-137`（`raw_range_to_plain_ranges` 回退条件）、`annotations.rs:331-334`（`deferred_for_sourcemap` 判定）、`annotations.rs:401-430`（RAF 重同步）。
- **事实**：屏蔽表只有 `* _ ` [ ] # > ~ \ & < | \r`，未覆盖 `-`、`+`、`=`、硬换行双空格（`"  \n"`）、4 空格缩进代码等 Markdown 语法。当 `display_text` 含这些构造时 `is_plain_unformatted_text()` 返回 `true` → `deferred_for_sourcemap == false` → **既不拒绝伪偏移，也不排 RAF 重同步**；首帧 `source_map == None` 下直接按 `display_text` 做 UTF-8→UTF-16 计数，随后 `TextView` 发布 `SourceMap` 也不会再触发 210 重算，错误高亮/reveal 持续存在。
- **可复现反例**：
  1. **用户消息硬换行（常见）**：`TranscriptItem::user("u", "第一行\n第二行", ...)`。207 的 `format_user_message_markdown` 生成 `"第一行  \n第二行"`（`coords.rs` hard break 分支）；NSH TextView 解析为 `Inline::Break`，`Document::write_text` 只写 1 个 `\n`（`document.rs:421`），plain 文本不含插入的两个空格。210 首帧未挂载 `SourceMap`，检测器对 `"  \n"` 判 plain（无屏蔽字符），fallback 把 display 中的 2 个硬换行空格计入 UTF-16 → 第二行批注偏移恒偏 +2，且不会通过 RAF 自愈。
  2. **Setext / 分隔线**：Assistant `"第一段\n---\n\n第二段"`。`---` 的 `-` 不在屏蔽表内；TextView plain 文本不含 `---`/`===` 下划线，fallback 将其计入 → 第二段批注偏移错误且不重同步。
  3. **缩进代码**：`"    code\n\n第二段"` 只含空格与换行；SourceMap 会隐藏/重映射缩进，fallback 直接计数缩进空格导致后续偏移错误。
- **影响**：首帧高亮错位、命中错位、`resolve_reveal_plain_range` 返回错误目标；与 R1 `P1-1` 同类缺陷，只是触发字符集不同。
- **建议修复**：安全侧应取消“按字符表猜测 plain”的绕过：只要 `source_map.is_none() && saw_any_target_span` 就一律 `deferred_for_sourcemap = true` 并排 RAF 重同步（plain fallback 最多只用于 `TextView` 永不挂载的无 OS 测试分支）；或将检测器扩展为对 `\n` 邻接 `-`/`=`/`+`、`"  \n"`、行首 4 空格等全部拒绝。并补 `"第一行\n第二行"` 用户消息与 `"第一段\n---\n\n第二段"` 的首帧 deferred 测试。

### P1-B `P1-4` 仍会错绑：`block_index` 启发式与 TextView 顶层块计数不一致，数字匹配 + 缓存可导致“表 B 取到表 A 内容”
- **位置**：`table_scroll.rs:268-410`（`block_count` / `cur_kind` 估算）、`table_scroll.rs:486-520`（`resolve_table_for_block_key`）。
- **事实**：估算器在空行处执行 `cur_kind = None`，因此**松散列表**（`- a\n\n- b`，TextView 解析为单个 `Block::List` 顶层块）会被计为 2 个块；列表类型切换（`- a\n1. b`）因 `cur_kind == List` 不递增而少计；`Title\n---` 被 `is_thematic_break_line` 当成额外块而多计；列表内嵌套表格/围栏也被当顶层块递增。`resolve_table_for_block_key` 先按 `block_key.parse::<usize>()` 找 `block_index == Some(key)`，**不检查该 table 位置是否已绑定给别的 block_key**。
- **可复现反例**（松散列表 + 两张表）：
  ```markdown
  - a

  - b

  | A1 | A2 |
  | --- | --- |
  | 1 | 2 |

  | B1 | B2 |
  | --- | --- |
  | 3 | 4 |
  ```
  TextView 顶层 `row.index`：列表 = `0`，表 A = `1`，表 B = `2`。210 估算：`block_count` 将 `- a`/`- b` 计 2 块，表 A `block_index = 2`，表 B `block_index = 3`。
  渲染顺序：
  1. 表 A 的 `block_key = "1"`：缓存未命中，`tables` 中无 `block_index == 1` → fallback 绑定 `"1" -> tables[0](A)`（碰巧正确）。
  2. 表 B 的 `block_key = "2"`：缓存未命中，数字匹配 `block_index == Some(2)` 命中 **tables[0]（表 A）** → 表 B 的表头 dimensions、全屏灯箱 markdown 全部变成表 A 内容（且缓存里两个 key 指向同一下标）。
  同理 `- a\n1. b` 少计块 + 两张表会把 A/B 互换。
- **影响**：含松散列表/切换列表/分隔线/Setext 标题的常见助手消息中，多表消息仍会展示错表的尺寸与全屏内容；R1 `P1-4` 要求“精确匹配、不错配”未达成。
- **建议修复**：不要再把启发式 block 计数当作可信数字索引：(a) 数字匹配命中若该 `table` 下标已被缓存分配给其他 `block_key`，必须拒绝并走“下一个未分配表”（按文档渲染顺序位置缓存即天然精确）；(b) 更好的是 `extract_markdown_tables` 与 NSH 解析一致的顶层块序列（或依赖 TextView 首次渲染顺序缓存 `block_key -> table_idx`，完全不使用 `block_index` 推测）；(c) 测试补松散列表 + 两表、`- a\n1. b` + 两表、Setext/`---` + 两表用例。

---

## P2（非阻塞建议 / 残余）

### P2-1 `P2-1` 残留：本地 208/210 仍会重复排队同游标补页；远端 `DispatchCore(LoadRemoteTranscriptPage)` 未走 `PageCoordinatorState`；32 步上限会被重验重置
- **位置**：`preflight.rs:398-436`、`preflight.rs:322-354`；`bridge/dispatch.rs:2944-3035`（`UiIntent::DispatchCore` 仅在本地 `LoadOlderTranscriptPage`/`LoadNewerTranscriptPage`/`LoadTranscriptUntilSeq` 分支进入 `enqueue_or_dispatch_page`，`LoadRemoteTranscriptPage` 落入 `_ => dispatch_core_command`）。
- **细节**：
  1. 首次 `NeedPage` 时 210 先经 `ctrl.dispatch_intent(DispatchCore(LoadOlderTranscriptPage))` 占住 coordinator，随后 `208` 的 `apply_preflight_outcome`（`features/composer/preflight.rs:196-213`）仍会再发一次本地 `LoadOlderTranscript`，后者进入 `queued_older_transcript`，首页返回后被 `on_read_track_released` promote 成第二次同游标请求（虽会被 reducer 单调性丢弃，但多一轮 Core 往返/协调器抖动）。
  2. 远端 `LoadRemoteTranscriptPage` 不经 coordinator，`is_older_page_already_active_for` 的 `older_in_flight/pending/queued` 永远不会命中远端请求；同一远端线程存在多个 pending preflight 时会重复派发同游标远端加载。
  3. 达 `MAX_PREFLIGHT_PAGE_STEPS=32` 时 `notify_preflight_page_loaded` 发 notice 给 208 → 208 重验 → `review_message_annotations` 重建 `PendingMessagePreflight` 且 `pages_loaded` 重置为 1 → 可继续 32 步批次无限续载（上限仅约束单批，不约束总次数）。
- **建议**：本地侧避免 210 与 208 双发（211/210 侧仅在 208 不自动补页的路径下派发，或让 coordinator 对同游标已返回页做 no-op 去重）；远端也登记 `ActivePageRequest` 同等单飞判断；把 `pages_loaded` 累计与 cap 做成跨重验持久（按 request_id/draft_key 记录）。

### P2-2 `P2-2` 未处理：`decide_table_horizontal_wheel` / `HorizontalWheelDecision` 仍为生产死代码，`extras_code_font_px` 生产未用
- `table_scroll.rs:435-484` 仍无生产调用（仅测试）；实际横向滚轮完全依赖 216 注册的 context hook。建议删除或明确注释为规范参考，避免测试覆盖率误导。

### P2-3 `P2-3` 未处理：灯箱请求 `kind`/`title` 仍在 207 回调 payload 中丢失，210 靠全局 `pending_table_lightbox.is_some()` 猜类型
- `mod.rs:329-362`：`title: None` 使图片 alt/title 丢失；全局槽推断在异步化/重入/残留时可能图/表互换。建议 payload 编码保留 kind/title 或由 210 显式分支注册。

### P2-4 `P2-6` 残留：Prompt Anchor Rail “当前位置”仍恒为最后已加载锚点
- `prompt_rail.rs:762-763` 仍以 `compute_active_prompt_anchor_id(..., None, true)` 计算，滚动中不更新 Active；仅修了 preview 高度 88、reduce_motion 分支与 archived 查找。建议从可用的视图滚动状态提取 top transcript index/is_at_bottom，或在注释中明确契约限制（`PromptRailHostContext` 无滚动位）。

### P2-5 新增响应式 reveal 读取的是过期 `host_dyn.reveal_request_id`；`anchor-N` 链接不再命中高亮
- **位置**：`mod.rs:457-470`（`host_dyn` 为上次 207 渲染快照）、`annotations.rs:371-389`、`annotations.rs:490-510`。
- **细节**：inner `dynamic` 订阅 `pending_reveal_annotation`，但 `sync_message_annotations_host` 仍以快照 `host.reveal_request_id` 为门控：若 207 未重渲染该行，`host_dyn.reveal_request_id` 为 `None`（或旧请求 ID）→ 新 reveal 要么跳过 210 精确高亮定位，要么用旧 request_id 调 `reveal_precise` 覆盖 207 新请求；另外 `links.rs` 的 `AnnotationAnchor` 使用 `annotation_id: "anchor-{index}"`，与 `DraftAnnotation.id` 不匹配，`resolve_reveal_plain_range` 现在返回 `None`，只退化为行首定位。建议 reveal 的 request_id 直接取自 `pending_reveal_annotation` 当前值（并校验 host/thread/row），并为 `anchor-N` 提供索引到高亮的映射或明确行级兜底。

### P2-6 新增性能/布局副作用：每行订阅 `composer_rev` 造成每次草稿键入全可见行重算；每行恒返回 `Some(dynamic)` 产生空子项；流式仍每 token `set_highlights`
- **位置**：`mod.rs:448-478`、`annotations.rs:361-370`、`bridge/dispatch.rs:2060-2074`、`features/transcript/row.rs:2116-2169/2528-2560`。
- **细节**：
  1. `composer_rev` 在每次草稿变更（含文本键入）都 bump；每个 mounted 消息行的 inner dynamic 都订阅它，导致每次按键对全部可见行重跑 `sync_message_annotations_host`（内部遍历整条 transcript 收集已提交批注 + `set_highlights` 重算所有 mounted leaves + 重建 on_hover/on_press 闭包）与 `render_message_annotation_extras`（再次扫描 transcript/draft）。长会话下为 `O(可见行 × transcript 条目)`/按键。建议对高亮结果做 memo/签名比较，或仅在存在目标批注/`annotations_rev` 时订阅 `composer_rev`。
  2. `render_message_extras` 对所有非流式消息都返回 `Some(dynamic)`，无批注时动态产出 `view().w(0).h(0)` 空子元素；207 用户卡片与助手列均为 `flex_col().gap(px(8.))`，空子项很可能引入额外 8px 间隔（每条消息视觉变松），建议实测截图确认并以不占 gap 的方式挂载。
  3. 流式分支（`mod.rs:420-433`）仍每 token 调 `set_highlights(host.content_rev, Vec::new())` 与 `register_row_restore_focus` 哈希插入（非严格 O(1)）；可仅在从非空→空或首次挂载时清理。

### P2-7 预检边角与事件误触发仍存
- `preflight.rs:120-132` 文件预览 / `/btw` 结论批注在结构检查后直接 `Ready`，未校验 thread 归属/owner；`:233-241` 越界/非字符边界归为 `StaleLocked` 而非“锚点损坏 `Blocked`”（仍与 R1 `P2-10` 同）。
- `notify_preflight_page_loaded` 会在 `NewerTranscriptPageLoaded`、`ThreadSelected`、任意 `RemoteThreadResynced` 上被调用：若当前 `earliest_loaded_seq == last_requested_cursor`（例如新页加载但游标未推进、或远端 resync 是更新页），会走 `else` 分支提前 drain 并通知 208，引发一轮“通知→重验→NeedPage→重建 pending/再派发”的抖动。

### P2-8 线程切换清理会触发 `restore_focus` 抢焦点；焦点映射/尝试计数清理不完整
- `mod.rs:274-299` 在 `ThreadSelected` / `RemoteThreadOpened` 调 `clear_annotation_transient_for_thread_switch` → `close_annotation_popover`（`annotations.rs:420-423`）会执行旧浮层的 `restore_focus` 回调（可能把焦点从刚点击的侧栏/搜索拉回 transcript）。建议线程切换直接清状态不调用恢复焦点。
- `last_restore_focus` 未随线程切换清空；`row_restore_focus` 在未切换线程的长期会话中对已卸载/被回收行不会移除（只在切换时 retain）；`sourcemap_resync_attempts` 在非 OS/未挂载路径上耗尽 `MAX_SOURCEMAP_RESYNC_ATTEMPTS` 后即使后续 TextView 挂载也不会重置（源 Map 就绪前无 bump）→ 高亮可能一直为空直到其他信号。建议 cleanup/切线程清理并给挂载后首次 sync 重置预算。

### P2-9 浮层选区兜底区间仍可能非字符边界
- `annotations.rs:1094-1110`：item 存在时新增了 char boundary 回退，但 `.unwrap_or(0..quote.len())` 在 item 未找到时仍可能生成非字符边界的 `source_range`（后续 preflight 会判 stale/blocked，但会产生无效草稿批注）。建议回退时同样夹到 `content` 字符边界或直接拒绝打开。

---

## 已确认修复 / 通过项

1. **`P0-1`**：`render_message_extras` 的 `dynamic` 已订阅 `annotations_rev`/`composer_rev`/`theme_mode`/`pending_reveal_annotation`；新增 `wo210_r1_p0_*` 回归测试验证开/关浮层、`composer_rev` chip、线程切换清理。
2. **`P1-2`**：`notify_preflight_page_loaded` 已实现多页自动续载（游标推进 + `pages_loaded` + 生成 `NextPageContinuation` 再派发），新增双页测试验证不提前发 notice、第二页就绪后发单次 `PreflightRevalidateNotice` 并 `Ready`。
3. **`P1-3`**：`review_message_annotations` 现收集所有 span slice，`source_spans_match_quote` 对单/多段分别用 `source_slice_matches_quote` 与 `\n`/空格拼接校验；新增 `extra_ranges` 源改写返回 `StaleLocked` 测试通过。
4. **`P1-5`**：`render_message_extras` `register_row_restore_focus`，`open_lightbox` intent 分支 `lookup_row_restore_focus` 传入；新增真实 `Custom(open_lightbox)` 关闭后 `restore_focus == 1` 测试通过。
5. **`P2-4`**：图片灯箱改读 `pixel_ratio()`（`effective_scale(max(0.5))`），视口 `viewport_width/height` 改为 tracked `.get()`（`lightbox.rs:463-464/894-895`），窗口 resize 可重算。
6. **`P2-5`**：新增 `is_allowed_inline_image_uri`（http/https/data:image/workbench-attachment），拒绝 `file://`、本地路径、`javascript:` 与控制字符，附件校验仍保留。
7. **`P2-7`**：`resolve_reveal_plain_range` 仅在精确 highlight ID 命中时返回范围，不再回退 `highlights.first()`；新增 `prompt-anchor` 返回 `None` 测试。
8. **`P2-9`**：UserMessage 高亮投影对齐 `resolve_display_user_message_annotations -> split_trailing_file_paths -> format_user_message_markdown`；新增尾部文件路径用户消息 3..7 区间测试。
9. **红线**：生产 6 文件无 `unwrap()/expect(/panic!/todo!/unimplemented!/unreachable!`，无 `model.borrow_mut()` 单写者绕过，无 `.text_size(px(N))` 字面量（字体 helper 仍 `max(15.0)` / `max(13.0)`），未出现 `PREFLIGHT_SLOT_DIFF_ANNOTATIONS`，改动仅限 7 个白名单文件，`198 passed` 实证有效。

## 建议补测

- `P1-A`：`"第一行\n第二行"` 用户消息首帧 `source_map=None` 必须 `deferred_for_sourcemap == true` 且 SourceMap 就绪后返回 `0..4`/正确第二行区间；`"第一段\n---\n\n第二段"` 同理。
- `P1-B`：松散列表 + 两张表、`- a\n1. b` + 两张表、Setext/`---` + 两张表，断言 `resolve_table_for_block_key` 不串表且缓存值不重复指向同一下标。
- `P2-1`：模拟 208 已排队/远端 pending 场景确认同游标不重复派发；`pages_loaded` 跨重验累计上限。
- `P2-6`：验证无批注消息行在 `composer_rev` 连续 bump 时的重算/重绘次数与视觉间距（无额外 8px 空档）。
