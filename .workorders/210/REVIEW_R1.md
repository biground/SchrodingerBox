# WO-210 独立代码审查报告 `R-210`（R1）

- **审查对象**：`wo/210-feature-message-extras` @ `c19f949f9d4d52190c011dc1f1c10048a38bb860`
- **基线**：`2f8c99258f61aafaed5d3193b1d591379b57ab2a`
- **Worktree**：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__210-feature-message-extras`
- **改动范围核验**：`git diff --name-only 2f8c992..c19f949` 仅 7 个文件，全部位于 `crates/app-nsh/src/features/message_extras/**`（`annotations.rs` / `lightbox.rs` / `mod.rs` / `preflight.rs` / `prompt_rail.rs` / `table_scroll.rs` / `tests.rs`），`git status --short` 干净，零冻结父文件改动。
- **复验方式**：只读代码、`git diff` 与静态检索；遵守红线未运行任何 `cargo` / `rustc`（主监督 S 已给 `rustfmt --check`、`cargo check`、3 轮 192 passed 实证）。

## 结论

**Verdict: changes_requested**

**P0: 1 / P1: 5 / P2: 10**

---

## P0（阻断）

### P0-1 就地批注浮层 / 聚焦高亮 / 草稿批注高亮完全非响应式（`annotations_rev` 是死信号）
- **位置**：
  - `features/message_extras/mod.rs:333-366`（`render_message_extras` 直接在 `207` 行 `dynamic` 内同步执行，未建立自己的 `dynamic`）
  - `features/message_extras/annotations.rs:278-362`（`sync_message_annotations_host`；`annotations.rs:303` 用 `ctrl.annotations_rev.get_untracked()`）
  - `features/message_extras/annotations.rs:387-427`（`open/close_annotation_popover` 只 `bump_annotations()` + `commit_dirty(dirty.overlay)`）
  - `features/message_extras/annotations.rs:325-347`（高亮 `on_press`）、`annotations.rs:505-530`（chip `on_press`）、`mod.rs:252-303`（intent handler 中所有 `bump_annotations()`）
- **事实**：全仓检索 `annotations_rev` 仅有 4 处：声明（`mod.rs:110`）、初始化（`:127`）、`bump`（`:143`）、`annotations.rs:303` 的 `get_untracked()`。**没有任何 `dynamic`/`effect`/组件读取 `annotations_rev.get()`**。
- **影响**：
  1. 点击高亮区间（`on_press`）或批注 chip → 写入 `annotation_popover` 状态并 `bump_annotations()`，同时只 bump `overlay_rev`；`207` 行 `dynamic` 只订阅 `content_rev/meta_rev/thread_meta_rev/theme_mode/edit_rev/expand_rev/copied_key`（`features/transcript/row.rs:1407-1430`），不订阅 `annotations_rev`/`overlay_rev`/`composer_rev` → **行不重绘，就地批注浮层不会出现**；关闭/保存/删除后同样不会消失。
  2. 通过 `207` 未聚焦选区 `Annotate`（`features/transcript/stream.rs:383-402`）打开的浮层同样永不显示（`open_popover_from_selection_payload` 后无响应式重绘）。
  3. `UiIntent::RevealAnnotation`（非 prompt-anchor）与 composer 批注架跳转设置 `focused_annotation_id` 后，高亮聚焦态不刷新；composer 架删除/新增草稿批注只置 `dirty.composer`，消息行高亮/chip 不刷新（`MutateDraft` 不 bump 行 `content_rev`，`bridge/dispatch.rs:2060-2074`）。
  4. 对比同域 `lightbox_rev`（`lightbox.rs:424`）与 `rail_rev`（`prompt_rail.rs:747`）均有真实 `.get()` 订阅，唯独 `annotations_rev` 缺失，属明确遗漏。
- **建议修复**：在 `render_message_extras` 内把 `sync_message_annotations_host` + `render_message_annotation_extras` 包进 `dynamic(move || { let _ = ctrl.annotations_rev.get(); let _ = cx.store.signals.composer_rev.get(); ... })`（或让 210 在浮层/草稿变更时同时 bump 目标行 `content_rev`），并补充“点击 chip/高亮 → 浮层出现；关闭/保存 → 浮层消失”的响应式回归测试。

---

## P1（高优先级）

### P1-1 首次挂载 `SourceMap` 尚为 `None`，Markdown 含格式文本时高亮与 reveal 坐标错位
- **位置**：`annotations.rs:286-305`（挂载时读取 `host.annotations.source_map()`）、`annotations.rs:88-110`（`None` 回退直接用 `display_text` 做 UTF-8→UTF-16）、`mod.rs:360-365`、`features/transcript/row.rs:1275-1316`。
- **事实**：`207` 的 `build_annotated_message_view` 先调用 `render_message_extras`（`row.rs:1275-1278`）再构造 `text_view()`；`nsh_base::TextView` 的 `SourceMap` 是在其 `document` computed 内才 `set_source_map(Some(map))`（`third_party/nsh/nsh-base/src/text_view/view.rs:532-546`），且该写入不触发 210 重绘。首帧 `source_map()` 必为 `None`，而回退路径对 Assistant 消息的 `display_text` 是含 `**`/`` ` ``/链接语法等隐藏字符的原始 Markdown，直接把 raw byte offset 按 UTF-16 计数 → 任何位于 Markdown 语法之后的已发送/草稿批注高亮与 `reveal_precise` 目标都偏移（例如 `**核心算法**` 的 2..6 被算成 plain 2..6 而非 0..4）。
- **影响**：打开含已发送批注的会话、重新挂载行后，高亮错位、点击命中错位、reveal 跳到错误位置；直到该行因主题/折叠等无关信号再渲染才会偶发修正。现有测试只在不含 Markdown 的纯文本上以 `source_map: None` 调用，未覆盖首帧真实挂载时序。
- **建议修复**：`source_map` 为 `None` 时不要用原始 Markdown 做假精确投影（可延后到挂载后首帧再 `set_highlights`），或由 210 在首帧挂载后通过 `request_animation_frame`/可订阅信号重新同步一次高亮与 reveal；补充含 `**bold**` 前置格式的挂载首帧用例。

### P1-2 发前复查缺页多页续载断链：`notify_preflight_page_loaded` 保留 pending 却不触发下一页加载
- **位置**：`preflight.rs:393-398`（注释明确写“trigger next page step and keep pending”，实际仅 `remaining.push(item)`）；触发加载仅在 `preflight.rs:256-276` 的首次 `NeedPage` 调 `trigger_older_page_load_for_preflight`（`:322-353`）。
- **影响**：批注目标消息位于 2 页以上历史时，第一次 `NeedPage` 加载一页后，若该页仍不含目标消息：
  - `notify_preflight_page_loaded` 不发送下一页 `LoadOlderTranscriptPage` / `LoadRemoteTranscriptPage`，也不发 `PreflightRevalidateNotice`；
  - `208` 侧只在收到 notice 时才重验并可能再次触发加载（`features/composer/preflight.rs:350-370`），因此**不会自动续载**，请求永久停在 `AwaitingPage`（除非用户手动滚历史触发新页事件再推进一步）。
- **附带**：`preflight.rs:328-330` 在 `earliest_loaded_seq == None` 时直接 return；若线程仅有 `archived_history_pages` 内存页（`has_more_history()` 为真但 core 无游标），同样既不加载也不发 notice，pending 卡死。
- **建议修复**：在 `remaining` 分支按当前 `thread.earliest_loaded_seq` 再次调用有界续载（并区分 archived 内存页走 `load_earlier_history` 路径），或返回需要续载的信号由 observer 派发下一次加载；补“需 2 页以上才定位到目标”的连续 `OlderTranscriptPageLoaded` 测试。

### P1-3 跨消息多段批注（`extra_ranges` 非空）跳过原文失配校验，过期批注可误判 `Ready`
- **位置**：`preflight.rs:228-239`。
- **事实**：仅当 `span_idx == 0 && ann.extra_ranges.is_empty()` 才比较 `source_slice_matches_quote(raw_slice, &ann.quote)`；只要含 `extra_ranges`，所有 span 都只检查“非空”，任何非空但已被替换的正文都会通过。
- **影响**：违反 `DISPATCH.md §4` “原文失配返回 `StaleLocked`”；跨消息选区批注在源消息被编辑/回退后仍被判 `Ready` 并发送，导致发送内容引用错误原文。另外越界/非字符边界被归为 `StaleLocked` 而非“锚点损坏 `Blocked`”（`preflight.rs:218-226`），语义可再核对。
- **建议修复**：对多段批注至少用各 span 与 `quote` 的可见文本分段/规范化拼接做一致性校验（或保存各段可见文本并按段校验），失配入 `stale_ids`；补 `extra_ranges` 源变更用例。

### P1-4 表格 `ParsedTableBlock` 错配：把 `TextView` 顶层 block 序号当成表格序号
- **位置**：`table_scroll.rs:391-403`（`match_table_for_block_key`）、`table_scroll.rs:417-434`；`extract_markdown_tables`（`table_scroll.rs:215-330`）不记录 block 序号。
- **事实**：`TextView` 顶层 block 的 `block_key` 是 `row.index.to_string()`（`third_party/nsh/nsh-base/src/text_view/view.rs:870`，即文档 block 下标，不是“第几张表”）；`extract_markdown_tables` 仅按表格出现顺序返回 vec。`match_table_for_block_key` 先尝试 `block_key.rsplit('-').next().parse::<usize>()` 并直接 `tables.get(parsed_idx)`。
- **反例**：Markdown 为 `段落\n\n表A\n\n段落\n\n表B` 时，表 A 的 block_key = `"1"`，`tables` 长度为 2，则 `tables.get(1)` 命中 **表 B**；该 hook 生成的表头 `dimensions_label` 与“全屏查看”塞入的 `ParsedTableBlock`（markdown/headers/rows）全部错成另一张表。仅当首张表 block 下标为 0 或下标 ≥ 表格总数时靠 fallback 计数器碰巧正确。
- **附带**：fallback `table_counter` 在 hook 闭包内单调自增且跨重渲染不复位；部分表格子块单独重渲染时会错位。
- **建议修复**：让 `extract_markdown_tables` 记录稳定的表格标识（如源码 span 与 block 序号的确定性映射/按 Markdown block 解析计数），不要用 `block_key` 数字直接索引表格 vec；补“段落 + 两张以上表格”用例断言第一张表与第二张表的表头/灯箱 markdown 分别正确。

### P1-5 图片灯箱从未写入 `restore_focus`，关闭时不恢复焦点
- **位置**：`mod.rs:264-289`（`open_lightbox` intent 分支固定传 `restore_focus: None`）、`mod.rs:350-357`（仅表格 hook 保存 `lightbox_restore_focus`）、`lightbox.rs:382-385`、`lightbox.rs:396-412`。
- **事实**：真实图片打开路径是 `207` `TextView::on_image_press` → `on_open_lightbox`（`features/transcript/stream.rs:2364-2374`）→ `Custom { domain:"message_extras", action:"open_lightbox" }`；`render_message_extras` 没有像表格那样把 `host.restore_focus` 存入 controller，intent handler 也传 `None`。因此普通图片灯箱 `lightbox_restore_focus == None`，`close_lightbox` 不会执行 `restore_focus`。表格路径因为 hook 闭包提前写入（`mod.rs:350-357`）而正常。
- **建议修复**：在 `render_message_extras` 中按当前 store/行保存 `host.restore_focus`（或由 intent handler 从活动行映射取回），图片打开时一并写入；补真实 `on_image_press` → 关闭 → `restore_focus` 计数用例。

---

## P2（中低优先级 / 健壮性与一致性）

### P2-1 发前复查补页直接 `dispatch_core_command`，绕过 `PageCoordinatorState` 单飞与读追踪；本地与 208 重复发页
- **位置**：`preflight.rs:322-353`；对照 `bridge/dispatch.rs:2960-2995`（`UiIntent::DispatchCore` 才统一走 `enqueue_or_dispatch_page`）与 `features/composer/preflight.rs:196-213`（208 对本地线程也会发一次 `LoadOlderTranscript`）。
- **影响**：违背 R2-04 “所有 transcript 分页命令走 `PageCoordinatorState`”；210 直接发 `LoadOlderTranscriptPage`/`LoadRemoteTranscriptPage` 不登记 `ActivePageRequest/generation`，与 208 的协调请求叠加时可能产生同游标重复拉页与 fence/晚到响应治理缺口。建议通过 `UiIntent::DispatchCore`（或 `LoadOlderTranscript`）统一提交，或让 210 仅负责远端分支并与 208 去重。

### P2-2 `decide_table_horizontal_wheel` / `HorizontalWheelDecision` 生产路径未接线
- **位置**：`table_scroll.rs:322-370`；全仓检索仅 `tests.rs` 调用；生产仅设置 `scrollbar(table_scrollbar_theme())` 后委托 `host.table_viewport_wrap`（`:428-431`）。
- **影响**：单测证明的是纯函数语义而非真实滚轮路径；若 `216` 未注册 context hook，表格 `Shift+Wheel`/边缘消费无任何 210 侧实现（仍为原生默认滚动）；“纵向/未溢出严格 Pass”实际完全依赖 216 平台钩子行为。建议要么在 hook 中通过平台契约接线，要么在评审说明中明确该函数仅为规范参考并删除死代码避免误判覆盖。`extras_code_font_px`（`mod.rs:62-64`）生产亦未使用。

### P2-3 灯箱请求元数据丢失与类型推断脆弱
- **位置**：`features/transcript/stream.rs:2364-2374`（payload 仅 `item|source_id`，丢弃 `req.kind` / `req.title`）；`mod.rs:268-286`（由全局 `pending_table_lightbox.is_some()` 猜测 `is_table`，`title: None`）。
- **影响**：同步 `emit` 当前能工作，但任何异步化/重入/残留 `pending_table_lightbox` 都会把图片误按表格打开或反之；图片 `title` 丢失（改用附件名/URL）。建议 210 请求接口携带类型与标题（或解析时保留 kind 字段），不要依赖跨调用全局槽推断。

### P2-4 图片灯箱 DPI 缩放系数硬编码、窗口 resize 不响应
- **位置**：`lightbox.rs:459`（`state.effective_scale(1.0)` 固定 `scale_factor=1.0`，违背 `WO-200 §5.2` 的 `1/scale_factor` 等倍率语义）；`lightbox.rs:439-440`（`viewport_width/height.get_untracked()`）；`shell/overlays.rs:139-145` 的 host `dynamic` 只订阅 `overlay_rev`/`theme_mode`，不订阅 viewport 尺寸。
- **影响**：125%/150% DPI 下 100%/150%/200% 显示尺寸偏差；灯箱打开期间调整窗口大小，`panel_w/panel_h` 与图片 canvas 尺寸不更新（模态根虽全窗但内容不 reflow/resize）。

### P2-5 非附件图片 `source_id` 直接作为 URI，缺少协议白名单
- **位置**：`lightbox.rs:231-248`。
- **事实**：持久化附件走 `validate_image_attachment_for_lightbox`（MIME/体积/尺寸/`resolve_attachment_path` 路径穿越校验，`:266-295`）是安全的；但未匹配附件的 `source_id`（来自 Markdown 图片 `image.src`）被原样作为 `resolved_uri` 交给 `image()`，未限制 `http(s)`/`data`/`workbench-attachment` 等允许协议。建议对 inline src 加 scheme allowlist，拒绝 `file://`/本地路径等，除非明确来自受控附件解析。

### P2-6 Prompt Anchor Rail 当前位置/统计与边界细节
- **位置与事实**：
  1. `prompt_rail.rs:755-756`：`compute_active_prompt_anchor_id(&data.anchors, &data.thread.transcript, None, true)` 永远以“在底部”计算，“当前位置”恒为最后一个已加载锚点，不能随滚动位置变化（`PromptRailHostContext` 未提供滚动位，但至少可从 207 视图状态或占位说明）。
  2. `prompt_rail.rs:32`：`PROMPT_RAIL_PREVIEW_ESTIMATED_HEIGHT = 96.0`，GPUI 基线为 `88.`（`crates/app/src/thread/prompt_rail.rs:29`），与 1:1 还原有 8 DIP 偏差。
  3. `prompt_rail.rs:697-705`：`reconcile_pending_rail_jump` 本地分支只在 `model.threads` 查线程，忽略 `viewing_archived_thread`；查看归档会话时 pending 会在下一事件被提前清除并错误置为 Active。
  4. `prompt_rail.rs:600-632`：若在悬停变形动画进行中将 `reduce_motion` 切为 true 而目标 scale 未越过阈值（`diff_dip < 0.0375`），已运行 spring 不会被 `stop()/set()`，可能继续过渡几帧，需在 `reduce_motion` 为真时无条件 stop+set 到目标。

### P2-7 reveal 目标回退过宽 + 取消分支实际不可达
- **位置**：`annotations.rs:364-383`、`:349-361`。
- **事实**：`resolve_reveal_plain_range` 在 `pending_reveal_annotation.annotation_id`（如 `prompt-anchor:<item>` 或 Markdown 锚点 `anchor-N`）与任何 highlight id 都不匹配时，仍回退到 `highlights.first()`；若目标消息恰有已发送批注，prompt-anchor 跳转会滚到第一条批注而非消息首行/块级目标。另 `207` 传入的 `reveal_request_id` 已过滤 `!r.is_cancelled()`（`features/transcript/row.rs:2068-2073`），故 210 的 `if cancelled { cancel_reveal() }` 分支在真实宿主下不会进入（目前靠 207 `cancel_active_reveal` 兜底）。建议仅在 id 真正命中时返回精确区间，否则返回 `None` 交给 207 块级/行级定位。

### P2-8 流式每 token 成本与批注状态生命周期
- **位置**：`mod.rs:343-362`、`annotations.rs:278-310`、`annotations.rs:387-427`。
- **事实**：流式 Assistant 行每次 token `content_rev` 变化都会重跑 `extract_markdown_tables(markdown_body)` 全量扫描增长中的正文（O(n²)），并注册闭包、调用 `set_highlights`（空集）一遍 mounted leaves；虽为单行局部订阅（未扩散整域），对长回复仍是不必要热路径。另 `annotation_popover` / `focused_annotation_id` 在切换线程时未清理，`open_annotation_popover` 打开后切线程会遗留 `overlays.annotation_popover_open = true`，直到用户按 Esc。建议流式阶段跳过表格解析/仅完成时解析，切换线程清理浮层状态。

### P2-9 用户消息坐标投影未对齐 207 的 `split_trailing_file_paths`
- **位置**：`annotations.rs:174-190`（对 `content` 直接 `format_user_message_markdown`）；对照 `features/transcript/row.rs:1906-1908`（先 `split_trailing_file_paths` 取 `body` 再 `format_user_message_markdown`）。
- **影响**：带尾部文件路径的用户消息，其显示 Markdown `D` 与 210 计算投影的 `body` 不一致；落在尾部文件列表附近的批注 raw 偏移映射可能越界/偏移。若尾部被剥离，至少应使用同一 `body` 计算，避免展示与高亮坐标基准分叉。

### P2-10 发前复查边角分类与归档线程查找
- **位置**：`preflight.rs:117-130`（文件预览/`/btw` 结论批注仅做结构检查后直接 `Ready`，未校验 thread 归属/owner）、`preflight.rs:176-189`（非字符边界/越界归为 `StaleLocked` 而非损坏 `Blocked`）、`preflight.rs:370-377`（本地页到达时只查 `model.threads`，忽略 `viewing_archived_thread`）。
- 影响有限（均有 fail-closed 或归档拦截兜底），但建议与 `DISPATCH.md §4` 的“归属不符/锚点损坏 -> Blocked”口径对齐并在注释中记录豁免范围。

---

## 通过项 / 正面核验

1. **范围与红线**：改动严格限定 `features/message_extras/**`（7 文件）；生产 6 文件无 `unwrap()/expect(/panic!/todo!/unimplemented!/unreachable!`（仅 `unwrap_or*`）；无 `store.model.borrow_mut()` 直写（全部经 `UiIntent`/`DraftMutation` 单写者）；无 `.text_size(px(N))` 字面量，字号统一走 `extras_ui_font_px/prose_font_px`（`max(15.0)`），`extras_code_font_px` 保证 `max(13.0)`。
2. **共用句柄与坐标桥**：确实复用 `MessageHostContext.annotations` 同一 `TextViewAnnotations` 实例（`mod.rs:351-362`）；`raw_range_to_plain_ranges` / `plain_range_to_raw_ranges` 正确使用 `SourceMap::plain_ranges` / `source_ranges` 与 `UserMessageMarkdown` 双向投影；优先级常量 `FOCUSED(40) > SEARCH(30) > DRAFT(20) > SUBMITTED(10)` 与 NSH `highlight_rank` 的 active/hover/priority 叠加语义吻合；流式 Assistant 跳过高亮正确。
3. **预检槽隔离**：`install` 注册 `PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS`（`mod.rs:193-196`），生产代码未出现 `PREFLIGHT_SLOT_DIFF_ANNOTATIONS`，与 211 槽在 `CompositePreflightReviewPort` 中可共存；`StaleLocked > NeedPage > Ready` 优先级、坏区间/错 owner/流式目标 `Blocked`、加载后 `PreflightRevalidateNotice(source_slot=message_annotations)` 单页链路已验证。
4. **Prompt Rail 远端保真**：`resolve_prompt_rail_data` 远端构造 `CardTargetContext::remote(host_id, Some(shared_workspace_id), thread_id)`（`prompt_rail.rs:442-456`），`dispatch_prompt_anchor_jump` 经 `host.scroll_to_anchor`（`shell/layout.rs:315-322` 走类型化 `SelectThread` 携带 `host_id/shared_workspace_id/target_seq`）并派发带 `host_id/thread_id/item_id` 的 `RevealAnnotation`；207 负责补页/展开折叠/挂载定位并尊重 `reveal_cancelled`；Dock 波形指标/布局/弹簧与 `reduce_motion` 分支基本 1:1，静止无定时器/常驻 RAF。
5. **表格横滚与灯箱**：`install_table_viewport_hook` 经 `host.table_viewport_wrap`（`wrap_table_scroll_with_viewport_hook` → `apply_table_viewport_hook_with_context`）原样传递 `TableScrollContext`（`block_key/content_width/viewport_width/scroll_ref`），未额外套第二层横向 `Scroll`；图片灯箱独立 modal 根 `on_wheel` 吞滚轮、`image_wheel` 缩放、`set_zoom_level` 清 pan、`clamp_image_pan` 夹紧、`0/+/-/-/Esc` 与 `store.overlays`+`overlay_rev` 同步、表格灯箱双向滚动/键盘步进/复制 Markdown/`Esc`/回退焦点（表格路径）实现完整；`preflight` 静态测试与 `tests.rs` 覆盖了常量/纯函数/开关联动/槽共存等。

## 测试缺口建议

- 响应式集成测试：在真实 `dynamic`/`effect` 环境下点击高亮/chip 断言浮层元素出现、关闭后消失、聚焦色刷新（当前 P0 无法被现有单测捕获）。
- 首帧挂载 + `**bold**` 前置 Markdown 的 `SourceMap` 高亮正确性测试。
- `NeedPage` 连续 2 页以上缺页自动续载与 `PreflightRevalidateNotice` 只在最终就绪/耗尽时触发（或每次可收敛）测试。
- 跨消息 `extra_ranges` 批注原文变更 `StaleLocked` 测试。
- “段落 + ≥2 张表格”表格 block 匹配/灯箱内容绑定测试。
- 真实图片打开路径的 `restore_focus` 计数测试。
