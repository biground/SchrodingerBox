Verdict: request_changes | P0: 0 / P1: 1 / P2: 4

# R-213d · 修复单 `213d` Round 2 复审（对话流与消息增强全量闭环）

## 0. 审查边界与证据

- 工作树：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__213d-wave2b-transcript-extras-closure`
- 分支 HEAD：`429c69182ae33f4b4fed8f03197e38aa8d0b558a`
- 本轮增量区间：`db73472dc3fd8b1ae4a91a475113b823ce19184d..429c69182ae33f4b4fed8f03197e38aa8d0b558a`（2 个提交：`8576b02`、`429c691`）
- 完整区间：`7b83f4245ba6be6f30427781d04d637ed8e384c3..429c69182ae33f4b4fed8f03197e38aa8d0b558a`
- 本轮独立执行：`git log/diff/status/--check`、逐文件源码审阅、生产代码红线检索、12 文件 `rustfmt --edition 2024 --check`（退出码 0）。
- 严禁项遵守：本轮未运行任何 `cargo` / `rustc`，未修改任何业务源码；唯一写入为本报告。
- S 提供的外部实证（`MODIFIED_COUNT=12`、`cargo check` 0 告警、`cargo test -p workbench-app-nsh --locked` 3/3 轮 281 passed / 0 failed）仅引用，未重跑。

### R1 结论校准说明（重要）

R1 报告 P1-1 的“原生 Rust 路径无人调用 `Core::name_selection_ends`”这一判断**有误**：本轮已核对真实依赖
`C:\Users\cyt4b\.cargo\git\checkouts\nsh-9218b667fc8c8325\ab16019\crates\nsh-engine\src\lib.rs:6919-6925`，
`nsh-engine` 在 `EventKind::SelectionChange` 时无条件调用 `state.core.name_selection_ends(&mut payload, ...)`，
`script == None` 时通过 `ListItemKey::NotMine` 落到 `selection_end_item` 的 `row.to_string()`（0-based 虚拟列表行号）
与 `offset_in_item(cell, text, offset)`（整条列表项副本 UTF-16 偏移）。因此 R2 的“数字行号键解析 + 正文装饰文本
`select_none()`”方向正确，普通 Single 消息行的选区反算已恢复可用；但列表项坐标系在**聚合行（展开 TurnProcess）**
仍存在残余错位，见 P1-1。

### 红线与白名单核查（完整区间 `7b83f42..429c691`）

| 检查项 | 结果 |
| --- | --- |
| 白名单 | 通过。`git diff --name-only` 共 12 个文件，全部位于 `crates/app-nsh/src/features/{transcript,message_extras}/**`（R2 新增 `transcript/pagination.rs`、`message_extras/table_scroll.rs`） |
| 工作树 | 干净（`git status --short` 空），HEAD 与 `429c691...` 一致 |
| 格式 | 12 文件 `rustfmt --edition 2024 --check` 退出码 0；`git diff --check` 无输出 |
| 生产代码显式失败调用 | 10 个生产文件检索 `.unwrap()` / `.expect(` / `panic!` / `todo!` / `unimplemented!` / `unreachable!()`：0 命中 |

## 1. 逐条复核（R1 两项 P1 + 四项 P2）

| R1 项 | R2 结论 | 说明 |
| --- | --- | --- |
| P1-1 选区端点契约 | **部分闭环（残余 P1-1）** | 数字行号键 / 结构键解析、`select_none()` 装饰文本、去掉 `start_utf16` 猜测已落地；普通 Single 消息行的 Q/A/B 精确反算路径成立。但展开 `TurnProcess` 聚合行仍是一个列表项内含多个正文 TextView + 209 工具卡可选中文本，行项副本偏移不减去聚合行前缀，且 endpoint row 键被折叠为 `first_transcript_index()`，仍会错位/错目标。 |
| P1-2 补页错误/放弃清理 | **主路径闭环（残留 P2-1）** | `notify_preflight_page_error` 处理 `CoreEvent::Error`；陈旧 pending 仅以 `PageCoordinatorState` 活跃请求去重并在新请求时剪枝；错误 latch `PageLoadFailed` 后通知 208、重试可重新派发；补上了 `NoMoreHistory` 终态测试。但本地错误 operation 不带 thread 目标，会按 `None => true` 误伤全部本地 pending；流侧 Error 处理亦无目标过滤。 |
| P2-1 非补页事件误锁 | **闭环** | 新增 `PreflightPageEventKind::{OlderPageReply,PassiveRefresh,ThreadClosed}`：`NewerTranscriptPageLoaded`、`ThreadSelected`、`ThreadTailPageLoaded`、`RemoteThreadOpened`、`RemoteThreadResynced(Lagged/Reconnected/Newer)` 走只读常驻检查，不再推进预算或锁 `CursorStalled`；`RemoteThreadResynced(OlderHistoryPage)` 才算旧页回执；`ThreadClosed` 清理并通知。测试覆盖本地/远端多事件。 |
| P2-2 分页观察器归属 | **部分闭环（残余 P2-2）** | 新增 `is_accepted_local_transcript_page`，不再因“存在下一排队请求”吞掉已完成页；陈旧 inspector 页在 `inspector_gen > 0` 时有模型落地/序列校验与空页特判。但 `inspector_gen == 0`（会话尚未用过 Library）时直接跳过模型落地校验，被 reducer 丢弃的陈旧/无效 Transcript 页仍可能通过守卫。 |
| P2-3 定位终态 | **部分闭环（残余 P2-3）** | `jump_tool_item` 历史耗尽时清理 `active_reveal`/`pending_reveal_annotation` 并 Toast；`focus_locate` 支持跨页续查、32 页上限、耗尽/错误提示。但 `jump_tool_item` 遇 `CoreEvent::Error` 时仅清分页与 `pending_focus_locate`，不清 `active_reveal`/pending 也不提示；`focus_locate` 命中仍仅行级 `0..0` 合成跳转，未做命中文本行内高亮。 |
| P2-4 端点猜测回退 | **闭环** | 删除 `sel.start_utf16` 单行猜测分支；`SendToBtw` 严格依赖结构化端点；`build_btw_selection_payload_for_row` 拒绝 `end <= start`；浮层 BTW 在无 `plain_range` 且无 SourceMap 映射时拒绝并 Toast，不再 `(0,len)`/raw-byte 直换。新增拒绝用例通过。 |

## 2. P1 阻塞项

### P1-1 · 展开的 `TurnProcess` 聚合行选区仍错位/错目标（R1 P1-1 残余）

**证据链**

1. 虚拟列表的一个 item cell 是整条展示行；展开的 `TurnProcess` 行在同一个 cell 内渲染多个子项（`row.rs:1632-1790`，`if expanded { for sub in &sub_items { ... render_single_item_slot_with_flags(...) / render_tool_group_row(...) } }`），其中包括多个可批注正文 TextView（过程 AssistantMessage）以及 209 的工具卡。
2. NSH 的 `TextSelectionEndpoint.offset` 是**整条 item cell 全副本**的 UTF-16 偏移：`third_party/nsh/nsh-core/src/core/selection_ends.rs:212-235` `offset_in_item(cell, ...)` 对该 cell 内 `list_texts` 列出的**全部**可选文本做 `copy_offset`（文本节点间还会插入换行/单元分隔符，`selection.rs` `copied_utf16_len_up_to`）。
3. R2 只给 `transcript/row.rs`、`watch_notice.rs`、`message_extras/{table_scroll,annotations}.rs` 的装饰文本加了 `.select_none()`；但 `features/cards/tool_group.rs` 等工具卡共 85 处 `text(...)` 无任何 `select_none()`，且展开 TurnProcess 内多个正文 TextView 自身全部可选中。因此除“目标恰为 cell 内第一个可选正文且其前无其它可选文本”外，`offset_in_item` 必然包含前面子项的正文/工具卡文本 + 分隔符。
4. `resolve_selection_endpoint_row`（`stream.rs:1896-1925`）对数字行号键只返回 `proj.rows[display_idx].first_transcript_index()` 对应的**首个** item，无法定位到聚合行内真正被选中的子项（`row.rs:70-82`）。`build_structured_selection_payload`（`stream.rs:480-590`）随后把这串 cell 级偏移直接当作该 item 的 TextView 纯文本偏移。

**可观测后果（典型：`u-1 → tool-1 → 过程 AssistantMessage(proc-note) → 最终 AssistantMessage`，展开过程后选 `proc-note` 文本）**

- `ep.key` 为 TurnProcess 行号（例如 `"1"`），`first_transcript_index()` 解析为 `tool-1`（ToolCall），而非 `proc-note`。
- 选区偏移还包含 `tool-1` 工具卡文本长度。
- `Quote` / `Annotate`：`resolve_selection_payload_to_raw_spans` 在 `build_display_projection_for_item(tool-1)` 或偏移越界处失败 → 拒绝并提示“定位尚未就绪/请重新选择”，展开过程里的过程消息无法批注/引用；若首个 item 恰为消息（无工具卡前缀）但选择的是后续第二个消息，则偏移落在错误文本，可能绑定错误区间或 `StaleLocked`。
- `SendToBtw`：不经过 `build_display_projection_for_item`，直接以 `RowKey = tool-1` 生成 `BtwSelectionPayload { item_id: "tool-1", start_utf16: <含前缀偏移>, selected_text: <proc-note 选文> }`，向 212 发出**目标消息错配**的载荷。
- 跨行选区的端点/中间行若落在展开 TurnProcess 行，同样丢失后续子项 spans（`first_transcript_index` 单 item 处理 + 偏移错位）。

**修复建议**：不能假设“一个虚拟列表 cell = 一个正文 TextView”。需在 207 侧按 NSH 文本节点/子项定位真实 item（或在每个可选中子项的 TextView 上提供各自节点级端点换算），将 cell 副本偏移换算为目标子项 TextView 的 0-based 纯文本偏移；并给聚合行内的非正文工具卡文本补 `select_none()` 或同样按子项分界计算。补充一条真实布局语义下的展开 TurnProcess 选区测试（首个 item 为 ToolCall、目标为后续 AssistantMessage，覆盖 Q/A/B 与跨行）。

## 3. P2 观察与整改项

### P2-1 · 页面错误缺少线程/宿主目标关联，跨 owner / 跨线程误杀

- 本地 `UiCommand::LoadOlderTranscriptPage` / `LoadNewerTranscriptPage` / `LoadTranscriptUntilSeq` 的错误由 core 统一以 `operation: op.to_string()`（仅命令名，无 thread 参数）发出（`core/src/command/dispatch.rs:2970-2977`）。
- `preflight.rs:673-742` `notify_preflight_page_error` 对 `target_arg == None` 的本地错误分支 `None | Some("") => true`，会匹配并 drain **所有本地线程**的 `pending_preflights`，逐一 latch `PageLoadFailed` 并通知 208。213e 已支持多 owner/多草稿并发等待，A 线程一次补页失败会把 B 线程合法等待项一并判 `Blocked`。
- `stream.rs:1829-1894` 的 `CoreEvent::Error` 处理同样无目标过滤：本地页错误会清空当前活动线程的 `pending_older/pending_until_seq` 与本地 `pending_focus_locate`；远端 `LoadRemoteTranscriptPage(host/thread)` 错误只判断 `matches!(p.origin, Origin::Remote { .. })`，不比对 host/thread，后台远端线程加载失败会清掉正在查看的另一远端会话的分页 pending 与定位目标并弹错误 Toast。
- 另：`cancel_preflight_request`（`message_extras/mod.rs:252`）已定义但全仓无调用方；当前死锁已由“协调器空闲即剪枝”缓解，但同一 `request_id` 复用场景仍依赖此清理，建议 208 取消/移除时显式接线，或按请求代数校验去重。

**建议**：错误事件按 `(host_id, thread_id)` 精确关联（本地错误可从 reducer 已消费的 `older_in_flight` 或协调器 `last_error` 记录目标线程，或让 210 记录最近派发的 `(thread,cursor)` 后匹配），不得对 `None` 目标广播；远端错误必须同时核对 host/thread。旧 cursor 的遗留 pending 也应随线程推进/请求取消一并剪枝。

### P2-2 · `is_accepted_local_transcript_page` 在 `inspector_gen == 0` 时跳过模型落地校验

- `pagination.rs:494-620` 的守卫只有在 `inspector_gen > 0` 时才校验 `page.items` 均已在本地线程、`earliest/latest` 与 `has_older/has_newer` 一致。
- 若会话尚未使用过 Library（`inspector_*_generation == 0`），一个被 reducer 因无效代次丢弃、未写入模型的陈旧 `OlderTranscriptPageLoaded` 仍满足 `!is_isolated && !has_in_flight`（reducer 已 take 槽位）且不命中 transient 页相等，从而返回 `true`：207 观察器会误清 `pending_older/pending_until_seq`、bump 投影并恢复 reveal；210 观察器会把它当 `OlderPageReply` 推进预算甚至锁 `CursorStalled`。
- 建议模型落地/序列一致性校验对所有本地 page 事件常开（对 reducer 合法应用的页天然成立），仅在无法从模型确认时才考虑降级；同时补充“从未使用 Library 时陈旧/丢弃页不生效”的测试。

### P2-3 · `jump_tool_item` 页面加载失败无终态，`focus_locate` 命中无行内高亮

- `stream.rs:1829-1894` 的 Error 分支仅清理分页 pending 与 `pending_focus_locate`；`jump_tool_item` 挂起的 `active_reveal` 与 `signals.pending_reveal_annotation` 不会被清理，也不会弹出“历史补页失败，无法定位工具卡”Toast，陈旧 reveal 持续占用保护并在后续行渲染中作为 `other_row_is_reveal_target` 抑制宿主 reveal。
- `focus_locate` 命中仍生成 `focus-locate:<item_id>` 合成请求，在 `scroll_to_resident_item` / `sync_message_annotations_host` 中走行级 `0..0` 分支（`stream.rs:1030-1060`），未对 `needle` 计算/下发命中文本的 `TextViewRange` 行内高亮；与派工 P1-12 “定位/滚动/高亮”及 R1 P2-3 观察项未完全对齐。
- 建议：Error 分支按 reveal 的 `annotation_id` 前缀清理 `tool-jump:` 并 Toast；`focus_locate` 可在命中行已就绪时用 `find_focus_locate_item_id` 的命中区间转 `resolve_precise_reveal_range` 或设置搜索式高亮。

### P2-4 · `.select_none()` 覆盖到系统通知/巡检/唤醒来正文与按钮，造成复制能力回退

- `row.rs:2608-2735` 将 `render_system_notice_card` 的正文 `display_text`、Pi 登录按钮、时间戳全部 `select_none()`；`watch_notice.rs:837-1175` 将 `render_child_stall_check` 的原始内容/标题/秒数、`render_watch_wake_notice` 的摘要/分支标题/引擎/原因/原文全部 `select_none()`。
- 这些内容不是“行头装饰文本”，而是用户可读的正文/告警文本。由于外层 Transcript 列表是唯一可选区域，`select_none()` 直接使整张系统通知/巡检/唤醒卡片不可选中、不可复制（此前可正常划词复制），属于以牺牲可复制性换取偏移清洁的回归。
- 建议：这些卡片不是可批注正文行，可通过让选区端点解析在非 Single 可批注行拒绝（或给这些行单独提供复制入口/保留可选择但拒绝 Q/A/B）来解决偏移问题；至少不要全局关闭系统通知正文的文本选择。

## 4. 测试与证据复核

- R2 新增 6 个测试组覆盖：真实 `TextSelectionEvent` 数字行号/结构键与 P2-4 零猜测拒绝（`transcript/tests.rs:4154`）、排队下一页不吞完成页与陈旧 inspector 忽略（`:4305`）、jump/focus 历史终态（`:4426`）；P1-2 错误清理/重试解锁/`NoMoreHistory`（`message_extras/tests.rs:2981`）、P2-1/P2-2 非旧页事件与陈旧 inspector（`:3159`）、P2-4 浮层 BTW 无 SourceMap 拒绝（`:3354`）。
- 覆盖缺口（不单列计数，建议返修补强）：
  1. 缺展开 `TurnProcess` 聚合行（含工具卡/多正文子项）的真实选区用例，现有真实事件测试仅覆盖两条 Single 行（且第一条特意换成 `UserMessage` 以避开 TurnProcess 折叠），无法发现 P1-1。
  2. P1-2 错误测试直接向观察器注入带线程后缀的 `"LoadOlderTranscriptPage(thr-err)"`，与 core 实际发出的 `"LoadOlderTranscriptPage"` 无目标格式不一致，且未覆盖多线程并发等待时错误隔离（P2-1）。
  3. P2-2 测试仅在 `inspector_older_generation = 2` 条件下验证，未覆盖 `inspector_gen == 0` 的陈旧 Transcript 页（P2-2）。
  4. 未覆盖工具跳转补页 Error 的清理终态与 `focus_locate` 行内高亮（P2-3）。
  5. 未覆盖系统通知/唤醒卡片文本仍可选中复制（P2-4）。

## 5. 复审建议

1. 修复 P1-1 的聚合行选区坐标与目标归属（含 209 工具卡文本与展开 TurnProcess 多子项），并补真实布局/事件级回归。
2. 收紧 P2-1 错误目标关联、P2-2 常开落地校验、P2-3 错误终态与高亮、P2-4 选择/复制回归。
3. 保留 213c/213e 合并后的端到端联调复核（`ACTION_ENQUEUE_BTW_SELECTION` 与 `InspectApprovalPayload` 消费链），本轮发射端契约未回退。
