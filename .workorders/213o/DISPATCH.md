# 派工任务书：`213o` — `F-Wave2B` R7 最后 4 项二阶组合 P1（`K01`~`K04`）与 `L09`~`L14` 终极收官闭环

- **基线与工作树**：切自 `feat/nsh-migration @ 44054bb01c7a9909808180558d26dad771061c5f`；专属隔离工作树 `D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__213o-wave2b-r7-final-closure`（分支 `wo/213o-wave2b-r7-final-closure`）。
- **参考终审报告**：务必先完整精读 `D:/WorkSpace/Everything/gpui-harness-workbench/.workorders/F-Wave2B/AUDIT_REPORT_R7.md` §三（`K01`、`K02`）、§四（`K03`、`K04`）、§六（`L09`~`L14`）与 §八（放行前最小复验集）。
- **严格可写白名单（共 9 个路径，零越界）**：
  1. `crates/app-nsh/src/store/mod.rs`
  2. `crates/app-nsh/src/bridge/dispatch.rs`
  3. `crates/app-nsh/src/bridge/pump.rs`
  4. `crates/app-nsh/src/bridge/recovery.rs`
  5. `crates/app-nsh/src/bridge/reducer.rs`
  6. `crates/app-nsh/src/features/cards/mod.rs`
  7. `crates/app-nsh/src/features/cards/tests.rs`
  8. `crates/app-nsh/src/features/message_extras/tests.rs`
  9. `crates/app-nsh/src/features/transcript/tests.rs`
  - **严禁**修改其他任何文件（严禁改 `crates/core/**`、`contracts/**`、`bridge/mod.rs`）！保持 6 个受保护结构/枚举（`ActivePageRequest`、`BackpressuredCommand`、`ReadTrackMeta`、`PageConsumer`、`UiIntent`、`PageOutcomeNotice`）零字段/变体增删！
- **绝对红线**：
  - **严禁运行任何 `cargo` / `rustc` 命令**（编译与单测由主监督 S 统一串行执行）；允许 `rustfmt --edition 2024 --check`、`rg`、`git`；严禁调用交互式提问或子代理委派工具；
  - **生产代码零新增禁用调用**：严禁在非 `#[cfg(test)]` 代码中新增 `.unwrap()` / `.expect(...)` / `panic!` / `todo!` / `unimplemented!` / `unreachable!()`；UI 字号 `>= 15px`；所有 `RefCell` 借用在跨模块通知/回调前显式释放；全部新增/修改的 `PumpDriver` 测试必须显式持有 `LocalPrefsTestGuard`！

---

## 必须 100% 根治的 4 项 P1（`K01`~`K04`）完备代数设计

### 1. `K01`（`bridge/reducer.rs` + `features/message_extras/tests.rs`）：远端流非分页重连/补快照（`Reconnected` / `RemoteResyncReason::Lagged`）同步过滤未弥合缺口外的孤立旧页
- **根因（`AUDIT_REPORT_R7.md` §3.1）**：
  - Core 的 `RemoteViewStreamSignal::Resynced`（`K/peer/remote_view.rs:524-551`）并不是重建新视图，而是把补快照（例如 `121..=162` 或空增量）**合并**进 Core 现有的 `view.items_by_seq`（其中仍躺着已被 UI 隔离的旧 `1..=40`！），再发出 `view.items()` 累计集合 `[1..=40, 121..=162]`！
  - `213n` 在 `reducer.rs:3378-3393` 对非分页 `RemoteResyncReason`（`Reconnected` / `Lagged`）直接调用了 `remove_isolated_remote_history_seqs` 清空屏蔽表并把完整 `items` 写进 `ui.model`（且未过滤 `observer_clone`），导致一次正常的远端流重连或补快照立刻把 `1..=40` 重新写进模型，使 `earliest_loaded_seq` 跳到 `1`，缺口 `41..=80`（含消息 `60`）再次永久不可达！
- **完备修复**：
  1. **只有真正重建 Core `ActiveRemoteThreadView` 或销毁视图的事件**（`RemoteThreadOpened`、`RemoteThreadClosed`、主机移除/吊销、UI 订阅总线 `SubscriberFrame::Lagged` 排空）才允许无条件清空 `isolated_remote_history_seqs[(host_id, thread_id)]`！
  2. 在 `CoreEvent::RemoteThreadResynced` 的**非分页分支**（`remote_page_meta.is_none()`，即 `RemoteResyncReason::Reconnected` 或 `RemoteResyncReason::Lagged`）：
     - 先从 `ui.model.borrow().active_remote_thread`（同 `host_id`、`thread_id`）提取当前 `prev_has_older = v.thread.has_older_history`、`prev_has_newer = v.thread.has_newer_history` 与 `prev_total = v.thread.total_transcript_items`；并从 `ui.page_coordinator.borrow().isolated_remote_history_seqs_for(&host_id, &thread_id)` 读取 `existing_isolated`！
     - 若 `!existing_isolated.is_empty()`：
       - 计算本次 `items` 中所有**不在 `existing_isolated` 内**的合法非屏蔽序号集合 `non_isolated_seqs: BTreeSet<i64>`：
       - **缺口弥合检测**：
         - 若 `let Some(&min_non_iso) = non_isolated_seqs.iter().next()`：从 `probe = min_non_iso - 1` 向下连续探测 `existing_isolated.contains(&probe)`——只有紧贴 `min_non_iso` 下方无缺口相连的连续段（即本次重连快照真把 `41..=120` 全部补齐使 `min_non_iso <= 41`！）才归入 `unblocked` 并从 `coord.remove_isolated_remote_history_seqs` 解封移除；否则（如 `min_non_iso == 121`，`120` 不在集合中，缺口 `41..=120` 仍在！）**保留 `1..=40` 在 `isolated_remote_history_seqs` 中**！
         - 对上界 `max_non_iso + 1` 向上连续探测同理对称解封！
       - 用剩余未解封的 `effective_isolated` **同时过滤写入 `ui.model` 的 `filtered_items` 以及传给 `NotifyObservers`（`observer_clone`）的 `CoreEvent::RemoteThreadResynced { items: filtered_items, .. }`**！
       - 落地后：若 `effective_isolated` 中仍有 `< min_non_iso` 的旧序号（或 `v.items_by_seq.len() < reported_total && prev_has_older`），确保 `v.thread.has_older_history = true`（对 `Newer` 同理保留 `has_newer_history`），且**不触碰 `PageCoordinatorState` 中正在等待的 `P1(before=121)` 槽位**！
  3. **必补 `K01` 回归测试**（`features/message_extras/tests.rs`）：
     - 在 `i01` 场景（或新增 `k01_*` 测试，显式持 `LocalPrefsTestGuard`）中：完成旧页 `[1..=40, 121..=160]` 隔离后、真 `P1(81..=120)` 到达前，**依次注入**：
       1) `RemoteThreadResynced { items: [1..=40, 121..=160], reason: RemoteResyncReason::Reconnected, .. }`（仅回送 Core 累计缓存）；
       2) `RemoteThreadResynced { items: [1..=40, 121..=162], reason: RemoteResyncReason::Lagged { missed_events: 2 }, .. }`（同时新增尾消息 `161, 162`）；
     - 断言：新增尾消息 `161, 162` 正常进入模型、观察器收到的原始事件**不含 `1..=40`**、`earliest_loaded_seq` **仍为 `Some(121)`**、`has_older_history == true`、`P1(before=121)` 槽位仍在途、随后真 `81..=120` → 自动续发 `before=81` → 真 `41..=80` 到达后目标 `seq=60` 正常命中、`210` 恰好续验 **1 次**、`208` 恰好发送 `SendRemoteAnnotatedPrompt` **1 次**！

---

### 2. `K02`（`bridge/recovery.rs` + `bridge/pump.rs` + `bridge/dispatch.rs` + `store/mod.rs` + `features/cards/tests.rs`）：与 Core 严格同构的 `HydratePinnedThreads` 已受理批次 FIFO 队列 + 在途分块去重
- **根因（`AUDIT_REPORT_R7.md` §3.2）**：
  1) 首块 `R0` 查询前 256 个归档根 `X`（块外还有活跃 `C` 与委派子线程 `D`）。`R0` 返回前先收到委派摘要 `[D]`，`213n` 在 `R0(X)` 仍在途时又重复发出了相同首块的 `R1(X)`；随后 `R0` 的空结果 `[]` 到达触发派发 `R2([C])`，将唯一的单槽 `queried_recovery_hydrate_batch` 改写成了 `{C}`！紧接着 Core 按严格 FIFO 返回 `R1(X)` 的第二份空结果 `[]`，`213n` 把 `R1(X)` 的空结果当成了 `R2([C])` 的空结果，**直接误删了活跃 `C` 的缓存、持久化标签与不确定交互锁**！
  2) 此外若恢复期间触发了普通核对读 `dispatch_solicited_interaction_reconcile`（发出了非恢复 `HydratePinnedThreads([Z_archived])`），其空回执也共享 `PinnedThreadsHydrated { threads: [] }` 入口！
- **与 Core 100% FIFO 同构的完备修复**：
  - **Core 物理定理**：Core 在单命令循环上按严格 FIFO 同步执行每一条已受理的 `UiCommand::HydratePinnedThreads { thread_ids }` 并各发回 1 条 `PinnedThreadsHydrated`；而 Core 的委派子线程摘要 `emit_delegation_summary` 永远只发 `threads.len() == 1` 的非空事件，**绝不可能发出空 `threads: []`**！此外，任何包含活跃线程 `t` 的查询批次在 SQLite `WHERE archived_at_ms IS NULL` 下也**绝不可能返回空 `threads: []`**！
  1. **在 `RecoveryCoordinator` 用严格按 Core 受理顺序排列的 FIFO 队列替代单槽 `queried_recovery_hydrate_batch`**：
     - 定义队列元素：
       ```rust
       #[derive(Debug, Clone, PartialEq, Eq)]
       pub enum InFlightHydrateBatch {
           Recovery {
               generation: u64,
               queried_ids: BTreeSet<String>,
           },
           Solicited {
               ticket: u64,
               queried_ids: BTreeSet<String>,
           },
       }
       ```
     - 在 `RecoveryCoordinator` 维护：
       - `pending_dispatch_recovery_hydrate_batches: VecDeque<(u64, BTreeSet<String>)>`（刚由 `on_initial_state_loaded` / `on_pinned_threads_hydrated` / `DropAmbiguousAndRefetch` 生成、尚未收到 `record_command_accepted` 回调的恢复水合批次）；
       - `accepted_in_flight_hydrate_batches: VecDeque<InFlightHydrateBatch>`（已确认被 Core 受理、按严格 Core FIFO 顺序等待回执的批次队列！`Lagged` `begin_resync_at` 时：因 `InitialStateLoaded` 到达证明此前所有同步本地 `HydratePinnedThreads` 已在 Core 排空，在 `on_initial_state_loaded` 入口清空旧世代残留即可）。
     - **受理挂钩**：
       - 当 `record_command_accepted` 收到 `RecoveryPhase::PinnedHydration` 时：从 `pending_dispatch_recovery_hydrate_batches` `pop_front` 对应 `(gen, ids)`，推入 `accepted_in_flight_hydrate_batches.push_back(InFlightHydrateBatch::Recovery { generation: gen, queried_ids: ids })`！（兼容不调 `dispatch_recovery_command` 的纯 `PumpDriver` 单测：若收到事件时 `accepted_in_flight_hydrate_batches` 为空而 `pending_dispatch_recovery_hydrate_batches` 非空，自动将队首 `pending` 视作当前批次弹出消费！）
       - 当 `arm_accepted_idle_hydrate_permit(permit)` 被调用时：除了原有 `solicited_idle_hydrate_permits`，若当前处于 `is_recovering()`（尤其是 `AwaitingPinnedHydration`），同步推入 `accepted_in_flight_hydrate_batches.push_back(InFlightHydrateBatch::Solicited { ticket: permit.ticket, queried_ids: permit.remaining_thread_ids.clone() })`！
  2. **杜绝在途相同块重复派发（消除冗余 `R1`）**：
     - 当非空 `PinnedThreadsHydrated { threads }`（如委派摘要 `[D]`）到达时：
       - 先从 `expected_recovery_hydrate_ids` 与 `requested_recovery_hydrate_ids` 扣除 `hydrated_ids`；
       - **剔除不可能返回空集的在途批次**：在 `accepted_in_flight_hydrate_batches` 中，任何 `queried_ids` 与本次**非空 `hydrated_ids` 有交集**的最早匹配批次（若本次 `threads` 覆盖了该批次中的活跃线程，该批次即使还未返回也绝不可能返回空集 `[]`；更进一步，若本次 `threads` 本身就是该批次的 DB 回复，它已在 Core 消费完毕！）：
         - 注意区分：若 `D ∉ B0.queried_ids`（如 `K02` 中 `B0` 查的是 256 个 `X`，而先到的是块外的委派 `[D]`！），`B0.queried_ids` 与 `{D}` **完全不相交** → **`B0(X)` 100% 仍在 Core 飞行中，原样保留在 `accepted_in_flight_hydrate_batches` 队首**！
         - 此时计算**尚未被任何在途 `Recovery` 批次（`accepted_in_flight_hydrate_batches` ∪ `pending_dispatch_recovery_hydrate_batches`）覆盖的剩余 `expected` 集合 `unqueried_expected`**！
           - 若 `B0(X)` 已在途，切莫再重复发一条查 `X` 的 `R1(X)`！要么此时 `unqueried_expected` 为 `{C}` 直接流水线补发 `HydratePinnedThreads([C])`（此时队列精确为 `[ Recovery(X), Recovery({C}) ]`），要么等 `B0(X)` 返回后再发 `[C]`！
           - 而若 `[A]` 命中了在途批次 `B0({A, B})`（`A ∈ B0.queried_ids`）：因为 `[A]` 可能是委派摘要也可能是 `B0` 本身的回复，将 `B0` 标记为 `may_be_non_empty = true`（或移出 `empty_eligible`：一个包含已知活跃线程 `A` 的 SQLite 查询**绝不可能返回空 `threads: []`**！），并对剩余 `{B}` 补发 `HydratePinnedThreads([B])`！
  3. **空回执 `PinnedThreadsHydrated { threads: [] }` 的 100% 精确 FIFO 归属**：
     - 当 `AwaitingPinnedHydration` 收到 `threads.is_empty()` 时：
       - 从 `accepted_in_flight_hydrate_batches`（若空则从 `pending_dispatch_recovery_hydrate_batches`）**按 FIFO 顺序取第一个可能返回空集的批次**（`pop_front`）：
         - **情况 1：队首是 `InFlightHydrateBatch::Solicited { ticket, queried_ids }`**（普通核对读的空回执！）：
           将该 `(ticket, queried_ids)` 作为 `last_matched_hydrate_permit` 交给 `reducer.rs`（仅清理被核对的 `queried_ids` 如 `Z_archived`），同步从 `solicited_idle_hydrate_permits` 移除对应 `ticket`，**绝不触碰 `expected_recovery_hydrate_ids`、绝不结束 `AwaitingPinnedHydration`（置 `last_recovery_hydrate_partial = true` 且 `on_pinned_threads_hydrated` 不额外重发已有在途恢复批次）**！`C` 毫发无损！
         - **情况 2：队首是 `InFlightHydrateBatch::Recovery { generation, queried_ids }`**：
           **仅将 `self.expected_recovery_hydrate_ids ∩ queried_ids` 确认为归档缺席**并推入 `accumulated_recovery_absent_ids`！
           - 即使此前队列里真的有两份相同的 `[ Recovery(X), Recovery(X), Recovery({C}) ]`：第 1 份 `[]` 弹出第 1 个 `Recovery(X)`（确认 `X` 缺席）；第 2 份 `[]` 弹出第 2 个 `Recovery(X)`（`expected ∩ X` 为空，而 `expected` 仍含 `{C}` 且队中仍有 `Recovery({C})` 在途 → **保持 `AwaitingPinnedHydration` 继续等 `Recovery({C})`！绝不会误删 `C`**）！
         - **情况 3：队列已空（无任何匹配的已受理/待派空候选批次）**：
           直接 `RecoveryEventDisposition::DropStale` 丢弃该无主空回执，绝不触碰任何目标！
  4. **必补 `K02` + `L12` 回归测试**（`features/cards/tests.rs`）：
     - 子场景 1（`K02` 精确复现）：首屏外 256 个归档根 `X` + 活跃标签 `C`（带旧缓存、持久化偏好标签与 `Lagged` 不确定审批锁）+ 委派目标 `D` → `R0(X)` 受理 → 先送 `[D]` → 无论是否额外注入重复空回执（按分帧测试 `[D]` → 空 → 空 → `[C]`，包括强制在途两份 `X` 查询 + 1 份 `[C]` 查询，以及插入 1 条普通 `dispatch_solicited_interaction_reconcile` 针对归档线程 `Z` 的空回执！）→ 断言 **`C` 的模型缓存、会话标签、持久化偏好与审批锁全程未被提前删除，最终 `[C]` 到达后正常对账解锁并进入 `Idle`**！
     - 子场景 2（`L12` 第 17 次部分覆盖保守退出单测）：构造 18 个待水合目标，连续喂入 17 份每次仅覆盖 1 个目标的非空部分摘要（触发 `MAX_PARTIAL_HYDRATE_REFETCHES = 16` 上限）→ 断言第 17 份触发 `unconfirmed_exit` 正常退出到 `Idle`（不死等），且剩余第 18 个未确认目标的缓存、标签和不确定锁完好保留！
     - 顺手清理 `bridge/recovery.rs` 中已无调用方的两个死方法 `add_expected_recovery_hydrate_ids` 与 `mark_initial_page0_covered`（闭合 `L13`）！

---

### 3. `K03` + `K04`（`features/cards/mod.rs` + `store/mod.rs` + `bridge/reducer.rs` + `features/cards/tests.rs`）：单写者精确交互 ID 未决 RPC 队列 + 吸收歧义错误后手动释放 `Q` 的在飞慢写保护延续
- **根因（`AUDIT_REPORT_R7.md` §4.1 & §4.2）**：
  - **`K03` 根因**：真实工作台安装了 `209`（`features::cards::install`）。当 `Q` 成功收到 1 条 `CoreEvent::RemoteInteractionResolved(H, T, "ia-q")` 时：① 父层 `reducer.rs:3701` 先调 `ui.clear_interaction_submissions_matching` 清除了已受理的 `Q`（此时 `A` 的保护预算仍为 `1`）；② 紧接着 `NotifyObservers` 触发 `cards/mod.rs:1098-1120`，先调 `domain.settle_interaction`（内部又调 `ui.clear_interaction_submissions_matching`），外层紧接着第 3 次调 `ui.clear_interaction_submissions_matching`！后两次调用因 `Q` 已不在 `accepted_interaction_attempts`（`removed_accepted_remote == 0`），命中了 `store/mod.rs:5480-5492` 不核对 ID 的盲减逻辑，**把留给 `A`（`"ia-a"`）的错误保护预算从 `1` 误扣成了 `0`**！导致下一帧 `A` 的迟到超时错误到达时，直接把新递补在途的 `R` 误打成了 `Failed`！
  - **`K04` 根因**：`A` 被快照清除留预算 `1`，`Q` 在途，`R` 排队。`A` 的真实无 ID 错误先到：扣掉预算 `1 -> 0`，将 `Q` 标为 `AbsorbedAmbiguousError + uncertain`（未决计数 `1 -> 0`）。此时 **`Q` 的真实网络请求仍在等待**！用户在 `Q` 终态前点击手动核对刷新，快照仍含 `[Q, R]`，`store/mod.rs:5150-5178` 将 `Q` 送入 `to_fail` 解锁并递补 `R`；但 `5302-5334` **只给 `PreLagUnobservedRpc` 留了旧错额度，没给 `AbsorbedAmbiguousError` 的 `Q` 留旧错额度**！紧接着 `Q` 的真实无 ID 错误迟到到达，直接把正在飞行的唯一候选 `R` 误判成了 `Failed`！
- **双重铁锁完备修复（同时 100% 根治 `K03` 与 `K04`，并保持 `I03` 零死锁！）**：
  1. **铁锁一（单写者边界，`features/cards/mod.rs` + `bridge/reducer.rs`）**：
     - 在 `CardDomainStore`（`features/cards/mod.rs`）新增纯本地卡片状态清理方法 `pub(crate) fn settle_card_local_only(&self, host_id: Option<&str>, shared_workspace_id: Option<&str>, thread_id: &str, interaction_id: &str) -> bool`（仅清理 `self.submissions`、`self.approval_notes`、`self.question_drafts` 并在有变化时 `self.bump()`，**绝不回调 `UiStore` 的任何 `clear_interaction_*` 方法**）；
     - 在 `features::cards::install` 的 `register_event_observer("wo-209-cards")` 中：收到 `CoreEvent::InteractionResolved` 与 `CoreEvent::RemoteInteractionResolved` 时，**只调用 `domain.settle_card_local_only(...)`，删掉观察器里多余的 `ui.clear_interaction_submissions_matching(...)` 调用**！（父层 `bridge::reducer` 是 `CoreEvent` 结算 `UiStore` 共享交互锁的**唯一写者**！保留原公开方法 `domain.settle_interaction` 供不走 `reducer` 的独立单测使用，但普通 `clear_interaction_submissions_matching` **绝对不触碰任何未决 RPC 预算**！）
  2. **铁锁二（按精确 `interaction_id` 追踪未观测到本机 RPC 终态的远端写队列，`store/mod.rs` + `bridge/reducer.rs`）**：
     - 将 `TransientPayloads` 中的盲计数 `abandoned_lag_remote_write_errors: HashMap<(String, String), usize>` **升级为精确 ID 队列**：
       `pub unobserved_remote_rpc_ids: HashMap<(String, String), VecDeque<String>>`（每个 `(host_id, thread_id)` 上限 16 条，按 `interaction_id` 去重保序；通道关闭/主机移除时清空）。
     - **何时登记未观测到本机 RPC 终态的 `interaction_id`（修复 `K04`！）**：
       - 在 `apply_interaction_reconcile_decisions` 的 **`to_clear` 与 `to_fail` 两个分支**中：
         只要被移除的远端键拥有 `protected_origin.is_some()`——**无论是 `ProtectedRemoteWriteOrigin::PreLagUnobservedRpc`（如 `A`）还是 `ProtectedRemoteWriteOrigin::AbsorbedAmbiguousError`（如 `K04` 中吸收过 1 次匿名错误后被手动释放、但自身本机 RPC 终态尚未观测到的 `Q`！）**——都将 `key.interaction_id.clone()` 推入 `tr.unobserved_remote_rpc_ids[(H, T)]`（若队列中尚未包含该 `interaction_id`，满 16 弹最老）！
     - **何时按精确 `interaction_id` 核销迟到成功（根治 `K03`！）**：
       - 普通 `clear_interaction_submission` 与 `clear_interaction_submissions_matching` **只清理当前锁表，绝对不扣减 `unobserved_remote_rpc_ids`**（哪怕被重复调用 100 次，对 `unobserved_remote_rpc_ids` 的影响恒为 **0**！）！
       - 仅在 `UiStore` 新增专供 `bridge::reducer` 处理 `CoreEvent::RemoteInteractionResolved` 调用的单写者方法（或在 `reducer.rs` 的 `CoreEvent::RemoteInteractionResolved` 分支调用 `ui.acknowledge_remote_interaction_rpc_resolved(&host_id, &thread_id, &interaction_id)`）：
         检查 `tr.unobserved_remote_rpc_ids.get_mut(&(host_id, thread_id))` 中**是否包含完全相同的 `interaction_id`**——**仅当命中该精确 `interaction_id`（例如迟到的 `"ia-a"` 自己成功返回）时**，才移除该 `"ia-a"` 条目（队列空则移除键）！当 `"ia-q"` 成功返回时，`"ia-q" != "ia-a"`，**`"ia-a"` 的保护条目 100% 原封不动**！
     - **当无 ID `CoreEvent::Error("ResolveRemoteInteraction(H/T)")` 到达时的精确守恒（同时满足 `I03`、`I04`、`K03`、`K04`！）**：
       - 若 `tr.unobserved_remote_rpc_ids.get_mut(&(H, T))` 非空：
         1) `pop_front()` 消费 **1 个**未观测旧 RPC ID（空则移除键）；
         2) **同步将 `tr.remote_unsettled_write_counts[(H, T)]` `saturating_sub(1)`**（空则移除键，确保绝不留下死锁计数阻断人工核对！）；
         3) 对当前 `(H, T)` 在途候选（如 `Q` 或 `R`）：保持 `SharedSubmissionState::InFlight`（`unlocked: 0`，**绝不直接打成 `Failed`**），分配新 `ticket` 标入 `uncertain_accepted_interactions`，并置 `protected_remote_writes.insert(cand, ProtectedRemoteWriteOrigin::AbsorbedAmbiguousError)`（暴露卡片「刷新核对状态」按钮）！
       - **验证 `K04` 双向完整闭环**：
         - **顺序 α（首错来自 `A` → 手动核对释放 `Q`（记 `"ia-q"` 入 `unobserved`）并递补 `R` → `Q` 的真错误随后到达 → `R` 自身终态）**：`Q` 的真错误到达时命中 `unobserved` 中的 `"ia-q"`（弹出 `"ia-q"`、`unsettled: 1 -> 0`），**`R` 保持 `InFlight` 不被误解锁**！紧接着：① 若 `R` 真成功 `RemoteInteractionResolved("ia-r")` → `R` 干净清锁；② 若 `R` 真失败第 3 条 `Error` 到达（此时 `unobserved` 已空！）→ `R` 作为唯一候选立即直接解锁为 `Failed`！
         - **顺序 β（首错已来自 `Q` 自身，`A` 错误早已在 `Lagged` 丢失 → 手动核对释放 `Q`（记 `"ia-q"` 入 `unobserved`）并递补 `R` → `R` 自身终态）**：① 若 `R` 真成功 `RemoteInteractionResolved("ia-r")` → `R` 直接干净清锁（顺手若 `(H, T)` 已无任何在途或串行排队交互且无未决写，保留或自然随队列界限管理）；② 若 `R` 真失败发出 `Error`（此时消费 `"ia-q"`，`unsettled: 1 -> 0`，`R` 转 `InFlight + uncertain`）→ 用户在保持连接下对 `R` 点击手动刷新（`RemoteThreadOpened` 确认 `R` 仍 pending）→ `remaining_in_flight == 0 && is_manual_ticket` → **`R` 立即解锁为 `Failed` 可重试，零死锁、零误解锁、零自动重放**！
  3. **必补 `K03` + `K04` 真实挂载 `209` 端到端回归测试**（`features/cards/tests.rs`，全程保持连接不断流，且**必须通过 `features::cards::install(&cx)` 真实挂载生产 `wo-209-cards` 观察器**！）：
     - **`K03` 测试**：真实安装 `209` → `A` 在途，`Q`、`R` 串行排队 → `Lagged` + 重开快照仅含 `[Q, R]`（清 `A` 留 `"ia-a"`，递补 `Q`）→ `Q` 成功返回 `RemoteInteractionResolved("ia-q")`（穿过 `reducer` + 真实 `wo-209-cards` 观察器！）→ 断言 `"ia-a"` 仍在 `unobserved_remote_rpc_ids` 中且 `R` 递补受理 → 注入 `A` 的迟到 `Error("ResolveRemoteInteraction(H/T)")` → 断言 **`R` 仍保持 `InFlight`（绝不被误判失败）** → 分别验证 `R` 自身成功/失败终态，以及迟到 `RemoteInteractionResolved("ia-a")` 只精确核销 `"ia-a"` 一次！
     - **`K04` 测试**：真实安装 `209` → 分别覆盖「首错真实属于 `A`（后面还有 `Q` 的迟到错误）」与「首错真实属于 `Q`（`A` 错误已在 `Lagged` 丢失，后面无 `Q` 事件）」两条分支：在首错到达后**均执行用户手动刷新释放 `Q`（递补 `R`）**，并在两条分支下各自继续运行到 `R` 自身成功和 `R` 自身失败（共 `2 × 2 = 4` 条子路径，全程不断连！），逐一核对 `A`/`Q`/`R` 的锁状态、attempt token 与实际发送次数（每笔写仅发送 1 次，0 自动重放）！

---

## 顺手清零同文件剩余小项（`L09`、`L10`、`L11`、`L14`，合计 `< 25` 行）
1. **`L09`（`store/mod.rs`）**：
   - 在 `on_remote_open_error` 弹出队首 `skip == 0` 的失败 `(0, failed_ticket)` 时，同步执行 `tr.manual_reconcile_tickets.remove(&failed_ticket);`；
   - 在 `reconcile_remote_thread_interactions_with_pending` 的 `tracked.is_empty()` 提前返回分支中，若 `let Some(t) = confirmed_ticket`，同步执行 `tr.manual_reconcile_tickets.remove(&t);`！并在 `cards/tests.rs` 补两行断言。
2. **`L10`（`store/mod.rs:520-531`）**：`record_invalidated_generation` 同 `(consumer, direction)` 淘汰优先筛选 `*g < generation` 的更老代次，若同组无更老代次再选同组 `**key != inserted` 或全局最小 `**key != inserted`。
3. **`L11`（`store/mod.rs` + `bridge/dispatch.rs` + `bridge/reducer.rs`）**：新增 `ui.clear_reopening_remote_without_selection()`，在所有显式改写 `*ui.latest_selection.borrow_mut() = Some(...)` 的位置及任意 `RemoteThreadClosed` 入口统一清除 `reopening_active_remote_without_selection`（在 `RemoteThreadClosed` 若满足无显式选择且同目标重开在途再重新置位）。
4. **`L14`（`features/message_extras/tests.rs:3621, 3967, 4385` + `features/transcript/tests.rs:5106`）**：为这最后 4 个直接使用 `PumpDriver` 的历史 `213g` 测试（`transcript/tests.rs` 若尚无 `LocalPrefsTestGuard` 封装则按同模式加一个 10 行辅助结构持有 `crate::theme::preferences::test_preferences_lock()`）补齐显式 `let _prefs_guard = LocalPrefsTestGuard::acquire();`，达成全仓 **100%（全部 PumpDriver 用例）显式持锁**！

---

## 交付检查清单
1. 对本单修改的全部 `.rs` 文件运行 `rustfmt --edition 2024 --check`，确认退出码 `0`；
2. 检查 `git diff --name-only 44054bb01c7a9909808180558d26dad771061c5f..HEAD` 严格仅含 9 项白名单路径，`git diff --check` 无输出，`git status --short` 干净；
3. **严禁运行任何 `cargo` / `rustc` 命令**；
4. 提交至 `wo/213o-wave2b-r7-final-closure` 并回报精确 `HEAD SHA`、改动文件清单与 `K01`~`K04` + `L09`~`L14` 逐项证据。
