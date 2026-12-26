# 派工任务书：`213m` — `F-Wave2B` R5 全量 7 项 P1 阻塞项（`G01`~`G07`）与关联边界（`H08`~`H12`）一次性闭环

- **基线与工作树**：切自 `feat/nsh-migration @ 5e69f552b3ca39503d280ac9663b10867e81b292`；专属隔离工作树 `D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__213m-wave2b-r5-batch-closure`（分支 `wo/213m-wave2b-r5-batch-closure`）。
- **参考审计报告**：务必先完整精读 `D:/WorkSpace/Everything/gpui-harness-workbench/.workorders/F-Wave2B/AUDIT_REPORT_R5.md` §二（`G01`~`G07`）、§五（`H08`~`H12`）与 §七（测试锁校准）。
- **严格可写白名单（共 11 个路径，零越界）**：
  1. `crates/app-nsh/src/store/mod.rs`
  2. `crates/app-nsh/src/bridge/dispatch.rs`
  3. `crates/app-nsh/src/bridge/pump.rs`
  4. `crates/app-nsh/src/bridge/recovery.rs`
  5. `crates/app-nsh/src/bridge/reducer.rs`
  6. `crates/app-nsh/src/features/cards/tests.rs`
  7. `crates/app-nsh/src/features/commands/mod.rs`
  8. `crates/app-nsh/src/features/commands/import_modal.rs`
  9. `crates/app-nsh/src/features/commands/tests.rs`
  10. `crates/app-nsh/src/features/message_extras/tests.rs`
  11. `crates/app-nsh/src/features/workspace/tests.rs`
  - **严禁**修改其他任何文件（尤其严禁改 `crates/core/**`、`contracts/**`、`bridge/mod.rs`）！保持 6 个受保护结构/枚举（`ActivePageRequest`、`BackpressuredCommand`、`ReadTrackMeta`、`PageConsumer`、`UiIntent`、`PageOutcomeNotice`）字段与变体零增删！
- **绝对红线**：
  - **严禁运行任何 `cargo` / `rustc` 命令**（编译和单测由主监督 S 统一串行执行）；允许 `rustfmt --edition 2024 --check`、`rg`、`git`；严禁调用交互式提问或子代理委派工具；
  - **生产代码零新增禁用调用**：严禁在非 `#[cfg(test)]` 代码中新增 `.unwrap()` / `.expect(...)` / `panic!` / `todo!` / `unimplemented!` / `unreachable!()`；UI 字号 `>= 15px`；所有 `RefCell::borrow_mut()` 必须在独立语句/块内提前释放，零重入风险！

---

## 核心架构背景：同批多帧归约（Same-Batch Multi-Frame Reduction）

`PumpDriver` 在单次泵循环中先对同批多条事件逐帧执行 `reduce(ui, event_i, &mut dirty, &mut effects)`，整批归约完毕后才遍历 `effects`（执行 `NotifyObservers`、`EmitPageOutcome`、收集 `outcome.commands`）并在最后派发命令。因此任何「在批末才从共享单槽读取归属或活跃度」的逻辑都会被同批第 2 条事件的 `reduce()` 覆写！本单必须从**事件归约当场绑定/剪枝**彻底根治！

---

## 必须 100% 根治闭环的 7 项 P1 + 5 项关联 P2

### 1. `G01`（`store/mod.rs` + `bridge/{reducer,pump,dispatch}.rs`）：同批或派发前原页已结算/排空时，撤销尚未发出的消歧确认读，杜绝多发无跟踪请求误杀后继页 `Q`
- **根因**：同批依次送入 `[旧错误, P 的有效成功（或 P 的第 2 次错误 / 关闭视图）]`：第 1 帧把 `P` 移入 `remote_disambiguating_pending` 并向 `effects` 压入普通 `EffectRequest::DispatchCommand(确认读)`；第 2 帧弹出 `P` 并推进 `Q`，此时只剪了 `ui.pending_backpressure`，未剪尚在 `effects` 里的 `P` 确认读！批末依次送出无跟踪的 `P` 确认读和 `Q`，既未登记 `twin`，一旦多发的 `P` 报错就会把唯一在途的 `Q` 误判 `Failed`！
- **精确修复**：
  1. 在 `bridge` 内部枚举 `EffectRequest` 新增专用变体：
     `DispatchRemoteDisambiguationConfirm { host_id: String, thread_id: String, direction: PageDirection, generation: u64, command: Box<UiCommand> }`（替代 `reducer.rs:4236` 的裸 `DispatchCommand`）。
  2. **同批 `effects` 即时剪枝 + 出泵前复核 + 发送前守卫三重保险**：
     - 凡是在 `reducer.rs`（`RemoteThreadResynced` 结算 `from_disambig_pending`、第 2 次 `Error` 结算 `take_remote_disambiguating_pending`、`RemoteThreadClosed`、`RemoteThreadOpened`、`ThreadSelected`、主机失效排空）或 `pump.rs`（`reset_in_flight_reads_on_lagged`）中结算或排空了远端消歧待派项时，**立即从当前 `effects`（及 `outcome`）中 `retain` 剪除匹配的 `DispatchRemoteDisambiguationConfirm`**；
     - 在 `pump.rs` 遍历 `effects`（约 `676` 行）与 `apply_ui_effect_immediate` 处理 `DispatchRemoteDisambiguationConfirm` 时：**先查 `ui.page_coordinator.borrow().has_remote_disambiguating_pending(&host_id, &thread_id, direction, generation)`**——若已为 `false`，**直接丢弃，绝不推入 `outcome.commands`，也绝不调用 `dispatch_core_command`**！
     - 在 `dispatch.rs::dispatch_core_command_with_tracking` 与 `retry_backpressured_with` 发送 `UiCommand::LoadRemoteTranscriptPage` 前：核对 `ui.page_coordinator.borrow().has_remote_pending_slot(&host_id, &thread_id, dir, cursor)` 为 `true`；若对应待派槽早已被结算或排空，直接跳过不发送（发送计数 `+0`）！

### 2. `G02`（`bridge/reducer.rs`）：在 `reduce()` 归约当场拦截被父层隔离的分页事件，禁止向 `effects` 推入 `NotifyObservers`
- **根因**：同批送入 `[旧错误, P 成功（仍缺目标需续拉下一页）]`：第 1 帧旧错误被父层隔离（不发 `PageOutcomeNotice::Failed`），但 `reducer.rs:4261` 仍把 `NotifyObservers(Error)` 推入了 `effects`；第 2 帧 `P` 成功把 `P` 从 `PageCoordinatorState` 弹出并推入 `EmitPageOutcome(Landed(P))`。等到批末执行 `effects` 时，`NotifyObservers(Error)` **先于 `Landed(P)` 运行**，此时协调器里已无 `P`（且 `Landed(P)` 还没触发消费者续拉下一页！），导致 `207`、`210` 与 `PromptRail` 的原始 `CoreEvent::Error` 兜底误以为已无协调请求，当场杀死了有效等待！
- **精确修复**：
  - 在 `bridge/reducer.rs::reduce` 局部维护 `let mut suppress_isolated_page_observer = false;`：
  - 凡是以下分页事件被父层 `PageCoordinatorState` **判定为迟到旧任务/重复确认回包/消歧等待中而隔离（未作为有效请求终态认领）**时，当场置 `suppress_isolated_page_observer = true`：
    1) `CoreEvent::Error` 中 `base_op` 为 `"LoadRemoteTranscriptPage"` 且 `isolated == true`（消费了 `abandoned`/`twin` 或转入消歧确认读，未发出 `Failed`），或本地分页错误在读隔离期被拦截；
    2) `CoreEvent::RemoteThreadResynced` 中 `remote_page_meta.is_some()`（`OlderHistoryPage` / `NewerHistoryPage`）且父层判定为异向/未推进游标的迟到或重复回包（`matched_remote.is_none()`，`coord.last_page_event_isolated == true`）；
    3) 本地 `CoreEvent::OlderTranscriptPageLoaded` / `NewerTranscriptPageLoaded` 因代次已失效（`!is_generation_valid`）被父层丢弃隔离时（此时父层已通过 `EmitPageOutcome(Failed)` 精确通知原代次消费者，绝不让失效旧页再走原始观察器污染 `207`/`210`）。
  - 在 `reduce()` 末尾（约 `4261` 行）：`if !suppress_isolated_page_observer && let Some(ev) = observer_clone { effects.push(EffectRequest::NotifyObservers { ... }); }`！
  - 这样隔离判定在**该帧归约当场生效**，完全不受同批后续帧弹出 `P` 的影响！

### 3. `G03`（`store/mod.rs` + `bridge/{recovery,pump,reducer}.rs`）：恢复期 `AwaitingPinnedHydration` 核实受理状态并按剩余集合渐进收敛，彻底杜绝部分委派摘要跳过未覆盖目标 `B`
- **根因**：
  1) 同批 `[InitialStateLoaded, 委派子线程 PinnedThreadsHydrated([A])]`：第 1 帧生成 `HydratePinnedThreads([A, B])` 放入 `outcome.recovery_commands`（尚未派发，`stage_command_state == PendingDispatch`）；第 2 帧 `pump.rs:972–984` 只查了 `ui.pending_backpressure` 没查本批尚未发出的 `outcome.recovery_commands`，且 `A ∈ {A, B}` 有交集，导致 `[A]` 直接被当作完整恢复水合通过、提前消费了唯一的 `pending_lag_hydrate_reconcile_ticket`、结束了 `AwaitingPinnedHydration`，批末 `HydratePinnedThreads([A, B])` 因阶段已过期被直接跳过——`B` 既没被水合也没被核对（甚至可能被误删标签）！
  2) 即便 `HydratePinnedThreads([A, B])` 已受理在途，单线程委派摘要 `[A]` 先到也会提前结束 `AwaitingPinnedHydration`，使随后到达的真正 `[A, B]` 被下一阶段或 `Idle` 拒收！同时 Core 对已归档/不存在的 ID 不会返回记录，不能死等集合严格相等。
- **精确修复**：
  1. **未派发/未受理硬拦截**：
     - 在 `pump.rs::apply_sequenced_event` 计算 `current_stage_queued_in_backpressure`（约 `972–984` 行）时，**同时检查 `outcome.recovery_commands` 与 `outcome.post_ack_commands` 中是否有当前阶段的待派恢复命令**（或者在 `RecoveryCoordinator::classify_incoming_event_with_context` 的 `AwaitingPinnedHydration` 分支：当 `matches!(self.stage_command_state, StageCommandState::BackpressuredUnaccepted)` 或命令尚在本批 `outcome.recovery_commands` 未送出时，任何到达的 `PinnedThreadsHydrated` 必为命令发出前的旧/委派事件）：
       - 注意兼容不挂载 `install_driver_recovery_hooks` 的纯 `PumpDriver` 单测（这类单测手工调 `process_frames` 分两批喂 `InitialStateLoaded` 和 `PinnedThreadsHydrated`，中间不调 `dispatch_recovery_command`，此时 `outcome.recovery_commands` 在第二批入口是**空的**！）：因此**检查 `current_stage_pending_in_this_batch_outcome || current_stage_queued_in_backpressure || matches!(self.stage_command_state, StageCommandState::BackpressuredUnaccepted)`**！这样同批未发出的 `HydratePinnedThreads([A, B])` 在 `outcome.recovery_commands` 中非空 -> 100% 拦截同批早到的 `[A]`（返回 `DropStale`），批末 `HydratePinnedThreads([A, B])` 正常发出！
  2. **部分覆盖渐进扣减 + 1 次有界补查剩余缺项（既不漏 `B`，也不因归档缺项死等）**：
     - 在 `RecoveryCoordinator` 新增 `recovery_hydrate_partial_refetched: bool`（进入 `AwaitingPinnedHydration` 时置 `false`）。
     - 当 `AwaitingPinnedHydration` 收到通过前置检查的 `CoreEvent::PinnedThreadsHydrated { threads }` 时：
       - 从 `self.expected_recovery_hydrate_ids` 中移除本次 `threads` 实际覆盖的 `t.id`；
       - **若 `threads.is_empty()` 或 `self.expected_recovery_hydrate_ids.is_empty()`**：说明所有预期目标均已覆盖（或剩余被查目标在 DB 中均已归档/无活跃记录）-> 标记**水合阶段完成**：
         - 在 `reducer.rs` 中：仅在本次水合阶段**真正完成**时才 `.take()` 消费 `pending_lag_hydrate_reconcile_ticket` 与解除 `*ui.pending_initial_hydration.borrow_mut() = false`（并对此前请求过但本次确认在活跃 DB 中缺席的本地不确定线程调用 `clear_absent_local_thread_interactions` 清锁）！
       - **若 `!threads.is_empty()` 且 `self.expected_recovery_hydrate_ids` 仍有未覆盖项 `uncovered`（例如预期 `{A, B}`，只来了委派单线程 `[A]`）**：
         - **若 `!self.recovery_hydrate_partial_refetched`**：
           1) 标记本次为**部分恢复水合（`partial_recovery_hydrate = true`）**：`Accept` 该事件更新 `A` 的摘要，在 `reducer.rs` 中**仅借阅（不 `.take()`！）`pending_lag_hydrate_reconcile_ticket` 对本次已到的 `[A]` 对账**，且**保持 `*ui.pending_initial_hydration.borrow() == true`（绝不提前裁剪 `B` 的标签！）**；
           2) 在 `pump.rs` 的 `InBandRecoveryAdvance::PinnedHydrated` 中：**不结束 `AwaitingPinnedHydration` 阶段**！置 `self.recovery.recovery_hydrate_partial_refetched = true`，重置阶段超时，针对剩余未覆盖的 `uncovered`（如 `[B]`）补发 **1 次定向 `RecoveryCommand { generation, target: RecoveryTarget::PinnedHydration, command: UiCommand::HydratePinnedThreads { thread_ids: uncovered } }`**！
           3) 紧接着：无论先到达的是原先已在路上的 `[A, B]` 完整回包（命中 `B` 使 `expected_recovery_hydrate_ids` 归零！），还是 `B` 已归档导致补查 `[B]` 返回空集 `threads = []`（命中 `threads.is_empty()`！），亦或第二次仍缺项（`recovery_hydrate_partial_refetched == true` 已达上界，确认缺席项已非活跃），都会立即干净完成 `AwaitingPinnedHydration`、结算 `B` 并推进下一阶段！**既 100% 保住 `B` 的水合与核对，又绝无死等风险！**

### 4. `G04`（`store/mod.rs` + `bridge/{reducer,pump,dispatch}.rs` + `features/cards/tests.rs`）：跨 `Lagged` 保护仍在执行的远端慢写，禁止自动恢复快照提前解锁未决写或放行后继 `Q` 被旧错误误伤
- **根因**：`crates/core` 的 `ResolveRemoteInteraction` 是独立异步网络任务，订阅满载触发 `Lagged` 并不会取消或等待在途远端写 `A`！原 `mark_accepted_interactions_uncertain` 直接清空了 `remote_unsettled_write_counts`，导致恢复期 `RemoteThreadOpened` 先于慢写 `A` 完成时（`pending_interactions` 仍列出 `A`），UI 把缺失计数当 `0`，提前将 `A` 解锁为 `Failed`（开放重复提交相反决定）并把串行排队的 `Q` 递补送入 Core；随后 `A` 的真实迟到无 ID 错误 `Error("ResolveRemoteInteraction(H/T)")` 到达时，将唯一在途的 `Q` 错误打成 `Failed`！
- **精确修复**：
  1. **区分「本地同步命令」与「远端异步网络写」在 `Lagged` 后的对账语义**：
     - 在 `TransientPayloads` 新增 `lag_uncertain_remote_keys: HashSet<SharedInteractionKey>`（以及按 `(host_id, thread_id)` 统计的迟到旧写错误吸收预算 `abandoned_lag_remote_write_errors: HashMap<(String, String), usize>`）：
     - 当 `mark_accepted_interactions_uncertain`（`Lagged`）执行时：**不要盲目把远端在途写当作已结束**！将当时所有 `host_id.is_some()` 的 `accepted_interaction_attempts` 键记入 `lag_uncertain_remote_keys`（并保持 `reconcile_remote_write_counters_for` 感知这些键仍在途/未知）！
     - **自动 `Lagged` 恢复重开快照（携带 `lag_ticket` 的 `RemoteThreadOpened` / `InBandRecoveryAdvance::ActiveThread`）对远端交互的精确行为**：
       - 若快照中 `A` **已经不在 `pending_interactions` 中**：100% 证明 `A` 已在对端成功结算！立即清除 `A` 的交互锁与 `lag_uncertain_remote_keys` 记录，并在 `(H, T)` 无其他在途已受理远端写时安全递补派发 `serialized_remote_interactions[(H, T)]` 中的 `Q`！
       - 若快照中 `A` **仍在 `pending_interactions` 中**：自动恢复快照**无法区分「A 的错误在 Lagged 中丢失」与「A 仍在网络飞行中」**！因此：**自动恢复 `lag_ticket` 绝对不得将 `lag_uncertain_remote_keys` 中仍 pending 的远端交互自动解锁为 `Failed`，也绝对不得递补派发 `serialized_remote_interactions[(H, T)]` 中的 `Q`**！保持 `A` 处于 `InFlight`（`is_interaction_uncertain(&A) == true`，卡片展示结果待核对与手动「刷新核对状态」入口），`Q` 继续安全留在本地串行队列（可随时撤回，0 次发送）！
     - **当慢写 `A` 随后在存活通道上返回真实结果时**：
       - 若返回 `CoreEvent::RemoteInteractionResolved(H, T, A)`：`A` 正常清锁、移出 `lag_uncertain_remote_keys`，**此时自动递补派发 `Q`**！
       - 若返回 `CoreEvent::Error("ResolveRemoteInteraction(H/T)")`：因为 `Q` 尚未送入 Core，`A` 仍是 `(H, T)` 唯一已受理候选 -> **100% 精确将 `A` 解锁为 `Failed(message)`**、移出 `lag_uncertain_remote_keys`，**并在此刻安全递补派发 `Q`（`A` 的错误绝不会命中 `Q`！）**！
     - **手动核对兜底**：若 `A` 的错误确实已在 `Lagged` 中丢失（不再有后续事件），当用户主动点击卡片「刷新核对状态」（`request_manual_interaction_reconcile` 分配显式 `manual_ticket`，在 `TransientPayloads` 记录 `manual_reconcile_tickets: HashSet<u64>`）且返回的最新 `RemoteThreadOpened` 确认 `A` 仍 pending 时：允许凭 `manual_ticket` 将 `A` 解锁为 `Failed`（同时若 `A` 曾属 `lag_uncertain_remote_keys`，给 `abandoned_lag_remote_write_errors[(H, T)] += 1`，万一 `A` 其实超慢并在 `Q` 发出后迟到报错，优先吸收 1 次旧写错误或走暂缓核对，绝不盲杀 `Q`）！
     - 同步更新 `features/cards/tests.rs` 中 `e01_lagged_recovery_active_thread_reload_no_refcell_panic` 子场景 `(c)` 的旧假设断言（自动恢复重开仍 pending 时 `0 panic`、恢复回到 `Idle`、`key_r` 保持安全 `InFlight + uncertain`，收到真实错误或手动刷新核对后才转 `Failed`），并在 `e06` / 新增 `g04` 单测中完整验证 `A` 受理 + `Q` 串行排队 -> `Lagged` -> 重开仍含 `A` -> 延迟 `A` 成功 / `A` 报错两种顺序！

### 5. `G05` + `G06` + `G07` + `H08`（`store/mod.rs` + `bridge/{dispatch,reducer,pump}.rs` + `features/commands/{mod,import_modal,tests}.rs`）：多批次本地会话导入终态归属完备代数
1. **`G05` 修复（逐事件 FIFO 归属队列 + 弹窗 `batch_seq` 严格校验，彻底消除同批多回执互相覆盖）**：
   - 将 `TransientPayloads` 中的单值 `last_import_outcome_attribution: Option<...>` 与 `last_import_error_attribution: Option<...>` **替换为严格按事件顺序入队/出队的 `VecDeque`**：
     - `import_outcome_attributions: VecDeque<ImportOutcomeAttribution>`：`reduce(LocalSessionsImported)` 每次 `push_back` 1 条；`commands/mod.rs` 观察器每次处理 `LocalSessionsImported` `pop_front` 1 条！
     - `import_error_attributions: VecDeque<ImportErrorAttribution>`：`reduce(Error("ImportLocalSessions*"))` 每次 `push_back` 1 条；`commands/mod.rs` 观察器每次处理 `Error("ImportLocalSessions*")` `pop_front` 1 条！
   - 在 `ImportSessionsModalState` 显式记录 `pub active_import_batch_seq: Option<u64>`（提交获 `Accepted` 或 `QueuedBackpressure` 时写入 `Some(r.seq)`，终态失败/撤回/解锁/成功结算时清 `None`）：
     - `commands/mod.rs` 收到 `ImportOutcomeAttribution::ActiveBatch { seq }` 时：**仅当 `imp.importing && imp.active_import_batch_seq == Some(seq)` 时**才消费 `imp.import_origin_target`、置 `imp.importing = false`、关闭弹窗并按该批次来源导航！若 `seq` 不等于当前弹窗的 `active_import_batch_seq`（或已结算），一律走非结算列表更新路径（`apply_late_import_outcome_non_settling`），绝不抢夺另一批次的来源或焦点！
2. **`G06` 修复（严禁任何 Core 回执或错误结算尚在背压队列未送达 Core 的新批次 `B`）**：
   - **因果铁律**：尚在 `pending_import_batches`（`QueuedBackpressure`，未调用 `mark_import_batch_accepted_with_items`！）的批次 `B` 从未进入 Core，**绝对不可能是任何 `LocalSessionsImported` 或 `Error("ImportLocalSessions*")` 的来源**！
   - 在 `store/mod.rs` 提供 `pub fn is_import_batch_queued_unaccepted(&self, batch_seq: u64) -> bool`（检查 `tr.pending_import_batches.contains(&batch_seq)`）；
   - 在 `classify_and_consume_imported_outcome` 与 `classify_and_consume_import_error` 中：候选集仅限 `accepted_import_batches`（已真正进入 Core 的批次）；若命中旧 `marked_uncertain` 批次 `A`（即使此时没有已受理的新批次 `B`，而只有背压排队中的 `B`！），**必须返回 `LateUncertainBatch { seq: A.seq }`（错误侧返回 `LateUncertainError`），绝不能因无活跃已受理批次就退化为 `Unattributed` 去清掉排队中的 `B`**！
   - 且即便 `accepted_import_batches` 为空返回 `Unattributed`，在 `reducer.rs` 与 `commands/mod.rs` 中：**只要当前 `last_import_dispatch_receipt` 或弹窗 `imp.active_import_batch_seq` 对应的是 `is_import_batch_queued_unaccepted(seq) == true` 的未受理排队批次 `B`**，`reducer.rs` **绝不清除 `last_import_dispatch_receipt`**，`commands/mod.rs` **绝不结束 `B` 的 `imp.importing`、绝不取走 `B` 的 `import_origin_target`、绝不关闭弹窗或跳转**——仅静默更新后台已导入会话标记（同时保留 `B` 的排队状态与「撤回排队」按钮；撤回则 `0` 发送，背压解除则 `B` 正常送出 `1` 次并等自己的回执结算）！
3. **`G07` 修复（歧义事件保留全部可能在途候选 + 正向会话键矛盾硬否决，禁止按数量盲猜覆盖键冲突）**：
   - **定律 A（歧义终态不盲删旧候选，改记未归属终态额度 `ambiguous_import_terminal_credits: usize`）**：
     - 当 `accepted_import_batches` 存在多笔批次（如未知 `A(1, {ext-a})` 与活跃 `B(2, {ext-b1, ext-b2})`）且收到无法唯一归属的 `Error("ImportLocalSessions*")` 或无键歧义回执时：**严禁盲目 `pop_front()` 删除 `A`**（因为报错终止的可能是 `B`，而 `A` 仍在后台运行）！
     - 正确做法：将活跃 `B` 也置为 `marked_uncertain = true`（**同时保留 `A` 和 `B` 在 `accepted_import_batches` 中**！），并将 `tr.ambiguous_import_terminal_credits += 1`，返回 `AmbiguousWithActiveBatch { active_seq: B.seq }` 安全解锁弹窗！
     - 每当后续某条 `LocalSessionsImported` 精确匹配并移除了某一具体批次（如 `A`）后：检查当时池中 `marked_uncertain` 批次剩余数量 `uncertain_left`——若 `uncertain_left <= tr.ambiguous_import_terminal_credits`（说明其余未决 `uncertain` 批次如 `B` 已被先前的歧义错误额度完全抵消！），立即清空所有剩余 `marked_uncertain` 批次并将 `ambiguous_import_terminal_credits` 归零（仅保留新受理的 `marked_uncertain == false` 活跃批次 `C`）！
   - **定律 B（正向键/错误 ID/总数矛盾硬否决 Veto，数量绝不推翻键冲突）**：
     - 在 `classify_and_consume_imported_outcome` 匹配任何批次 `X`（尤其是判定能否归属给当前活跃批次 `C`）前，先计算 **`is_batch_compatible(X, outcome)`**：
       1) 若 `!outcome_keys.is_empty()` 且存在任意 `k ∈ outcome_keys` **不在 `X.session_keys` 中**（例如 `outcome` 导入了 `ext-a`，而 `C` 请求的是 `ext-c`）-> **`X` 硬否决（`false`）**！
       2) 若 `!outcome_err_ids.is_empty()` 且存在任意 `eid ∈ outcome_err_ids` **不在 `X.external_ids` 中** -> **`X` 硬否决（`false`）**！
       3) 若 `X.item_count > 0 && outcome_total > 0 && outcome_total != X.item_count` -> **`X` 硬否决（`false`）**！
     - 任何被硬否决的批次**绝对禁止在任何层级（包括 `item_count` 层级！）被匹配选中**！
     - 若当前活跃批次 `C` 被硬否决（例如 `A(1, {ext-a})` 的回执到达，与 `C(1, {ext-c})` 键矛盾！）：**100% 证明该回执不属于 `C`** -> 若兼容集中命中了某个 `marked_uncertain` 旧批次则移除该旧批次，否则消费 1 个 `ambiguous_import_terminal_credits`（若无则仅做后台更新），统一返回 **`LateUncertainBatch`**——**`C` 的锁、来源、弹窗与后续结算不受丝毫干扰**！
     - 若 `C` 与至少一个 `marked_uncertain` 旧批次**同时兼容且无法唯一区分**（例如旧 `A` 与新 `C` 勾选了完全相同的会话且均返回 0 键纯重复）：才走 `AmbiguousWithActiveBatch`（将 `C` 标 `marked_uncertain`、`credits += 1`、安全解锁弹窗允许退出且不乱跳焦点）。

### 6. 顺手收口 5 项极简关联 P2（`H08`~`H12`）与 4 项测试锁校准
- **`H08`**：`PumpDriver::handle_event_channel_closed` 置 `dirty.overlay = true; dirty.transient = true`；在 `features/commands/mod.rs` 的 `sync_overlay_transitions`（或 `transient` effect）中，若 `*ui.event_channel_closed.borrow()` 为 `true` 且 `imp.scanning == true`，立即将 `imp.scanning = false` 并置 `imp.error_message = Some("事件通道已关闭，本地会话扫描已中断".to_owned())`！
- **`H09`**：`store/mod.rs::fail_all_accepted_interactions_on_channel_closed` 先读取 `let kind = tr.shared_interaction_kinds.remove(&key)`，对 `Some(SharedInteractionKind::Question)` 写入 `"事件订阅通道已关闭，已受理问答提交结果未知，请重连核对后再操作"`，其余保持审批/交互文案！
- **`H10`**：`PageCoordinatorState::invalidated_generations` 超 256 条时淘汰同 `(consumer, direction)` 最小旧代次；`prune_remote_aux_maps` 在非活动目标淘汰后若仍 `> 32` 则淘汰任意最早键确保硬上限 `<= 32`！
- **`H11`**：`bridge/dispatch.rs::request_manual_interaction_reconcile` 在切换 `latest_selection` 到非当前远端会话时，同步调用 `invalidate_page_consumer_and_pump(ui, PageConsumer::Transcript)` 作废旧本地 Transcript 分页！
- **`H12`**：`store/mod.rs::record_accepted_remote_reconcile_open` 在 `skip_prior_opens == 0` 时合并保留最新最大 `ticket`（避免 Core 取消前次打开流留下旧票堆积），且 `reconcile_remote_thread_interactions_with_pending` 在 `tracked.is_empty()` 时顺手清理该 `(host_id, thread_id)` 的 `deferred_wire_reconcile_snapshots` 与已无待核对项的 `accepted_remote_reconcile_opens`！
- **测试锁校准（`AUDIT_REPORT_R5.md` §七）**：为 `features/commands/tests.rs` 的 `f11_*`、`features/message_extras/tests.rs` 的 `wo213l_e03_and_f07_*`、以及 `features/workspace/tests.rs` 的 `wo213l_f06_*` 与 `wo213l_f09_*`（及本单全部新增 `PumpDriver` 测试）统一补上 `LocalPrefsTestGuard`（持有 `crate::theme::preferences::test_preferences_lock()` 并在 `Drop` 恢复），实现 100% 显式持锁！

---

## 必须新增的端到端高强度回归单测

1. **`G01` 同批确认读取消测试**（`bridge/pump.rs`）：
   - 远端 `H/T` 有 `abandoned = 1`，`P(before=50)` 在途、`Q(before=40)` 在 `remote_queued_pages` 排队 → **单次 `drv.process_frames` 同批送入 `[Error("LoadRemoteTranscriptPage(H/T)"), RemoteThreadResynced(P 成功 40..49)]`**，并按真实泵出口对 `out.commands` 逐条调 `dispatch_core_command` → 断言 **`out.commands` 只含 `Q(before=40)`（发送计数仅 +1，绝不多发 `P` 的确认读！）**，`P` 恰好 1 次 `Landed` → 紧接着送入 1 次 `Error("LoadRemoteTranscriptPage(H/T)")` 验证 `Q` 干净 `Failed`（或送 `Q` 真页干净 `Landed`），并覆盖「同批旧错误 + `P` 真错误」与「同批旧错误 + `RemoteThreadClosed`」！
2. **`G02` 同批隔离错误不杀新续页跨模块联调测试**（`features/message_extras/tests.rs`，真实挂载 `207 + 208 + 210 + PromptRail + PumpDriver`）：
   - `H/T` 有 `abandoned = 1`，`P1(before=40)` 在途（目标消息在更早的 `seq=15`，`P1` 将返回 `20..39, has_more=true` 仍缺目标！）→ **单次 `drv.process_frames` 同批送入 `[Error("LoadRemoteTranscriptPage(H/T)"), RemoteThreadResynced(P1: 20..39, has_more=true)]`** → 断言：旧错误**发出 0 次失败续验、不取消 207 定位、不清 PromptRail `LoadingTarget`**，`P1` 的 `Landed` 正常驱动 210 分页预算推进 **恰好 1 次**并发起下一页 `P2(before=20)` → 再送入 `P2(10..19, 含目标)` → 断言 210 恰好续验 **1 次**、208 恰好发送 **1 次**、207 与 Rail 同时收尾！
3. **`G03` 恢复水合部分覆盖防漏目标测试**（`features/cards/tests.rs`）：
   - `A`（固定/标签中的委派子线程）与 `B`（非首屏、非当前活动线程、带已受理不确定本地审批的线程）同属恢复水合目标：
     - 子场景 1（**派发前同批**）：单次 `process_frames` 同批送入 `[InitialStateLoaded(首屏不含 B), PinnedThreadsHydrated([A])]` → 断言 `[A]` 未截断 `AwaitingPinnedHydration`、`HydratePinnedThreads([A, B])` 仍在批末正常派发、随后 `[A, B]`（`B` 仍 pending）到达将 `B` 精确解锁为 `Failed` 且 `B` 的标签未被误裁！
     - 子场景 2（**受理后部分摘要先到 + 归档缺项收尾**）：`HydratePinnedThreads([A, B])` 已受理后，单线程委派摘要 `[A]` 先到 → 断言仍保持等待 `B`（或触发 1 次 `[B]` 补查），分别验证 `[A, B]` 随后到达解锁 `B` 以及 `B` 已归档返回 `[]` 时清锁正常进入 `Idle`（绝不死等）！
4. **`G04` 跨 `Lagged` 远端慢写保护测试**（`features/cards/tests.rs`）：
   - 真实 `handle_intent` 串行入口：同一远端 `H/T` 提交审批 `A`（已受理在途）与问答 `Q`（本地串行排队）→ 发生 `Lagged` + `InitialStateLoaded` + `RemoteThreadOpened`（此时 `A` 仍在网络执行中，快照仍列出 `A` 和 `Q`）→ 断言 **`A` 保持 `InFlight + uncertain` 不被提前解锁为 `Failed`、`Q` 仍留在串行队列（发送次数为 0）**：
     - 分支 1：随后 `A` 慢写成功返回 `RemoteInteractionResolved(A)` → `A` 清锁且 `Q` 自动递补发出（发送 +1）；
     - 分支 2：随后 `A` 慢写失败返回无 ID `Error("ResolveRemoteInteraction(H/T)")` → **仅 `A` 解锁为 `Failed`**，紧接着 `Q` 自动递补发出（发送 +1，且 `Q` 保持 `InFlight` 绝不被 `A` 的错误误伤）！
5. **`G05` + `G06` + `G07` + `H08` 导入多批次完备测试**（`features/commands/tests.rs`）：
   - `G05`：`A(ext-a)` 未知、`B(ext-b)` 已受理且用户停在 `B` 来源页 → **单次 `process_frames` 同批**分别按 `[A成功, B成功]` 与 `[B成功, A成功]`（及混入错误）喂入 → 断言只有 `B` 正常结算 1 次、弹窗关闭并**精确跳转到 `B` 的首条会话**（绝不跳 `A`）！
   - `G06`：`A(ext-a)` 未知、`B(ext-b)` 首次发送遇 `Backpressure`（排队未受理）→ 送入 `A` 的 `LocalSessionsImported(ext-a)`（及 `Error("ImportLocalSessions")` 分支）→ 断言 `A` 只更新列表，`B` **保持 `importing == true`、来源完好、可撤回**；分别验证撤回 `B` 后发送次数为 `0`、不撤回待背压解除后 `B` 恰好发送 `1` 次并结算！
   - `G07`：完整复现审计三批序列 **`A(1项: ext-a)` 未知 → `B(2项: ext-b1, ext-b2)` 受理后返回 `Error("ImportLocalSessions")` 解锁 → `C(1项: ext-c)` 受理 → `A(1项: ext-a)` 迟到成功到达 → `C(1项: ext-c)` 真成功到达** → 断言 `A` 成功到达时**绝不把 `C` 误认结算或跳到 `A`**，`C` 真成功到达时才精确结算 1 次并跳到 `C`！
   - `H08`：扫描在途（`imp.scanning == true`）时调用 `handle_event_channel_closed` → 同步后断言 `imp.scanning == false` 且中断提示可见！

## 交付检查清单
1. 对本单修改的全部 `.rs` 文件运行 `rustfmt --edition 2024 --check`，确认退出码 `0`；
2. 检查 `git diff --name-only 5e69f552b3ca39503d280ac9663b10867e81b292..HEAD` 严格仅含 11 项白名单路径，`git diff --check` 无输出，`git status --short` 干净；
3. **严禁运行任何 `cargo` / `rustc` 命令**；
4. 提交至 `wo/213m-wave2b-r5-batch-closure` 并回报精确 `HEAD SHA`、改动文件清单与 `G01`~`G07` + `H08`~`H12` 逐项证据。
