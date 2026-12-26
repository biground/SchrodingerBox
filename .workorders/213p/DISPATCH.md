# 派工任务书：`213p` — `F-Wave2B` R8 最后 6 项跨模块终态守恒 P1（`M01`~`M06`）与 `N09`/`N11` 终极收官闭环

- **基线与工作树**：切自 `feat/nsh-migration @ c99df9320ada109b0add5c827f96ce51e46e3949`；专属隔离工作树 `D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__213p-wave2b-r8-final-closure`（分支 `wo/213p-wave2b-r8-final-closure`）。
- **必读基准文档**：先完整精读 `D:/WorkSpace/Everything/gpui-harness-workbench/.workorders/F-Wave2B/AUDIT_REPORT_R8.md` §三（`M01`）、§四（`M02`、`M03`、`M04`）、§五（`M05`、`M06`）、§六（`N09`、`N11`）及 §八（放行前最小复验集 1~7）。
- **严格可写白名单（共 7 个路径，零越界）**：
  1. `crates/app-nsh/src/store/mod.rs`
  2. `crates/app-nsh/src/bridge/dispatch.rs`
  3. `crates/app-nsh/src/bridge/pump.rs`
  4. `crates/app-nsh/src/bridge/recovery.rs`
  5. `crates/app-nsh/src/bridge/reducer.rs`
  6. `crates/app-nsh/src/features/cards/tests.rs`
  7. `crates/app-nsh/src/features/message_extras/tests.rs`
  - **严禁**修改其他任何文件（严禁改 `crates/core/**`、`contracts/**`、`bridge/mod.rs`）！保持 6 个受保护结构/枚举（`ActivePageRequest`、`BackpressuredCommand`、`ReadTrackMeta`、`PageConsumer`、`UiIntent`、`PageOutcomeNotice`）零字段/变体增删！
- **绝对红线**：
  - **严禁运行任何 `cargo` / `rustc` 命令**（编译与单测由主监督 S 统一串行执行）；允许 `rustfmt --edition 2024 --check`、`rg`、`git`；严禁调用交互式提问或子代理委派工具；
  - **生产代码零新增禁用调用**：严禁在非 `#[cfg(test)]` 代码中新增 `.unwrap()` / `.expect(...)` / `panic!` / `todo!` / `unimplemented!` / `unreachable!()`；UI 字号 `>= 15px`；所有 `RefCell` 借用在跨模块通知/回调前显式释放；全部新增/修改的 `PumpDriver` 测试必须显式持有 `LocalPrefsTestGuard`！

---

## 一、`M01`（`store/mod.rs` + `bridge/reducer.rs` + `features/message_extras/tests.rs`）：非分页快照预填在途分页槽位范围追踪，杜绝真实分页回包被误判为 `duplicate_noop`

### 1.1 根因（`AUDIT_REPORT_R8.md` §三 `M01`）
- 旧视图 `before=81` 晚到返回 `41..=80`（被屏蔽入 `isolated_remote_history_seqs`）→ 真 `P1(before=121)` 落地 `81..=120`（UI 拥有 `81..=160`）→ 210 续发真 `P2(before=81)` 占住单飞槽位；
- `P2(before=81)` 在途期间，非分页 `Reconnected`（或 `RemoteResyncReason::Lagged`）携带 Core 累计 `41..=160` 到达，连续探测解封了 `41..=80` 并写入 `ui.model`（此时 `ui_existing_seqs` 已含 `41..=160`，但 `P2(before=81)` 仍占唯一槽位！）；
- 紧接着真 `P2(before=81)` 返回 `41..=160, has_more = true`：扣掉 `ui_existing_seqs` 后 `candidate_new` 为空，被误判为 `this_page_satisfies_cursor = false` 且 `duplicate_noop = true` 走入隔离分支，**不弹 `P2(before=81)` 槽位、不发 `PageOutcomeNotice`**，导致 `P3(before=41)` 永远发不出、目标 `seq=20` 永久停滞！

### 1.2 完备代数修复（不改受保护结构 `ActivePageRequest`！）
1. **在 `PageCoordinatorState`（`store/mod.rs`）维护在途远端槽位被非分页快照预填的序号表**：
   - 新增私有字段（随 `drain_remote_pages_for_target*`、`drain_remote_pages_for_hosts`、`drain_all`、槽位 `take_remote_in_flight` / `take_remote_disambiguating_pending` 及 `prune_remote_aux_maps` 同步清理，上限 32 目标 / 每目标 4096 序号）：
     `remote_slot_prefilled_seqs: HashMap<(String, String, PageDirection, i64, u64), BTreeSet<i64>>`（键为 `(host_id, thread_id, req.direction, req.cursor_seq, req.generation)`）。
   - 提供辅助方法：
     - `record_remote_slot_prefilled_seqs(&mut self, host_id: &str, thread_id: &str, newly_landed_seqs: &BTreeSet<i64>)`：检查当前 `(host_id, thread_id)` 的 `peek_remote_in_flight` 与 `peek_remote_disambiguating_pending`；对每个活动 `req`，仅收集 `newly_landed_seqs` 中**位于 `req.cursor_seq` 目标方向一侧**的序号（`Older` 取 `< req.cursor_seq`，`Newer` 取 `> req.cursor_seq`）并写入 `remote_slot_prefilled_seqs[key]`；
     - `remote_slot_prefilled_seqs_for(&self, host_id: &str, thread_id: &str, req: &ActivePageRequest) -> BTreeSet<i64>`；
     - 在 `take_remote_in_flight`、`take_remote_disambiguating_pending`、`clear_remote_disambiguation_for_req`、目标关闭/主机移除/全量 drain 中同步移除对应键！
2. **在 `CoreEvent::RemoteThreadResynced` 非分页分支（`reducer.rs:3384-3515`）记录预填范围**：
   - 在 `apply_remote_thread_resynced_with_meta` **之前**拍下当前活动视图已有的序号集 `before_non_page_seqs: BTreeSet<i64>`；
   - 在 `applied == true` 落地后，计算本次非分页快照**真正新写入 `ui.model` 的序号集** `newly_landed: BTreeSet<i64>`（即落地后 `v.items_by_seq.keys()` 减去 `before_non_page_seqs`，其中自然包含刚从 `existing_isolated` 解封的 `41..=80` 以及重连补进来的任何新序号！）；
   - 若 `!newly_landed.is_empty()`，调用 `ui.page_coordinator.borrow_mut().record_remote_slot_prefilled_seqs(&host_id, &thread_id, &newly_landed)`！
3. **在 `CoreEvent::RemoteThreadResynced` 分页分支（`reducer.rs:3020-3260`）精确识别覆盖了游标的真回包并保留旧包/断层隔离**：
   - 对当前 `active_slot` 的 `p_req`（且 `p_req.direction == dir`）：
     取出本次返回 `items` 中命中的槽位预填集：
     `let slot_prefilled_hit: BTreeSet<i64> = coord.remote_slot_prefilled_seqs_for(&host_id, &thread_id, &p_req).into_iter().filter(|s| items_seq_set.contains(s)).collect();`
   - 对 `Older`（`Newer` 严格对称）：
     - `new_below: Vec<i64>` = `candidate_new` 中 `< p_req.cursor_seq` 的有序序号；
     - `covered_below: BTreeSet<i64>` = `new_below` ∪（`slot_prefilled_hit` 中 `< p_req.cursor_seq` 的序号）；
     - **精确边界连续性校验（防内部断层！）**：
       - 当前连接上界：若 `!slot_prefilled_hit.is_empty()`，检查 `slot_prefilled_hit` 本身与 `p_req.cursor_seq` 是否无缺口紧邻（即 `slot_prefilled_hit.last() + 1 == p_req.cursor_seq`），且若 `!new_below.is_empty()`，检查 `new_below.last() + 1 == *slot_prefilled_hit.first()`（防止例如 `prefilled = 41..=80` 而旧跨视图请求返回 `1..=20` 留下 `21..=40` 内部断层却蒙混过关！）；
       - 写成统一代数判据：`has_boundary_gap` 为真当且仅当 `!covered_below.is_empty()` 且（`**covered_below.iter().next_back() + 1 < p_req.cursor_seq` **或** `covered_below` 内部在 `new_below` 与 `slot_prefilled_hit` 交界处不连续：即 `new_below.last()` 与 `slot_prefilled_hit.first()` 均存在且 `new_below_max + 1 < prefilled_min`）！
     - `satisfies = !has_more || covered_below.first().is_some_and(|&s| s < p_req.cursor_seq);`
     - `total_gap = has_active_remote_view && !has_more && (has_boundary_gap || (new_below.is_empty() && (!effective_isolated.is_empty() || has_abandoned || has_twin))) && ui_existing_seqs.len().saturating_add(new_below.len()) < reported_total;`（防止旧 `before=1` 空页 `has_more=false` 在 `reported_total=160, ui=120` 时误结清 `P2`！）
     - `duplicate_noop = has_active_remote_view && covered_below.is_empty() && has_more;`（对于真 `P2(81)`，`covered_below` 含 `41..=80` 非空且连续紧贴 `81`，故 `has_boundary_gap = false`、`satisfies = true`、`duplicate_noop = false` → **正常弹槽并发出 `PageOutcomeKind::Landed`**！而若此后再来一份真正的重复 `41..=80`，因 `P2(81)` 已弹槽且 `prefilled` 已清空，下一槽 `P3(41)` 下 `covered_below (< 41)` 为空，重复包仍被 100% 隔离！）
4. **必补 `M01` 回归测试**（`features/message_extras/tests.rs`，持 `LocalPrefsTestGuard`）：
   - 完整复现 `AUDIT_REPORT_R8.md` §三 & §八第 1 项：160 条连续消息（尾页 `121..=160`），207/208/210/Rail + 真实 `PumpDriver`；旧视图发出 `before=81` 后关闭，重开同 `H/T`，目标 `seq=20`，发真 `P1(121)` → 旧 `41..=80` 晚到被隔离 → 真 `P1(121)` 返回 `81..=120` 落地并续发 `P2(81)` → **`P2(81)` 在途期间分别验证插入 `RemoteResyncReason::Reconnected` 与 `RemoteResyncReason::Lagged`（累计 `41..=160`）解封 `41..=80`** → 真 `P2(81)` 返回（`41..=160, has_more = true`）→ 断言 `P2(81)` **唯一正常弹槽落地、自动单发 `P3(before=41)`** → 真 `P3(41)` 返回 `1..=40`（`has_more = false`）→ 最终下界 `earliest == Some(1)`、目标 `seq=20` 命中、210 恰好续验 **1 次**、208 恰好发送 `SendRemoteAnnotatedPrompt` **1 次**！

---

## 二、`M02` + `M03` + `M04` + `N11`（`bridge/recovery.rs` + `bridge/pump.rs` + `bridge/reducer.rs` + `bridge/dispatch.rs` + `store/mod.rs` + `features/cards/tests.rs`）：水合单批队首唯一消费、跨层票据同步与部分命中完备结算

### 2.1 三大缺陷的共同根因与 Core 物理定理
- **Core 物理定理**：
  1) `K/command/session.rs:876-883` 的旁路委派摘要 `emit_delegation_summary` **永远只有 1 条摘要**（`threads.len() == 1`），不消费任何 `HydratePinnedThreads` 命令；
  2) `K/command/dispatch.rs:1645-1649` + `K/store/search.rs:567-624` 对每条已受理 `HydratePinnedThreads`（最多 256 根）按 **100% 严格同步 FIFO** 返回 **恰好 1 条** `PinnedThreadsHydrated { threads }`（包含该批全部活跃根及至多 64 个活跃后代）或 **恰好 1 条** `Error("HydratePinnedThreads")`，**绝不会为同一条命令再发第二条空集回执**！
- **`M02` 根因**：`R(X)` 空回执被 `RecoveryCoordinator` 认领后（`pump_matched = None`），`reducer.rs:413` 因无法区分「已经过 `PumpDriver` 分类归属给恢复批」与「未走 `PumpDriver` 的裸 `reduce()` 单测」，又回退调用 `ui.consume_matching_solicited_hydrate_permit(&[])` 误弹了 `UiStore` 里排在后面的 `S(Z)`，用旧缓存将 `Z` 提前打成 `Failed` 开放重提！同理 `reducer.rs:4315` 在 `Error("HydratePinnedThreads")` 时无条件弹 `UiStore` 普通票，与 `PumpDriver` 脱节（`N11`）。
- **`M03` 根因**：`[R(A, B), S(A)]` 收到 `R(A, B)` 的真回执 `[A, B]` 时，`recovery.rs:1624-1731` 在整队扫描匹配了后排 `S(A)` **同时**又弹出了队首 `R(A, B)`（一条回执消费了两条命令！），且 `reducer.rs` 只按 `pump_matched = S(A)` 核对了 `{A}`，导致 **`B` 的交互锁彻底漏结算**，下一帧真正的 `S(A)` 回执 `[A]` 反而无票被丢弃！
- **`M04` 根因**：普通多根查询 `S(A, B, C)`（`A, B` 活跃、`C` 归档）收到唯一真实回执 `[A, B]`（含 2 条摘要，100% 排除单条委派事件！）后，代码只扣掉 `A, B` 而把未发出的残余 `{C}` 留在 `accepted_in_flight_hydrate_batches` 与 `solicited_idle_hydrate_permits` / `UiStore` 队首，既未结算 `C` 的缺席锁，又导致下一笔独立 `S(D) -> []` 或 `Error` 错弹 `{C}`！

### 2.2 完备统一架构修复
1. **`dispatch.rs` 普通核对分块对齐 256 根上限**：
   - 在 `dispatch_solicited_interaction_reconcile` 中，若去重非空 `local_thread_ids.len() > 256`，按 `.chunks(256)` 分块派发（每块分配独立子票或共享手动标记的新票并各自 `record_accepted_solicited_hydrate_permit`），保证**每一条**已受理 `Solicited` `HydratePinnedThreads` 物理命令严格 `1 <= queried_ids.len() <= 256`，与 Core SQLite `MAX_PINNED_ROOT_IDS = 256` 1:1 精确同构！
2. **明确传递 `PumpDriver` 分类所有权，彻底斩断 `UiStore` 二次盲弹（根治 `M02` & `N11`）**：
   - 在 `TransientPayloads`（`store/mod.rs`）新增帧级瞬态字段：
     - `pub current_frame_hydrate_classified_by_pump: bool`
     - `pub current_frame_hydrate_confirmed_absent_ids: Vec<String>`（专供 `Solicited` 多根查询确证缺席的未返回根结算缺席锁）
     - `pub current_frame_hydrate_followup_ids: Option<(u64, Vec<String>)>`（专供 `Solicited` 多根查询遇到 `threads.len() == 1` 歧义单条回执时派发有界追踪续查）
     - `pub current_frame_hydrate_error_classified_by_pump: Option<Option<u64>>`（`Some(Some(ticket))` = 队首是 `Solicited(ticket)` 报错，仅精确回收该 `ticket`；`Some(None)` = 队首是 `Recovery` 报错，`reducer` **严禁**触碰 `UiStore` 的 `Solicited` 票据；`None` = 未走 `PumpDriver` 的裸 `reduce()` 单测，保留原回退逻辑！）
   - 在 `reducer.rs` 处理 `CoreEvent::PinnedThreadsHydrated` 时：
     - 若 `classified_by_pump == true`：**严禁调用 `ui.consume_matching_solicited_hydrate_permit` 回退匹配**！
       - 当 `pump_matched == Some((ticket, active_covered))` 时：调用新增的 `ui.remove_solicited_hydrate_permit_completely(ticket)` 将该已完结物理批次从 `UiStore` **整批彻底移除**（绝不留未派发残余 `{C}`！），对 `active_covered` 执行 `reconcile_local_threads_interactions(&active_covered, Some(ticket))`，对 `confirmed_absent_ids`（包含空回执时的 `queried_ids` 以及 `threads.len() >= 2` 时的 `queried_ids \ hydrated_ids`！）执行 `clear_absent_local_thread_interactions(&confirmed_absent_ids)`；若 `followup_ids` 非空，推入 `EffectRequest::SolicitInteractionReconcile { ticket, local_thread_ids: followup, remote_targets: Vec::new() }`（若原 `ticket` 是手动票，在 `UiStore` 为续查继承手动权限；用计数器限制同一链最多续查 4 次防无限循环）！
       - 当 `pump_matched == None` 时（即本帧由 `PumpDriver` 判定为 `Recovery` 批次或旁路单条委派摘要）：**绝对不触碰 `UiStore` 的任何 `Solicited` 票**！仅用 `lag_ticket`（部分恢复借用、完成恢复 `.take()`）对 `hydrated_ids` 执行 `reconcile_local_threads_interactions` 及完成时的 `recovery_absent_ids` 缺席清理！
   - 在 `PumpDriver` 处理 `CoreEvent::Error`（`HydratePinnedThreads`）时：**在调用 `reduce()` 之前**先从 `self.recovery` 的 `accepted_in_flight_hydrate_batches` 检查并弹出队首（1 条错误严格消费 1 个队首批次！），设置 `tr.current_frame_hydrate_error_classified_by_pump = Some(Some(ticket))`（队首为 `Solicited`）或 `Some(None)`（队首为 `Recovery` 或空），使 `reducer.rs` 与 `InBandRecoveryAdvance::Failure` 共用**同一次**精确归属，两侧票据在任意帧 100% 同步！
3. **严格「一帧至多消费队首一个物理批次」的水合归属状态机（根治 `M03` & `M04`）**：
   - 在 `RecoveryCoordinator`（覆盖 `Idle`、`AwaitingInitialState`、`AwaitingPinnedHydration`、`AwaitingActiveThreadReload` 全四阶段！）统一遵循以下 **Core FIFO 单批定理**：
     - **规则 A（`threads.is_empty()`，`len == 0`）**：
       100% 是队首物理命令回执！**仅 `pop_front` 队首 1 个批次**：
       - 若队首为 `Solicited { ticket, queried_ids, .. }`：移除该 `ticket`，产出 `pump_matched = Some((ticket, BTreeSet::new()))`、`confirmed_absent_ids = queried_ids`（若处于 `AwaitingPinnedHydration` 则置 `last_recovery_hydrate_partial = true`，不动任何 `Recovery` 批次与 `expected`）；
       - 若队首为 `Recovery { queried_ids, .. }`：`pump_matched = None`，仅将 `expected ∩ queried_ids` 移入 `accumulated_recovery_absent_ids`。
     - **规则 B（`threads.len() >= 2`）**：
       **100% 排除单条委派摘要（`emit_delegation_summary` 恒为 `len == 1`）**，必为一条物理 `HydratePinnedThreads` 命令的**完整最终回执**！
       - 先检查小容量表 `ambiguous_single_popped_batches: VecDeque<(AmbiguousBatchOwner, BTreeSet<String>)>`（上限 8，仅在规则 C2 因 `len == 1` 提前弹出过 `queried_ids.len() >= 2` 的多根批次时记录）：
         若当前队首 `front` 不可能产生本次 `threads`（即 `threads` 中存在 `t.parent_thread_id.is_none()` 的根线程不在 `front.queried_ids` 中），且 `ambiguous_single_popped_batches` 中最早匹配的 `prev` 覆盖了 `threads` 的根线程 → 消费该 `prev`（**不弹当前 `front`！**）：若 `prev` 是 `Recovery` 则按恢复回执扣除 `expected`；若 `prev` 是 `Solicited(ticket)` 则产出 `pump_matched = Some((ticket, prev.queried_ids ∩ hydrated_ids))` 与 `confirmed_absent_ids = prev.queried_ids \ hydrated_ids`！
       - 否则：**仅 `pop_front` 当前队首 `front` 这 1 个批次（严禁扫描或消费后排批次！根治 `M03`！）**：
         - 若 `front` 为 `Solicited { ticket, queried_ids, .. }`：整批彻底移除 `ticket`，产出 `pump_matched = Some((ticket, queried_ids ∩ hydrated_ids))` 及 **`confirmed_absent_ids = queried_ids \ hydrated_ids`**（根治 `M04` `S(A,B,C) -> [A,B]`：`C` 当帧确证缺席清锁，队列 0 残票！若当前处于 `AwaitingPinnedHydration`，保持 `last_recovery_hydrate_partial = true`，后排 `Recovery` 批次原封不动留在队列中等待它自己的回执，绝不漏算后排 `B`！）；
         - 若 `front` 为 `Recovery { .. }`：`pump_matched = None`（`reducer` 用 `lag_ticket` 核对全部 `hydrated_ids`，`M03` 中 `[R(A,B), S(A)] -> [A,B]` 首帧完整核对 `A` 和 `B`，后排 `S(A)` 原封不动留在队列队首等待次帧 `[A]`！），并从 `expected_recovery_hydrate_ids` / `requested_recovery_hydrate_ids` 扣除 `hydrated_ids`。
     - **规则 C（`threads.len() == 1`，单条 `[X]`）**：
       - **C1（无在途队首，或 `X ∉ front.queried_ids`）**：
         因为 `search.rs:610-614` 必先将命中的查询根放入结果集再扩展后代，单条 `[X]` 且 `X ∉ front.queried_ids` **100% 是旁路 `emit_delegation_summary([X])`**！
         **0 批次被弹出**（既不弹 `front`，也**绝对不越过 `front` 去弹后排的 `S(X)` 或 `R(...)`**！）；
         在 `AwaitingPinnedHydration` 中：若 `X` 在 `expected_recovery_hydrate_ids` 中（如 `K02` 块外的 `[D]`），从 `expected_recovery_hydrate_ids` 扣除 `X` 并置 `last_recovery_hydrate_partial = !expected.is_empty()`（若 `front` 仍覆盖剩余 `expected` 则不重发命令）；若 `X` 与恢复集无关且队中无任何批次关心 `X` 则 `DropStale`（若有后排 `Solicited` 关心 `X`，可放行 `Accept` 更新模型摘要但 `pump_matched = None`，等后排 `Solicited` 自己的物理回执到达队首时再精确核对清票！）。
       - **C2（`X ∈ front.queried_ids`）**：
         **仅 `pop_front` 队首 `front` 这 1 个批次（整批弹出，绝不留未派发残片在物理队列！）**：
         - 若 `front.queried_ids.len() >= 2`（存在未见项 `unseen = front.queried_ids \ {X}`）：将该 `(owner, front.queried_ids)` 记入 `ambiguous_single_popped_batches`（上限 8，供万一 `[X]` 实为旁路委派摘要、紧随其后到达 `len >= 2` 真回执时精确吸收！）；
         - 若 `front` 为 `Solicited { ticket, queried_ids, .. }`：整批移除 `ticket`，产出 `pump_matched = Some((ticket, {X}))`、`confirmed_absent_ids = []`；若 `!unseen.is_empty()`，产出 `followup_ids = Some((ticket, unseen))` 触发一条真实受追踪的有界续查 `HydratePinnedThreads(unseen)`（闭合 `M04` 单条部分命中分支！）；若处于 `AwaitingPinnedHydration` 则置 `last_recovery_hydrate_partial = true`（不触碰后排 `Recovery` 批次！）；
         - 若 `front` 为 `Recovery { .. }`：`pump_matched = None`，从 `expected_recovery_hydrate_ids` 扣除 `X`，按既有 `MAX_PARTIAL_HYDRATE_REFETCHES = 16` 续查剩余 `expected` 或保守退出（保持 `I02` 与 `L12` 100% 兼容！）。

4. **必补 `M02` + `M03` + `M04` 回归测试**（`features/cards/tests.rs`，持 `LocalPrefsTestGuard`）：
   - **`M02` 测试**：`Z`（第 257 根，有标签、旧缓存含 pending、**在 `Lagged` 前已受理写并被打上 `Lagged` 不确定锁**），`R(X_256)` 受理后用户在 `Z` 点核对发 `S(Z)` → 首份空集 `[]` 到达：逐帧同时断言 `RecoveryCoordinator` 与 `UiStore` 两套票据（`S(Z)` 两侧均完好保留）、**`Z` 仍为 `InFlight` 不可重提** → 次份结果到达才结算 `S(Z)`；并另验首帧为 `Error("HydratePinnedThreads")` 时仅中止恢复、`S(Z)` 两侧票据同步不误弹（闭合 `N11`）！
   - **`M03` 测试**：首屏外 `A`、`B` 均有 `Lagged` 本地不确定锁（无活动重载）：① `R(A, B)` → `S(A)` → `[A, B]` → `[A]`（分别测 `B` 已解决清锁与 `B` 仍 pending 解锁 `Failed` 两支：断言首帧 `[A, B]` 后 **`B` 已按恢复票完成结算**且 `S(A)` 仍在两侧队列，次帧 `[A]` 才消 `S(A)`）；② 反向 `S(A)` → `R(A, B)` → `[A]` → `[A, B]`；③ 插入单条委派摘要 `[A]` 组合，验证零重复下发、零漏锁、零残票！
   - **`M04` 测试**：① 普通多根 `S(A, B, C)`（`A, B` 活跃、`C` 归档不在模型且持不确定锁）收到唯一 `[A, B]` → 断言 `S(A, B, C)` 已彻底退出两侧物理在途队列（残票 `(0, 0)`）、`A/B/C` 锁全部结算完成，紧接着独立 `S(D) -> []` 与 `S(D) -> Error("HydratePinnedThreads")` 两支均 100% 仅归属 `D`；② 再测 2 根 `S(A, C) -> [A]`（单条歧义部分返回）退出原批并自动发出 1 条真实有界续查 `HydratePinnedThreads([C])` -> `[]` 结算 `C`，两侧残票 `(0, 0)`！

---

## 三、`M05` + `M06`（`store/mod.rs` + `bridge/reducer.rs` + `features/cards/tests.rs`）：远端写入按网络尝试令牌（`(interaction_id, attempt_token)`）一对一守恒冲销

### 3.1 根因（`AUDIT_REPORT_R8.md` §五 `M05` & `M06`）
- **`M05` 根因**：无 UI 总线 `Lagged` 时，普通已受理在途写 `A`（`protected_origin == None`）被先到的 `Reconnected` 或同目标 `RemoteThreadOpened` 快照发现已不在 `pending_interactions` 中，`to_clear` 清除了 `A` 并递补 `Q`，但 `store/mod.rs:5353` 要求 `protected_origin.is_some()` 才登记未观察 RPC！导致 `A` 仍在飞行的本机 RPC 随后报传输错误时，查不到待吸收项，直接把正在执行的 `Q` 误打成 `Failed`！
- **`M06` 根因**：① `A₁` 手动核对释放记入未观察队列，用户对**同一交互 ID** 重试提交 `A₂`（并排队 `Q`）；当收到**一条** `RemoteInteractionResolved(A)` 时，`reducer.rs:3811-3825` 先调 `clear_interaction_submissions_matching` 移除了已受理的 `A₂`（消掉第 1 份责任），**紧接着又无条件调 `acknowledge_remote_interaction_rpc_resolved` 删掉了 `A₁` 的未观察条目（同一条成功事件消掉了两次网络尝试的保护！）**，导致另一条尝试的匿名错误到达时误杀 `Q`！② `record_unobserved_remote_rpc_id` 按 `interaction_id` 去重，多次人工释放同一 ID 时丢失真实未决尝试次数！

### 3.2 完备网络责任守恒修复（$\Delta(U + I) = -1$ 严格一对一定理）
1. **升级未观察队列为按尝试令牌去重的 `(interaction_id, attempt_token)` 队列**：
   - 将 `TransientPayloads` 的 `unobserved_remote_rpc_ids: HashMap<(String, String), VecDeque<String>>` 升级为：
     `pub unobserved_remote_rpc_attempts: HashMap<(String, String), VecDeque<(String, u64)>>`（每 `(host_id, thread_id)` 上限 16 条；**仅当 `attempt_token != 0` 且队中已存在完全相同的 `(existing_id, existing_token) == (id, attempt_token)` 时去重**，同 `interaction_id` 的不同 `attempt_token` 必须作为独立网络尝试分别入队！）。
2. **`to_clear` 无条件保护一切已受理远端在途写（根治 `M05`）**：
   - 在 `apply_interaction_reconcile_decisions` 的 **`to_clear` 分支**中：
     先取出 `let was_accepted_remote = tr.accepted_interaction_attempts.remove(&key).is_some() && key.host_id.is_some();` 与 `let attempt_token = tr.shared_interaction_attempt_tokens.remove(&key).unwrap_or(0);`；
     **只要 `was_accepted_remote == true`（无论 `protected_origin` 是 `Some(...)` 还是 `None`！）**，因为该已受理远端尝试在被快照清除前尚未收到其本机 RPC 终态事件，**一律调用 `tr.record_unobserved_remote_rpc_attempt(h, t, key.interaction_id, attempt_token)`**！
   - 在 `apply_interaction_reconcile_decisions` 的 **`to_fail` 分支**（及 `apply_deferred_wire_reconcile_snapshot_if_settled`）中：
     当 `was_accepted_remote && protected_origin.is_some()` 时，调用 `tr.record_unobserved_remote_rpc_attempt(h, t, key_id, attempt_token)`！
3. **一条 `CoreEvent::RemoteInteractionResolved` 最多冲销一次网络尝试责任（根治 `M06`）**：
   - 在 `UiStore` 新增或调整结算返回值（例如新增专供 `reducer.rs` `CoreEvent::RemoteInteractionResolved` 调用的单写者方法 `pub fn settle_remote_interaction_resolved(&self, host_id: &str, shared_workspace_id: Option<&str>, thread_id: &str, interaction_id: &str) -> bool`，内部记录 `removed_accepted_remote`）：
     - 第一步：清理业务锁（同现有 `clear_interaction_submissions_matching`：移除匹配的 `shared_interaction_submissions`、`accepted_interaction_attempts` 等并扣减 `removed_accepted_remote` 对应的 `remote_unsettled_write_counts`）；
     - 第二步：**仅当 `removed_accepted_remote == 0` 时**（即本次 `RemoteInteractionResolved` **没有**从 `accepted_interaction_attempts` 中冲销任何当前在途远端尝试），才从 `unobserved_remote_rpc_attempts[(host_id, thread_id)]` 按 `id == interaction_id` 弹出**最早的 1 条**匹配尝试！
     - **当 `removed_accepted_remote > 0` 时**（例如 `A₂` 正在 `accepted_interaction_attempts` 中，而 `A₁` 在 `unobserved_remote_rpc_attempts` 中）：移除 `A₂` **已经精确冲销了本次事件对应的 1 份网络责任**（总未决网络尝试从 `2 -> 1`），**严禁再弹出 `unobserved_remote_rpc_attempts` 中的 `A₁`**！
       - 若刚成功的是 `A₂`、`A₁` 稍后报匿名 `Error`：保留的 1 条未观察责任精确吸收 `A₁` 的 `Error`，保护递补在途的 `Q` 不被误解锁！
       - 若刚成功的是 `A₁`（此时 `A₂` 业务锁已清、`Q` 已递补）、`A₂` 稍后报匿名 `Error`：保留在 `unobserved_remote_rpc_attempts` 中的那 1 条责任同样精确吸收 `A₂` 的 `Error`，保护 `Q` 不被误解锁！
       - 若 `A₁` 与 `A₂` 均返回 `RemoteInteractionResolved(A)`：第 1 条清 `A₂`（`removed_accepted_remote == 1`），第 2 条到达时 `removed_accepted_remote == 0` 精确弹出剩下的 1 条未观察责任，最终归零！
4. **必补 `M05` + `M06` 回归测试**（`features/cards/tests.rs`，安装真实 `209`，持 `LocalPrefsTestGuard`）：
   - **`M05` 测试**：全程无 UI 总线 `Lagged`！`A` 在途、`Q` 排队 → 分别用 ① `RemoteThreadResynced(Reconnected)` 快照已无 `A` 仅剩 `Q`、② 同目标 `RemoteThreadOpened` 快照已无 `A` 仅剩 `Q` 两条路径先清掉 `A` 递补 `Q` → 验证 `A` 的迟到匿名 `Error("ResolveRemoteInteraction(H/T)")` 到达时 **`Q` 保持 `InFlight` 绝不提前解锁**（以及 `A` 迟到 `RemoteInteractionResolved(A)` 仅核销 `A` 的未观察条目）→ 再到 `Q` 自身成功或失败终态，零自动重放！
   - **`M06` 测试**：真实安装 `209`！`A₁` 经 `Lagged` + 手动核对释放后，用户对**同一交互 ID `A`** 手动重试提交 `A₂`（新 attempt token），并提交 `Q`（及后继 `R`）排队 → 分别交叉验证 ① 先收到 `RemoteInteractionResolved(A)` 再收到另一尝试的匿名 `Error`（此时 `Q` 已在途，断言单条成功仅冲销 1 份责任、剩余责任数 `== 1`、匿名 `Error` 被吸收不误解锁 `Q`，随后 `Q`/`R` 正常走完终态）、② 先收到 `A₁` 匿名 `Error` 再收到 `RemoteInteractionResolved(A)`、③ 两次人工释放同 ID（`A₁`、`A₂` 均进 `unobserved`，长度 `== 2` 不被去重吞掉！）后 `A₃` 成功 + 两条旧错依次被吸收，最终责任清零！

---

## 四、顺手闭合 `N09` 逆序插入真实淘汰断言（`bridge/pump.rs:6103-6175`，`< 15` 行）
- 在 `bridge/pump.rs` 的 `record_invalidated_generation` 满表淘汰测试中：预留真实空号（例如先用偶数代次 `2, 4, ..., 512` 填满 256 项，使 `100` **不在**集合中且最小更老项为 `2`），插入逆序缺号 `100` 后断言：长度仍为 `256`、`100` 已在表中、**具体被淘汰受害项 `2` 的 `is_generation_valid` 恢复为 `true`（证明真实触发了同组更老项淘汰）**，并再验同组全部 `> 100` 时优先淘汰跨组更老项！

---

## 交付检查清单
1. 对本单修改的全部 7 份 `.rs` 文件运行 `rustfmt --edition 2024 --check`，确认退出码 `0`；
2. 检查 `git diff --name-only c99df9320ada109b0add5c827f96ce51e46e3949..HEAD` 严格仅含上述 7 项白名单路径，`git diff --check` 无输出，`git status --short` 干净；
3. **严禁运行任何 `cargo` / `rustc` 命令**；
4. 提交至 `wo/213p-wave2b-r8-final-closure` 并回报精确 `HEAD SHA`、改动文件清单及 `M01`~`M06` + `N09`/`N11` 逐项证据。
