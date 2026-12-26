REVIEW 213o fbd2d3ff483bf06840a8a0e15f11fd84c5564b05 approve_with_notes
P0: 0 / P1: 0 / P2: 6

# R-213o Round 1 · 独立代码复审报告

**审查标的**：工单 `213o`（`F-Wave2B` R7 最后 4 项二阶组合 P1 `K01`~`K04` 与 `L09`~`L14` 终极收官闭环）
**被审工作树**：`D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__213o-wave2b-r7-final-closure`（分支 `wo/213o-wave2b-r7-final-closure`）
**Base SHA**：`44054bb01c7a9909808180558d26dad771061c5f`
**Target HEAD SHA**：`fbd2d3ff483bf06840a8a0e15f11fd84c5564b05`
**裁决**：**`approve_with_notes`**（4 项 P1 `K01`~`K04` 与 6 项 P2 `L09`~`L14` 全部实质闭合；无 P0/P1，留 6 条低频 P2 观察项）

---

## 一、核验方法与硬约束自查

| 项 | 结果 |
| --- | --- |
| 只读被审工作树 | 是。未修改 `wo__213o-wave2b-r7-final-closure` 内任何文件；仅写入本报告 |
| 禁用 `cargo` / `rustc` | 是。全程仅用 `git` / `rg` / 文件读取 + 逐帧代数推演；未运行任何编译或测试命令 |
| 交互式提问 / 子代理 | 未调用 |
| 提交结构 | `git log 44054bb0..fbd2d3ff` 仅 1 个提交：`wo(213o): close F-Wave2B R7 P1 K01-K04 and P2 L09-L14` |
| 工作树状态 | `git status --short` 空；`git diff --check 44054bb0..fbd2d3ff` 退出码 `0` |
| 规模 | 9 文件，+2763 / −211（含 1556 行 `cards/tests.rs`、430 行 `message_extras/tests.rs`、21 行 `transcript/tests.rs`） |
| 主监督 S 串行实证（采信） | 9/9 份 `.rs` `rustfmt --edition 2024 --check` 退出 0；`cargo check -p workbench-app-nsh --bins --tests --locked` 0 告警；连续 3/3 轮 `cargo test -p workbench-app-nsh --locked` 均 `375 passed; 0 failed`（372 + 3 个新 `#[test]` 相符） |

---

## 二、白名单与保护契约

`git diff --name-only 44054bb0..fbd2d3ff` 实测输出严格为 9 条，与 `DISPATCH.md` 白名单逐条一致：

1. `crates/app-nsh/src/store/mod.rs`（+217/−…）
2. `crates/app-nsh/src/bridge/dispatch.rs`（+7）
3. `crates/app-nsh/src/bridge/pump.rs`（+62/−…）
4. `crates/app-nsh/src/bridge/recovery.rs`（+450/−…）
5. `crates/app-nsh/src/bridge/reducer.rs`（+155/−…）
6. `crates/app-nsh/src/features/cards/mod.rs`（+76/−…）
7. `crates/app-nsh/src/features/cards/tests.rs`（+1556）
8. `crates/app-nsh/src/features/message_extras/tests.rs`（+430）
9. `crates/app-nsh/src/features/transcript/tests.rs`（+21）

- `crates/core/**`、`contracts/**`、`bridge/mod.rs` **零修改**（不在 `--name-only` 列表内）。
- 6 个受保护结构/枚举（`ActivePageRequest`、`BackpressuredCommand`、`ReadTrackMeta`、`PageConsumer`、`UiIntent`、`PageOutcomeNotice`）：对 `store/mod.rs` + `bridge/**` 的 diff 全量检索仅命中上下文行与测试内 `PageConsumer::Transcript` 字面量，**零字段/变体增删**。
- 唯一公共结构变更：`TransientPayloads.abandoned_lag_remote_write_errors: HashMap<(String,String), usize>` 升级为 `unobserved_remote_rpc_ids: HashMap<(String,String), VecDeque<String>>`（不在受保护名单内，属 `K03`/`K04` 设计要求）；全仓 `rg` 确认无遗留引用。

---

## 三、`K01`（非分页远端流 `Reconnected` / `Lagged` 累计快照隔离守恒）

### 3.1 清空屏蔽表的唯一合法入口

`rg clear_isolated_remote_history_seqs` 全仓仅 2 处调用，均为真正重建/销毁视图：

- `bridge/reducer.rs:2470`：`CoreEvent::RemoteThreadOpened` 新视图替换旧窗口前清空；
- `store/mod.rs:1279`：`drain_remote_pages_for_target*`（`RemoteThreadClosed` 入口经 `reducer.rs:3554` 触发）。

另有 `store/mod.rs:1146`（按 `(h,t)` retain 丢弃非保留目标）、`1217`（`drain_remote_pages_for_hosts` 主机移除/吊销）、`1346`（全量 drain，对应 UI 订阅总线 `SubscriberFrame::Lagged` 排空）。**`RemoteThreadResynced` 路径已彻底移除无条件 `clear`**（原 `reducer.rs:3378-3393` 的 `clear_isolated_remote_history_seqs` 删除）。

### 3.2 非分页分支的缺口弥合探测与双通道过滤（`reducer.rs:3384-3509`）

逐行核对：

1. 先读 `prev_has_older / prev_has_newer / prev_total`（`ui.model.borrow()` 在块内结束），再 `ui.page_coordinator.borrow().isolated_remote_history_seqs_for(...)` 读取 `existing_isolated`。**无重叠 `RefCell` 借用**。
2. `non_isolated_seqs` = 本次 items 中不在 `existing_isolated` 内的序号集。
3. 下界探测：`probe = min_non_iso - 1`，仅当 `existing_isolated.contains(&probe)` 时连续向下收集并 `checked_sub(1)`；上界 `max_non_iso + 1` 对称。仅连续无缺口段进入 `unblocked`，并从 `PageCoordinatorState` 移除。
   - `min_non_iso = 121`、`existing = {1..=40}` → `120 ∉ existing` → 立即 break → **`1..=40` 完整保留**。
   - `min_non_iso = 41`、`existing = {1..=40}` → 连续解封 `40..=1` → `effective_isolated` 空 → 正常解封，**不会永久孤立**。
4. `effective_isolated = existing \ unblocked`；`filtered_items` 过滤 `ui.model` 写入；`observer_clone` 的 `CoreEvent::RemoteThreadResynced { items }` **同步替换为 `filtered.clone()`**（`reducer.rs:3460-3467`），`observer_clone` 在 `reducer.rs:196` 由原始事件克隆，`!suppress_isolated_page_observer` 时才外发（`4789`）。
5. `applied && !effective_isolated.is_empty()` 时补写边界标志：
   - `has_older_isolated = earliest_loaded_seq.is_some_and(|e| effective_isolated.range(..e).next().is_some())` → `121` 且 `1..=40` 在下方 → `has_older_history = true`；
   - `has_newer_isolated` 对称（`l.checked_add(1)` 后查 `range(next_seq..)`）；
   - 兜底 `items_by_seq.len() < reported_total && prev_has_older/prev_has_newer` 亦置真。
   - 只置真不置假，因 `K/model/mod.rs:2302-2365` 的 `apply_resync_with_meta` 对 `Reconnected`/`Lagged` **完全不触碰** `has_older_history`/`has_newer_history`，故无「误清为 false」风险。
6. **不触碰 `PageCoordinatorState` 在途槽位**：非分页分支未调用任何 `take_remote_in_flight` / `abandon` / `prune`，`P1(before=121)` 槽位原样保留（测试 `peek_remote_in_flight().cursor_seq == Some(121)` 断言覆盖）。

### 3.3 回归测试（`features/message_extras/tests.rs:6161-6586`）

`k01_remote_non_paginated_reconnected_and_lagged_resync_preserve_isolated_gap_and_reach_seq60`，显式 `LocalPrefsTestGuard::acquire()`，安装 207/208/210/Rail 全链路 + 真实 `PumpDriver` + 记录命令的 sink：

- 步骤 4：注入 `Reconnected` + Core 累计集合 `[1..=40, 121..=160]` → 断言观察器载荷 `all(|s| s >= 121)`、`earliest == Some(121)`、`has_older_history == true`、`items_by_seq` 无 `< 121`、`P1(before=121)` 槽位仍在；
- 步骤 5：注入 `Lagged { missed_from_seq: 161 }` + `[1..=40, 121..=162]` → 断言 `161/162` 落地、观察器载荷仍不含 `1..=40`、`latest_loaded_seq == Some(162)`、`earliest` 仍 `121`、`has_older_history == true`、槽位仍在、无提前 revalidate；
- 步骤 6：真 `81..=120` 落地 → `earliest == Some(81)`，自动续发 `before_seq=81` 恰好 1 条；
- 步骤 7：真 `41..=80` 落地 → `earliest == Some(41)`、`revalidate_notices.len() == 1`（`request_id` 对齐）、`SendRemoteAnnotatedPrompt` 恰好 1 次、preflight/pagination/prompt_rail 等待全清；
- 步骤 8：`Reconnected` 携带 `1..=162`（缺口真补齐）→ `isolated_remote_history_seqs_for(...).is_empty()` 且 `earliest == Some(1)`。

**判定：`K01` 闭合。**（测试判别力瑕疵见 §八 P2-4。）

---

## 四、`K02` + `L12` + `L13`（Core FIFO 同构的 `HydratePinnedThreads` 已受理批次队列）

### 4.1 队列结构与受理挂钩

`bridge/recovery.rs:238-250` 新增 `InFlightHydrateBatch::{Recovery{generation, queried_ids}, Solicited{ticket, queried_ids}}`；`RecoveryCoordinator` 以 `pending_dispatch_recovery_hydrate_batches: VecDeque<(u64, BTreeSet<String>)>` + `accepted_in_flight_hydrate_batches: VecDeque<InFlightHydrateBatch>` 取代单槽 `queried_recovery_hydrate_batch`。

- `record_command_accepted`（`recovery.rs:572-598`）：`is_meta_valid` 为真且 `phase == PinnedHydration` 时，从 pending 取**首个同代次**批次 `remove(pos)` 并 `push_back` 进 accepted。生产 `dispatch_recovery_command` 同步派发并立即回调 accepted hook（`dispatch.rs:825-827` + `pump.rs:2634` 安装），因此 pending 至多 1 条、顺序即 Core 受理顺序。
- `arm_accepted_idle_hydrate_permit`（`recovery.rs:626-635`）：`is_recovering()` 时同步 `push_back(Solicited{...})` 进 accepted。
- `prepare_initial_recovery_hydrate_batch` / `begin_resync_at` / `on_initial_state_loaded` / `on_pinned_threads_hydrated` 尾部 / 超时与失败复位：**全部同步清空两条队列**（`rg` 核对 7 处清理点，无残留跨代次条目）。
- `reclaim_front_solicited_idle_hydrate_permit`（`649-662`）与 `reclaim_front_in_flight_solicited_hydrate_if_front`（`664-690`）在回收 permit 时同步移除 accepted 中的 `Solicited` 条目；`pump.rs:1289-1316` 的失败分支先尝试只回收队首 `Solicited`，命中即不触发 `on_recovery_failure`（不打断在途恢复）。

### 4.2 在途分块去重（消除冗余 `R1`）

非空回复且 `intersects_recovery` 时（`recovery.rs:1345-1381`）：只 `remove(pos)` **最早相交**的 accepted `Recovery` 批次（或 pending 中最早相交者），**不相交的在途批次原样保留**。

代数不变式（逐帧推演）：任何被非空回复相交命中的 `Recovery` 批次，其 `queried_ids` 含至少一个**活跃**根（委派摘要 `[D]` 的 `D` 是真实存在的子线程；某批自身的 DB 回复亦然），SQLite `WHERE archived_at_ms IS NULL` 下该批**绝不可能返回空 `threads: []`**。因此：
- 弹出该批不会使任何「未来空回执」失去归属 —— 它未来只可能返回非空；
- 队首永远是下一条可能为空回执的真实来源。

`on_pinned_threads_hydrated`（`recovery.rs:1770-1776`）新增 `has_in_flight_recovery_hydrate_covering_expected(generation)`（`recovery.rs:749-775`，同时扫描 accepted 与 pending）为真时直接 `return None`，**不重复派发相同块、不消耗 `MAX_PARTIAL_HYDRATE_REFETCHES` 预算**。

### 4.3 空回执 `threads: []` 的 100% 精确 FIFO 归属（`recovery.rs:1207-1265`）

`threads.is_empty()` 时 `accepted.pop_front()`（空则回退 `pending.pop_front()`，兼容不调 `record_command_accepted` 的裸单测）：

- **`Solicited{ticket, queried_ids}`**：从 `solicited_idle_hydrate_permits` / `_tickets` 移除该 ticket，置 `last_accepted_hydrate_reconcile_ticket = Some(ticket)`、`last_matched_hydrate_permit = Some((ticket, queried_ids))`、`last_recovery_hydrate_partial = true`，**绝不触碰 `expected_recovery_hydrate_ids` / `accumulated_recovery_absent_ids`，绝不结束 `AwaitingPinnedHydration`**。
- **`Recovery{queried_ids, ..}`**：`confirmed_batch = expected ∩ queried_ids` 才推入 `accumulated_recovery_absent_ids`，并同步从 `requested` 移除；`expected` 非空则 `last_partial = true` 继续等。
- **队列全空**：`DropStale`，零副作用。

`reducer.rs:405-437` 配套单写者修正：新增 `from_solicited_permit = pump_matched.is_some()`，把「`hydrated_ids.is_empty()` 时的 `clear_absent_local_thread_interactions(reconcile_ids)`」条件从 `!is_partial_recovery && !is_unconfirmed_exit` 放宽为 `((!is_partial_recovery && !is_unconfirmed_exit) || from_solicited_permit)`，同时把 `recovery_absent_ids` 的清理严格锁死在 `!is_partial_recovery`。经逐分支等价性核对：`is_partial && !from_solicited_permit` 时两条内层 `if` 均不触发，与 213n 行为等价；`from_solicited_permit` 时只清理被核对线程（如 `Z_archived`）。

### 4.4 交错推演（重点核查项）

**推演 A（`B0({A,B})` 中活跃 `A` 先被 `[A]` 覆盖，随后 `B0` 自身返回 `[A]`，再 `B1([B_archived])` 返回 `[]`）**

| 帧 | 输入 | accepted 队列 | expected | 结论 |
| --- | --- | --- | --- | --- |
| 1 | `B0({A,B})` 受理 | `[B0]` | `{A,B}` | — |
| 2 | 非空 `[A]`（委派摘要或 `B0` 自身） | `[B0]`→`[]`（`A ∈ B0.queried_ids`，`position` 命中并移除） | `{B}` | 正确弹出 `B0`（`B0` 含活跃 `A`，其自身回复必非空） |
| 3 | 补发 `B1({B})` 受理 | `[B1]` | `{B}` | — |
| 4 | 若 `B0` 自身迟到的 `[A]` 到达 | 保持 `[B1]` | `{B}` | `A ∉ requested/expected` 且集合非空 → `all(|t| 不在两集合)` 为真 → **`DropStale`**，不弹任何元素 |
| 5 | `B1([B_archived])` 返回 `[]` | `[B1]`→`[]` | `{}` | 队首 `B1.queried_ids = {B}` → 仅确认 `B` 缺席，**正确** |

即：第 2 帧弹出 `B0` 后，第 4 帧的迟到非空回复要么被 `DropStale` 拦下，要么在 `A` 仍属 `requested` 时落入 `intersects_recovery` 分支而 `position` 找不到含 `A` 的 accepted 批次（`B1` 只含 `B`）→ **不弹任何元素**。**不存在批次错位弹错队列元素。**

**推演 B（`K02` 主场景：256 归档根 `X` + 活跃 `C` + 委派 `D`）**

`R0(X)` 受理 → `[D]` 到达（`D ∉ X`，`accepted` 原样保留；`expected` 去 `D`；`has_in_flight_covering_expected` 真 → `last_partial = true` 且**不重复派发 `R1(X)`**，不烧预算）→ `R0` 空回执弹出 `R0`，确认 `X` 缺席，派发 `R1([C])` → `[C]` 非空：`intersects_recovery` 命中 `R1` 弹出，`expected` 清空，`absent = X`，转 `Idle`。**`C` 的模型缓存 / 会话标签 / 持久偏好 / 审批锁全程无损。**

**推演 C（双份 `X` 在途 + `[C]`）**：`[Recovery(X), Recovery(X)]` → 第 1 份 `[]` 弹首个 `X`、确认 `X`、派发 `[C]` → 队列 `[Recovery(X), Recovery({C})]` → 第 2 份 `[]` 弹第二个 `X`，`confirmed = {C} ∩ X = ∅` → 不动 `C`，`has_in_flight_covering_expected` 真（`{C}` 覆盖 `C`）→ 继续等 → `[C]` 到达弹出 `{C}` 并解锁。

### 4.5 `L12` / `L13`

- `L12`：`recovery.rs:1401-1420` 的保守退出分支现在同时清空 `pending_dispatch` 并 `retain` 仅保留 `Solicited` 条目；测试 `k02_l12_...` 子场景 2 构造 18 个目标、连续 16 份单目标部分摘要后第 17 份触发 `unconfirmed_exit` → 断言 `stage == Idle`、`pending_initial_hydration == false`、第 18 项模型缓存/会话标签/持久偏好/不确定审批锁全部完好。计数核对：`MAX_PARTIAL_HYDRATE_REFETCHES = 16`，第 1..16 份各递增一次（16 < 16 为假发生在第 17 份）→ 与断言一致。
- `L13`：`add_expected_recovery_hydrate_ids` 与 `mark_initial_page0_covered` 已从 `bridge/recovery.rs` 删除；全仓 `rg` 两个符号 + `queried_recovery_hydrate_batch` **零命中**（退出码 1）。

**判定：`K02` / `L12` / `L13` 闭合。**

---

## 五、`K03` + `K04`（单写者边界 + 精确 `interaction_id` 未决远端 RPC 队列）

### 5.1 铁锁一：单写者边界

- `features/cards/mod.rs` 新增 `pub(crate) fn settle_card_local_only(...)`（`mod.rs:665-685`），复用抽出的私有 `settle_card_local_with_keys`（仅处理 `submissions` / `approval_notes` / `question_drafts` 并在有变化时 `bump()`），**不回调任何 `UiStore::clear_interaction_*`**。
- `features::cards::install` 的 `register_event_observer("wo-209-cards")`（`mod.rs:1117-1149`）：`CoreEvent::InteractionResolved` 与 `CoreEvent::RemoteInteractionResolved` 分支**已删除多余的 `ui.clear_interaction_submissions_matching(...)`**，只调 `settle_card_local_only`。`CoreEvent::Error` 分支不变（`handle_core_error`）。
- 父层 `bridge::reducer` 仍是 `CoreEvent` 结算 `UiStore` 共享交互锁的唯一写者（`reducer.rs:1614-1625` 本地、`reducer.rs:3804-3825` 远端）。保留的公开 `settle_interaction` 仅供不走 reducer 的独立单测（`rg` 确认生产代码零调用）。
- **RefCell 安全**：`settle_card_local_only` 只借用 `CardDomainStore` 内部 `RefCell`（`submissions` / `approval_notes` / `question_drafts` 三段互斥作用域，`submission_order` 在 `submissions` 借用块内获取并在块末释放），跨模块无嵌套借用。

### 5.2 铁锁二：精确 `interaction_id` 队列

`store/mod.rs:2774` 新字段 `pub unobserved_remote_rpc_ids: HashMap<(String,String), VecDeque<String>>`；`record_unobserved_remote_rpc_id`（`2889-2907`）按 `interaction_id` 去重保序，上限 16，满则 `pop_front` 最老。

| 场景 | 代码位置 | 行为核对 |
| --- | --- | --- |
| 普通 `clear_interaction_submission` | `store/mod.rs:4921-4937` | **不触碰** `unobserved_remote_rpc_ids`（`rg` 全量确认零引用） |
| 普通 `clear_interaction_submissions_matching` | `store/mod.rs:5463-5541` | 已删除原 `else if ... removed_accepted_remote == 0` 的盲减预算分支；**100% 不触碰** 该表，重复调用 100 次影响恒为 0 |
| `RemoteInteractionResolved` 核销 | `store/mod.rs:5546-5568` `acknowledge_remote_interaction_rpc_resolved` + `reducer.rs:3822` | 仅 `queue.iter().position(|id| id == interaction_id)` **精确命中**才 `remove(pos)`；`"ia-q"` 成功返回时 `"ia-q" != "ia-a"` → `"ia-a"` 原封不动 |
| `to_clear` 登记 | `store/mod.rs:5345-5358` | 条件由 `== Some(PreLagUnobservedRpc)` 放宽为 `protected_origin.is_some()` → **两种 origin 均登记** |
| `to_fail` 登记 | `store/mod.rs:5371-5391` | 同上，`protected_origin.is_some()` → **两种 origin 均登记**（修复 `K04`），`failed_remote_counts` 仍按 `(h,t)` 计数并扣减 `remote_unattributed_error_counts` |
| 无 ID `Error` 到达 | `store/mod.rs:5644-5680` | `unobserved` 非空 → `pop_front()` 1 条；同步 `remote_unsettled_write_counts.saturating_sub(1)`（空则移除键）；`candidates` 非空时对每个在途候选 `protected_remote_writes.entry(...).or_insert(AbsorbedAmbiguousError)` + 新 `ticket` 标入 `uncertain_accepted_interactions`，`reconcile_remote_write_counters_for` 兜底钳制，返回 `InteractionErrorAttribution::default()`（`unlocked == 0`，**绝不直接打成 `Failed`**） |
| 清理边界 | `store/mod.rs:5012`（`Lagged` 重置）、`6858`（主机移除/吊销 retain） | 与 `protected_remote_writes` / `remote_unsettled_write_counts` 同批清理，无泄漏 |

### 5.3 `K04` 双向逐帧推演（实机状态核算）

设 `A` 已被重开快照 `to_clear` 清除 → `unobserved = ["ia-a"]`，`unsettled = 1`（仅 `Q` 已受理；`R` 仍在 UI 串行队列中，未进 `accepted_interaction_attempts`）。

**顺序 α（首错真实来自 `A`）**

| 步 | 事件 | `unobserved` | `unsettled` | `Q` | `R` |
| --- | --- | --- | --- | --- | --- |
| 1 | 首条无 ID `Error` | `["ia-a"]`→`[]` | 1→0（键移除） | `InFlight` + `uncertain(ticket)` + `AbsorbedAmbiguousError` | 排队 |
| 2 | 手动核对释放 `Q`（`to_fail`） | 记 `"ia-q"` | 0 | `Failed`，token 清 | 递补 `InFlight`，`unsettled` 1 |
| 3 | `Q` 真错误到达 | `["ia-q"]`→`[]` | 1→0 | — | **保持 `InFlight`**（`unlocked == 0`） |
| 4a | `R` 真成功 `RemoteInteractionResolved("ia-r")` | `[]`（无匹配） | 0 | — | 干净清锁 |
| 4b | `R` 真失败（第 3 条 `Error`） | 空 | 0 | — | `candidates == [R]` → 直接 `Failed("real R error ...")` |

**顺序 β（首错真实来自 `Q`，`A` 错误已在 `Lagged` 丢失）**

| 步 | 事件 | `unobserved` | `unsettled` | `Q` | `R` |
| --- | --- | --- | --- | --- | --- |
| 1 | 首条无 ID `Error`（实为 `Q`） | `["ia-a"]`→`[]` | 1→0 | `InFlight` + `uncertain` + `Absorbed` | 排队 |
| 2 | 手动核对释放 `Q` | 记 `"ia-q"` | 0 | `Failed` | 递补 `InFlight`，`unsettled` 1 |
| 3a | `R` 真成功 | `["ia-q"]` 留存（幻影，见 P2-1） | 1→0 | — | 干净清锁 |
| 3b | `R` 真失败 | `["ia-q"]`→`[]` | 1→0 | — | `InFlight` + `uncertain` + `Absorbed`（`unlocked == 0`） |
| 3b-2 | 用户手动核对 `R` | 记 `"ia-r"`（幻影） | 0 | — | `manual_absorbed_ready && ticket_ready` → **`to_fail` → `Failed`，零死锁** |

- 全 4 条子路径每笔写仅发送 1 次（`sent_writes == ["ia-a","ia-q","ia-r"]`），**零自动重放**。
- `remote_unsettled_write_counts` 在每一步 `saturating_sub` 后由 `reconcile_remote_write_counters_for` 钳制，**不会留下阻断人工核对的死锁计数**。
- `Q` 成功时 `removed_accepted_remote == 1` 的扣减路径未变，且不再被 209 的重复调用二次扣减（`K03` 根因消除）。

### 5.4 真实挂载 209 的端到端回归测试（`features/cards/tests.rs:7191-7956`）

`k03_k04_real_209_observer_exact_id_retirement_and_manual_release_slow_write_protection`，显式 `LocalPrefsTestGuard::acquire()`，通过 `build_feature_ports` + `install(&cx)` **真实挂载生产 `wo-209-cards`**，全程不断流：

- 夹具：`A` 受理（`sent_writes == ["ia-a"]`）→ `Lagged` + `InitialStateLoaded` + `RemoteThreadOpened([Q,R])` → 断言 `A` 清锁、`Q` 递补发送、`unobserved == ["ia-a"]`。
- `K03 Part A`（`for r_succeeds in [true,false]`）：`Q` 成功 1 次（穿过 reducer + 真实 209）→ 断言 `unobserved` 仍为 `["ia-a"]`、`R` 递补受理、卡片域 `domain.submission_status(&card_key_q) == Settled`（证明 209 本地状态机仍生效）→ `A` 迟到 `Error` → 断言 `R` 仍 `InFlight` 且 `unobserved` 清空 → 分别验 `R` 成功清锁 / `R` 失败 `Failed("real R error")`。
- `K03 Part B`：迟到 `RemoteInteractionResolved("ia-a")` 精确核销 `"ia-a"` 一次 → 随后 `R` 真错误立即解锁 `Failed`。
- `K04`（`for first_error_is_a in [true,false]` × `for r_succeeds in [true,false]` = 4 条）：均含 `request_manual_interaction_reconcile` + 重开快照释放 `Q`，断言 `unobserved == ["ia-q"]`、`R` token 不变、α 分支 `Q` 真错后 `R` 仍 `InFlight`、β 分支 `R` 真错后手动核对 `R` 解锁 `Failed`，末尾统一断言 `sent_writes == ["ia-a","ia-q","ia-r"]`。

**判定：`K03` / `K04` 闭合。**

---

## 六、`L09` / `L10` / `L11` / `L14` 与工程红线

| 项 | 实现核对 | 测试核对 |
| --- | --- | --- |
| `L09` | `store/mod.rs:4701-4725` `on_remote_open_error`：重构为 `failed_ticket` 局部变量，`pop_front` 出的 `skip == 0` 票同步 `tr.manual_reconcile_tickets.remove(&ticket)`；原提前 `return` 改为 `if let Some(queue)` 包裹，语义等价。`store/mod.rs:5157-5180` 提前返回分支：`confirmed_ticket` 同步移除，`accepted_remote_reconcile_opens.remove` 时一并清掉队列内全部孤儿票 | `cards/tests.rs:6391-6428` 两条断言（失败票已移除 + 其他有效票 `keep_manual` 保留） |
| `L10` | `store/mod.rs:519-545` 四级淘汰：① 同 `(consumer,direction)` 且 `*g < generation` 最小；② 全局 `*g < generation` 最小；③ 同组排除新项最小；④ 全局排除新项最小 | `bridge/pump.rs:6152-6175` 满表回填 `generation=100`，断言长度仍 256、`100` 与 `300` 均在表中 |
| `L11` | `store/mod.rs:4169-4174` 新增 `clear_reopening_remote_without_selection()`；`reducer.rs:3583` 在 `RemoteThreadClosed` 入口**无条件清**后再按 `reopening_same_without_selection` 重新置位（删除原 `else` 分支的 H/T 匹配清理）。显式选择改写点：`reducer.rs:583/1497/2809/5619/5665/5698/5752/5781`、`dispatch.rs:543/1249/3489/3688/4943/6001/6037` —— 与 `rg latest_selection.borrow_mut() = Some` 的生产命中点（reducer 7 处 + dispatch 6 处）**逐一对应，无遗漏** | `cards/tests.rs:6431-6466` 断言任意异目标 `RemoteThreadClosed` 清标记、显式 `SelectThread` 清标记 |
| `L14` | `message_extras/tests.rs:3621/3967/4385` 与 `transcript/tests.rs:5127` 各补 `let _prefs_guard = LocalPrefsTestGuard::acquire();`（`transcript/tests.rs:68-86` 按同模式新增 10 行辅助结构，复用 `crate::theme::preferences::test_preferences_lock()`） | 脚本扫描全仓 `#[test]` 函数体（花括号配对）中含 `PumpDriver::` 或 `.process_frames(` 的用例：**未显式持锁计数 = 0（100% 持锁）** |

**工程红线**

| 维度 | 结果 |
| --- | --- |
| 禁用调用 | 对 6 份生产文件（`store/mod.rs`、`dispatch.rs`、`pump.rs`、`recovery.rs`、`reducer.rs`、`cards/mod.rs`）的 diff 新增行全量检索 `.unwrap(` / `.expect(` / `panic!` / `todo!` / `unimplemented!` / `unreachable!`：**全部 0 命中** |
| `RefCell` 借用 | 新增代码逐处核对：`reducer.rs:3384-3400` 先结束 `model` 只读再取 `page_coordinator`；`3417-3452` 读/写借用分块；`recovery.rs` 无 `RefCell`；`store/mod.rs` 新方法均在 `tr` 已借用作用域内就地操作，无二次借用 `self.transient`；`dispatch.rs:1249` 在 `latest_selection` 借用块结束后调用；`cards/mod.rs` 三段互斥借用。**无确定性动态借用冲突** |
| 字号 / 流式性能 | 未新增字号或像素设置；新增逻辑均为事件驱动的一次性集合运算，无逐 token 整树扫描 |
| 测试断言有效性 | 新增 3 个 `#[test]`（`k01_*`、`k02_l12_*`、`k03_k04_*`）均为真实全链路（真实 `PumpDriver` + `install_driver_recovery_hooks` + 真实 207/208/210/Rail 或真实 `wo-209-cards`），断言具体状态/命令/载荷/持久偏好，无空断言 |

---

## 七、R7 §八「放行前最小复验集」逐条对照

| §八 项 | 覆盖位置 | 复判 |
| --- | --- | --- |
| 1. `K01`（`Lagged` + `Reconnected`、模型/观察载荷/页结果/207/208/210/Rail、游标序列、目标 60、一次派发） | `message_extras/tests.rs:6161-6586` 步骤 4~8 | 覆盖到位（含 207/208/210/Rail 与 `SendRemoteAnnotatedPrompt` 恰好 1 次） |
| 2. `K02`（256 归档根 + `C` + `D` + `[D]` + 两次空 + `[C]`，C 缓存/标签/偏好/锁；保留 257 根与连续部分覆盖；第 17 次保守退出） | `cards/tests.rs:6489-7190` 子场景 1a/1b/2；原有 257 根与 [A]/[B]/[B,C] 用例未改动 | 覆盖到位（额外插入 `dispatch_solicited_interaction_reconcile(Z)` 空回执交错） |
| 3. `K03`（安装 209、`A/Q/R`、`Q` 先成功、`A` 真错、一次结算只一次、反向验 `A` 迟到成功只核销 `A`） | `cards/tests.rs:7191-7425` Part A/B | 覆盖到位 |
| 4. `K04`（首错分属 `A`/`Q`，第二终态前核对并释放 `Q`，两组都到 `R` 成功/失败，无误解锁/无自动重放/仍可人工恢复，不以断连收尾） | `cards/tests.rs:7427-7956`（`2×2`） | 覆盖到位 |
| 5. 保留 G01/G02、双向导入、排队撤回、手动票合并、容量断言 | 既有用例未删除；`cards/tests.rs` 原 `i03_i04_j09_j10_j12_*` 仅追加 L09/L11 断言块 | 保留到位 |

---

## 八、遗留 P2 观察项（不阻塞放行）

| 编号 | 位置与现象 | 影响与建议 |
| --- | --- | --- |
| P2-1 | `K04` 幻影条目：`store/mod.rs:5389` 在 `to_fail` 中对 `AbsorbedAmbiguousError` 候选登记其自身 `interaction_id`。当被吸收的无 ID 错误**实际属于该候选自身**（顺序 β）时，该 ID 的 RPC 已终结，登记项永不被消费；若随后该交互成功（3a）则 `"ia-q"` 留存，若失败并手动核对（3b）则又登记 `"ia-r"` | 幻影条目会把保护向后平移一格：同一 `(H,T)` 后续新交互的首条无 ID 错误会被当作迟到旧错吸收（该交互转 `InFlight + uncertain`，需用户手动核对一次才能重试）。**fail-closed、上限 16、可人工恢复、零死锁零自动重放**。建议后续在 `RemoteInteractionResolved` 成功时若 `(H,T)` 已无任何已受理/排队交互且 `unsettled == 0`，顺手清空该目标的 `unobserved_remote_rpc_ids`（或为每个条目记 `(id, absorbed_count)` 双向消耗） |
| P2-2 | 跨阶段 `Solicited` 空回执归属：`recovery.rs:626-635` 仅在 `is_recovering()` 时把 solicited permit 记入 `accepted_in_flight_hydrate_batches`。若某 solicited `HydratePinnedThreads` 在 `Idle` 被受理，随后在回执到达前发生 `Lagged`，该空回执在 `AwaitingPinnedHydration` 到达时会 `pop_front` 掉队首 `Recovery` 批并确认 `expected ∩ queried_ids` 缺席（`stale_hydrate_to_drain` 因 `Idle` 期 `accepted_count == 0` 未计入） | **213n 基线同构缺陷，本单未引入回归**；需「`Idle` 期 solicited 水合 + 紧接 `Lagged` + 首块已受理」三重条件，频率低。建议后续把 `Idle` 期 armed 的 solicited 批也登记，或在 `begin_resync_at` 把 `solicited_idle_hydrate_permits` 长度并入 `stale_hydrate_to_drain` |
| P2-3 | `pump.rs:1296-1316` `reclaim_front_in_flight_solicited_hydrate_if_front` 仅当队首为 `Solicited` 时回收；若 `HydratePinnedThreads` 错误对应的 solicited 批不在队首（如队首仍有 `Recovery` 批因丢帧滞留），错误会落到 `on_recovery_failure` 中断恢复 | 保守方向（中止恢复而非误删活跃目标），无数据丢失。建议改为按 permit/ticket 匹配或扫描 `Solicited` 位置而非仅查 `front()` |
| P2-4 | `message_extras/tests.rs:6565-6586` 步骤 8 断言 `earliest_loaded_seq == Some(1)` **不具判别力**：`K/model/mod.rs:2309-2311` 的 `apply_resync_with_meta` 是**合并**语义，步骤 7 已把 `1..=162` 写入 `items_by_seq`，即使未解封该断言也成立。真正判别的是同处 `isolated_remote_history_seqs_for(...).is_empty()`（若未解封则为 `{1..=40}` 且 `filtered` 会保留旧表） | 断言集合本身仍有效（`isolated...is_empty()` + `effective_isolated` 过滤路径可判别），但建议为步骤 8 增补 `items_by_seq` 长度或改用全新视图夹具，避免误判为「双重覆盖」 |
| P2-5 | `recovery.rs:1770-1779` `on_pinned_threads_hydrated` 中 `stage_command_state = PendingDispatch` 改为仅在 `accepted_in_flight_hydrate_batches.is_empty()` 时执行；若此时仍有 `Solicited` 批在途，状态保持 `Accepted{n}` | 仅影响 `unaccepted_in_backpressure` 判定（该路径下 solicited 批不受 recovery 背压语义约束），未观察到功能影响。建议补注释说明或按「是否存在在途 Recovery 批」判定 |
| P2-6 | `features/cards/mod.rs:692-715` 保留的公开 `settle_interaction` 仍会按 `matched_keys` 逐个调 `ui.clear_interaction_submission` 并再调一次 `clear_interaction_submissions_matching`（不再触碰 `unobserved_remote_rpc_ids`，但会移除 `accepted_interaction_attempts` 而不直接扣 `remote_unsettled_write_counts`，依赖 `reconcile_remote_write_counters_for` 兜底）。全仓 `rg` 确认仅 `cards/tests.rs` 5 处测试调用 | 当前无生产风险，但属于可能被未来误用的双写入口。建议加 `#[cfg(test)]` 或文档明确「禁止在生产 `CoreEvent` 路径调用」 |

---

## 九、结论

- 白名单、保护契约、禁用调用、`RefCell` 借用、`LocalPrefsTestGuard` 100% 持锁全部满足；
- `K01`、`K02`（含 `L12`、`L13`）、`K03`、`K04` 四项 P1 经逐帧代数推演与代码核对均**实质闭合**，且各自带真实全链路回归测试；
- `L09`、`L10`、`L11`、`L14` 全部落地并附断言；
- 遗留 6 条均为低频/防御性 P2 观察项（其中 P2-2 为 213n 既有、非本单回归），不构成 P0/P1。

**机读裁决：`REVIEW 213o fbd2d3ff483bf06840a8a0e15f11fd84c5564b05 approve_with_notes`；`P0: 0 / P1: 0 / P2: 6`。**
