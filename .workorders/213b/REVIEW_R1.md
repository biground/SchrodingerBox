Verdict: request_changes | P0: 0 / P1: 2 / P2: 9

# WO-213b · 独立代码审查 R1

审查对象：`DISPATCH.md`（派工书 `213b`）全部 15 文件改动，比较区间 `b818ff95d60a5b9d1cc5be3dc422cbd68f3071fb..1e07e41074643120224b1b60ee79a7d785549b41`（分支 `wo/213b-wave2b-parent-closure`，两个提交 `8ed1fdc8` / `1e07e410`）。

## 1. 审查边界与独立证据

- **未运行 `cargo` / `rustc`**；未改任何业务源码；唯一写入为本报告 `.workorders/213b/REVIEW_R1.md`。
- 已逐文件读取完整 diff、相关调用方/被调用方源码与新增测试；`git status --short` 为空（工作树干净），`git diff --check` 无输出。
- 独立执行 `rustfmt --edition 2024 --check` 覆盖全部 15 个改动文件：退出码 `0`。
- 编译/单测结论引用主监督 S 的串行实证（`cargo check` 0 告警、3×262 passed / 0 failed），本轮未重跑。
- **白名单核查**：`git diff --name-only b818ff95..1e07e410` 严格为 15 个文件，全部落在 9 条白名单内，无越界：
  `bridge/dispatch.rs`、`bridge/reducer.rs`、`contracts/ports.rs`、`features/cards/{approval,mod,tests}.rs`、`features/commands/{import_modal,mod,palette,tests}.rs`、`features/sidebar/{mod,tests}.rs`、`shell/layout.rs`、`store/{mod,signals}.rs`。

## 2. 逐项闭环核对

### 2.1 5 组共享契约

| 契约 | 结论 | 证据与备注 |
| --- | --- | --- |
| **P1-02** 合成引用常量与校验 | ✅ 主体闭环 | `contracts/ports.rs:208-245` 导出 3 个常量与 `is_known_synthetic_quote_annotation`；未知 target 严格 `false`，`id`/区间/`quote`/`all_spans` 均校验；`file-preview:` 走 `parse_file_preview_annotation_target`，legacy `workbench-file-preview|` 要求非空后缀。测试 `ports.rs:1238-1284` 覆盖合法/非法。注：消费端 210 `features/message_extras/preflight.rs` 不在白名单，尚未接入该 helper（按派工书属下游）。 |
| **P1-04 / P1-06** `BtwSelectionPayload` / `InspectApprovalPayload` | ⚠️ 运行语义闭环，契约缺项 | 常量、字段、`encode`/`decode` 往返与严格类型解析均在 `ports.rs:247-362`，测试 `1287-1328`。但两结构体均**缺少派工书明确要求的 `serde::Serialize, serde::Deserialize` derive**（见 P2-1）。 |
| **P1-11** Composer 附加态快照与清理桥接 | ⚠️ 功能闭环，落点偏差 | `ComposerExtraSnapshot` / `ComposerDraftBridgePort`、注册/快照/清理 Helper、`UiStore` reset 清理已实现（`ports.rs:364-378,1177-1190`、`store/mod.rs:1463,1903-1921,3013`），无跨 RefCell borrow。端口字段放在 `UiStore` 而非 `FeaturePorts`（见 P2-2）。 |
| **P1-01** 不可变预检上下文 | ✅ 主体闭环 | `PreflightRequestContext` + `TransientState` 表 + `register/preflight_context/remove` 及 128 上限（`store/mod.rs:1033-1041,1148-1149,1923-1949`）；`handle_submit_draft` 对队列项/含批注项先登记再调 reviewer，Ready/StaleLocked/Blocked 清理（`dispatch.rs:3440-3520`）。`diff_annotations_fingerprint` 与 `features/workspace/diff_preflight.rs:619-640` 的过滤前缀/分隔符逐字节一致。残留生命周期见 P2-9。 |
| **P1-15** 细粒度旁白流式信号 | ✅ 闭环（含下游依赖） | `AppSignals.btw_stream_rev` 初始化 0，`DirtyFlags.btw_stream` 纳入 `is_empty` 与 `commit_dirty`（`signals.rs:131-136,199-201,261-263,299,334`）；`BtwExplainDelta` 仅置 `dirty.btw_stream=true`，`Finished` 同时置 `btw_stream` 与 `aux`（`reducer.rs:2958-2996`）。**提示**：212 `features/auxiliary` 不在白名单，尚未订阅 `btw_stream_rev`；合并下游前若单独启用本提交，旁白增量期间不会有 UI 重绘。 |

### 2.2 直接闭环项

| 项 | 结论 | 证据与备注 |
| --- | --- | --- |
| **P1-05** Prompt Rail 远端切换/重同步/关闭失效 | ✅ 闭环 | `RemoteThreadOpened`/`RemoteThreadResynced`/`RemoteThreadClosed` 均置 `dirty.prompt_rail`，`Resynced` 同时置 `active_thread_changed`；`reduce` 末尾兜底 `active_thread_changed => prompt_rail`（`reducer.rs:2449-2453,2584-2588,2601-2605,3362-3364`）；`signals.rs:255-257` 递增 `active_target_rev`；`layout.rs:308-309` 外层 `dynamic` 同时订阅 `prompt_rail_rev` 与 `active_target_rev`。测试 `commands/tests.rs:1466` 覆盖本地 A→远端 B（同 ID）、远端 B→C（同 ID）、重同步、关闭。 |
| **P1-07** 209/211 统一审批防重锁 | ❌ 存在 P1 缺陷 | 统一键/状态、`begin/fail/clear/is_submitting/state`、dispatch 入口占锁/重复拒绝、209 `try_submit_approval` 读写统一锁、`InteractionResolved`/`RemoteInteractionResolved`/CoreError 清理均已实现。但**断连/取消/背压耗尽的锁状态与被保留命令队列不同步，可产生重复或相反决定**（P1-1）；背压耗尽亦未按契约置 `Failed`。 |
| **P1-12** 注册命令可执行 | ✅ 主体闭环 | `PaletteCommandRegistry` 保留 `register` 签名，新增 `executors`/`register_with_handler`/`execute`/`has_handler` 与手写 `Debug`，执行时不持 borrow（`ports.rs:667-724`）；`palette.rs:1609-1621` 先关面板再执行 handler，失败才回退 `palette/palette` Custom；`File` 改用 `workspace / preview_artifact`（`palette.rs:1690-1696`，与 `features/workspace/mod.rs:1458` 对齐）；`palette.rs:1509` 原 `unreachable!()` 已改为安全 no-op；5 个 `sidebar.*` 均注册真实 handler 且 intent_handler 兼容 `palette` 域兜底（`sidebar/mod.rs:214-291,356-412`）。焦点边界见 P2-5/P2-6。 |
| **P1-13** 导入断连/背压永不锁死 | ❌ 存在 P1 缺陷 | `ImportDispatchOutcome/Receipt/import_dispatch_seq/last_import_dispatch_receipt/import_terminal_failure` 齐备（`store/mod.rs:1070-1104,1156-1161,2129-2160`）；`submit_import_selected_sessions` 派发后立即检查回执，`Disconnected`/`Rejected` 不进入 `importing=true` 并展示错误；`CoreEvent::Error(ImportLocalSessions)` 调 `fail_import_batch`；`import_terminal_failure` 经 `transient_rev` effect 消费（`commands/mod.rs:191-213,355-358,452-457`）；即时断连与立即取消可恢复 Esc/关闭。但**已排队命令在断连/耗尽被保留时即宣告失败并解锁**，可致重复导入/误杀新批次（P1-2）。 |
| **P1-14** 搜索代次单次消费与错误隔离 | ✅ 主体闭环，残留契约偏差 | 调色板/侧栏分离 `result_seq`/`result_generation`/`error` 槽（`store/mod.rs:1130-1145`），reducer 按消费者写入并只清自身 error；CoreError 按 `in_flight`/`pending_dispatch` 归属（`reducer.rs:605-647,3192-3256`）；`enqueue_or_dispatch_search`/`accept/release` 只清自身 error（`dispatch.rs:318-322,359-366,493-578,4150-4162`）；`palette` 以 `result_seq > last_consumed` + generation 匹配消费一次（`palette.rs:939-977`、`commands/mod.rs:215-239`）；侧栏只读 `sidebar_search_error`（`sidebar/mod.rs:479-485`）。残留见 P2-3/P2-4。 |
| **P2-04** 导入来源隔离与关闭焦点 | ⚠️ 来源闭环，焦点未完全闭环 | `ImportOriginTarget` 区分空白本地/本地线程/远端（`import_modal.rs:39-74`），提交快照、成功/失败/断连/背压取消/关闭均清理来源（`import_modal.rs:203-233,431-503`、`commands/mod.rs:406-443`）；仅成功且当前目标严格匹配才自动跳过。焦点问题见 P2-6。 |
| **P2-05** 统一 `MarkChangesRead` 写入路径 | ⚠️ 仅父层分支闭环，生产路径残留 | `dispatch.rs:3408-3433` 统一执行模型写入、`dirty.workspace/sidebar`，`Disconnected` 且 `changed && prev_unread` 时回退未读。但 211 既有调用方仍先自行清 `has_unread_changes` 并手动 bump 信号后才派发（`features/workspace/mod.rs:500-520`，不在白名单），父层看到的 `prev_unread/changed` 恒为 `false`，真实断连路径无法回退（P2-7）。 |
| **P2-06** 导入界面字号 | ✅ 闭环 | `import_modal.rs:918-948`（当前工作区过滤标签/路径拆分）、`1364-1398`（样本标签/路径/等拆分）、`1563-1578`（无路径文案用 `ui_font_px`，路径用 `code_font_px`）。`ui_font_px` 下限 15px、`code_font_px` 下限 13px（`commands/mod.rs:35-55`）。 |

## 3. P1 阻塞项（2）

### P1-1 · 审批统一锁在“命令仍被保留于背压队列”时提前解锁，可重发第二笔/相反决定（P1-07）

**证据。**
- `bridge/dispatch.rs:931-972` `fail_queued_import_and_approvals_on_disconnect` 在 `pending_backpressure` / `exhausted_backpressure` 中扫描审批命令，并对每个 key 调 `fail_interaction_submission` 置 `Failed`，但**未移除这些命令**。
- 同一函数在 `dispatch.rs:1163-1177` 与 `dispatch.rs:1449-1451` 两个断连分支被调用；`retry_backpressured_with` 在断连时把 `remaining` 重新放回 `pending_backpressure`（`dispatch.rs:1438-1446`），`dispatch_core_command_with_tracking` 断连分支也不清理既有 pending。因此命令仍在队列中，未来重试/自动 hook 仍会它送达 Core。
- 另在 `dispatch.rs:1488-1508` 背压重试耗尽时，导入命令被保留在 `exhausted_backpressure` 且写入 terminal failure；审批命令则未按派工书 2.2 置 `Failed`，处于 `InFlight` 锁定态。
- 旧 209 卡片失败后允许重试：`features/cards/approval.rs:131-135,194-221` + `store/mod.rs:1953-1980`（`Failed -> InFlight` 返回 `true`）。211 Pending 也直接派发 `ResolveApproval`。

**触发与影响。**
1. 审批命令先因背压进入 `pending_backpressure`（回执 `QueuedBackpressure`，锁 `InFlight`）。
2. 随后任意命令触发传输断连：`fail_queued_import_and_approvals_on_disconnect` 把锁置 `Failed`，卡片/211 视为可重试，但原 `ResolveApproval` 仍保留在 pending。
3. 用户重试（本地/远端、批准/拒绝均可）：`handle_intent` 将 `Failed -> InFlight` 并把新命令压入同一 pending；后续 `retry_backpressured_with` / 重试 Toast 会**先发旧命令再发新命令**，同一交互产生两笔决定（可能相反），直接违反 P1-07“同一交互只允许一个在途命令”“失败才允许重试”。
4. 若旧命令已在 `exhausted_backpressure`，用户重试新决定后再取消旧命令，`release_terminal_command_locks`（`dispatch.rs:912-919`）会按同一 `SharedInteractionKey` 把**新**在途提交置为 `Failed`，进一步允许继续叠加命令。

**修复建议。** 宣告终端失败/解锁与命令处置必须原子一致：要么在断连/耗尽/取消时确认从 `pending_backpressure` 与 `exhausted_backpressure` 移除对应命令后再置 `Failed`；要么保留命令时不置 `Failed`/不允许新派发，并在队列项上记录所属尝试 token 防止旧队列项影响新提交。另按派工书在背压耗尽时明确处理审批锁状态（并加队列残留测试）。

### P1-2 · 导入终态失败在命令仍保留/取消旧命令时误判批次序号，可重复导入或误杀新批次（P1-13）

**证据。**
- `bridge/dispatch.rs:931-959`：只要 pending/exhausted 存在 `ImportLocalSessions`，或 `last_import_dispatch_receipt` 是 `Accepted|QueuedBackpressure`，即写入当前 `import_dispatch_seq` 的 `import_terminal_failure`，**不区分该命令是否仍在队列中会被后续重试送达**，也不区分旧回执是否已经完成（`last_import_dispatch_receipt` 在成功完成后从未清理）。
- `commands/mod.rs:193-213` 消费该失败后 `fail_import_batch` 清来源、`importing=false`，弹窗解锁可重试（正确方向），但旧导入命令仍保留在 `pending_backpressure` / `exhausted_backpressure`。
- `bridge/dispatch.rs:912-925` `release_terminal_command_locks` 对取消的导入命令使用**当前全局** `import_dispatch_seq`（`let seq = ui.transient.borrow().import_dispatch_seq`），而非该被取消命令所属批次序号。
- `bridge/dispatch.rs:1488-1508` 背压耗尽也立即写 terminal failure，但命令仍被 `extend` 进 `exhausted_backpressure`。

**触发与影响。**
1. 导入先因背压入队（`importing=true`，seq=N）。
2. 断连时被标记 terminal failure（seq=N）→ 弹窗解锁允许重试，但旧 `ImportLocalSessions` 仍在 pending，未来重试会再次发送旧命令。
3. 用户按提示重试：新导入递增为 seq=N+1，因旧 pending/exhausted 命令造成 `has_pending_mutating`/手动队头，新命令被压入队列；旧命令与新命令都可能被 `retry_backpressured_with` 依次发送，产生**重复导入**，违反 P1-13“真正在途时不能重复提交”。
4. 更具体的错杀：旧导入耗尽（seq=1，仍在 exhausted）后用户重试（seq=2，`importing=true`），再取消旧 exhausted 命令 → `release_terminal_command_locks` 用当前 `import_dispatch_seq=2` 写入 `import_terminal_failure=(2, ...)`；`consume_import_terminal_failure` 判定 `2 > last_consumed(1)` 且 `importing=true`，**立刻把刚提交的新批次解锁并清来源**，同时 `cancel_exhausted_command_with` 又马上把新批次从 pending 重试发送。

**修复建议。** 在 `BackpressuredCommand`（或平行表）记录导入批次 seq；终端失败仅针对真正未能送达且已从队列移除的命令写入对应 seq；保留命令时不要解锁，或解锁同时丢弃/取消队列项；`release_terminal_command_locks` 必须使用被取消命令的原始 seq，且 `last_import_dispatch_receipt` 应在 `LocalSessionsImported` 终态后清理，避免无关断连反复写伪失败。

## 4. P2 项（9）

### P2-1 · `BtwSelectionPayload` / `InspectApprovalPayload` 缺少契约要求的 `serde::Serialize` / `Deserialize` derive
- `contracts/ports.rs:254`、`322` 只 derive `Debug, Clone, PartialEq, Eq`；派工书 1.2 明确要求同时 derive `serde::Serialize, serde::Deserialize` 并注明 `encode = serde_json::to_string(self).ok()` / `decode = serde_json::from_str(raw).ok()`。
- 手写 `encode`/`decode` 往返测试通过且更宽容（缺省 optional 可解析），但下游若直接 `serde_json::to_string(&payload)` 或 `serde_json::from_str::<BtwSelectionPayload>` 会编译失败，构成共享契约缺口。

### P2-2 · P1-11 端口字段落在 `UiStore` 而非派工书指定的 `FeaturePorts`
- 派工书 1.3 要求在 `FeaturePorts` 增 `composer_draft_bridge` 字段；实现改为 `UiStore.composer_draft_bridge`（`store/mod.rs:1463`）+ `FeatureCtx` 便捷方法（`ports.rs:1177-1190`）。功能上 208/212 可通过 `cx.set_composer_draft_bridge` / `cx.composer_extra_snapshot` / `cx.clear_composer_extras` 使用，但严格按派工书写 `cx.ports.composer_draft_bridge` 的下游会编译失败。
- 该偏差应是为避免改动白名单外的 `features/mod.rs` 与 `features/transcript/tests.rs`（`FeaturePorts` 所有构造点）；建议在交付说明/下游派工书中显式声明替代落点。

### P2-3 · P1-14 契约细节仍有偏差：未派发等待可消费、共享 `last_error` 未移除、unsolicited 代次未写
- `features/commands/palette.rs:961-969`：`awaiting.dispatched == false` 时，只要 `result_generation > base_coordinator_generation` 仍会进入 `apply_search_page` 消费；派工书明确要求“仅当 `pending.dispatched == true` 才消费”。当前追踪的调用链中 `palette_generation` 只在 dispatch 时推进，暂未构造出可利用路径，但防御条件不符合契约。
- `bridge/reducer.rs:3212` 仍写跨消费者共享的 `coord.last_error = Some(...)`；虽已无生产读取方（侧栏改读 `sidebar_search_error`），但派工书要求“移除跨消费者共享的 `coord.last_error` 污染”。保留应是为兼容白名单外既有 `bridge/mod.rs` 测试。
- `bridge/reducer.rs:636-647` unsolicited fallback 写入 `sidebar_search_results`、递增 seq、清 error，但未写 `sidebar_search_result_generation`（保留旧值/0），与“每次落盘写入 result_generation”不完全一致。

### P2-4 · 断连/恢复中止写入的 `palette_search_error` 没有调色板消费方
- `bridge/dispatch.rs:318-322`、`359-366` 在 `fail_all_reads_on_disconnect` / `fail_reads_on_unconfirmed_recovery_abort` 里直接写 `tr.palette_search_error` 并标 `dirty.overlay/transient`。
- 但 `features/commands/mod.rs` 仅在 `CoreEvent::Error(SearchThreads)` 分支读取 `palette_search_error`（`444-482`）；`sync_overlay_transitions`（`241-359`）不消费该槽。调色板等待中的请求在传输断连后不会清 `awaiting_request`、不会显示 `palette.search_error`，也不会 `bump_ui`（除非其他 overlay 变化）。侧栏因直接渲染 `sidebar_search_error` 不受此影响。

### P2-5 · `sidebar.focus_search` 在侧栏折叠/窄屏抽屉关闭时只打开容器，未保证搜索框焦点
- `features/sidebar/mod.rs:385-394`：先 `ensure_sidebar_visible()` 派发 `UiIntent::ToggleSidebar`，同一同步调用内立即 `state.focus_sidebar_landmark(...)`。搜索输入框的 `ElementRef` 仅在下一帧重绘时才通过 `render_sidebar_full_content` / narrow drawer 挂载；
- `features/sidebar/state.rs:363-378` 在 `focus_target` / `narrow_focus_target` 为空或节点不存在时直接返回 `false`；`sidebar.focus_landmark` 失败后回退 `focus_consumers.focus_region(Sidebar)` 仍调用同一函数，无延迟/重试。宽屏已展开时正常聚焦；折叠或窄屏从关闭状态执行该命令时只会展开侧栏/抽屉而可能丢失搜索框焦点。

### P2-6 · P2-04 焦点恢复只覆盖键盘 Esc；鼠标点击接受仍可能回焦即将卸载的输入框
- `features/commands/palette.rs:1928-1933` 仅在 `PaletteKeyAction::Dismiss` 调用 `restore_focus_after_palette_close`；`AcceptSelected`（`1918-1927`）关闭面板后不恢复焦点，`ClosePalette` 的遮罩点击路径（`palette.rs:2486-2489`）也未恢复。
- `palette.rs:2771-2777` 鼠标点击行接受后仍只判断 `state_click.palette.borrow().open` 后调用 `input_ref.focus()`，未像键盘分支那样同时检查 `store.overlays.palette_open`。若 effect 尚未同步 `on_closed`，仍可能对即将卸载的输入框发起聚焦；即使已关闭，接受行后也缺少合理落点恢复。

### P2-7 · P2-05 生产路径仍被 211 预清状态绕过，断连回退实际不可达
- `features/workspace/mod.rs:500-520`（白名单外既有代码）在派发 `UiCommand::MarkChangesRead` 前已 `model.mark_thread_changes_read(tid)` 并手动递增 `workspace_rev`/`sidebar_rev`。
- 随后 `bridge/dispatch.rs:3408-3432` 读到 `prev_unread = false`、`changed = false`，即使 `dispatch_core_command` 返回 `Disconnected`，回退条件 `changed && prev_unread`（`3419`）恒为 false。真实 UI 断连后仍表现为“已读”，后端未收到命令；父层分支仅在直接派发 `UiCommand::MarkChangesRead` 的测试/未来调用方场景成立。需后续在 211 移除预写或由父层设计协议化回退。

### P2-8 · 新增测试未覆盖派工书要求的部分关键终态
- **P1-13/P2-04/P2-06**（`commands/tests.rs:1988`）：覆盖即时断连、手动移入 exhausted 后取消、空白本地 vs 远端来源、`preview_artifact`，但未覆盖派工书要求的 `CoreEvent::Error(ImportLocalSessions)` 解锁路径，也未覆盖“先 QueuedBackpressure、再断连、再重试”这一实际暴露 P1-2 的交错；P2-06 仅用 `include_str!` 判断源码包含标签字符串，未实际断言渲染字号下限。
- **P1-07**（`cards/tests.rs:1345`）：覆盖 209/211 双向、不同交互独立、`InteractionResolved` 清理、即时断连与重试；未覆盖 `CoreEvent::Error` 对共享锁的解锁、远端审批 key（host/shared workspace）、背压耗尽/保留队列取消对锁的影响（即 P1-1 场景）。
- **P1-05**（`commands/tests.rs:1466`）：断言 reducer flags 与 `prompt_rail_rev`/`active_target_rev` 递增，但未挂载 `shell/layout.rs` outer `dynamic` 验证宽屏尺寸不变下 rail 实际重挂/卸载。
- **P1-14** 测试（`commands/tests.rs:1819`）对 A→B→A、侧栏成功/错误与 overlay 重同步覆盖较好，但未覆盖断连写入 `palette_search_error` 的消费路径。

### P2-9 · P1-01 预检上下文在 Loading/NeedPage/放弃流程中依赖 128 上限淘汰而非终态清理
- `bridge/dispatch.rs:3484-3510` 仅对 `Ready`、`StaleLocked`、`Blocked` 调 `remove_preflight_context`；`NeedPage`/`Loading` 保留（重验过程复用原 request_id 合理），但用户放弃、切换草稿、重试产生新 request_id 时旧条目无回收路径，只靠 `store/mod.rs:1926-1930` 的 128 上限移除最小 id。长期会话中可能积累陈旧上下文，并存在淘汰仍在等待重验的较老活动上下文的边界。建议在 208 重验完成/丢弃或草稿清空时增加回收钩子（需跨白名单协调）。

## 5. 红线、兼容性与测试边界

| 检查项 | 结论 |
| --- | --- |
| 白名单 15 文件无越界 | ✅ 通过（见 §1） |
| `git status --short` 干净 / `git diff --check` | ✅ 通过 |
| `rustfmt --edition 2024 --check` | ✅ 15 文件独立复跑退出码 0 |
| 禁止 `cargo` / `rustc` | ✅ 审查期间未运行；引用 S 提供结果 |
| 向下兼容既有公开字段/导出 | ✅ 未发现已有公开字段改名/改型/删除或公开导出移除；`PaletteCommandRegistry` 保留 `Debug`（手写实现）与 `Default`；`PreflightReviewRequest`、`SendDraftPayload`、`UiIntent`、`DirtyFlags`/`AppSignals`/`TransientState` 现有字段均保留。新增字段集中在有 `Default`/内部构造的公开结构及新结构体。低风险提示：`PaletteAwaitingSearch` 新增 2 个 pub 字段且未 derive `Default`，若 213c/d/e 以结构体字面量直接构造该类型会不兼容（应走 `mark_awaiting*`）。 |
| 生产代码禁止调用（新增） | ✅ 新增生产代码 0 处 `.unwrap()`/`.expect()`/`panic!`/`todo!`/`unimplemented!`/`unreachable!()`；`features/commands/palette.rs` 原 `unreachable!()` 已消除。注意冻结父层既有基线（非本单新增、diff 未触碰）：`bridge/dispatch.rs:2924,3438` 的 `unreachable!()`、`bridge/reducer.rs:2337,3621,3695` 的 `.expect`；其中 `dispatch.rs:3438` 依赖 `handle_intent` 顶部对 `UiIntent::Custom` 的提前返回。 |
| 死锁 / RefCell borrow | ✅ 新增代码均在 clone/快照后释放 `RefCell` 再回调（`composer_extra_snapshot`、`PaletteCommandRegistry::execute`、`settle_interaction/fail_submission/handle_core_error`、`sync_overlay_transitions`）；未发现 RefCell 重入或自锁。 |
| 并发/锁与旧状态串扰 | ❌ P1-1/P1-2 的队列-锁失配；❌ P2-4 调色板断连错误未消费；❌ P2-7 已读回退被 211 预清绕过；P1-14 主路径已隔离。 |
| 测试覆盖（派工书 §三 7 项） | 1)P1-05 ✅（仅 reducer/flags）；2)P1-07 ✅ 主路径，缺 CoreError/远端/耗尽；3)P1-12 ✅；4)P1-13/P2-04/P2-06 ⚠️ 缺 CoreError/排队断连，P2-06 静态字符串断言；5)P1-14 ✅ 主交错；6)P1-15 ✅；7)P1-02/04/06/11 ✅（无 serde trait 断言）。 |

## 6. 复核结论

主路径的共享契约、Prompt Rail 失效、搜索结果代次隔离、导入回执即时判定、命令可执行绑定与字号修复均已落地，且白名单/格式合规。但 **P1-1（审批锁提前解锁但命令仍被保留重放）** 与 **P1-2（导入终态失败/取消旧命令的 seq 误判与重复导入）** 会在真实的背压+断连/取消交错下破坏 P1-07/P1-13 的核心不变量（同一交互最多一笔命令、真正在途不得重复提交），因此本轮裁决 `request_changes`。建议先修复两处 P1 及其对应交错测试，再处理 P2-4/P2-6/P2-7 等闭环残留后复审。
