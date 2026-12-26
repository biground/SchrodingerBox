# 派工任务书：`213g` — `F-Wave2B` R2 对话流与消息增强阻断项闭环（`B01`/`B02` 消费端 + `B06` + `B07` + `N01`/`N03`/`N04`/`N06`）

- **基线与工作树**：切自 `213f` 合入后的 `feat/nsh-migration` HEAD；专属隔离工作树 `D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__213g-wave2b-r2-transcript-extras-closure`（分支 `wo/213g-wave2b-r2-transcript-extras-closure`）。
- **参考审计报告**：精读 `.workorders/F-Wave2B/AUDIT_REPORT_R2.md` §2（`B01`、`B02`、`B06`、`B07`）与 §5（`N01`、`N03`、`N04`、`N06`），并先查看 `213f` 已合入的 `crates/app-nsh/src/contracts/ports.rs` 与 `crates/app-nsh/src/store/mod.rs` 中的 `PageOutcomeNotice` / `PageOutcomeKind` / `ui.page_outcomes` / `ui.preflight_cancelled` / `PageCoordinatorState::is_page_active_for`。
- **严格可写白名单（与并行工单 `213h` 100% 零文件重叠）**：
  1. `crates/app-nsh/src/features/transcript/**`
  2. `crates/app-nsh/src/features/message_extras/**`
  - **严禁**修改其他任何目录（包括 `contracts/`、`store/`、`bridge/`、`shell/`、`features/{sidebar,composer,cards,workspace,auxiliary,commands}/**`）！
- **绝对红线**：
  - **严禁运行任何 `cargo` / `rustc` 命令**；允许 `rustfmt --edition 2024 --check`、`rg` 与 `git`；严禁调用交互提问工具；
  - 生产代码严禁新增 `.unwrap()` / `.expect(...)` / `panic!` / `todo!` / `unimplemented!` / `unreachable!()`；UI 字号 `>= 15px`。

---

## 一、`B01` & `B02` & `N01`（207 `transcript` + 210 `message_extras` 侧）：接入权威 `ui.page_outcomes` 与 `ui.preflight_cancelled`

1. **210 侧（`features/message_extras/{mod.rs, preflight.rs}`）**：
   - 在 `message_extras::install(cx)` 中订阅：
     - `cx.store.page_outcomes.subscribe(...)`：
       - **严格只处理 `notice.consumer == PageConsumer::Transcript`**（`PageConsumer::LibraryInspector` 的落地与错误 100% 忽略，零串扰！）；
       - `PageOutcomeKind::Landed { .. }`（当 `notice.direction == PageDirection::Older`）：调用 `notify_preflight_page_loaded(ui, &ctrl, notice.host_id.as_deref(), &notice.thread_id, PreflightPageEventKind::OlderPageReply)`！因为 `PageOutcomeNotice::Landed` 仅在父层 `reducer.rs` 真正验证通过并采纳该页时才发出，既能唤醒多线程并发补页中的在途线程 `A`（即使 `B`、`C` 已排队），也从根源上杜绝了陈旧空页误触发预算推进（同时兼容无 `PageOutcomeBus` 的纯单测直接事件注入路径，避免同一帧重复消费两次预算：可在 `PendingPreflightEntry` 记录已消费的 `(generation, cursor_seq)` 防重！）;
       - `PageOutcomeKind::Failed { ref reason }`（当 `notice.direction == PageDirection::Older`）：调用精确目标版的 `notify_preflight_page_error_for_target(ui, &ctrl, notice.host_id.as_deref(), &notice.thread_id, reason)`——**直接按 `notice` 携带的精确 `(host_id, thread_id)` 将等待该目标的 `pending_preflights` 置为 `PageLoadFailed` 并发出 `PreflightRevalidateNotice` 给 208**！绝不再优先读取 `last_dispatched_local_older_thread` 把在途 `A` 的错误张冠李戴给排队中的 `B`！
     - `cx.store.preflight_cancelled.subscribe(...)`（`N01`）：
       - 当 `208` 因用户换稿、暂停、停止、移除队列项或另一槽 `Blocked` 调用 `ui.remove_preflight_context(request_id)` 时，立即从 `ctrl.pending_preflights` 与 `ctrl.preflight_budgets` 清理对应 `request_id`，停止为已取消的请求继续续发下一页补页！同时在 `notify_preflight_page_loaded` 续发下一页前也检查 `ui.preflight_context(item.request_id)`（若生产路径已登记过上下文且现已被移除，直接丢弃不再续页；兼容未登记 `preflight_context` 的独立单测）。
   - **远端同游标在途识别（`B01` 第 5 点）**：
     - `is_older_page_already_active_for` 改用 `ui.page_coordinator.borrow().is_page_active_for(PageConsumer::Transcript, host_id, thread_id, PageDirection::Older, before_seq)`！现在本地和远端 `LoadRemoteTranscriptPage` 都在 `PageCoordinatorState` 中有权威追踪，同游标第二笔远端预检不会再误把第一笔有效等待当成遗留项剪掉！
   - **同步未送达/断连即时失败（`B02`）**：
     - 在 `review_before_submit` 首次需要补页并调用 `dispatch_preflight_older_page` 时：先插入 `pending_preflights` 再派发；若无通道/同步 `Disconnected` 导致 `dispatch.rs` 在派发栈内**同步**触发了 `PageOutcomeKind::Failed`（已将该请求记入 `PageLoadFailed` 并从 `pending_preflights` 移除），`review_before_submit` 派发返回后立即复查 `preflight_budgets` 中该请求的 `terminal`：若已是 `Some(PageLoadFailed { message })`，**直接当场返回 `PreflightSlotOutcome::Blocked { reason: message }`（绝不返回 `NeedPage` 让 208 进入死等待）**！而异步断连、背压重试耗尽、`Lagged` 丢弃在途页则经 `page_outcomes` 异步发出 `PreflightRevalidateNotice` 让 208 立即退出等待并保留草稿/队列供手动重试！
2. **207 侧（`features/transcript/{mod.rs, stream.rs, pagination.rs}`）**：
   - 在 `transcript` 安装处订阅 `cx.store.page_outcomes.subscribe(...)`：
     - **仅当 `notice.consumer == PageConsumer::Transcript`** 时处理（彻底排除 `PageConsumer::LibraryInspector` 同名 `LoadOlderTranscriptPage` 错误对 207 主流的误伤！）；
     - 收到 `PageOutcomeKind::Failed { ref reason }` 时：按 `notice` 携带的精确 `(notice.host_id, notice.thread_id, notice.direction)` 精确清理**该目标会话**的 `pending_older` / `pending_newer` / `pending_until_seq`、等待该目标的 `pending_focus_locate` 以及 `active_reveal`（并提示清晰 Warning Toast），**绝不再凭 `active_local_tid` 把后台线程预检失败算到当前活动会话头上，也绝不在断连/背压耗尽无 CoreEvent 时让分页 loading / 定位永久卡死**！

---

## 二、`B06`（`features/message_extras/annotations.rs`）：分离浮层挂载行与批注主锚点，跨消息次段编辑绝不改绑主区间

- **问题根因**：跨消息批注 `A (0..4, "left") + B (0..5, "right")` 在两行均渲染高亮与芯片。当用户从第二段 `B` 点击高亮（`annotations.rs:694-705`）或芯片（`annotations.rs:963-978`）打开浮层时，`AnnotationPopoverState.row_key` 被设为 `B`，但 `source_range` 却是 `A` 的 `primary_range()`！随后点击「保存批注」（`1253-1270`）、「仅加摘录 (Q)」（`1143-1159`）或「侧栏 /btw 解释」（`1404-1443`）时，用 `pop.row_key.item`（`B`）覆盖了主锚点 `target_item_id`，把 `A+B` 篡改成了 `B+B`！
- **精确修复**：
  1. 在 `AnnotationPopoverState` 中新增 `pub primary_row_key: RowKey`（专门保存批注主锚点所在行 `RowKey { origin, thread, item: ann.target_item_id }`），保留 `row_key: RowKey` 专门表示**浮层当前挂载展示在哪一行**（点击 `B` 就挂在 `B` 行下展示，`popover_for_row` 仍按 `p.row_key == host.row_key` 过滤）；对于新建选区批注，`primary_row_key` 等于选区首段 `primary_row_key`！
  2. 点击「保存批注」或「仅加摘录 (Q)」时：
     - 若 `pop.annotation_id` 为 `Some(existing_id)`（编辑既有批注）：先从 `ui.model.borrow()` 实时读取当前草稿所有者（`target_owner` 由 `pop.primary_row_key` 推导，支持本地与远端草稿键！）的实时草稿 `version` 与该 `existing_id` 原批注：
       - 若原批注仍在：以原批注的 `target_item_id`、`primary_range()`、`extra_ranges`、`quote` 为准**逐字节原样保留全部目标与字节区间**，仅修改 `note`（保存批注更新为用户输入 `note`，仅加摘录清空 `note = String::new()`），并携带 `expected_version: Some(current_draft_version)`（及明确 `target_owner`）派发 `UpsertAnnotation`！
       - 若原批注不在实时草稿（极少见兜底）：使用 `pop.primary_row_key.item`（**绝不用挂载行 `pop.row_key.item`**！）、`pop.source_range`、`pop.extra_ranges`、`pop.quote`。
     - 若 `pop.annotation_id` 为 `None`（新建批注）：使用 `pop.primary_row_key.item`、`pop.source_range`、`pop.extra_ranges`、`pop.quote` 及当前 `expected_version`。
  3. 点击浮层「侧栏 /btw 解释」（`dispatch_popover_send_to_btw`）：
     - 查找主锚点 `pop.primary_row_key` 对应的 `TranscriptItem` 与 `SourceMap`（而非直接拿挂载行 `host` 的 `item` 去套 `pop.source_range`！），在主锚点行上将 `pop.source_range` 映射为精确 UTF-16 范围，并以 `&pop.primary_row_key` 构造 `BtwSelectionPayload`（保证 `item_id`、`start_utf16..end_utf16` 与 `pop.quote` 完全自洽，从次段 `B` 打开浮层点击转旁白也绝不错切原文或静默失败！）。

---

## 三、`B07`（`features/transcript/{coords.rs, stream.rs}` + `features/message_extras/annotations.rs`）：选区捕获时刻冻结每段稳定身份与版本，彻底阻断补页重排/内容变更后的行号漂移

- **问题根因**：`parse_selection_event` 仅保存了 NSH 列表返回的数字行下标字符串（如 `"0"`、`"1"`），等到按键触发 `Q` / `A` / `B` 时才在 `build_structured_selection_payload` 中按**当前最新 `last_projection`** 把 `"0"` 解析成消息并当场读取当前 `content_rev`。若选中 `A` 后、按键前插入了旧历史页（新行 `B` 占据下标 `0`，`A` 下移）、或 `A` 内容被修改、或 `TurnProcess` 展开折叠变化，就会把 `Q/A/B` 错误绑定到 `B` 且版本检查恒等失效！
- **精确修复**：
  1. 在 `OuterTranscriptSelection`（`coords.rs`）中增加捕获期冻结快照字段（保持 `Default` 与既有构造辅助函数兼容）：
     - `pub frozen_from_live_event: bool`
     - `pub frozen_origin: Option<Origin>`
     - `pub frozen_thread_id: Option<String>`
     - `pub frozen_spans: Vec<FrozenSelectionSpan>`，其中每条 `FrozenSelectionSpan` 在 `parse_selection_event` **捕获当刻**冻结：
       - `row_key: RowKey`（稳定的消息 `item_id`，彻底脱离易变的数字行下标！）
       - `start_utf16: u32`、`end_utf16: u32`
       - `content_version: u64`（捕获当刻 `ui.rows` 中该行的 `content_rev`）
       - `raw_content_fingerprint: u64`（捕获当刻该 `TranscriptItem` 原始 Markdown 文本的确定性哈希 + 字节长度，即使无 `RowSlot` 也能 100% 识别任何原文改动！）
       - `turn_process_state_key: Option<String>`（若该段来自展开的 `TurnProcess`，记录其 `turn_process_state_key`）
  2. 在 `TranscriptStreamController::parse_selection_event` 中：
     - 捕获事件当刻立即解析选区覆盖的全部消息段并填入 `frozen_spans`（`frozen_from_live_event = true`）；若捕获当刻端点不完整或覆盖不可批注项，`frozen_spans` 为空。
  3. 在 `build_structured_selection_payload`（供 `Q` / `A` / `B` 共用）中：
     - 当 `sel.frozen_from_live_event` 为真时：**严禁再次拿 `anchor.key` / `focus.key` 数字行号去查新投影**！直接使用捕获期冻结的 `sel.frozen_spans`，并对每一段逐项向当前权威状态复核：
       1. 当前活动 `(origin, thread_id)` 与 `frozen_origin` / `frozen_thread_id` 一致；
       2. 该稳定 `span.row_key.item` 仍存在于当前会话 `transcript` 中且仍可批注（**注意**：若只是顶部补入了旧历史页导致 `B` 占据了原下标 `0`、而 `A` 移动到了下标 `10`，由于我们按稳定 `span.row_key.item == "A"` 查找，能**精准继续命中 `A` 的原选区（如第二个重复词）**，绝不会漂移到 `B`！）；
       3. 当前该行 `ui.rows` 的 `content_rev == span.content_version` **且** 当前该 `TranscriptItem` 的 `raw_content_fingerprint == span.raw_content_fingerprint`（任何捕获后的消息修订立刻被检出！）；
       4. 若 `span.turn_process_state_key` 为 `Some(tp_key)`，当前 `self.expanded_turn_processes` 仍包含 `tp_key`（若用户已折叠该过程组，立刻拒绝并要求重选！）；
       5. 该行的 `SourceMap` 仍存在且 `span.end_utf16 <= sm.plain_len()`。
     - 任一复核不通过：立即调用 `self.clear_outer_selection(ui)` 失效旧选区（若批注浮层标记打开也同步回收），返回 `None`（由调用方弹明确 Warning Toast 要求重新选择文本，**0 错绑、0 静默猜测**）！
     - （兼容路径：仅当测试直接手工构造 `OuterTranscriptSelection` 且 `frozen_from_live_event == false` 时，保留原回退解析逻辑，保证既有 305 条单测 100% 兼容。）
  4. 此外，在 `toggle_turn_process_expanded` 切换展开/折叠时，若当前 `outer_selection` 关联该 `turn_key`，主动清理 `clear_outer_selection(ui)`。

---

## 四、顺手干净收口同域 3 项高价值 P2（`N03`、`N04`、`N06`）

1. **`N03`（`features/message_extras/preflight.rs`）— Markdown HTML 实体反转义对齐 SourceMap**：
   - 在 `preflight.rs` 比对原文切片与展示摘录 `quote` 的归一化函数（`489-523, 606-615`）中，补充对常见标准 HTML/Markdown 实体（`&amp;` → `&`、`&lt;` → `<`、`&gt;` → `>`、`&quot;` → `"`、`&#39;` / `&apos;` → `'`、`&nbsp;` → 空格，以及十进制/十六进制合法字符实体 `&#...;`）的解码归一化，仅作用于原文侧的实体解码后再与选中文本比对，保持对真实原文篡改/区间越界的严格 `StaleLocked`/`Blocked` 检查不放松！
2. **`N04`（`features/transcript/watch_notice.rs`）— 点击已知过期 Watch 审批时同步通知 211 清空旧审批详情**：
   - 在 `watch_notice.rs:650-697, 760-795, 816-818`：当用户点击某条 Watch 审批 `Y` 且 207 本地已知 `Y` 已过期/已解决时，除了显示过期提示外，**若右栏当前处于或即将进入 `Pending`，同样派发一次 `ACTION_DOMAIN_WORKSPACE / ACTION_INSPECT_APPROVAL`（携带 `Y` 的四元组）**（或仅派发 `inspect_approval(Y)`），让 `211` 统一走失效目标清理逻辑清掉之前显示的另一项有效审批 `X`，防止界面仍停留展示 `X` 的详情按钮！
3. **`N06`（`features/transcript/stream.rs`）— 手动滚动/滚轮/拖拽滚动条同步取消跨页等待中的 `pending_focus_locate`**：
   - 在 `cancel_active_reveal`（及滚轮/滚动条拖动取消入口 `898-916, 1199, 3196-3210`）中，**同步清空 `*self.pending_focus_locate.borrow_mut() = None;`**！确保跨页搜索尚未命中期间用户主动滚动视口后，迟到的旧页命中绝不再抢走用户当前视口位置！

---

## 五、必须新增的回归单元测试（写入 `features/transcript/tests.rs` 与 `features/message_extras/tests.rs`）

1. **`B01` & `B02` 真实链路测试**（经真实 `bridge::dispatch::handle_intent` + `PumpDriver` / `reducer` + `210` & `207`，不绕过协调器直接调观察器！）：
   - 本地线程 `A`、`B`、`C` 同时存在引用未常驻旧消息的预检请求：`A` 在途、`B` 与 `C` 排队；`A` 旧页返回后成功落地并发出 `PreflightRevalidateNotice(A)`，自动推进 `B`；再测 `A` 先返回无目标 `CoreEvent::Error("LoadOlderTranscriptPage")`，断言**仅 `A` 被判 `PageLoadFailed` / `Blocked`，`B` 绝不被误锁且继续正常派发成功**！
   - 同线程 `LibraryInspector` 分页失败时，断言 `207` 主流的 `pending_older` / `pending_focus_locate` 与 `210` 的 `pending_preflights` 均不受影响；远端同游标两笔请求共享同一在途请求不误剪第一笔等待者；
   - `B02`：无通道立即 `Disconnected`、背压 5 次重试耗尽、异步断连、`Lagged`（无任何 Core 页事件到达）时，断言 `210` `pending_preflights` 清空并通知 208 退出等待，`207` `pending_older` / `pending_focus_locate` / `active_reveal` 清空，手动重试可重新派发。
2. **`B06` 次段全入口测试**（`message_extras/tests.rs`）：
   - 构造跨消息批注 `A ("left", 0..4)` + `B ("right", 0..5)`：从第二段 `B` 分别通过高亮点击与芯片点击打开浮层，依次执行：(a) 修改备注保存；(b) 点击「仅加摘录 (Q)」；(c) 点击「侧栏 /btw 解释」；逐字节断言草稿中该批注的 `target_item_id == A`、`primary_range == 0..4`、`extra_ranges == [(B, 0..5)]`、`quote` 不变，且发前预检 `Ready`、转旁白载荷指向 `A` 的合法区间！
3. **`B07` 选后重排与版本漂移测试**（`transcript/tests.rs`）：
   - 在消息 `A`（`"foo xx foo"`）选中第二个 `"foo"`（通过 `apply_selection_event` 走真实数字下标 `"0"` 捕获），随后在按键前：**在 `A` 前面插入一条新加载的旧页消息 `B`（同样包含 `"foo xx foo"`，占据新下标 `0`，`A` 移至下标 `1`）**，再分别触发 `Q`、`A`、`B` 三个动作：断言生成结果**100% 仍绑定 `A` 的第二个 `"foo"`**，绝不绑定到 `B`！
   - 选中 `A` 后修改 `A` 的正文/递增 `content_rev`（以及展开 `TurnProcess` 选中子项后折叠该 `TurnProcess`），再按 `Q`/`A`/`B`：断言全部安全拒绝、清空旧选区并回收浮层标记。
4. **`N01` / `N03` / `N04` / `N06` 测试**：
   - `ui.remove_preflight_context(req_id)` 后 `210` 清理 `pending_preflights` 不再继续补页；
   - 原文含 `a &amp; b` 选中 `&` 按 `Q` 后通过 `210` 预检返回 `Ready`（原文真正被改为 `a | b` 时仍返回 `StaleLocked`）；
   - 先在右栏选中有效审批 `X`，再在 207 点击已知过期 Watch 审批 `Y`，断言发出 `InspectApprovalPayload(Y)`；
   - `focus_locate` 跨页等待期间触发用户滚动取消，迟到旧页到达后不抢视口。

## 六、交付检查清单
1. 对本单全部修改 `.rs` 文件运行 `rustfmt --edition 2024 --check` 确认退出码 `0`；
2. 检查 `git diff --name-only <base>..HEAD` 严格仅含 `crates/app-nsh/src/features/{transcript,message_extras}/**`，`git diff --check` 无输出，`git status --short` 干净；
3. **严禁运行任何 `cargo` / `rustc` 命令**；
4. `git commit` 提交至 `wo/213g-wave2b-r2-transcript-extras-closure` 并回报精确 `HEAD SHA`、修改文件清单与逐项闭环证据。
