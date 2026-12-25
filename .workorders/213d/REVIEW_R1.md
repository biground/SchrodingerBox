Verdict: request_changes | P0: 0 / P1: 2 / P2: 4

# R-213d · 修复单 `213d`（对话流与消息增强全量闭环）第一轮独立代码审查

## 0. 审查边界与证据

- 目标工作树：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__213d-wave2b-transcript-extras-closure`
- 分支：`wo/213d-wave2b-transcript-extras-closure`，HEAD `db73472dc3fd8b1ae4a91a475113b823ce19184d`
- 比较区间：`7b83f4245ba6be6f30427781d04d637ed8e384c3..db73472dc3fd8b1ae4a91a475113b823ce19184d`
- 本轮独立执行：`git diff --name-only/--stat/--check`、逐文件只读审阅、生产代码红线检索、`rustfmt --edition 2024 --check`（10 文件，退出码 0）。
- 本轮严格未运行任何 `cargo` / `rustc`，未修改任何业务源码；唯一写入为本报告。
- 主监督 S 提供的 `cargo check`（0 告警）与 `cargo test -p workbench-app-nsh --locked`（3/3 轮 275 passed / 0 failed）作为外部证据引用，本轮未重跑。

### 红线与白名单核查

| 检查项 | 结果 |
| --- | --- |
| 白名单 | 通过。`git diff --name-only` 仅 10 个文件，全部落在 `crates/app-nsh/src/features/{transcript,message_extras}/**`（含两个 `tests.rs`） |
| 工作树 | 干净（`git status --short` 空），HEAD 与审查区间终点一致 |
| 格式 | 10 文件 `rustfmt --edition 2024 --check` 退出码 0；`git diff --check` 无输出 |
| 生产代码显式失败调用 | 8 个生产文件检索 `.unwrap()` / `.expect(` / `panic!` / `todo!` / `unimplemented!` / `unreachable!()`：0 命中 |
| 跨域消费者依赖 | `P1-04` 的 212 消费侧、`P1-06` 的 211 消费侧分别由 `213e`/`213c` 实现，当前隔离工作树基线尚未包含；本轮只核对 213d 发射端是否严格匹配 `contracts/ports.rs` 冻结契约，未把并行工单未合入的消费者缺失计为 213d 缺陷 |

## 1. 逐条闭环核对

| 派工项 | 结论 | 核对要点 |
| --- | --- | --- |
| P1-02 合成引用预检 | **通过** | `preflight.rs:188-212` 先做 ID/区间/摘录/跨段结构 fail-closed 校验，再对 `is_known_synthetic_quote_annotation` 白名单放行；`btw-conclusion` / `workbench-btw-conclusion` / `scratchpad-note` / 合法 `file-preview` 在新会话（`thread_id: None`）与既有会话均 Ready；未知目标、空摘录、坏区间、坏 extra_ranges 仍进入正文校验并 Blocked。单测覆盖与实现一致。 |
| P1-03 Q/A 选区反算 | **未闭环（P1-1）** | 逻辑已改为结构化载荷 + `plain_range_to_raw_ranges`，但端点来源与坐标系与 NSH 实际输出不匹配：原生 Rust NSH 下 `anchor/focus` 实际为空；即便填充也是“整条列表行副本”UTF-16 偏移而非 `TextView` 纯文本偏移，直接送入 `SourceMap` 会旧会话错位或全部拒绝。见 P1-1。 |
| P1-04 B 键/浮层送入旁白 | **部分闭环（受 P1-1 影响）** | 发射端统一 `ACTION_DOMAIN_AUXILIARY / ACTION_ENQUEUE_BTW_SELECTION` + `BtwSelectionPayload`，无冗余 `OpenRightRoute`，无选区不回落最后一条消息；浮层路径测试通过。但 B 键依赖 P1-1 的 `OuterTranscriptSelection` 端点/RowKey，真实选区下会直接走“请先选择”拒绝分支；且存在 `unwrap_or(0)` 猜测回退（P2-4）。 |
| P1-05 Prompt Rail 身份与点击复核 | **通过** | `prompt_rail.rs:805-890` 已把 target/anchors 解析移入 `dynamic`，订阅 `rail_rev` / `active_target_rev` / `prompt_rail_rev` / `active_thread`；`dispatch_prompt_anchor_jump` 派发前实时读 `model` 复核 host/thread/shared_workspace，能区分本地与远端同 ID、两远端同 ID、关闭后空目标，旧点击零派发。 |
| P1-06 Watch 审批四元组 | **通过（发射端）** | `watch_notice.rs:775-796` 使用冻结 `InspectApprovalPayload { host_id, shared_workspace_id, thread_id, interaction_id }`，先 `OpenRightRoute(Pending)` 再派发 `ACTION_DOMAIN_WORKSPACE / ACTION_INSPECT_APPROVAL`，与 213c 契约一致。 |
| P1-12 `jump_tool_item` / `focus_locate` | **部分闭环（P2-3）** | `stream.rs:1815-1834` 已注册两个消费者，payload 解析与 `session_background.rs` / `session_context.rs` 发送格式一致，命中时能展开容器并定位/滚动。但历史耗尽后的未命中无终态 Toast/清理，`focus_locate` 不检索未加载旧历史（P2-3）。 |
| P2-01 单入口补页去重与预算 | **未完全闭环（P1-2、P2-1）** | 210 已是 210 侧唯一发起方，同 `(thread,cursor)` 去重、32 页累计预算、游标停滞/无历史终态均有实现与测试。但：① 页面加载失败/请求被放弃后 `pending_preflights` 无清理入口，后续请求被陈旧 pending 永久去重阻塞（P1-2）；② 观察器把非补页事件也当页回执判 `CursorStalled`（P2-1）。 |
| P2-02 已挂载行定位与 Rail 实时视口 | **基本通过（P2-4 回退路径除外）** | `row.rs:1231-1254` 实时读 pending reveal 并匹配完整 RowKey；`annotations.rs:599-710` 订阅 `pending_reveal_annotation`/`reveal_cancelled`，按完整 RowKey+request_id 精确定位；`scroll_to_resident_item` 已用精确范围替代 `0..0`（合成跳转除外）；`prompt_rail` 通过 `read_live_transcript_viewport` 订阅 `viewport_rev` 计算活动锚点。 |
| P2-03 分页观察器归属 | **部分闭环（P2-2）** | `stream.rs:1162-1295` 与 `message_extras/mod.rs:353-372` 新增了 inspector/在途/活动会话守卫，但依赖 `transient.library_inspector_page == page` 与“任意 Transcript 在途即忽略”的启发式，存在陈旧检视器页漏判与正常完成被过度抑制两条残余串扰路径。 |

## 2. P1 阻塞项

### P1-1 · P1-03/P1-04 选区端点契约与 NSH 实际输出双重失配（真实选区下 Q/A/B 全部拒绝或错位）

**根因一：原生 Rust NSH 下 `TextSelectionEvent.anchor/focus` 实际不会被填充。**

- 平台侧发送的是 `END_FIELDS`（`anchorNode/anchorNodeOffset`、`focusNode/focusNodeOffset`）：
  - `third_party/nsh/nsh-core/src/selection.rs:1070-1103`
  - `third_party/nsh/nsh-platform-macos/src/selectable_view.rs:327-397`
  - `third_party/nsh/nsh-platform-windows/src/selectable_view.rs:487-545`
- 这些字段只有在调用 `Core::name_selection_ends` 后才会被替换为 `ITEM_FIELDS`（`anchorKey/anchorOffset`），而 `name_selection_ends` 在整个仓库/依赖树中除定义外**没有任何调用方**（无 QuickJS/TSX runtime，`cargo tree` 证据见审计报告）：`third_party/nsh/nsh-core/src/core/selection_ends.rs:127-170`。
- `TextSelectionEvent` 解析器只读取 `anchorKey/anchorOffset`：`third_party/nsh/nsh-core/src/element/events.rs:672-699`。因此原生应用收到的 `event.anchor` / `event.focus` 恒为 `None`。
- 213d 新路径全部依赖这两个端点：
  - `coords.rs:921-942` `from_selection_event` 只在 `anchor/focus` 存在时解析 `row_key` → 实际恒为 `None`；
  - `stream.rs:423-560` `build_structured_selection_payload` 三条分支分别要求 `intra_row_utf16_range()`（需要 anchor+focus）或 `anchor+focus` 跨行或 `row_key`（实际 None）→ 恒返回 `None`；
  - 结果：`Quote` / `Annotate` 恒弹“选区缺少有效定位”，`SendToBtw` 恒弹“请先在对话消息中选择要送入 /btw 解释的文本”。P1-03、P1-04 在真实运行路径上不仅未闭环，而且相对旧的文本兜底路径出现功能回退。
  - 现有单测（`transcript/tests.rs:3693-3875`、`message_extras/tests.rs:2191-2527`）均手工构造 `OuterTranscriptSelection`/`StructuredAnnotationSelectionPayload` 注入 `anchor/focus`，绕过了真实 `TextSelectionEvent` 解析链，无法暴露该问题。

**根因二：即便 `anchor/focus` 被填充，其偏移也不是 `TextView` 纯文本 UTF-16 偏移。**

- `TextSelectionEndpoint.offset` 的契约是“整条列表项副本（copy of whole item）中的 UTF-16 偏移”：`third_party/nsh/nsh-core/src/element/events.rs:180-193`、`core/selection_ends.rs:210-235`（`offset_in_item` 按 `list_texts` 汇总**整行 item 内全部可选文本节点**并用 `copy_offset` 计算，包含文本节点间换行/单元分隔符）。
- 本应用的列表 item 是整条消息卡片：assistant 行（`row.rs:2480-2595`）在正文 `TextView` 之前还有引擎/模型/时间/远端宿主等多个 `text(...)` 节点；普通 `text()` 节点 `AttributedText.selectable == None`，平台判定规则是 `selectable != Some(false)` 即参与选区/复制（macOS `selectable_view.rs:223-228`、`collect`/`TextTree`；Windows `selectable_view.rs:255-270`）。
- 因此 `anchor.offset` 至少包含“行头文本长度 + 分隔符”前缀。`stream.rs:442-458` 直接把它作为 `TextViewRange` 送入 `SourceMap::source_ranges`（`annotations.rs:198-220`、`coords.rs:961-1085`）：
  - 短消息：偏移超出 `SourceMap` 纯文本长度 → 映射为空 → Q/A 直接拒绝；
  - 长消息：偏移整体后移，映射到错误文本 → 保存错误锚点或发前预检 `StaleLocked`；B 键载荷 `start_utf16/end_utf16` 同样整体偏移。
- 该问题同样覆盖跨行分支（`stream.rs:460-535` 把 item 副本偏移直接当各 `TextView` 纯文本偏移），并影响 `dispatch_popover_send_to_btw` 端点的语义一致性。

**修复方向（供返修参考）**：207 需在把 `TextSelectionEvent` 转成结构化载荷前，将行项副本 UTF-16 偏移换算为正文 `TextView` 的纯文本偏移（或给 `TextView` 提供节点级端点/在行头装饰文本上显式 `select_none()` 并处理文本节点分隔符）；同时需解决原生 Rust 路径 `anchorNode → anchorKey` 无转换方的问题（在 207 侧接入 `Core` 可用的 item 端点方案，或在 205/平台边界补齐端名）。修复后必须用真实 NSH 事件（而非手工 `OuterTranscriptSelection`）回归 assistant 行头偏移、重复词、中文、代理对、Markdown 链接与跨行选区。

### P1-2 · P2-01 补页错误/放弃后陈旧 `pending_preflights` 永久去重，208 无终态地无限等待

- `review_message_annotations` 发起补页时在 210 记录 `PendingMessagePreflight` 与预算（`preflight.rs:340-445`）；去重条件是 `is_older_page_already_active_for` 同时检查 `PageCoordinatorState` 与 `ctrl.pending_preflights`（`preflight.rs:589-614`）。
- 210 没有任何针对 `CoreEvent::Error` 的清理分支（`message_extras/mod.rs:350-438` 观察器只处理页面/线程/锚点事件），也没有向 208 暴露取消/移除清理入口；`clear_preflight_tracking` 只在 `review_message_annotations` 自身返回 Ready/Stale/Blocked/terminal 时调用（`preflight.rs:198,332,354,369,391,400,453`）。
- 一旦以下任一情况发生：
  1. `LoadOlderTranscriptPage` / `LoadRemoteTranscriptPage` 返回 `CoreEvent::Error`（父层 reducer 会在错误时清空 `older_in_flight`，见 `bridge/reducer.rs:3047-3070, 3285-3305`，但 210 的 pending 仍保留）；
  2. 208 在 NeedPage 等待期间取消/暂停/移除队列项（213e 清理 composer 槽位但无法清理 210 pending）；
  3. 页面回执被 `is_read_isolated` 丢弃或传输断连；
- 之后同一 `(thread_id, cursor)` 的新请求（新 `request_id`）：
  - `already_pending_for_request` 为假（request 不同），预算正常推进；
  - `is_older_page_already_active_for` 命中陈旧 `pending_preflights` → `already_in_flight = true` → **不再派发任何补页命令**；
  - 返回 `NeedPage` 后不会再有任何页面事件触发 `notify_preflight_page_loaded`，预算/终态永远不会被评估，208 端也没有超时/恢复路径，形成跨轮次永久等待，直接违反“绝不无限循环等待/必须明确进入 Blocked 终态并通知 208”。
- 建议：210 观察 `CoreEvent::Error`（按 operation+thread 匹配）释放对应 pending/budget 并发出可判定终态或重试信号；为 `pending_preflights` 建立过期/请求代数校验（仅认同 `request_id` 活跃的 pending 作为去重依据，而不是任意陈旧 entry）；并提供 208 取消路径的清理调用。

## 3. P2 观察与整改项

### P2-1 · `notify_preflight_page_loaded` 把非“旧页回执”事件当作补页结果，误锁 `CursorStalled` / `NoMoreHistory`

- `message_extras/mod.rs:351-420` 在 `NewerTranscriptPageLoaded`、`ThreadSelected`、`ThreadTailPageLoaded`、`RemoteThreadOpened`、`RemoteThreadResynced`（任意 `reason`，含 Lagged/Reconnected）、`RemoteThreadClosed` 上都会调用 `notify_preflight_page_loaded`。
- 该函数对任意匹配 thread 的 pending 项按“目标未命中 + 仍有更早历史 + `earliest_loaded_seq` 未严格小于 `last_requested_cursor`”判定为 `CursorStalled` 并立刻 drain + notify 208（`preflight.rs:718-845`）。
- 触发示例：目标缺页补页在途期间，用户滚到底部触发 `NewerTranscriptPageLoaded`，或远端 `RemoteThreadResynced(Lagged/Reconnected)` / 回滚 `ThreadTailPageLoaded` 到达，`earliest_loaded_seq` 未推进 → 合法草稿被错误 `Blocked`（“补页游标未推进”），而真正的旧页回执随后到达也已被放弃。建议只在确属该 `(thread,cursor)` 旧页回执时更新预算/判停滞，其余事件仅做“目标是否已自然变为常驻”的只读检查。

### P2-2 · P2-03 分页归属守卫仍存在陈旧检视器漏判与正常完成被抑制

- `stream.rs:1162-1295` 与 `message_extras/mod.rs:353-372` 用 `transient.library_inspector_page.as_ref().is_some_and(|p| p == page)` 判断检视器页：
  - 当 bridge reducer 因无效 generation/隔离期直接丢弃检视器页时，`transient.library_inspector_page` 不会更新为该页（保留旧值或 None），事件随后仍会通知观察器；流观察器可能因此清空主 `pending_older/pending_until_seq` 并 bump `projection_rev`，`message_extras` 观察器则可能将其送入 `notify_preflight_page_loaded` 触发 P2-1 的误锁。
- `transcript_older_still_waiting` 只要发现 `older_pending_dispatch`/`queued_older_transcript` 中存在任意 `PageConsumer::Transcript` 同 thread 请求就 early-return：当 reducer 在处理前一页完成时同时把排队中的下一 Transcript older 请求提升为 `older_pending_dispatch`（`bridge/reducer.rs:748-770` / `store/mod.rs` `take_next_queued`），观察器会把**真实完成的上一页**误判为“仍等待”而跳过清理与展开状态迁移、bump 投影与 `resume_pending_reveal_if_matching`。
- 建议按事件携带/记录的 `consumer`、方向、代次与完成回执精确匹配，不要把“存在下一条在途请求”当作忽略当前回执的条件。

### P2-3 · P1-12 定位消费者缺少未命中终态，`focus_locate` 不覆盖未加载旧历史

- `handle_jump_tool_item`（`stream.rs:718-781`）：当目标不在常驻页但 `has_more_history()` 为真时，设置 `pending_reveal_annotation` 并启动补页；若历史加载完毕仍无该 tool id，`resume_pending_reveal_if_matching` 仅返回 false（`stream.rs:930-975`），不弹出“目标不存在”Toast、不清理 `pending_reveal_annotation` / `active_reveal`，且该陈旧 pending 会让其他行 `other_row_is_reveal_target = true` 而禁用宿主 reveal 回退。派工要求“若目标不在当前会话或无效则提示 Toast”仅在 resident 缺失且无历史分支满足。
- `handle_focus_locate`（`stream.rs:783-874`）：仅在常驻 `transcript` 与当前草稿中查找；目标位于未加载旧页时直接提示“未在当前会话或草稿中找到”，不发起补页/不区分“尚未加载”。命中时使用 `focus-locate:*` 合成跳转，只做行级 `0..0` reveal，未对命中文本做行内高亮。

### P2-4 · 若干端点回退仍存在 `0`/长度猜测与原始字节直换

- `coords.rs` 解析 `OuterTranscriptSelection` 的第 3 分支（`stream.rs:536-557`）把 `sel.start_utf16` 当作行内偏移，但 `TextSelectionEvent.start` 契约是“整个视图副本起点”（`events.rs:151-153`），并非行内 `TextView` 偏移；缺失单端点的真实选区会写出错误起止点。
- `SendToBtw` 二次回退（`stream.rs:657-663`）在结构化载荷失败时使用 `sel.start_utf16.unwrap_or(0)` + `selected_text` 长度，属于派工明确禁止的端点猜测，且跨行选区会退化为单行归属。
- `dispatch_popover_send_to_btw`（`annotations.rs:1335-1359`）在 `plain_range=None` 且无 `SourceMap` 时退化为 `(0, len)` 或按原始 Markdown 字节做 `utf8_byte_to_utf16_unit`（非展示纯文本坐标系），可产生与高亮/预检不一致的 BTW 端点。
- 建议这些分支在定位信息不完整/`SourceMap` 未就绪时统一拒绝并提示，而非猜测端点。

## 4. 单元测试与验证证据审查

- 新增测试覆盖了 P1-02（合成引用新旧会话与损坏拦截）、P1-03（重复词/中文/Emoji/链接反算、高亮/预检一致、未就绪回收浮层标记）、P1-04（浮层结构化载荷与无冗余路由）、P1-05（本地/远端同 ID、两远端同 ID、关闭后旧点击拒绝）、P1-06/P1-12（审批载荷、jump_tool_item、focus_locate）、P2-01（重复去重、停滞游标、32 页上限）、P2-02（已挂载行连续两批注、取消不回跳、Rail 视口）、P2-03（检视器页与在途 Transcript 页不清理主流）。
- 但存在会掩盖本轮缺陷的测试构造方式与覆盖缺口（不改变上方计数，供返修补强）：
  1. P1-03/P1-04 测试全部手工构造 `TextSelectionEndpoint`/`OuterTranscriptSelection`，端点值直接写成 `TextView` 纯文本偏移，未经过真实 NSH `TextSelectionEvent`（因此无法发现 P1-1 的“端点恒空 + item 副本坐标”问题）。
  2. P2-01 测试函数名声称覆盖 `no_history`，实际三个场景只覆盖“原地游标 / 32 页上限 / 检视器页忽略”，没有 `has_more_history=false` / 历史耗尽 `NoMoreHistory` 的断言，也没有覆盖页面加载 `CoreEvent::Error` 后的重试终态（P1-2）。
  3. P1-05 测试仅直接 `notify(RemoteThreadClosed)` 并验证 `rail_rev`，未覆盖远端重同步场景下 `render_prompt_rail` 的实际刷新（该路径依赖 213b store 信号，当前仅间接覆盖）。
  4. P2-03 测试直接手工摆布 `PageCoordinatorState` 与 `transient.library_inspector_page` 后调 `event_observers.notify`，未经过 reducer 的真实消费/代次丢弃/下一排队请求提升流水线（P2-2）。
  5. P2-02 测试直接调 `sync_message_annotations_host` 与 `resolve_active_prompt_anchor_for_viewport`，未验证 `render_prompt_rail` 动态订阅真实 `viewport_rev` 与滚轮取消时 `pending_reveal_annotation` 联动。

## 5. 复审建议

1. 优先修复 P1-1（选区端点来源与坐标系换算）并补真实 NSH 选区/原生平台解析级回归；在此之前 Q/A/B 在真实应用上不可用，P1-03/P1-04 不能签通过。
2. 修复 P1-2（补页错误/放弃清理与去重仅认活跃请求），并处理 P2-1 的事件归属误判。
3. 按 P2-2～P2-4 收口 P2-03 围栏、P1-12 终态与端点回退分支，并补齐上述测试缺口。
4. 合入 213c/213e 后按审计报告复验矩阵复核 P1-04（212 消费 `ACTION_ENQUEUE_BTW_SELECTION` + `BtwSelectionPayload`）与 P1-06（211 消费 `InspectApprovalPayload` 精确切到目标审批）的端到端闭环。
