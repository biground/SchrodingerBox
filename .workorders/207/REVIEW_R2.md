REVIEW 207 6e75c921f780464621c91a48e495b236c93f7573 request_changes

# WO-207 Round 2 增量只读复审报告（R-207）

- 工单：`207` — Wave 2A 对话流、流式性能、坐标与分页、链接、看门狗/Watch 提示（`features/transcript/**`）
- 分支：`wo/207-feature-transcript`
- 被审 HEAD：`6e75c921f780464621c91a48e495b236c93f7573`
- 前序被审：`57874af2fef5a3cbaaaa5ac767ab36a884651d1b`
- 基线：`209552c55e367bcc871d5cdb8b0133e024a56af9`
- 增量范围：`row.rs`、`stream.rs`、`watch_notice.rs`、`tests.rs`（4 文件，+2279/-247）；全量白名单仍严格为 `features/transcript/**` 10 文件，0 触碰冻结父文件（已核对）。
- 审查方式：只读源码/契约/参考基线对照；未修改业务源码；未运行 `cargo`/`rustc`。
- 静态约束复核：生产文件仍无 `unwrap()`/`expect(`/`panic!`/`unreachable!`/`todo!`；无 `sidebar_rev`/`workspace_rev` 订阅；无 `<15px` 字面 `text_size(px(...))`；测试数增到 130（S 串行核验 3/3 通过）。

**裁决：request_changes**。P0-1 与 P1-1、P1-3、P1-4、P1-5(远端)、P1-6、P2-2 已实质闭环；但 P1-2 / P1-5(本地等待态) / P1-7(实时分支刷新) 仍被一个共同的 CoreEvent 缺口破坏：本地/远端交互审批事件未接入 TranscriptController 观察者，导致审批请求/结清时页脚等待态、编辑守卫可见性、尾部实时 Watch 脉络与折叠投影均不刷新。按“仅 P0/P1 实质缺陷判 request_changes”规则仍判 request_changes。

---

## 1. 逐项闭环核验

### P0-1（NSH 虚拟列表响应式行槽 + tracked `key_at` 结构键）— 已闭环（代码层）

核验结果：
- `stream.rs:1753-1792` 行 cell 内新增 `row_memo = computed(...)`，同时 `at.index()` 与 `projection.with(...)` 都在 computed 依赖中，外层 `dynamic` 订阅 `row_memo.get()`；NSH 复用 cell 时 `bind_virtual_cell` 更新 `row_intex` 信号即可触发重算，修复了“内容只创建一次、回收后不换行”的根因。
- `stream.rs:1794-1801` `.key_at` 改为 tracked `projection.with(...)`，返回 `structural_keys`；NSH key memo 通过 `key_at(0)` 订阅到 `projection`，行数不变但结构变化时也会重算 key diff。
- `row.rs:109-181` 结构键编码 Single(`S:<id>`)、ToolGroup(`G:<group>:start:len:last`)、TurnProcess(`T:<turn>:start:len:subs:last`)；`Single -> ToolGroup` 同数量合并、同数量页替换、prepend 索引偏移都会变化。
- 备注（P2）：结构键含 `range.start`，prepend 时既有 G/T 行 key 全变，虽 `row_memo` 已能刷新内容，但会造成 cell 重建/潜在滚动锚点扰动；可考虑将列表稳定 key 与内容结构 revision 分离。测试 `p0_1` 目前只断言 projection/key/`projection_rev`，未断言真实挂载 cell 渲染内容（测试加强项，不单独阻塞）。

### P1-1（聚合行全成员 RowSlot + 展开子项注解）— 已闭环

- `row.rs:1461-1482` `ensure_range_member_slots` 为范围内非隐藏成员逐个 `ensure_slot`；`render_tool_group_row`（1492-1499）与 `render_turn_process_row`（1611-1618）dynamic 订阅全部成员 `content_rev/meta_rev`，非首成员更新会驱动组行重算。
- 展开 TurnProcess 的 Single 子项（`row.rs:1724-1737`）改为 `render_single_item_slot_with_flags(..., true)`：拥有独立 RowSlot、真实 `content_rev`、流式保护与 `on_register_annotations`/cleanup 生命周期（`row.rs:1328-1436`）；测试 `p1_1` 覆盖成员槽位与子项注解注册/释放。
- 备注（P2 性能）：任何成员更新都会导致整个 TurnProcess 行 dynamic 重算并重建全部展开子项（子项自身有独立 dynamic，属冗余工作）；大过程行可优化为仅转发成员信号或让父行不订阅已展开子项的槽位。不影响正确性。

### P1-2（易变线程元数据实时化 + 编辑守卫）— 部分闭环（残留 P1，见 §2.1）

已实现：
- `row.rs:1107-1186` `VolatileThreadMeta` + `snapshot_volatile_thread_meta`；`RowHostMeta` 增加 `thread_meta_rev`，用户消息编辑守卫与助手分叉/模型名均读取 live snapshot（`row.rs:2091-2101, 2351-2510`）。
- `stream.rs:197-288` `begin_inline_edit` / `submit_inline_edit` 通过 `can_edit_local_user_message` 重新完整校验本地/非远端/非归档/Agy/idle/非乐观/非 watch wake 及 item 类型；非法编辑不再改 overlays 或派发 `SubmitRollbackEdit`。测试 `p1_2` 覆盖配置变化、非法引擎/wake、运行中提交拒绝。
- `ThreadStateUpdated`/`TurnMetricsUpdated`/`ThreadArchived`/`ThreadUnarchived`/`ThreadConfigUpdated`/`RemoteThreadConfigUpdated`/`RemoteThreadUpdated` 等均 bump `thread_meta_rev`（`stream.rs:964-1079`）。

残留缺陷：本地/远端交互事件未 bump `thread_meta_rev`（见 §2.1），审批挂起/结清时 `is_idle` 派生的编辑按钮可见性仍可能陈旧（虽点击会被动作层守卫拒绝）。

### P1-3（远端双向分页 pending 清理）— 已闭环

- `stream.rs:751-845` 新增 `CoreEvent::RemoteThreadResynced` 分支，按 `RemoteResyncReason::OlderHistoryPage/NewerHistoryPage/Lagged/Reconnected` 清理 `pending_older`/`pending_newer_thread_key`/`pending_until_seq`（按 `remote_draft_key` 或 thread_id 匹配）；`stream.rs:846-885` 处理 `RemoteThreadClosed` 清理并释放保护。
- 测试 `p1_3` 覆盖连续 Older/Newer 请求及关闭清理，逻辑闭环。

### P1-4（Watchdog 忽略集合清理与恢复提示 TTL）— 已闭环

- `stream.rs:1004-1070` 在检测 recovered 后，将 `ignored_watchdog_alerts` 与 `expanded_watchdog_alerts` retain 到当前仍存在的告警/相位；清除过期或同线程重新告警的 recovered notice；在 `try_os` 环境为 recovered notice 安排 `WATCHDOG_RECOVERED_NOTICE_TTL` 定时清理并 bump `watchdog_rev`、替换时 cancel 旧 timer；切线程清理 notice/timer（`stream.rs:1205-1213`）。
- 测试 `p1_4` 覆盖忽略后消失清理、同相位复发重新可见、recovered 生成与重新告警清除。
- 备注（P2）：单测环境 `try_os()==None` 不实际创建 timer，TTL 定时路径未被单测覆盖；`visible_watchdog_alerts` 仍按活动本地线程过滤（参考为全局展示），属既有 P2 偏差。

### P1-5（远端运行页脚刷新）— 远端路径已闭环；本地等待态残留（见 §2.1）

- `stream.rs:962-977` 对 `RemoteThreadUpdated::ThreadStateUpdated/TurnMetricsUpdated/InteractionRequested/InteractionResolved` 增加 `running_footer_rev`/`pagination_rev`/`thread_meta_rev` bump；`RemoteThreadResynced/Closed` 同样刷新。测试 `p1_5` 覆盖运行/等待/空闲三态与 rev 递增。
- 残留：本地 `CoreEvent::InteractionRequested/InteractionResolved` 未处理，页脚不会在审批/提问出现或结清时切换“等待你确认交互…”/恢复“工作中…”，需与 §2.1 一并修复。

### P1-6（Reveal 去重/跨线程/挂载后定位/折叠行内偏移）— 主要闭环，存在测试与边界风险（P2）

已实现：
- `stream.rs:427-439` `start_reveal_request_once` + `last_seen_reveal_req_id` 去重，intent handler（`stream.rs:1128-1134`）与 mount Effect2（`stream.rs:1243-1251`）共用单一入口，消除双启动。
- `stream.rs:459-533` `resume_pending_reveal_if_matching` 在 `ThreadSelected`/`ThreadTailPageLoaded`/`OlderTranscriptPageLoaded`/`RemoteThreadResynced`/`RemoteThreadOpened` 及 mount 切线程到目标线程（`stream.rs:1195-1230`）时重新评估：resident 则展开并滚动，不 resident 且有更早历史则触发 `PageConsumer::Transcript` 补页；`scroll_to_resident_item` 增加 `estimate_intra_row_offset_for_display_row` 行内偏移（`row.rs:145-190`）。
- `stream.rs:2311-2333` `on_register_annotations` 在新挂载行匹配 active reveal 时立即 `reveal_precise` 并计数，解决虚拟化行晚挂载不触发的问题。
- 测试 `p1_6` 覆盖幂等去重、跨线程切换后补页、折叠展开与行内偏移 > 0、挂载触发计数与手动取消释放。

备注（P2）：
- 测试 `p1_6` 的挂载触发使用自写 `on_register_annotations` 闭包复制逻辑，没有调用真实 `build_row_callbacks` 中的实际回调（只验证了行为模型而非真实接线），建议后续补实际 callback/挂载集成测试。
- 目标 item 完全不存在且无更早历史时 `active_reveal` 保持保护直到用户滚动/切线程，无“未找到目标”提示/自动释放；跨页时 `scroll_to_index` 在对象行实际挂载前发出，依赖 NSH command 排队与 `on_register_annotations` reveal 兜底，建议真实窗口用例验证首帧定位。

### P1-7（Watch Scheme A 历史/实时分支与点击语义）— 部分闭环（残留 P1，见 §2.1；另 P2 见 §2.3）

已实现：
- `watch_notice.rs:601-617` `current_wake_item_id` 与参考 `current_wake` 等价；`row.rs:1793-1810` 仅当前最新 wake 卡追加 live branches，不再污染历史 wake 卡。
- `stream.rs:1498-1549` 在 transcript list footer 的尾部渲染 `render_live_watch_deck`（仅本地且当前非 wake turn，`watch_notice.rs:1136-1157`），补上末尾裸监听脉络。
- `watch_notice.rs:619-785` 引入 `WatchTargetAction`/`resolve_watch_target_action`/`dispatch_watch_branch_click`：Pending 审批分支路由到 Pending inspector；缺失本地线程/已撤销远端目标显示 Warning toast 且不派发 `SelectThread`；测试 `p1_7` 覆盖历史/当前 wake 区分、Pend 审批点击、缺失/撤销告警。
- 残留：live deck 在子会话审批/提问状态变化时不刷新（§2.1），且 InspectApproval 未校验目标审批仍存在/直接改 model（§2.3）。

### P2-2（可见性签名边界 + 折叠可见项）— 已闭环

- `row.rs:269-377` `collect_visible_item_ids_with_expansion` 增加 `first >= rows.len()` 保护；折叠 ToolGroup/TurnProcess 仅上报可见 lead item，展开后按嵌套 ToolGroup 展开状态上报；`stream.rs:1966-1977` 传入线程 id 与展开集合。测试 `p2_2` 覆盖越界 first 与折叠/展开结果。兼容 wrapper 以默认折叠行为调用新函数。

---

## 2. 残留缺陷

### 2.1 P1（阻塞）：本地/远端交互审批事件未接入 TranscriptController 观察者，等待态/守卫可见性/实时 Watch 分支不刷新

**位置**：
- `crates/app-nsh/src/features/transcript/stream.rs:680-1082`（`handle_core_event` 全部 `CoreEvent` 分支中无 `InteractionRequested` / `InteractionResolved` / `RemoteInteractionResolved` / `RemoteHostPendingInteractionsSynced`）
- 对照 reducer 已实际处理这些事件并修改模型：`crates/app-nsh/src/bridge/reducer.rs:1197-1250`（local InteractionRequested/Resolved 更新 `updated_thread` 状态与 pending、card resolution）、`reducer.rs:2687-2721`（RemoteInteractionResolved）、`reducer.rs:2672-2686`（RemoteHostPendingInteractionsSynced）
- Core 实际只发这些单事件（无配套 `ThreadStateUpdated`）：`crates/core/src/command/codex_events.rs:1628-1633, 1279-1283, 1685-1689`、`pi.rs:1742-1746`、`agy.rs:3349-3353, 3415-3419`、`dispatch.rs:258-262, 381-385`

**具体影响**：
1. **本地运行页脚等待态不刷新**：线程等待审批/提问（`pending_interactions` 增加，`state` 可为 NeedsAttention）或审批结清后，`running_footer_host` 只订阅 `running_footer_rev`/`pagination_rev`（`stream.rs:1461-1478`），两信号都不变，页脚仍显示“工作中…”而非“等待你确认交互…”，或结清后仍停留在等待态，直到下一次 `TurnMetricsUpdated`/状态事件偶然刷新。这违反“运行中页脚计时/等待确认”必达行为。
2. **编辑守卫可见性陈旧**：`InteractionRequested` 更新 `updated_thread.pending_interactions/state` 后无 `thread_meta_rev` bump；`render_user_message_card` 的 live `is_idle` 不会重算，运行/挂起切换时“编辑重跑”按钮可见性或隐藏态可能与 `can_show_user_message_edit_button` 不一致（动作层 `begin/submit` 会拒绝非法提交，但 UI 仍显示错误按钮）。
3. **尾部实时 Watch Scheme A 脉络不刷新**：`live_watch_el` dynamic 只订阅 `projection_rev`/`running_footer_rev`/`expand_rev`/theme（`stream.rs:1505-1509`）。子线程进入待审批（`append_live_branches` 应投影为 `Pending`）或审批结清转为 `Approved/Delivered` 时，`InteractionRequested/Resolved` 不 bump 任何这些信号，尾部实时脉络卡不会出现新审批项也不会更新状态——恰是 Scheme A 最关键的待处理状态。远端子线程 pending 在 `RemoteHostPendingInteractionsSynced` 同样不刷新。
4. **投影/延迟更新**：`InteractionResolved` 仅 reducer 标记 interaction 行 meta（card 自身可刷新），但 pending 阻止的 TurnProcess 折叠状态不会因 `projection_rev` bump 而重算；离尾状态下交互卡追加/结清也未记录 `pagination_rev`/detached 状态；`RemoteInteractionResolved` 也未刷新 remote footer/thread meta。

**修复要求**：
- 在 `handle_core_event` 增加：
  - `CoreEvent::InteractionRequested { updated_thread, .. }` / `InteractionResolved { updated_thread, .. }`：当线程为活动本地线程（或全局供 live watch/页脚使用）时 bump `running_footer_rev`、`pagination_rev`、`thread_meta_rev`、`projection_rev`；必要时记录 detached 更新。
  - `CoreEvent::RemoteInteractionResolved { .. }`、`CoreEvent::RemoteHostPendingInteractionsSynced { .. }`：对活动远端/父子监听脉络 bump `running_footer_rev`/`pagination_rev`/`thread_meta_rev`/`projection_rev`。
  - 同步覆盖 `CoreEvent::TranscriptItemAppended`（见 §2.2）与 `PromptSubmitted` 的离尾/投影刷新（如需要）。
- 增加真实事件驱动测试：本地 `InteractionRequested/Resolved` 后 `running_footer_rev`、`thread_meta_rev`、`projection_rev`、`pagination_rev` 增长与 `resolve_running_footer_state(...).waiting_user` 切换；子线程交互请求后 live watch 分支 fact 从 Delivered/Waiting 变 Pending 并在结清后恢复；`RemoteInteractionResolved` 远端等待态刷新。

### 2.2 P2：本地 `TranscriptItemAppended` 未处理 & 离尾新消息计数范围不精确

- `handle_core_event` 仅处理 `TranscriptItemUpserted`（`stream.rs:897`），但 core 大量系统通知/MCP 桥/命令直接追加使用 `CoreEvent::TranscriptItemAppended`（`dispatch.rs:415, 1836`、`codex.rs:900`、`mcp_bridge.rs:286`、可配 `AppendTranscriptItem`）；reducer 将两者合并处理（`reducer.rs:1266-1284`）。当前追加的 SystemNotice/MCP assistant 不会进入 detached 更新计数，也不会显式 bump `projection_rev`/`pagination_rev`（靠 thread_keys 信号偶然驱动投影）。
- 反之 `TranscriptItemUpserted` 分支对所有 item 类型都调用 `record_message_appended(item.item.id())`（`stream.rs:905-910`），把工具调用/推理项/交互卡 upsert 也计入“N 条新消息”；参考仅对新增 `UserMessage|AssistantMessage` 计数，其余走 `record_tail_changed(false)`（`crates/app/src/layout/events.rs:1117-1132`）。建议与参考对齐，并对 `TranscriptItemAppended` 按同规则处理。

### 2.3 P2：Watch 分支审批点击未校验审批仍存在且直接写 model

- `watch_notice.rs:647-660` 的 `InspectApproval` 分支只检查 `target.interaction` 非空，未像参考 `focus_inspector_target`（`crates/app/src/layout/navigation.rs:249-277`）核实 store 中仍存在匹配 host/workspace/thread/interaction 的 `PendingInteractionKind::Approval`；目标审批已失效/过期时仍返回 `InspectApproval`，不显示参考的“该请求已失效或正在处理，请核对待处理列表”警告，并会设置无效 `focused_interaction_id`。
- `dispatch_watch_branch_click` 直接 `model.focused_interaction_id = Some(...)`（`watch_notice.rs:741-744`），绕过 `UiIntent` 单写者/205 reducer；且发送的 `Custom { domain:"cards", action:"inspect_approval" }` 目前在 `cards` stub 无接收方。建议通过 205 暴露的 intent/custom 通道或由 209/205 提供 focus 入口，并在 `resolve_watch_target_action` 内按 `right_panel::requests` 等价条件验证审批存在与未提交态。

### 2.4 其他 P2 备注

- `stream.rs:1307-1313` 新测试 `p0_1` 只验证结构键与 `projection_rev`，未断言挂载列表 cell 实际更新；`p1_6` 挂载回调测试使用手写回调模拟而非真实 `build_row_callbacks` 接线。建议后续补真实 NSH 挂载/滚动集成断言（当前不否定代码实现）。
- `render_single_item_slot`/聚合行 dynamic 均订阅 `meta.thread_meta_rev`，而 `TurnMetricsUpdated`/`ThreadStateUpdated` 频繁 bump `thread_meta_rev`（`stream.rs:1076-1079`），会导致每次计时事件所有可见行 dynamic 重算（含重建 TextView 元素描述）；虽最终 props 可能复用，仍与 60 tok/s/per-row 局部性优化目标有偏差，建议把易变 meta 选择器拆成仅受影响属性或行内局部绑定。
- `resolve_watch_target_action`/live watch deck 复核：`append_live_branches` 在远端活动时返回空、历史 wake 不追加 live 分支、`current_wake_item_id` 逻辑与参考一致，已通过；仅刷新联动（§2.1）与 stale approval 校验（§2.3）待补。
- `P2-5` watchdog 可见范围仍按 active local thread/parent 过滤（`stream.rs:526-548`），参考为全局 `watchdog_alerts`；且 recovered TTL timer 依赖 `try_os().is_some()`，单测未覆盖真实定时器路径。属低频一致性备注。

---

## 3. 结论与放行条件

- P0-1、P1-1、P1-3、P1-4、P1-5（远端）、P1-6、P2-2 经代码核验已闭环；P1-2 / P1-5（本地等待态）/ P1-7（实时分支刷新）因 §2.1 未闭环。
- 判定 **request_changes**：请补齐本地/远端交互事件（`InteractionRequested`、`InteractionResolved`、`RemoteInteractionResolved`、`RemoteHostPendingInteractionsSynced`）及 `TranscriptItemAppended` 的观察者信号刷新与事件驱动测试；顺手处理 §2.2/§2.3 P2 后送 R3 复审。
