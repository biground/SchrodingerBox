REVIEW 213o 233bac6121e28adcc4410f5af83760fad975b775 approve_with_notes
P0: 0 / P1: 0 / P2: 3

# R-213o Round 2 · 增量 + 全量闭环复审报告

**审查标的**：工单 `213o`（`F-Wave2B` R7 最后 4 项二阶组合 P1 `K01`~`K04` 与 `L09`~`L14` 终极收官闭环）
**被审工作树**：`D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__213o-wave2b-r7-final-closure`（分支 `wo/213o-wave2b-r7-final-closure`）
**Base SHA**：`44054bb01c7a9909808180558d26dad771061c5f`
**Round 1 终点**：`fbd2d3ff483bf06840a8a0e15f11fd84c5564b05`
**Target HEAD SHA（R2）**：`233bac6121e28adcc4410f5af83760fad975b775`
**裁决**：**`approve_with_notes`**（R1 三项重点 P2（P2-2/P2-4/P2-5/P2-6）全部闭合；跨阶段 `Solicited` + `Recovery` 全局 Core FIFO 水合守恒经逐帧推演成立；无 P0/P1，留 3 条低频 P2 观察项）

---

## 一、核验方法与硬约束自查

| 项 | 结果 |
| --- | --- |
| 只读被审工作树 | 是。未修改 `wo__213o-wave2b-r7-final-closure` 内任何文件；仅写入本报告 |
| 禁用 `cargo` / `rustc` | 是。全程仅用 `git` / `rg` / 文件读取 + 逐帧代数推演 |
| 交互式提问 / 子代理 | 未调用 |
| 提交结构 | `git log fbd2d3ff..233bac61` 仅 1 个提交：`wo(213o): harden cross-stage hydrate FIFO conservation and close R1 P2-4/P2-5/P2-6` |
| 增量规模 | 4 文件，+927 / −89（`bridge/recovery.rs` 515、`features/cards/tests.rs` 451、`features/message_extras/tests.rs` 46、`features/cards/mod.rs` 4） |
| 工作树状态 | `git status --short` 空；`git diff --check 44054bb0..233bac61` 退出码 `0` |
| 主监督 S 串行实证（采信） | 9/9 份 `.rs` `rustfmt --edition 2024 --check` 退出 0；`cargo check -p workbench-app-nsh --bins --tests --locked` 0 告警；连续 3/3 轮 `cargo test -p workbench-app-nsh --locked` 均 `375 passed; 0 failed`（新增用例均为既有 3 个 `#[test]` 内新增子场景，测试函数计数不变，与 375 相符） |

---

## 二、白名单与红线（全量 + 增量）

`git diff --name-only 44054bb0..233bac61` 实测严格仍为 `DISPATCH.md` 规定的 9 条路径（`store/mod.rs`、`bridge/{dispatch,pump,recovery,reducer}.rs`、`features/cards/{mod,tests}.rs`、`features/message_extras/tests.rs`、`features/transcript/tests.rs`）；增量仅触及其中 4 条，**零越界**。

- `crates/core/**`、`contracts/**`、`bridge/mod.rs` **零修改**。
- 6 个受保护结构/枚举（`ActivePageRequest`、`BackpressuredCommand`、`ReadTrackMeta`、`PageConsumer`、`UiIntent`、`PageOutcomeNotice`）全量区间零字段/变体增删（本轮增量未触碰 `store/mod.rs` 与 `bridge/mod.rs`）。
- 生产代码禁用调用：对 6 份生产文件**全量区间**（`44054bb0..233bac61`）新增行检索 `.unwrap(` / `.expect(` / `panic!` / `todo!` / `unimplemented!` / `unreachable!`：**全部 0 命中**。
- `RefCell` 借用：本轮增量仅改 `bridge/recovery.rs`（`RecoveryCoordinator` 纯数据结构，无 `RefCell`）与 `features/cards/mod.rs`（仅加 `#[cfg(test)]` 属性 + 文档注释），**未引入任何新的动态借用路径**。
- 测试专用辅助：`push_accepted_recovery_hydrate_batch_for_test` 与 `pending_solicited_hydrate_counts_for_test` 均带 `#[cfg(test)]`，不进入生产二进制。

---

## 三、重点核查项 1：跨阶段 `Solicited` + `Recovery` 全局 Core FIFO 水合队列守恒

### 3.1 `after_initial_cmd` 语义与受理时刻判定（`recovery.rs:246-254, 628-641`）

```rust
let after_initial_cmd = !matches!(self.stage, RecoveryStage::AwaitingInitialState { .. })
    || matches!(self.stage_command_state, StageCommandState::Accepted { .. });
```

- `Idle` / `AwaitingPinnedHydration` / `AwaitingActiveThreadReload` → `true`；
- `AwaitingInitialState` + `LoadInitialState` 已受理（`Accepted`）→ `true`（Core 先执行 `LoadInitialState`，该 hydrate 的回执必在 `InitialStateLoaded` 之后）；
- `AwaitingInitialState` + `PendingDispatch` / `BackpressuredUnaccepted` → `false`（Core 先执行该 hydrate，回执必在 `InitialStateLoaded` 之前）。

**核验 Core 侧同步性**：`K/command/dispatch.rs:1645-1649` 确认 `UiCommand::HydratePinnedThreads` 在 Core 单命令循环内**同步**返回 `Some(CoreEvent::PinnedThreadsHydrated { threads })`，与 `LoadInitialState` 共享同一有序事件流，故上述二分判定与 Core 实际执行顺序严格一致。

同时 `arm_accepted_idle_hydrate_permit` 现在**无条件**入队（不再 `if is_recovering()`），这正是 R1 P2-2 的根因修复：`Idle` 期受理的 solicited 批也被追踪。

### 3.2 队列 1:1 同步不变量（全生命周期穷举）

`accepted_in_flight_hydrate_batches` 中 `Solicited` 条目与 `solicited_idle_hydrate_permits` / `_tickets` 的所有增删点逐一核对（共 20 处，全部成对）：

| 站点 | 行号 | 同步动作 |
| --- | --- | --- |
| `arm_accepted_idle_hydrate_permit` | 628-641 | accepted `push_back(Solicited)` + permits `push_back` ✓ |
| `clear_solicited_idle_hydrate_tickets` | 855-862 | tickets/permits `clear()` + accepted `retain(!Solicited)` ✓ |
| `begin_resync_at` | 2011/2015 | 上法 + accepted `clear()` ✓ |
| `handle_event_channel_closed`（断连，`pump.rs:300`） | — | 调 `clear_solicited_idle_hydrate_tickets` ✓ |
| `on_recovery_failure`（`CoreDisconnected`） | 2374 | 同上 ✓ |
| `reclaim_front_solicited_idle_hydrate_permit` | 717-730 | permits 弹出→同步移除对应 ticket + `sync_solicited_in_flight_after_idle_consume`；无 permit 时 tickets 弹出→同步 accepted ✓ |
| `reclaim_front_in_flight_solicited_hydrate_if_front` | 733-745 | accepted `pop_front(Solicited)` → `remove_solicited_ticket_from_idle_queues` ✓ |
| `Idle` 空回执 | 1064-1080 | permits 弹出 → 移除 ticket + `sync(..., None)` ✓ |
| `Idle` 非空命中 | 1109-1132 | `is_empty` → 移除 permit/ticket + `sync(None)`；否则 `sync(Some(covered))` 修剪（空则移除） ✓ |
| `Idle` 仅 ticket 回退 | 1142-1146 | tickets 弹出 → `sync(None)` ✓ |
| `AwaitingInitialState` 空回执 | 1245-1253 | 仅当队首为 `after_initial_cmd: false` 才 `pop_front` + 清 idle 队列 ✓ |
| `AwaitingInitialState` 非空 | 1255-1308 | 仅匹配 `after_initial_cmd: false`；`is_empty` → 移除 accepted + 清 idle；否则修剪 permit（空则清） ✓ |
| `AwaitingActiveThreadReload` 空 / 非空 | 1325-1403 | 与上同构，并置 `last_accepted_hydrate_reconcile_ticket` / `last_matched_hydrate_permit` ✓ |
| `AwaitingPinnedHydration` 早期 Solicited 空 | 1440-1456 | `pop_front(Solicited)` → `remove_solicited_ticket_from_idle_queues` ✓ |
| `AwaitingPinnedHydration` 早期 Solicited 非空 | 1458-1516 | 与上同构（`intersects_solicited && !intersects_recovery_early` 守卫） ✓ |
| `AwaitingPinnedHydration` 主空回执 | 1574-1588 | `pop_front(Solicited)` → 清 idle 队列 ✓ |
| `AwaitingPinnedHydration` 主非空 sync | 1625-1678 | `is_empty` → 移除 accepted + 清 idle；否则修剪 permit（空则清） ✓ |
| `on_initial_state_loaded` | 2062-2090 | 收集 `after_initial_cmd == false` 的 ticket 并从 idle 队列清除；accepted `retain(after_initial_cmd: true)` ✓ |
| `on_pinned_threads_hydrated` 尾部 | 2177-2180 | accepted `retain(Solicited)`（保留，两侧同步保留） ✓ |
| `finish_recovery` | 2406-2409 | 同上 ✓ |

结论：**不存在单侧泄漏**（既无 permit 残留而无 accepted 条目，也无 accepted 条目而无 permit）。

### 3.3 重点子场景 A：`AwaitingInitialState` 已受理 `LoadInitialState` 后的 `Solicited(Z_archived)`

逐帧推演（对应 `cards/tests.rs` 子场景 1c）：

1. `Lagged` → `begin_resync_at` → stage `AwaitingInitialState`，`stage_command_state` 在 `LoadInitialState` 被 Core 受理后为 `Accepted{1}`。
2. `dispatch_solicited_interaction_reconcile(Z)` → `record_accepted_solicited_hydrate_permit` → `arm_accepted_idle_hydrate_permit`：`after_initial_cmd = true`，accepted = `[Solicited(Z, true)]`，permits = `[Z]`。
3. `InitialStateLoaded` 到达 → `on_initial_state_loaded`：`stale_hydrate_to_drain = 0`；`stale_pre_initial_tickets` 空（该条为 `true`）；accepted `retain(after_initial_cmd: true)` → **`[Solicited(Z, true)]` 保留在队首**；`prepare_initial_recovery_hydrate_batch` → pending = `[(gen, {C})]`，命令 `HydratePinnedThreads([C])` 派发并受理 → `record_command_accepted` → `push_back(Recovery({C}))` → accepted = **`[Solicited(Z, true), Recovery({C})]`**。
4. `Z` 的空回执 `[]` 先到（Core FIFO 保证）→ `AwaitingPinnedHydration` 早期 Solicited 块命中队首 → `pop_front(Solicited(Z))`、清 idle 队列、`last_matched_hydrate_permit = Some((ticket_z, {Z}))`、`last_recovery_hydrate_partial = true`、`return Accept`。**`Recovery({C})` 原封不动**，`expected_recovery_hydrate_ids = {C}` 未被触碰，`accumulated_recovery_absent_ids` 未被触碰。
5. reducer：`from_solicited_permit = true`、`is_partial_recovery = true`、`hydrated_ids` 空 → 仅执行 `clear_absent_local_thread_interactions({Z})`；`recovery_absent_ids` 清理因 `!is_partial_recovery` 守卫跳过；`pruned_tabs = None`（不裁标签、不写偏好）。
6. pump `on_pinned_threads_hydrated`：`last_partial == true` → `has_in_flight_recovery_hydrate_covering_expected(gen)` 为真（accepted 仍含 `Recovery({C})`）→ `return None`（不重复派发、不烧部分覆盖预算）。
7. `[C]` 到达 → 主非空分支弹出 `Recovery({C})` → `expected` 清空 → 转 `AwaitingActiveThreadReload` / `Idle`，`C` 缓存/标签/偏好/锁全程完好并最终解锁为 `Failed`。

测试 1c 断言 `pending_solicited_hydrate_counts_for_test() == (0, 0)`（accepted 中 Solicited 数、permits 数）—— **`C` 的模型缓存 / 会话标签 / 持久偏好 / 不确定锁全部保留**，闭合 R1 P2-2。

### 3.4 重点子场景 B：`AwaitingActiveThreadReload` 期间的 `Solicited` 回执

逐帧推演（对应 `cards/tests.rs` 子场景 1d）：

1. 恢复进入 `AwaitingPinnedHydration`，accepted = `[Recovery({C})]`；随后受理 `Solicited(Z)` → accepted = `[Recovery({C}), Solicited(Z)]`。
2. `[C]` 到达 → 主非空分支弹出 `Recovery({C})` → `expected` 清空 → `on_pinned_threads_hydrated` 尾部 accepted `retain(Solicited)` → `advance_to_active_thread_reload`（有远程目标）→ stage `AwaitingActiveThreadReload`，accepted 仍含 `Solicited(Z)`、permits 仍含 `Z`（计数 `(1, 1)`，测试断言覆盖）。
3. `Z` 的空回执到达 → `AwaitingActiveThreadReload` 分支：队首为 `Solicited` → `pop_front`、清 idle 队列、`last_accepted_hydrate_reconcile_ticket`/`last_matched_hydrate_permit` 就位、`return Accept` → reducer 走 `from_solicited_permit` 路径清 `Z` 的锁；**计数降为 `(0, 0)`，零 permit 泄漏到 `Idle`**。
4. 远程重载完成 → `finish_recovery` → `Idle`，accepted 为空；随后游离的空回执被 `Idle` 分支按 `block_unsolicited_idle_hydrate` 判 `DropStale`（测试末段显式断言）。

补充：该分支对 `is_partial_recovery == false` 的回执会触发 reducer 的标签校准与偏好写回，此时模型已由 `InitialStateLoaded` + 完成的水合确立权威，属安全写回（与 R1 的 `Idle` 分支同构）。

### 3.5 `stale_hydrate_to_drain` 复位正确性（`recovery.rs:2062`）

`on_initial_state_loaded` 新增 `self.stale_hydrate_to_drain = 0;`。依据：`HydratePinnedThreads` 在 Core 单命令循环**同步**执行（见 §3.1），凡是 `Lagged` 之前已被 Core 受理的 hydrate，其回执必然已在 `LoadInitialState` 执行之前发出——要么已被处理，要么已被 `Lagged` 丢弃。收到确认过的 post-`Lagged` `InitialStateLoaded` 即可证明全部旧 hydrate 回执已排空，故复位是**精确**的（与既有 `stale_local_to_drain.clear()` 同一证明结构）。

配套 `note_superseded_in_flight(supersede_hydrates: bool)`（`recovery.rs:864-916`）：
- `begin_resync_at` 传 `true`，`AwaitingPinnedHydration` 时取 `accepted_count.max(in_flight_hydrates)` 避免同一批次重复计数；其余阶段取 `in_flight_hydrates`（含 `Idle` 期受理的 solicited 批）；
- `update_user_target` 传 `false`（目标切换不应把 hydrate 计入初始快照的排空预算），且 `AwaitingPinnedHydration` 分支的 `stale_hydrate_to_drain` 累加已从 `match` 中移除，统一走 `supersede_hydrates` 守卫。

**该复位使 `AwaitingPinnedHydration` 内 `if self.stale_hydrate_to_drain > 0` 分支在生产路径上恒为假**（防御性死分支），不构成缺陷；`finish_recovery` 的 `= 0` 亦为冗余防御。

### 3.6 R1 P2-5 闭合（`recovery.rs:2149-2155`）

`on_pinned_threads_hydrated` 的复位条件已改为：

```rust
if !self.accepted_in_flight_hydrate_batches.iter()
    .any(|b| matches!(b, InFlightHydrateBatch::Recovery { .. }))
{
    self.stage_command_state = StageCommandState::PendingDispatch;
}
```

即按「是否仍有在途 `Recovery` 批」而非「队列是否全空」判定 —— 在 `Solicited` 批滞留队首时不再误判为 `Accepted`。**P2-5 闭合**。

### 3.7 回归测试保真度

子场景 1b 原先通过 `Lagged #2` + `stale_hydrate_to_drain = 1` 触发 `DropAmbiguousAndRefetch` 自然产生两份在途 `Recovery(X)`；本轮因 §3.5 的精确复位改为通过 `#[cfg(test)] push_accepted_recovery_hydrate_batch_for_test(gen2, X)` 直接播种该队列态。播种后的队列内容 `[Recovery(X), Recovery(X)]` 与断言目标（`[D]` → `[]` → `[C]` 受理 → `[]` → `[C]`）完全一致，且新增 `init2.recovery_commands.len() == 1` 断言补强了复位后的行为。**可接受**（见 P2-3 备注）。

---

## 四、重点核查项 2：R1 P2-4 与 P2-6 闭合

| R1 编号 | 本轮修复 | 核对结论 |
| --- | --- | --- |
| `P2-4`（K01 测试步骤 8 判别力） | `message_extras/tests.rs:6554-6626`：在步骤 8 前**重建全新活动远端窗口**（`make_remote_tail()` = 仅 `121..=160`，40 条，`earliest == Some(121)`），并显式 `record_isolated_remote_history_seqs(1..=40)`；先断言 `earliest == Some(121)`、`items_by_seq.len() == 40`、屏蔽表长度 40，再注入 `Reconnected(1..=162)` | 修复前若未解封，`filtered_items` 会剔除 `1..=40`，合并后 `earliest` 保持 121、`len == 42`、屏蔽表非空 → 三项断言**均具判别力**：`earliest == Some(1)`、`items_by_seq.len() == 162`、屏蔽表空。**P2-4 闭合** |
| `P2-6`（`settle_interaction` 双写入口） | `features/cards/mod.rs:692-698`：加 `#[cfg(test)]` 并补文档说明「生产 `CoreEvent` 结算仅走 `bridge::reducer` + `settle_card_local_only`」 | 全仓 `rg settle_interaction` 仅剩 `cards/mod.rs` 定义 + `cards/tests.rs` 4 处测试调用；生产二进制不可达。**P2-6 闭合** |

---

## 五、全量回归核对（R1 结论保持性）

本轮增量未触碰 `store/mod.rs`、`bridge/dispatch.rs`、`bridge/pump.rs`、`bridge/reducer.rs`、`features/transcript/tests.rs`，故 R1 已核验的下列结论**原样保持**：

- **`K01`**：`clear_isolated_remote_history_seqs` 仅剩真正重建/销毁入口；非分页分支连续探测解封 + 双通道过滤 + 边界标志守恒 + 不触碰在途 `P1` 槽位（`reducer.rs:3384-3509` 无改动）。
- **`K02`/`L12`/`L13`**：`InFlightHydrateBatch` 队列骨架、去重、空回执归属、`MAX_PARTIAL_HYDRATE_REFETCHES` 保守退出、两个死方法删除（本轮在其上扩展 `Solicited` 跨阶段归属，见 §三）。
- **`K03`/`K04`**：209 单写者（`settle_card_local_only`）、`unobserved_remote_rpc_ids` 精确 ID 队列、`to_clear`/`to_fail` 双 origin 登记、无 ID `Error` 弹出 + `saturating_sub(1)` + 候选 `AbsorbedAmbiguousError`（`store/mod.rs` 与 `reducer.rs` 零改动，4 条端到端测试路径不变）。
- **`L09`~`L11`/`L14`**：票据清理、同组更老代次优先淘汰、`reopening_active_remote_without_selection` 全显式选择点清理、全部 `PumpDriver` 用例 100% 持 `LocalPrefsTestGuard`（本轮未新增/删除 `PumpDriver` 用例）。
- **R7 §八 五项放行前最小复验集**：覆盖关系不变（`K01` 步骤 8 反而增强）。

---

## 六、遗留 P2 观察项（不阻塞放行）

| 编号 | 位置与现象 | 影响与建议 |
| --- | --- | --- |
| P2-1（R1 遗留） | `K04` 幻影 `unobserved_remote_rpc_ids` 条目：`store/mod.rs:5389` 在 `to_fail` 对 `AbsorbedAmbiguousError` 候选登记其自身 `interaction_id`；当被吸收的无 ID 错误**实属该候选自身**时，该条目永不被消费，把保护向后平移一格 | fail-closed、上限 16、可人工恢复、零死锁零自动重放；本轮未涉及该文件。建议后续在 `RemoteInteractionResolved` 成功且该 `(H,T)` 已无任何在途/排队交互与未决写时顺手清空该目标的 `unobserved_remote_rpc_ids` |
| P2-2（R1 P2-3 遗留） | `pump.rs:1296-1316` `reclaim_front_in_flight_solicited_hydrate_if_front` 仍只在 `accepted` **队首**为 `Solicited` 时回收；若 `HydratePinnedThreads` 错误对应的 solicited 批不在队首（队首仍有 `Recovery` 批滞留），错误会落到 `on_recovery_failure` 中断恢复 | 保守方向（中止恢复而非误删活跃目标），无数据丢失；本轮未涉及该文件。建议改为按 ticket 精确匹配或扫描 `Solicited` 位置 |
| P2-3（新增，测试保真度） | `cards/tests.rs` 子场景 1b 改为用 `#[cfg(test)] push_accepted_recovery_hydrate_batch_for_test` 直接播种重复的 `Recovery(X)` 在途批次，不再由生产路径（`DropAmbiguousAndRefetch`）自然产生 | 生产路径因 §3.5 的精确 `stale_hydrate_to_drain` 复位已不可能产生该重复态，故播种是合理的等价构造；仅提示：该 helper 绕过了 `pending_dispatch → record_command_accepted` 挂钩，未来若调整队列不变量需同步维护。另注 `AwaitingPinnedHydration` 内 `stale_hydrate_to_drain` 分支现为恒假防御分支，可在下次清理时移除或加注释 |

**本轮已关闭的 R1 P2**：P2-2（跨阶段 solicited 归属）、P2-4（K01 步骤 8 判别力）、P2-5（`stage_command_state` 复位条件）、P2-6（`settle_interaction` 生产可达性）。R1 共 6 条 P2，关闭 4 条，剩 P2-1、P2-3（对应本轮 P2-1、P2-2），新增 1 条（P2-3）。

---

## 七、结论

- 白名单 9 文件零越界；`crates/core/**` / `contracts/**` / `bridge/mod.rs` 零修改；6 个受保护结构零变更；全量区间生产代码禁用调用 0 命中；本轮增量不引入任何新 `RefCell` 借用路径。
- 跨阶段 `Solicited` + `Recovery` 全局 Core FIFO 水合守恒：`after_initial_cmd` 二分判定与 Core 同步执行顺序一致，20 处队列增删点全部成对同步（**无单侧泄漏**），`AwaitingInitialState` / `AwaitingPinnedHydration` / `AwaitingActiveThreadReload` / `Idle` 四个阶段均有逐帧推演与真实 `PumpDriver` 回归断言覆盖（子场景 1c/1d，含 `pending_solicited_hydrate_counts_for_test == (0,0)` 零残留断言）。
- `on_initial_state_loaded` 复位 `stale_hydrate_to_drain` 有同步 FIFO 证明支撑；`on_pinned_threads_hydrated` 的 `PendingDispatch` 复位条件已改为按在途 `Recovery` 批判定（P2-5 闭合）。
- R1 P2-4（K01 步骤 8 判别力）与 P2-6（`settle_interaction` 仅测试可达）均已闭合。
- 全量区间 R1 已确认的 `K01`~`K04`、`L09`~`L14` 结论保持有效。
- 遗留 3 条均为低频/防御性 P2 观察项，不构成 P0/P1。

**机读裁决：`REVIEW 213o 233bac6121e28adcc4410f5af83760fad975b775 approve_with_notes`；`P0: 0 / P1: 0 / P2: 3`。**
