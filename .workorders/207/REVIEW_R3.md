REVIEW 207 21316453a24ce9f98629b3e86189b96aefb2cdd2 approve_with_notes

# WO-207 Round 3 轻量增量复审报告（R-207）

- 工单：`207` — Wave 2A 对话流 `crates/app-nsh/src/features/transcript/**`
- 分支：`wo/207-feature-transcript`
- 被审 HEAD：`21316453a24ce9f98629b3e86189b96aefb2cdd2`
- 前序 HEAD：`6e75c921f780464621c91a48e495b236c93f7573`
- 增量范围：`stream.rs`、`tests.rs`、`watch_notice.rs`（3 文件，+453/-21）；全量白名单严格 10 个 `features/transcript/**` 文件，零冻结父文件改动（已核对）。
- 核验方式：只读增量源码/测试/参考基线对照；未修改业务源码；未运行 `cargo` / `rustc`。静态复核生产文件仍无 `unwrap()/expect(/panic!/unreachable!/todo!`，无 `sidebar_rev/workspace_rev` 订阅，无 `<15px` 字面 `text_size(px(...))`。

## 裁决

- **Verdict: approve_with_notes**
- **P0: 0 / P1: 0 / P2: 5**（仅余非阻塞一致性与测试加强建议，不阻塞合入）

机读行：`REVIEW 207 21316453a24ce9f98629b3e86189b96aefb2cdd2 approve_with_notes`

---

## 1. R2 重点核查项逐项结论

### §2.1 P1（交互事件刷新）— 已闭环
`stream.rs:915-934`：
- `CoreEvent::InteractionRequested { updated_thread, .. } | InteractionResolved { updated_thread, .. }` 已接入；活动本地线程离尾时 `record_tail_changed(false)`，并恒 bump `running_footer_rev`、`pagination_rev`、`thread_meta_rev`、`projection_rev`。
- 子线程交互状态变化时虽然 `is_active` 为 false，但仍 bump 上述四信号，尾部 `live watch` 脉络卡会随 `running_footer_rev/projection_rev` 刷新 Pending/Approved 状态。
- `stream.rs:935-957` 新增 `CoreEvent::RemoteInteractionResolved { host_id, thread_id, .. }`（活动远端离尾 `record_tail_changed(false)` + 四信号 bump）与 `CoreEvent::RemoteHostPendingInteractionsSynced`（四信号 bump），覆盖远端等待态与父会话实时脉络刷新。
- 测试 `r2_1_interaction_events_refresh_footer_edit_meta_live_watch_and_remote_waiting` 验证本地 Requested/Resolved 四 revs、waiting_user 切换、子线程 Waiting→Pending→Approved 及两个远端事件。

### §2.2 P2（`TranscriptItemAppended` 与离尾计数范围）— 已闭环
- `stream.rs:897-914` 将 `CoreEvent::TranscriptItemAppended` 与 `TranscriptItemUpserted` 合并处理：活动本地线程离尾统一调用 `record_detached_item_update`；`RemoteThreadUpdated` 的 `TranscriptItemAppended/Upserted` 在 `stream.rs:989-993` 同样走该函数。
- `stream.rs:1142-1151` `record_detached_item_update` 仅对 `UserMessage`/`AssistantMessage` 调用 `record_message_appended(id)`，其余 ToolCall/Reasoning/Interaction 等只 `record_tail_changed(false)`，与 GPUI 参考 `events.rs:1117-1132` 一致。
- 测试 `r2_2_3_4...` 覆盖 `TranscriptItemAppended` 工具项不涨计数但置 tail_changed、assistant 追加涨 1。

### §2.3 P2（Watch 审批目标校验 + 移除直接写 model）— 已闭环
- `watch_notice.rs:647-695` `InspectApproval` 先校验 interaction id 非空，再在本地 `store.threads[..].pending_interactions` 或远端 `remote_host_states[host].pending_interactions` 中校验目标线程/工作区/交互 id 仍存在且 `kind == Approval`（远端还排除 revoked peer）；失效时返回参考同文案 Warning `"该请求已失效或正在处理，请核对待处理列表"`。
- `watch_notice.rs:769-791` 已彻底移除 `store.model.borrow_mut().focused_interaction_id = ...` 直接写入，仅通过 `UiIntent::OpenRightRoute(Review(Pending))` 与 `UiIntent::Custom { domain:"cards", action:"inspect_approval", payload }` 派发（符合 205 单写者边界）。
- 测试 `r2_2_3_4...` 验证活动审批返回 InspectApproval 且 `focused_interaction_id` 保持 None；pending 清空后返回 Warn。

### §2.4 P2（`TurnMetricsUpdated` 解耦 `thread_meta_rev`）— 已闭环
- 本地 `stream.rs:1128-1133` `TurnMetricsUpdated` 仅 bump `running_footer_rev`、`pagination_rev`，不再 bump `thread_meta_rev`。
- 远端 `stream.rs:1008-1019` `RemoteThreadUpdated::TurnMetricsUpdated` 仅 bump `running_footer_rev`、`pagination_rev`；`ThreadStateUpdated/InteractionRequested/InteractionResolved` 仍 bump `thread_meta_rev`。
- 测试明确断言 `TurnMetricsUpdated` 后 `running_footer_rev`/`pagination_rev` 增长且 `thread_meta_rev` 不变。

### 新引入 P0/P1 核查 — 未发现
- 新增 match 分支字段绑定/借用、`TranscriptItem` 引用传递、bump 顺序与 RefCell 借用释放均安全；无新增直接 model 写入、无新 `unwrap/expect/panic`、无新跨域信号订阅、无新 `<15px` 字体。
- 既有 P0-1/P1-1/P1-3~P1-7/P2-2 的 R2 修复未被本轮改动回退；S 反馈 `cargo check` 0 warnings、`cargo test` 3/3 全绿 `132 passed; 0 failed` 与源码结构一致。

---

## 2. 剩余非阻塞 P2 建议（approve_with_notes）

1. **P2 `cards/inspect_approval` 下游契约依赖** — `watch_notice.rs:780-790` 移除直接写 `focused_interaction_id` 后，精确选中/聚焦待审批卡片依赖 `features/cards`（209）消费 `Custom { domain:"cards", action:"inspect_approval" }`；当前 `cards` 仍是 stub，未注册该 custom handler 时只会打开 Pending 页但不会定位到具体审批项。建议在 209 合并时补齐 handler，或由 205/209 提供显式 typed intent；当前不阻塞 207，因单写者边界整改方向正确。
2. **P2 Watchdog 展示范围与 TTL 定时器测试** — `stream.rs:526-548` `visible_watchdog_alerts` 仍按活动本地线程/父线程过滤（参考 GPUI 为全局 `watchdog_alerts`）；`WATCHDOG_RECOVERED_NOTICE_TTL` timer 仅在 `try_os().is_some()` 创建，当前单测环境不覆盖真实定时回调，建议桌面集成用例验证 8 秒自动消失。
3. **P2 结构键含 `range.start` 的 prepend 扰动** — `row.rs` 结构键 `G:<group>:start:len:last` / `T:<turn>:start:len:...` 在历史 prepend 后整体变化，会导致既有已展开 G/T 行的 NSH cell key 重置（`row_memo` 已能正确刷新内容，无功能错误），但可能增加重排成本/影响极端锚点；后续可拆分稳定列表 key 与内容结构 revision。
4. **P2 测试补强** — `p0_1` 仍主要断言投影/结构键/`projection_rev`，未断言真实 NSH cell 在滚动回收后的渲染文本；`p1_6` 挂载触发用自写回调模拟，未直接调用 `build_row_callbacks` 的真实 `on_register_annotations` 闭包。现有实现经源码核验正确，建议后续补桌面/挂载级回归。
5. **P2 事件全局 bump 的轻微放大** — `InteractionRequested/Resolved` 对子线程/非活动线程也会 bump `projection_rev/running_footer_rev/pagination_rev`，会触发当前页脚/实时脉络/列表 footer 重算（`projection` 结果相等时不会重挂行）；频率低且保证实时 Watch 正确性，可接受，后续可按受影响线程收窄。

## 3. 结论

R2 指出的唯一阻塞项（§2.1）及三项重点 P2 均已真实闭环，未引入新的 P0/P1；剩余仅非阻塞 P2 一致性/测试加强建议。建议 **approve_with_notes**，可合入 `feat/nsh-migration`。
