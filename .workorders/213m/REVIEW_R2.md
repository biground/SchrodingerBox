REVIEW 213m 505028b44dfd3ec3afb54db106b4e1f4b3b3dfd9 approve_with_notes

P0: 0, P1: 0, P2: 2

# 213m `F-Wave2B R5` 批次闭环独立审查报告（Round 2，R-213m）

- 被审工作树：`D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__213m-wave2b-r5-batch-closure`
- 分支与提交：`wo/213m-wave2b-r5-batch-closure` @ `505028b44dfd3ec3afb54db106b4e1f4b3b3dfd9`（返修提交 `8e5eb96` + 纯测试类型修正 `505028b`）
- 返修增量区间：`745f618e1f9c3ca73645b128257c0a0f72b2ddc7..505028b44dfd3ec3afb54db106b4e1f4b3b3dfd9`
- 完整区间：`5e69f552b3ca39503d280ac9663b10867e81b292..505028b44dfd3ec3afb54db106b4e1f4b3b3dfd9`
- 审查方式：仅只读 `git` / `rg` / 文件读取；**未执行任何 `cargo` / `rustc` 命令**；**未修改任何业务或测试源码**（唯一写入为 `.workorders/213m/REVIEW_R2.md`）。
- 主监督 S 串行实证：11/11 白名单文件 `rustfmt --edition 2024 --check` 退出 0；`cargo check -p workbench-app-nsh --bins --tests --locked` 0 告警；连续 3/3 轮 `cargo test -p workbench-app-nsh --locked` 369 passed / 0 failed（本轮返修新增断言合入既有测试函数，故用例总数维持 369；本审未重跑构建测试）。

---

## 一、R1 阻塞项与 P2 修复逐项复核

### P1-1（已根治）+ P2-3（已根治）：分页待派槽缺失的静默跳过与三层精确剪枝

| 核查点 | 结论与证据 |
| --- | --- |
| 发送守卫零假断连 | `bridge/dispatch.rs:1708-1728`：`dispatch_core_command_with_tracking` 在无待派槽时返回 `Ok(SendDisposition::Coalesced)`（`:1726`），不再返回 `Err(Disconnected)`；该早退发生在 `try_send` 与 `Err(Disconnected)` 全局清理分支（`:1882-1907`）之前，0 发送、零 `transport_disconnected`/读清理/导入审批失败/恢复中止副作用。 |
| `effects` 批内统一剪枝（含普通分页） | `bridge/reducer.rs:4409-4435` `prune_remote_page_effects(ui, effects)` 以 `ui.page_coordinator` 实况槽位为准，同时保留/剪除两类 effect：消歧确认 `DispatchRemoteDisambiguationConfirm` 精确核对 `(host, thread, direction, generation)` 的 `has_remote_disambiguating_pending`（`:4412-4418`）；普通 `DispatchCommand(LoadRemoteTranscriptPage)` 核对 `(host, thread, dir, cursor)` 的 `has_remote_pending_slot`（`:4419-4431`，cursor 方向由 `remote_page_direction_and_cursor` 换算，该函数公开见 `dispatch.rs:340`）。所有排空/结算调用点均已切换：`reducer.rs:589,664,2206,2318,2776,3141,3209,4340,5077`，覆盖 `ThreadSelected`、`ThreadNewSelected(本地创建落地)`、主机吊销、**`PairedPeerRemoved`（`:2318`，即 R1 P2-3 漏点）**、`RemoteThreadOpened`、`RemoteThreadResynced` 消歧结算、`RemoteThreadClosed`、远端分页错误隔离、`reconcile_authoritative_paired_peers`。`reset_in_flight_reads_on_lagged`（`pump.rs:1711-1722`）仍同时剪除两类 effect/命令。 |
| 泵出口二次复核（普通 + 消歧） | `bridge/pump.rs:680-704`：`EffectRequest::DispatchCommand(cmd)` 若为 `LoadRemoteTranscriptPage`，先查 `has_remote_pending_slot`，缺失则直接丢弃不入 `outcome.commands`；`DispatchRemoteDisambiguationConfirm` 继续以 `has_remote_disambiguating_pending` 精确复核（`:705-722`）。 |
| 立即应用路径二次复核 | `bridge/reducer.rs:5453-5473` `apply_ui_effect_immediate` 对普通 `DispatchCommand(LoadRemoteTranscriptPage)` 同样先查 `has_remote_pending_slot`；确认读分支 `:5474-5487` 使用 `has_remote_disambiguating_pending`。 |
| 重试路径 | `retry_backpressured_with` 在 `dispatch.rs:2040-2065` 仍对已隔离条目原子移出并按目标排队，对无待派槽条目 `continue` 静默丢弃（`0` 发送），未受影响。 |
| 新回归测试 | `bridge/pump.rs:6133-6292`（`g01_and_h10_...` 第 4 部分，Sub-case D/E）同批构造 `[RemoteThreadResynced(P 成功递补队列中 Q), ThreadSelected(本地)]` 与 `[..., RemoteThreadClosed]` 两种顺序，断言 `out.commands` 无任何 `LoadRemoteTranscriptPage`、队列中预置审批锁保持 `InFlight`、直接陈旧派发 Q 返回 `Ok(Coalesced)`、发送计数 0、`transport_disconnected == false`、无 `后台核心已断开` Toast；测试内 `.expect("acquire keep lock")` 位于 `#[cfg(test)] mod wave2b_r2_tests`（`pump.rs:3028-3029`）内。原 G01 子场景 A/B/C（同批旧错误+P 成功/第 2 次错误/关闭视图/重试守卫/H10 上限）继续保留。 |
| 结论 | R1 `P1-1` 与 `P2-3` 均已根治，未发现新回归。 |

### P1-2（已根治）：`requested_recovery_hydrate_ids` 与 E04 协同，page0 活跃目标 + 归档缺项不再误丢

| 核查点 | 结论与证据 |
| --- | --- |
| 全量请求集合保留 | `bridge/recovery.rs:321-325,372` 新增 `requested_recovery_hydrate_ids`；`on_initial_state_loaded` 在 `:1352` 与 `expected` 同步写入全量 `hydrate_ids`（含随后被 `mark_initial_page0_covered` 从 expected 移除的 page0 成员）；`add_expected_recovery_hydrate_ids`（`:599-608`）同时并入 `requested`（覆盖 `missing_uncertain_locals`）；部分补查分支在 `:1385-1391` 将 `requested` 收窄为剩余未覆盖集合（`expected.clone()`），使后续无关旧回包重新可判 `DropStale`；`begin_resync`/无 hydrate 分支/`on_pinned_threads_hydrated` 完成分支/`finish_recovery` 均在 `:1301,1367,1402-1403,1627` 清理 `requested`，无跨阶段残留。 |
| E04 零交集守卫协同 | `bridge/recovery.rs:978-991`：仅当 `threads` 非空且既不命中 `requested_recovery_hydrate_ids` 也不命中 `expected_recovery_hydrate_ids` 时才 `DropStale`。P1-2 复现序列中 `prefs={A,B}`、page0 含 `A`、`expected` 扣除 `A` 后为 `{B}`、`requested={A,B}`，Core 过滤归档 `B` 返回 `[A]` 时命中 `requested` → 不再误丢 → 进入 G03 渐进块 `:1018-1041` 产生 1 次有界 `[B]` 补查；补查 `[]` 时 `threads.is_empty()` 走缺席收尾 → `Accept` → `on_pinned_threads_hydrated` 清 `expected/requested` 并推进下一阶段，零超时。 |
| 幽灵缓存/锁/标签收口 | 补查 `[]` 完成帧：`reducer.rs:356-440` 因 `!is_partial_recovery && !recovery_absent_ids.is_empty()` 驱逐 `model.threads` 中确认缺席项、`clear_absent_local_thread_interactions(&recovery_absent_ids)` 清锁、`.take()` 消费 lag ticket、置 `pending_initial_hydration=false` 并执行 `session_tabs.reconcile_with_store` 校准标签；下一阶段正常推进至 `Idle`。 |
| 新回归测试 | `features/cards/tests.rs:4743-4848`（`g03` 子场景 2c）：`prefs={A,B}`、page0 直接含活跃 `A`、`B` 归档且持有已受理 uncertain 本地审批锁；首帧 `HydratePinnedThreads([A,B])` 返回 `[A]` 断言 `hyd_d3.recovery_commands.len()==1` 且发出 `[B]` 补查（`:4795-4810`），补查 `[]` 后断言 `RecoveryStage::Idle`（零超时）、`pending_initial_hydration == false`、`key_b` 锁清除、`local:thr-g03-b` 过期标签被裁剪（`:4826-4847`）。该用例头仍持有 `LocalPrefsTestGuard`（`:4437-4438`）。 |
| 结论 | R1 `P1-2` 已根治；主场景 `[A]` 部分回复、`[B]` 补查、`[]` 归档完成与空集合边界均逻辑自洽，未发现新回归。 |

### P2-1（已根治）：Law B3 恢复严格计数硬否决

- `store/mod.rs:5629-5632`：`if batch.item_count > 0 && outcome_total > 0 && outcome_total != batch.item_count { return false; }`，删除原“无 uncertain 且有键时仅 `>` 否决”的放宽分支，所有情况统一严格 `!=`，`has_uncertain_batches` 冗余变量一并移除。
- 既有 `g07`（`features/commands/tests.rs:3505` 起 Part 3）三批序列继续覆盖键否决与精确数量匹配；同时 `features/commands/tests.rs:3349-3355` 的 `e07` 测试修正为提交 B 前先清空 `selected_keys` 再选择 `ext-b`，使伪造的 B 回执总数（1）与 B 实际批次项数（1）一致；该修正是对测试构造不一致的校正，不是对生产分类器的迁就（若 B 真勾选两项，Core 回执按 `imported+skipped+failed` 必然为 2）。

### P2-2（已根治）：`ActiveBatch | Unattributed` 终态分支补齐排队 receipt 守卫

- `reducer.rs:3620-3623` 的 `Unattributed if receipt_is_queued_unaccepted` guard 分支保持在前；`AmbiguousWithActiveBatch` 分支（`:3627-3629`）与合并后的 `ActiveBatch | Unattributed` 分支（`:3635-3640`）均以 `if !receipt_is_queued_unaccepted` 保护 `tr.last_import_dispatch_receipt`，排队未受理批次 `B` 的派发回执不再可能被旧 `ActiveBatch` 成功回执清空；其余 in-flight/uncertain 清理不影响排队 B 的 modal 锁与 `pending_backpressure` 撤回入口（`commands/mod.rs:534-537,643-647,716-759` 仍在）。

### P2-4（已根治）：手动核对票据前置校验 + 合并保留手动权限

- `dispatch.rs:511-524`：`request_manual_interaction_reconcile` 将 `!has_live_command_transport(ui)` 与远端 `is_remote_host_valid_for_open` 校验前移到 `next_reconcile_ticket/record_manual_reconcile_ticket` 之前，无效主机/无传输时不再产生孤儿手动票据。
- `store/mod.rs:4070-4091`（`preserve_remote_reconcile_open_ticket` 队首 `skip==0` 合并）与 `store/mod.rs:4385-4405`（`record_accepted_remote_reconcile_open` 队尾 `skip==0` 合并）：合并 `old_ticket` 与新 `ticket` 为 `max`，并检查任一旧/新 ticket 是否在 `manual_reconcile_tickets` 中，命中则将 `merged_ticket` 重新登记为手动票据。手动刷新后紧接自动恢复 `OpenRemoteThread(skip=0)` 的票据覆盖不再降级手动解锁权限；R1 `H12` 的合并与空 tracked 清理逻辑保持。

---

## 二、白名单、受保护契约与工程红线复核

| 项目 | 结论与证据 |
| --- | --- |
| 完整区间白名单（11 路径） | `git diff --name-only 5e69f552..505028b` 仍严格为 11 项白名单路径（`bridge/{dispatch,pump,recovery,reducer}.rs`、`features/cards/tests.rs`、`features/commands/{mod,import_modal,tests}.rs`、`features/message_extras/tests.rs`、`features/workspace/tests.rs`、`store/mod.rs`），零越界；返修增量仅触及 7 个已授权文件。 |
| 6 个受保护结构/枚举 | `contracts/**`、`bridge/mod.rs`、`crates/core/**` 在完整区间零差异；`ActivePageRequest`（`store/mod.rs:301`）、`BackpressuredCommand`（`store/mod.rs:2916`）、`ReadTrackMeta`（`store/mod.rs:1865`）字段/变体零改动（返修增量对 `store/mod.rs` 的 hunk 仅在 `TransientPayloads` 方法、`reconcile` 合并逻辑与导入分类器）。 |
| 生产禁用调用 | 对返修增量与完整区间全部 7 个生产文件新增行复查 `.unwrap()/.expect(/panic!/todo!/unimplemented!/unreachable!()`：**生产代码 0 命中**；增量唯一 `.expect("acquire keep lock")` 位于 `pump.rs:6133+` 的 `#[cfg(test)] mod wave2b_r2_tests`（`pump.rs:3028-3029`）内。 |
| UI 字号 | 完整区间新增生产行无字体/字号/像素设置，无 `< 15px` 新增样式。 |
| `RefCell` 安全 | 新增/修改代码逐处复核：`pump.rs:683-700`、`reducer.rs:5453-5473` 的 `page_coordinator.borrow()` 仅用于计算布尔 `allow` 后即释放；`reducer.rs:4409-4435` `prune_remote_page_effects` 借用 `coord` 期间仅操作 `effects` 向量不回调 `ui`；`store/mod.rs:4070-4091,4385-4405` 先在块内完成队列 `entry` 借用再释放后操作 `tr.manual_reconcile_tickets`；`recovery.rs` 无 `RefCell`；`dispatch.rs:511-524` 校验函数无嵌套可变借用。未发现动态重借 panic 路径。 |
| 格式/工作树 | `git diff --check 745f618..505028b` 退出 0；被审工作树 `git status --short` 干净；`HEAD == 505028b44dfd3ec3afb54db106b4e1f4b3b3dfd9`。 |
| 期外边界 | `H01`~`H07`/`H13`、`214`~`216` 设置与平台切片、`217` 全量回归压测仍按 R1 期外豁免，不计入本单裁决。 |

---

## 三、P2 Notes（低频残余观察，不阻断放行）

1. **P2-R1 · 手动票据合并在乱序/发送失败边角仍可能留下无害孤儿标记**：`store/mod.rs:4085-4091,4399-4405` 中当新传入 `ticket` 本身是手动票且小于旧票（`merged_t == old_t`）时，`contains(&ticket)` 为真但未 `remove(&ticket)`，合并后集合会同时保留 `merged_t` 与原 `ticket`；另 `dispatch.rs:523-524` 的 `record_manual_reconcile_ticket` 仍在实际 `dispatch_solicited_interaction_reconcile` 之前执行，若前置校验通过后 `try_send` 仍返回 `Disconnected`（竞态）会留下 1 个未消费票据。两者均有 64 上限（`store/mod.rs:4095-4103`）且不改变手动解锁权限，属低频边角。
2. **P2-R2 · 两处 P2 修复缺直接针对性用例**：`P2-2`（历史 `ActiveBatch` 成功事件与新排队未受理 B 的 `last_import_dispatch_receipt` 共存）与 `P2-4`（手动票据与较新非手动 `skip=0` 票据合并后仍保留手动权限）目前仅由代码审查确认，现有测试未构造这两种交错（`cards/tests.rs` 只覆盖连续两次手动刷新合并，此时两者均为手动票）。建议后续补 2 条最小单测固化语义。

---

## 四、结论

- **裁决：`approve_with_notes`**。
- **计数：`P0: 0, P1: 0, P2: 2`**（均为上述非阻断残余观察/测试建议）。
- R1 检出的 **2 项 P1（`P1-1`、`P1-2`）与 4 项 P2（`P2-1`~`P2-4`）均已 100% 闭环**，且新增回归断言覆盖了同批普通后继 `Q` + `ThreadSelected`/`RemoteThreadClosed` 假断连防护与“page0 含 A + 归档 B 返回 `[A]` → `[B]` 补查 → `[]` 零超时收尾”关键路径；白名单、受保护契约与工程红线全部保持合规，未发现新的 P0/P1 回归。期外切片维持豁免，可放行进入后续集成/压测阶段。
