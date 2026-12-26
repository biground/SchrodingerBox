REVIEW 213m 745f618e1f9c3ca73645b128257c0a0f72b2ddc7 request_changes

P0: 0, P1: 2, P2: 4

# 213m `F-Wave2B R5` 批次闭环独立审查报告（Round 1，R-213m）

- 被审工作树：`D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__213m-wave2b-r5-batch-closure`
- 分支与提交：`wo/213m-wave2b-r5-batch-closure` @ `745f618e1f9c3ca73645b128257c0a0f72b2ddc7`
- 增量区间：`5e69f552b3ca39503d280ac9663b10867e81b292..745f618e1f9c3ca73645b128257c0a0f72b2ddc7`
- 审查方式：仅只读 `git` / `rg` / 文件读取；**未执行任何 `cargo` / `rustc` 命令**；**未修改任何业务或测试源码**。
- 主监督 S 的串行实证（11 文件 `rustfmt --edition 2024 --check` 退出 0、`cargo check -p workbench-app-nsh --bins --tests --locked` 0 告警、连续 3 轮 `cargo test -p workbench-app-nsh --locked` 369 passed / 0 failed）仅作为既有构建证据引用，不等同于本审对语义缺陷的豁免。

---

## 一、白名单、红线与结构契约核验

| 项目 | 结论与证据 |
| --- | --- |
| 白名单（11 路径） | `git diff --name-only 5e69f552...745f618e` 精确为 `bridge/{dispatch,pump,recovery,reducer}.rs`、`features/cards/tests.rs`、`features/commands/{mod,import_modal,tests}.rs`、`features/message_extras/tests.rs`、`features/workspace/tests.rs`、`store/mod.rs` 共 11 项，零越界；`crates/core/**`、`crates/app-nsh/src/contracts/**`、`bridge/mod.rs` 无差异。 |
| 6 个受保护结构/枚举 | `bridge/mod.rs` 与 `contracts/**` 未被修改；`ActivePageRequest`（`store/mod.rs:301`）、`BackpressuredCommand`（`store/mod.rs:2916`）、`ReadTrackMeta`（`store/mod.rs:1865`）所在定义区间不在任何 diff hunk 中，零字段/变体增删；`PageConsumer`/`UiIntent`/`PageOutcomeNotice`（`contracts/intent.rs:150,298`、`contracts/ports.rs:665`）文件未改。 |
| 生产禁用调用 | 对 7 个生产文件新增行执行 `rg` 扫描 `.unwrap()/.expect(/panic!/todo!/unimplemented!/unreachable!()`：**0 命中**；新增测试中出现的 `.expect("...")` 位于测试断言上下文中，符合隔离要求。 |
| 字号 | 新增生产行无任何字号/字体/像素设置变更，无低于 15px 的新增 UI 样式。 |
| RefCell 安全 | 逐项核查新代码中的 `borrow()/borrow_mut()`：`reducer.rs:346-440`（PinnedThreadsHydrated）、`reducer.rs:3595-3643/3896-3933`（导入分类）、`store/mod.rs:4667-4745/4880-4990/5538-5900`、`pump.rs:683-701/993-1014/1146-1156`、`commands/mod.rs:459-466/525-775` 均在跨模块调用/回调/`reconcile_*` 前结束借用，未发现确定性动态重借 panic 路径。 |
| 格式/空白 | `git diff --check 5e69f552..745f618e` 退出 0，无输出；被审工作树 `git status --short` 干净；`HEAD` 匹配指定 SHA。 |

---

## 二、P1 阻塞项（2 项，均属本单引入/未闭环）

### P1-1 `G01` 发送前守卫把“已结算/排空的普通分页命令”误判为传输断开，触发全局假断连副作用

- **位置**：
  - 守卫：`crates/app-nsh/src/bridge/dispatch.rs:1703-1721`（缺失 pending slot 时直接 `return Err(CommandSendError::Disconnected)`）；
  - 断开副作用：`crates/app-nsh/src/bridge/dispatch.rs:1882-1907`（置 `transport_disconnected = true`、`fail_all_reads_on_disconnect`、`fail_queued_import_and_approvals_on_disconnect`、`recovery_failure_hook("CoreDisconnected", ...)`、弹出“后台核心已断开” Toast）；
  - 普通后继命令仍是 `DispatchCommand`：`crates/app-nsh/src/bridge/reducer.rs:3189-3190`（`P` 成功/失败递补 `Q` 后压入 `EffectRequest::DispatchCommand(LoadRemoteTranscriptPage)`），`pump.rs:680-681` 仅原样 `outcome.push_command(*cmd)`（只有新变体 `DispatchRemoteDisambiguationConfirm` 在 `pump.rs:683-701` 做了 `has_remote_disambiguating_pending` 二次复核）；
  - 同批取消路径只剪消歧确认变体，不剪普通分页 `DispatchCommand`：`reducer.rs:582,657,2766,3199,5061` 仅调用 `prune_remote_disambiguation_effects`（且其中 `:2307-2311` 主机移除分支还没调用），`reducer.rs:4406-4428` 只 retain `DispatchRemoteDisambiguationConfirm`。
- **可复现同批序列（无需人为构造异常）**：单次 `process_frames` 同批送入 `[RemoteThreadResynced(P 成功，仍有排队页 Q), ThreadSelected(本地会话 T)]`（或 `RemoteThreadClosed` / 全量 `RemoteThreadResynced` / `RemoteThreadOpened` 重开）。
  1. 第 1 帧 `reducer.rs:3131-3140,3189-3190` 将 `Q` 压入 `remote_pending_dispatch_pages` 并压入 `EffectRequest::DispatchCommand(Q)`；
  2. 第 2 帧 `ThreadSelected`（`reducer.rs:657-658`）或 `RemoteThreadClosed`（`reducer.rs:3199-3201`）调用 `drain_remote_pages_*_and_prune_backpressure`，把 `Q` 的 pending slot 排空并发出 `EmitPageOutcome(Failed Q)`，但第 1 帧已压入的 `DispatchCommand(Q)` effect 仍在 `effects` 中；
  3. 批末 `pump.rs:680-681` 将该 `Q` 推入 `outcome.commands`，主循环 `pump.rs:2738-2743` 逐条 `dispatch_core_command(&ui_loop, Q)`；
  4. `dispatch.rs:1714-1720` 查不到 pending slot → 返回 `Err(Disconnected)` → `dispatch.rs:1882-1907` 把一次已取消的分页命令升级为**全局传输断开**：标记 `transport_disconnected = true`、失败所有在途读、失败队列中的导入/审批并解锁/丢弃用户请求、若在恢复中直接调用 `recovery_failure_hook` 中止恢复、弹出核心断开错误 Toast。主监督的 369 项测试未覆盖“普通后继 Q + 同批切换/关闭”组合。
- **与任务书要求不符**：`DISPATCH.md` G01 第 3 条明确要求“若对应待派槽早已被结算或排空，直接跳过不发送（发送计数 `+0`）”，即静默丢弃而不是返回 `Disconnected`。
- **修复建议**：
  1. 该守卫命中时不得走 `Disconnected` 语义：可在 `dispatch_core_command_with_tracking` 中按幂等空操作返回 `Ok(SendDisposition::Coalesced)`（或增加专用内部错误并被上层忽略为 no-op），确保不触碰 `transport_disconnected`/fail-all 路径；
  2. 同步让 reducer 的 `drain_remote_pages_*` 路径（`ThreadSelected`、`RemoteThreadClosed`、全量 `RemoteThreadResynced`、`RemoteThreadOpened`、主机移除/撤销）一并从 `effects` 与 `outcome.commands` 剪除已被排空目标的 `DispatchCommand(LoadRemoteTranscriptPage)`（或统一经生成代次复核），使三层保护对普通后继同样成立；
  3. 增补单测：同批 `[P 成功 -> Q 排队, ThreadSelected(local)]` 与 `[P 成功 -> Q 排队, RemoteThreadClosed]` 断言 `sent==0/仅期望命令` 且 `transport_disconnected == false`、无 `core-disconnected` Toast、队列中导入/审批不被失败。

### P1-2 `G03` `mark_initial_page0_covered` 与 E04 零交集拦截冲突：归档缺项 + 首屏已覆盖线程时水合回复被当成无关事件丢弃，恢复拖到超时且锁/标签不清理

- **位置**：
  - 首屏覆盖剔除：`crates/app-nsh/src/bridge/pump.rs:1146-1155` 调 `recovery.mark_initial_page0_covered(&page0_covered)`；实现见 `bridge/recovery.rs:604-611`（把 page0 已含线程从 `expected_recovery_hydrate_ids` 移除）；
  - 初始期望集合与请求命令仍包含 page0 线程：`bridge/recovery.rs:1336-1353`（`collect_local_hydration_ids(prefs)` 同时包含 `pinned_threads` 与 `session_tabs` 中全部 `local:*`，`ingress.rs:46-57`）；
  - E04 零交集丢帧：`bridge/recovery.rs:975-982`（`threads` 非空、`expected_recovery_hydrate_ids` 非空且 `threads` 全部不在 expected 中 → `DropStale`）；
  - Core 水合会返回 page0 中的活跃请求线程且过滤归档：`crates/core/src/command/dispatch.rs:1645-1649` → `crates/core/src/store/search.rs:601-607`（`WHERE t.archived_at_ms IS NULL AND t.id IN (...)`）；
  - 超时后果：`bridge/recovery.rs:1491-1506` → `on_recovery_failure` → `finish_recovery`（`:1589-1615`）不清理 `pending_initial_hydration`（全仓仅 `reducer.rs:360` 在真正完成水合时清零，见 `store/mod.rs:3550-3557`）。
- **最小复现（Laggged 恢复场景，极常见组合）**：持久化 prefs 的 `session_tabs/pinned_threads` = `{A, B}`，`InitialStateLoaded` 第 0 页包含活跃线程 `A`（不在 page0 的 `B` 是已删除/归档的旧标签或缺失的不确定本地线程）。
  1. `on_initial_state_loaded` 生成 `HydratePinnedThreads([A, B])`，`expected = {A, B}`；
  2. `pump.rs:1154` 执行 `mark_initial_page0_covered({A})` → `expected = {B}`（命令仍请求 `[A, B]`）；
  3. 命令被受理后 Core 返回 `PinnedThreadsHydrated { threads: [A] }`（`B` 已归档被 `archived_at_ms IS NULL` 过滤，`A` 活跃被返回）；
  4. `recovery.rs:975-982` 判定 `[A]` 与当前 `expected={B}` 零交集 → **`DropStale`**；注意该判断位于 `unaccepted_in_backpressure`/`stale_hydrate_to_drain` 与 G03 渐进扣减块（`:1018-1039`）之前，被丢弃帧不会推进任何状态；
  5. 不会再有同一命令的后续回复，`AwaitingPinnedHydration` 只能等到 `stage_deadline` 超时，由 `finish_recovery` 丢弃 `expected_recovery_hydrate_ids`：`B` 的本地交互锁不会经 `clear_absent_local_thread_interactions` 清理，`pending_initial_hydration` 永远保持 `true`（后续 `session_tabs.reconcile_with_store` 长期被跳过，且恢复被记为超时失败）。这直接违背 `G03` “确认缺席（归档）时先驱逐 `model.threads` 中的 `Lagged` 前幽灵缓存再清锁与校准标签（不漏 `B` 亦不死等）”与任务书要求“`B` 已归档返回 `[]` 时清锁正常进入 `Idle`”。
  - 现有 `cards/tests.rs:4745-4826` 的 `g03` 测试子场景 2b 中 page0 仅放了 `thr_page0`（不在 prefs 水合集合内），未覆盖“page0 含有水合集合成员 A + 剩余目标 B 归档”的交叠情况，因此 369 项通过未暴露该缺陷。
- **修复建议**：
  1. E04 无关事件判定应排除/区分“本次 `HydratePinnedThreads` 请求或 page0 已覆盖的线程”：在 `RecoveryCoordinator` 保留一份本阶段 `requested_hydrate_ids`（或 `page0_covered_hydrate_ids`），当 `threads` 命中请求集合（即使命中项已从剩余 expected 扣除）时按 G03 逻辑 `Accept` 并走完成/缺席判定，仅对真正既不在请求集合也不在 expected 中的委派摘要 `DropStale`；
  2. 若 `expected` 为空但 `page0_covered` 仍收到对应回复，应直接 `Accept` 并允许完成（不误判无关）；
  3. 增补 `g03` 子场景：prefs `{A,B}`、page0 含 `A`、`B` 归档，`HydratePinnedThreads([A,B])` 回复 `[A]` → 断言一次即可完成水合、清 `B` 锁并进入 `Idle`/`pending_initial_hydration=false`，且不产生超时。

---

## 三、G01~G07 与 H08~H12 逐项核查

| 项 | 结论 | 核查证据 |
| --- | --- | --- |
| `G01` 消歧确认读三层拦截 | **基本闭环，但发送守卫副作用为 P1-1** | 新变体与泵/归约剪枝、发送前复核均已实现：`reducer.rs:55-61,4406-4428`；在 `RemoteThreadResynced` 结算 `from_disambig_pending`（`reducer.rs:3090-3140`）、第 2 次 `Error` 结算 `take_remote_disambiguating_pending`（`:4290-4337`）、`RemoteThreadClosed`（`:3199`）、`RemoteThreadOpened`/全量重同步（`:582,2766`）、`ThreadSelected`（`:657`）、主机撤销（`:2197`）、`reconcile_authoritative_paired_peers`（`:5061`）、`reset_in_flight_reads_on_lagged`（`pump.rs:1711-1722`）均剪枝；`pump.rs:683-701`、`reducer.rs:5452-5463` 用 `has_remote_disambiguating_pending`（`store/mod.rs:833-854`）复核；`dispatch.rs:2035-2059` 重试路径用 `has_remote_pending_slot` 丢弃（`:214,2327` 提升路径正常）。P1-1 仅涉普通后继 `DispatchCommand` 在同批被取消后走 `Err(Disconnected)`，见上节。 |
| `G02` 归约当场拦截隔离分页观察器 | **闭环** | `reducer.rs:196` 局部 `suppress_isolated_page_observer`；远端分页错误隔离/消歧分支置位（`:4116,4187,4334`）；远端成功/错误/本地页回执隔离置位（`:982,998,1182,1198,3187`）；末尾 `:4395-4400` 条件推入 `NotifyObservers`，逐帧归约因此不受同批后续帧弹出 `P` 影响。真实挂载 `207+208+210+PromptRail` 联调测试见 `message_extras/tests.rs:5446`（`g02_same_batch_isolated_error_before_partial_page_keeps_207_208_210_rail_continuation`），覆盖同批 `[旧错误, P1(20..39,has_more)]` 后仅续发 `P2(before=20)`、210 预算恰好 +1、207/Rail 不取消、再落 P2 仅续验 1 次/208 仅发送 1 次。 |
| `G03` 水合受理拦截 + 渐进扣减 + 有界补查 | **部分闭环，P1-2 阻塞** | 同批未派发拦截：`pump.rs:993-1012` 检查 `outcome.recovery_commands/post_ack_commands` 中有效命令并作为 `current_stage_queued_in_backpressure` 传入 `recovery.rs:938-963`（`unaccepted_in_backpressure`/`stale_hydrate_to_drain`）；部分覆盖渐进扣减与 1 次补查：`recovery.rs:326-330,1018-1039,1365-1384` → `pump.rs:1385-1389`（`on_pinned_threads_hydrated` 返回补查命令）→ `reducer.rs:348-440`（partial 保持 `pending_initial_hydration=true`、借用不消费 lag ticket、不裁剪标签；缺席时驱逐 `model.threads` 幽灵缓存并 `clear_absent_local_thread_interactions`、消费 ticket、校准标签）。`cards/tests.rs:4437` 覆盖同批早到 `[A]`、受理后 partial `[A]` 触发 `[B]` 补查、`[A,B]` 完成与 `[]` 归档完成。**缺陷**：`mark_initial_page0_covered` 剔除 page0 的 `A` 后，E04 零交集判断（`recovery.rs:975-982`）会丢弃只含 `A` 的水合回复，导致 `B` 缺席时死等超时（P1-2）。 |
| `G04` 跨 Lagged 远端慢写保护 | **闭环** | `store/mod.rs:2620-2629` 新增 `lag_uncertain_remote_keys`/`manual_reconcile_tickets`/`abandoned_lag_remote_write_errors`；`mark_accepted_interactions_uncertain`（`store/mod.rs:4667-4698`）记录远端键并保留不确定性；`reconcile_remote_thread_interactions_with_pending`（`:4880-4990`）对 `is_lag_remote && !is_manual_ticket` 保持 `InFlight + uncertain`（`:4947-4952`），缺席快照则清锁并递补（`:4887-4916` + reducer `:2827-2840` 在无 accepted 在飞时 `PumpSerializedRemoteInteraction`）；真实成功/错误（`reducer.rs:3348-3450,3946-3978`）清锁后递补 `Q`；手动刷新 `dispatch.rs:512-545` 记录 `manual_reconcile_ticket`，解锁时 `apply_interaction_reconcile_decisions`（`store/mod.rs:5071-5099`）为曾属 lag-uncertain 的项增加 1 次迟到错误吸收预算（`≤16`），错误归类 `store/mod.rs:5324-5347` 优先吸收预算保护被递补的 `Q`。测试 `cards/tests.rs:4745-5100` 覆盖自动重开仍 pending 保持 InFlight+uncertain、A 延迟成功/无 ID 错误后 Q 仅递补 1 次且不被 A 错误误杀、手动刷新+连续票合并+吸收超慢 A 错误；`e01` 断言已按新语义校准（`cards/tests.rs:3526-3560`）。 |
| `G05` 导入归属逐事件 FIFO + 弹窗 seq 核对 | **闭环** | `store/mod.rs:2694-2700,2896-2911` 用 `VecDeque<ImportOutcomeAttribution>` 取代单槽；`reducer.rs:3598-3606,3898-3911` 每事件 `push_back`；`commands/mod.rs:525-529,707-711` 每事件 `pop_front`；`import_modal.rs:111,514-526,560,575` 记录/清理 `active_import_batch_seq`；观察器 `commands/mod.rs:589-600` 仅当 `modal_importing && modal_batch_seq == Some(seq) && !queued` 才结算/跳转，否则走 `apply_non_settling_late`；`consume_import_terminal_failure`/`consume_import_uncertain_outcome` 同步核对 seq（`:199-205,238-242`）。测试 `commands/tests.rs:3505` Part1 覆盖同批 `[A,B]` 与 `[B,A]` 仅关闭一次且只跳 `thr-g05-b`。 |
| `G06` 未受理排队批次硬保护 | **闭环** | `store/mod.rs:5471-5490` `is_import_batch_queued_unaccepted`；拒绝旧批次不再退化为 `Unattributed`：`classify_and_consume_imported_outcome`（`:5569-5571,5622-5690`）在无非活跃已受理但有不确定批次时一律 `LateUncertainBatch`；`classify_and_consume_import_error`（`:5873-5901`）同理；`reducer.rs:3604-3641,3903-3933` 对排队 receipt 不清除 `last_import_dispatch_receipt`/in-flight，错误分支 `:3915-3930` 保留；`commands/mod.rs:534-537,643-647,716-719,730-760` 对 `modal_batch_is_queued_unaccepted` 一律非结算/不失败；`withdraw_queued_import_from_modal`（`import_modal.rs:568-608`）可撤回且 0 发送。测试 `commands/tests.rs:3505` Part2 覆盖 A 成功/错误两类旧事件不结算 B、撤回 0 发送、背压解除恰好发送 1 次并结算。 |
| `G07` 多候选保留 + 正向键/ID/总数硬否决 | **闭环（含 1 项 P2 观察）** | 歧义终态不再删旧候选而改记 `ambiguous_import_terminal_credits`（`store/mod.rs:2702,2881-2894`）并在匹配移除后抵消（`:5634-5680,5727-5740,5820-5830,5852-5865`）；`classify_and_consume_import_error` 保留所有 uncertain 候选并给活跃批次标 uncertain（`:5846-5865`）；`is_batch_compatible`（`:5580-5620`）对 `outcome_keys` 不在 `X.session_keys`、错误文本含他批 external id 而本批无、以及 `item_count != outcome_total`（有不确定批次或空键时）做硬否决；活跃批次 `C` 被否决时绝不结算 `C`，统一返回 `LateUncertainBatch`（`:5700-5745`）。测试 `commands/tests.rs:3505` Part3 复现 `A(1,ext-a)→B(2,ext-b1,b2) Error→C(1,ext-c)→A 成功→C 成功`，验证 A 到达时不结算 C/不跳转，C 真成功才关闭并跳 `thr-g07-c`。P2-1：B3 在“无 uncertain 且有键”时把严格 `!=` 放宽为 `>`，见 P2 Notes。 |
| `H08` 扫描中断提示 | **闭环** | `pump.rs:305-308` 在 `handle_event_channel_closed` 强制 `dirty.overlay/transient=true`；`commands/mod.rs:457-466` 检测 `event_channel_closed && scanning` 置 `scanning=false` 并写入“事件通道已关闭，本地会话扫描已中断”；测试 `commands/tests.rs:3505` Part3 第 6 步覆盖。 |
| `H09` 通道关闭问答区分文案 | **闭环** | `store/mod.rs:4699-4725` 先 `remove(&key)` 读取 `shared_interaction_kinds`，Question 写“事件订阅通道已关闭，已受理问答提交结果未知，请重连核对后再操作”，其余沿用审批/交互文案；测试 `cards/tests.rs:5100-5130` 验证远端 Question 与本地 Approval 文案分流。 |
| `H10` 辅助表硬上限 | **闭环** | `store/mod.rs:503-534` `record_invalidated_generation` 同 `(consumer, direction)` 最小旧代次淘汰直至 `<=256`，pump `:1582-1604` 两处改用该入口；`store/mod.rs:709-723,745-756` `prune_remote_aux_maps` 非活动淘汰后仍超 32 时按键排序淘汰至硬上限；pump `pump.rs:6061-6087` 测试断言两张表 `<=32` 且新代次保留。 |
| `H11` 手动核对切换后本地页作废 | **闭环** | `dispatch.rs:536-539` 在切换 `latest_selection` 到非当前远端目标时调用 `invalidate_page_consumer_and_pump(ui, PageConsumer::Transcript)`；测试 `cards/tests.rs:5070-5100` 断言 `queued_older_transcript` 被清空。 |
| `H12` 核对票据合并与空 tracked 清理 | **闭环** | `store/mod.rs:4067-4078` `record_accepted_remote_reconcile_open` 对 `skip_prior_opens==0` 且队尾 `skip==0` 合并为 `max(ticket)`；`preserve_remote_reconcile_open_ticket`（`:4361-4380`）对队首 `skip==0` 同法合并；`reconcile_remote_thread_interactions_with_pending`（`:4879-4895`）在 `tracked.is_empty()` 时清理 `deferred_wire_reconcile_snapshots` 且无任何已受理交互时清理 `accepted_remote_reconcile_opens`。测试 `cards/tests.rs:5050-5070` 断言连续两次 `skip=0` 手动刷新合并为 1 条。 |

---

## 四、测试锁校准与新增回归单测覆盖

| 校准目标 | 结论与证据 |
| --- | --- |
| `commands/tests.rs::f11_*` | 已加 `LocalPrefsTestGuard::acquire()`（`features/commands/tests.rs:3449`）。 |
| `message_extras/tests.rs::wo213l_e03_and_f07_*` | 已加守卫（`:4977-4978` 附近新增 `let _prefs_guard`；文件新增 `LocalPrefsTestGuard` 结构 `:60-80`）。 |
| `workspace/tests.rs::wo213l_f06_*` / `wo213l_f09_*` | 两测均已加守卫（`features/workspace/tests.rs:4823,4984`），文件新增 `LocalPrefsTestGuard`（`:63-81`）。 |
| 本单全部新增 PumpDriver 测试 | `pump.rs:5703-5704`、`cards/tests.rs:4437-4438,4745-4746`、`commands/tests.rs:3505-3506`、`message_extras/tests.rs:5446-5447` 均显式持锁；被修改的 `cards/tests.rs:3120-3121`（e01）及 `:4081-4082`（e06）亦持锁。100% 显式持锁达成。 |
| 新增端到端单测覆盖 | `G01`（`pump.rs:5703` 含旧错误+P 成功/P 真错误/同批关闭/重试守卫/H10 上限）、`G02`（`message_extras/tests.rs:5446` 真实 207+208+210+Rail 联调）、`G03`（`cards/tests.rs:4437` 同批 + 受理后部分摘要 + 归档空集）、`G04`（`cards/tests.rs:4745` 成功/错误/手动刷新/吸收预算 + H09/H11/H12）、`G05~G07+H08`（`commands/tests.rs:3505` 双向同批、排队撤回/放行、三批歧义、扫描中断）均接入对应断言；但 `G01` 普通后继同批取消假断连与 `G03` page0 覆盖+归档回复两类组合缺失，正是 P1-1/P1-2 漏网原因。 |
| 统计口径 | 本审未新增/修改任何 `#[test]`；S 的 369 passed 与增量新增测试数量一致的可信度以 S 串行记录为准，本审只复核源码覆盖语义。 |

---

## 五、P2 Notes（不单独阻断放行，建议后续修补/补测）

1. **P2-1 · `store/mod.rs:5609-5615` Law B3 计数否决被局部放宽**：任务书要求 `X.item_count > 0 && outcome_total > 0 && outcome_total != X.item_count` 一律硬否决；现实现对“无 `marked_uncertain` 且 `outcome_keys` 非空”的单一活跃批次只否决 `outcome_total > item_count`。若旧批次遗留带子集键、总数更小的迟到/重复 `LocalSessionsImported` 到达且此时无 uncertain 批次，可能按键子集巧合结算活跃批次。建议恢复严格 `!=` 或补齐证明该放宽为何必要及对应测试。
2. **P2-2 · `bridge/reducer.rs:3634-3641` 导入成功终态分支缺少排队 receipt 保护**：`Unattributed` 的排队 receipt 已由前置 guard 分支保护（`:3620-3623`）、`AmbiguousWithActiveBatch` 也加了 `if !receipt_is_queued_unaccepted`（`:3627-3629`），但 `ActiveBatch | Unattributed` 合流分支无条件 `tr.last_import_dispatch_receipt = None`。若历史已受理批次 A 的 `ActiveBatch` 成功事件与新排队未受理批次 B 的 receipt 共存，会清掉 B 的派发回执，与 G06“任何旧回执绝不清除 B 的 receipt”存在边缘缝隙。建议该分支同样以 `if !receipt_is_queued_unaccepted` 保护（或按 seq 相等才清）。
3. **P2-3 · `bridge/reducer.rs:2307-2311` 主机移除分支漏剪 `DispatchRemoteDisambiguationConfirm`**：其余四个排空/撤销分支均已调用 `prune_remote_disambiguation_effects`，唯独 `drain_remote_pages_for_hosts_and_prune_backpressure(ui, &removed_hosts, false)` 前未调用；由于 `drain_remote_pages_for_hosts`（`store/mod.rs:1033-1081`）会 `clear_remote_disambiguation_for_req`，`pump.rs:683-701` 与 `reducer.rs:5452-5463` 的二次代次复核仍能丢弃确认读，暂未发现多发请求，但三层防御不一致，建议补齐。另 `prune_remote_disambiguation_effects`（`reducer.rs:4412-4427`）按 `(host,thread)` 剪枝未携带 direction/generation，会顺带剪掉同目标其他代次的确认（偏保守，无害但可精确化）。
4. **P2-4 · `dispatch.rs:515-516` / `store/mod.rs:4067-4078` 手动核对票据边缘**：`record_manual_reconcile_ticket(ticket)` 位于 host 有效性/传输可用性检查之前（`:516` 在 `:519-521` 之前），主机无效或 `Disconnected` 时会在 64 上限集合中留下孤儿手动票据；另外 H12 的 `skip=0` 合并规则若“手动开流”后紧接一次自动恢复 `OpenRemoteThread`（`skip=0`、ticket 更大），会把队首手动票据替换为较新的非手动票据，`manual_reconcile_tickets` 中的旧手动标记无从消费，极端交错下会把手动解锁降级为自动快照的“保持 InFlight”行为。概率低，建议后续把手动标记与合并后的 `max(ticket)` 同步迁移或改为 `(ticket, is_manual)` 元组。

---

## 六、结论

- **裁决：`request_changes`**（首行机读头：`REVIEW 213m 745f618e1f9c3ca73645b128257c0a0f72b2ddc7 request_changes`）。
- **计数：`P0: 0, P1: 2, P2: 4`**。
- 7 项 P1 中 `G01`/`G02`/`G04`/`G05`/`G06`/`G07` 的主体机制与单测均已实质落地，`G03` 的未派发拦截、渐进扣减与有界补查也已实现；但 `G01` 的发送前守卫引入假断连副作用（P1-1），`G03` 的 `mark_initial_page0_covered` 与 E04 零交集拦截在“page0 含水合目标 + 剩余目标归档”组合下导致恢复死等超时且锁/标签不清理（P1-2），两项均属本轮主路径阻塞缺陷，需修复并补齐对应组合单测后再复审。H08~H12 与 4 项测试锁校准全部达标；期外 H01~H07/H13、214–216、217 未纳入本轮裁决。
