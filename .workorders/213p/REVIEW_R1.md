REVIEW 213p 2a7c1ad4741f8b5a3d470b0f4d113ec9fbeddd34 approve_with_notes
P0: 0 / P1: 0 / P2: 4

# 213p Round 1 独立代码复审（`F-Wave2B` R8 终态守恒闭环）

- **被审工作树**：`D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__213p-wave2b-r8-final-closure`（分支 `wo/213p-wave2b-r8-final-closure`）
- **Base SHA**：`c99df9320ada109b0add5c827f96ce51e46e3949`
- **Target HEAD SHA**：`2a7c1ad4741f8b5a3d470b0f4d113ec9fbeddd34`（3 提交：`914d4bb` → `1c06f35` → `2a7c1ad`）
- **基准文档**：`.workorders/213p/DISPATCH.md`、`.workorders/F-Wave2B/AUDIT_REPORT_R8.md`（§三/§四/§五/§六/§八）
- **审查方式**：严格只读被审工作树；仅使用 `git` / `rg` / 文件读取，**未运行任何 `cargo` / `rustc`**；未调用交互式提问或子代理。以下逐事件结论均为静态逐帧代数推演，运行期证据沿用主监督 `S` 的串行实证（7/7 `rustfmt --edition 2024 --check` 退出 0；`cargo check -p workbench-app-nsh --bins --tests --locked` 0 告警；连续 3/3 轮 `cargo test -p workbench-app-nsh --locked` 各 `380 passed; 0 failed`）。

---

## 一、白名单与保护契约

| 核验项 | 结果 | 证据 |
| --- | --- | --- |
| 改动路径白名单 | **通过（7/7 精确匹配）** | `git diff --name-only c99df93..2a7c1ad` = `store/mod.rs`、`bridge/{dispatch,pump,recovery,reducer}.rs`、`features/cards/tests.rs`、`features/message_extras/tests.rs`，与 `DISPATCH.md` 7 项白名单逐字一致，零越界 |
| `crates/core/**` / `contracts/**` / `bridge/mod.rs` | **零修改** | 同上清单不含三者 |
| 6 个受保护结构/枚举 | **零字段/变体增删** | `store/mod.rs` 仅向 `PageCoordinatorState` 新增私有字段 `remote_slot_prefilled_seqs`、向 `TransientPayloads` 新增 4 个帧级瞬态字段、`unobserved_remote_rpc_ids` 升级为 `unobserved_remote_rpc_attempts`；`ActivePageRequest`（`store/mod.rs:301-310`）、`BackpressuredCommand`、`ReadTrackMeta`、`PageConsumer`、`UiIntent`、`PageOutcomeNotice` 在 diff 中零出现 |
| `git diff --check` / `git status --short` | **干净** | 无输出；`HEAD == 2a7c1ad4741f8b5a3d470b0f4d113ec9fbeddd34` |
| 增量规模 | 4213+ / 725−（生产 5 文件 1534+/716−；测试 2 文件 2679+/9−，测试侧 9 行删除仅为 `unobserved_remote_rpc_ids → attempts` 断言改名） | `--numstat` |

---

## 二、`M01`（非分页快照预填在途分页槽位范围追踪）

### 2.1 槽位预填表的生命周期（无泄漏）

- 新增私有表 `PageCoordinatorState.remote_slot_prefilled_seqs: HashMap<(host_id, thread_id, direction, cursor_seq, generation), BTreeSet<i64>>`（`store/mod.rs:377-381`），键含 `generation`（`bump_generation` 每次请求单调 +1），天然按物理请求隔离。
- 写入：`record_remote_slot_prefilled_seqs`（`store/mod.rs:885-945`）仅对 `peek_remote_in_flight` 与 `peek_remote_disambiguating_pending` 两个活动槽位按方向侧过滤（`Older → seq < cursor`，`Newer → seq > cursor`）写入；单槽上限 4096（`Older` 淘汰最小、`Newer` 淘汰最大，即始终保留**最贴近游标**的连续段），并在写入后调用 `prune_remote_aux_maps()`（32 槽上限，先淘汰非活动键）。
- 读取：`remote_slot_prefilled_seqs_for`（克隆快照）。
- 清理点逐项核对，**全部同步**：
  - 槽位弹出：`take_remote_in_flight`（`1882-1884`）、`take_remote_in_flight_any_dir`（`1897-1899`）均调用 `clear_remote_slot_prefilled_seqs_for_req`；`take_remote_disambiguating_pending`（`1188-1189`）与 `take_remote_pending_dispatch`（`1855-1856`）经 `clear_remote_disambiguation_for_req`（`1094-1105`）清理；`promote_pending_to_in_flight` 保持同一键（方向/游标/代次不变）。
  - 目标关闭：`drain_remote_pages_for_target`（`1449-1451` retain）。
  - 主机移除：`drain_remote_pages_for_hosts`（`1386-1388` retain）。
  - 全量 drain：`drain_all`（`1518` clear）。
  - UI 总线 `SubscriberFrame::Lagged`：`pump.rs:1681` `clear_all_remote_slot_prefilled_seqs()`。
  - 容量上限：`prune_remote_aux_maps`（`821-869`）。

### 2.2 非分页 `Reconnected` / `Lagged` 落地记账（`reducer.rs:3481-3630`）

- 落地前拍 `before_non_page_seqs = v.items_by_seq.keys()`（`3481-3499`）；`apply_remote_thread_resynced_with_meta` 后以 `applied && (after \ before)` 计算 `newly_landed_non_page_seqs`（`3604-3626`）。解封的 `41..=80` 正是通过 `remove_isolated_remote_history_seqs` 进入 `filtered_items` 再落入 `items_by_seq`，因此**必然包含在 `newly_landed` 内**。
- 仅 `applied && !newly.is_empty()` 时调用 `record_remote_slot_prefilled_seqs`（`3627-3635`）。`use_lagged=true` 额外落地的 `161/162` 因 `> 81` 不进入 `Older` 槽位记录，正确。

### 2.3 分页回包的代数判据（`reducer.rs:3126-3255`）

- `slot_prefilled_hit = prefilled ∩ items_seq_set`；`covered_below = new_below ∪ prefilled_below`（`Newer` 严格对称）。
- 边界连续性：`top_gap`（`max(covered)+1 < cursor`）与 `junction_gap`（`new_below.last+1 < prefilled.first` 或 `prefilled.last+1 < new_below.first`，双向均覆盖）→ `has_boundary_gap = !covered.is_empty() && (top_gap || junction_gap)`。
- `satisfies = !has_more || covered.first() < cursor`；`dup_noop = has_active_remote_view && covered.is_empty() && has_more`；`total_gap` 追加 `has_abandoned || has_twin`（`new_below.is_empty()` 且 `ui_existing+new_below < reported_total` 时防止旧空页 `has_more=false` 越权结清）。
- **真 `P2(81)` 逐帧推演**：`prefilled={41..=80}`，回包 `41..=160 (has_more=true)` → `ui_existing` 已含 `41..=160`，`new_below=∅`，`prefilled_below={41..=80}`，`covered={41..=80}`，`top_gap: 80+1=81<81` 假，`junction_gap` 假 → `has_boundary_gap=false`、`satisfies=true`、`total_gap=false`、`abandoned_gap=false`、`dup_noop=false` → `should_isolate=false` → `take_remote_in_flight` 弹槽并清预填 → `EmitPageOutcome(Landed)`（`reducer.rs:3439-3461`），`last_page_event_isolated=false`。
- **100% 隔离回归校验**：
  - 内部断层：`new_below={1..=20}` 与 `prefilled={41..=80}` → `junction_gap` 真 → `has_boundary_gap` 真；`has_more=true` 时经 `abandoned_gap` 隔离，`has_more=false` 时经 `total_gap`（`ui+new < reported_total`）隔离。
  - 空页越权：`covered=∅`、`has_more=false` 且 `ui_existing < reported_total` → `total_gap` 隔离。
  - `P2(81)` 结算后真正重复 `41..=160`（`has_more=true`，槽位已是 `P3(41)`，预填已清）→ `covered_below=∅`（`41..=80 > 41` 且均已在 `ui_existing`）→ `dup_noop=true`、`satisfies=false` → `should_isolate=true`。

### 2.4 测试覆盖（`features/message_extras/tests.rs:6627-7090`）

- `m01_non_paginated_reconnected_and_lagged_prefill_allows_real_p2_to_settle_and_reach_seq20`：`LocalPrefsTestGuard` 持有；`for with_207_reveal in [true,false] { for use_lagged in [false,true] }` **四组合全覆盖**；207/208/210/Rail + 真实 `PumpDriver`；断言 `P2(81)` 弹槽、`P3(41)` 恰发一次、`peek_remote_in_flight == Some(41)`、后续重复包仍隔离、`earliest_loaded_seq == Some(1)`、`items_by_seq` 含 20、`revalidate_notices.len() == 1`（对应 `submit_req_id`）、`SendRemoteAnnotatedPrompt` 恰 1 次。原有 K01 用例（`6162-6624`）未删改。

**结论：`M01` 关闭（P1 → 无）。**

---

## 三、`M02` + `N11`（水合单批队首唯一归属，跨层票据同步）

- `TransientPayloads` 新增 `current_frame_hydrate_classified_by_pump: bool`、`current_frame_hydrate_error_classified_by_pump: Option<Option<u64>>`（`store/mod.rs:2931-2948`），并在 `clear_pending_solicited_reconcile_tickets`（`4391-4394`）与 Lagged 清理（`5243-5246`）同步复位。
- `PumpDriver` 在 `reduce()` 之前为每个 `Accept` 的 `PinnedThreadsHydrated` 帧写入 `classified_by_pump = true`（`pump.rs:1108-1119`）；`reducer.rs:420-448` 在 `classified_by_pump == true` 时**彻底跳过** `ui.consume_matching_solicited_hydrate_permit` 回退，只有裸 `reduce()` 单测（flag=false）保留旧逻辑。
- `N11` 错误出口：`pump.rs:1121-1131` 在 `reduce()` 前调用 `RecoveryCoordinator::classify_and_pop_front_hydrate_error()`（`recovery.rs:872-907`），**严格按 Core FIFO 队首**：队首 `Solicited(ticket)` → `Some(ticket)`（同时清理 idle 队列 / followup 计数 / ambiguous 记录）；队首 `Recovery` → 弹出该恢复批并返回 `None`；队空且 `!is_recovering()` 才回退到 idle 票。`reducer.rs:4430-4441` 据此 `Some(Some(t)) → remove_solicited_hydrate_permit_completely(t)`、`Some(None) → 不动 UiStore`、`None → 旧回退`。`pump.rs:1311-1312` 以 `matches!(pump_classified_hydrate_error, Some(Some(_)))` 判定 `handled_solicited_err`，两侧共享**同一次**归属。
- 新增 `UiStore::remove_solicited_hydrate_permit_completely`（`store/mod.rs:4257-4263`）同时清理 `accepted_solicited_hydrate_permits` 与 `accepted_solicited_hydrate_tickets`，无残片。
- 测试 `m02_n11_recovery_empty_or_error_never_steals_queued_solicited_permit_across_both_layers`（`cards/tests.rs:8367-8749`，持 guard）：Z 为第 257 根、`Lagged` 前已受理并打不确定锁；`first_frame_is_error in [false,true]` 双支；每帧同时断言 `RecoveryCoordinator.pending_solicited_hydrate_counts_for_test() == (1,1)`、`UiStore` 两表各 1、`Z` 仍 `InFlight`、重提被拦截（写入数仍为 1）；次帧真实 `[Z]` 后两套票据同步归 `(0,0)` 且锁清空；错误支断言恢复退到 `Idle` 且 `S(Z)` 双侧保留。

**结论：`M02` 与 `N11` 关闭（P1 → 无）。**

---

## 四、`M03`（重叠目标水合：一帧至多消费队首一个物理批次）

- `RecoveryCoordinator` 新增 `ambiguous_single_popped_batches`（上限 8）、`last_hydrate_confirmed_absent_ids`、`last_hydrate_followup_ids`、`solicited_followup_counts`（上限 64 票、每链 4 次续查）。
- 全四阶段统一 Core FIFO 单批规则：
  - `Idle`（`1255-1418`）：A（空集）仅 `pop_front` 1 批；B（`len>=2`）先判 `front_can_produce = batch_can_produce_threads(front.queried_ids, threads)`，仅当队首不能产出时才查 `ambiguous_single_popped_batches`（弹出 0 个当前队首批次），随后**仅** `pop_front` 队首 1 批——旧代码 `1624-1731` 的“整队扫描后排 `S(A)` + 再弹队首 `R(A,B)`”双消费路径已彻底删除。
  - `AwaitingInitialState`（`1490-1541`）：按 `threads` 长度分支只裁剪队首 1 个 `after_initial_cmd == false` 的 `Solicited` 批次，不再整队扫描。
  - `AwaitingActiveThreadReload`（`1545-1634`）：同样严格单批 + 歧义吸收。
  - `AwaitingPinnedHydration`（`1636-2070`）：A/B/C 三分支均只弹队首 1 批，`Solicited` 队首结算不触碰 `expected_recovery_hydrate_ids` 与后排 `Recovery` 批（`last_recovery_hydrate_partial = true` 仅用于维持阶段等待）。
- `[R(A,B), S(A)] → [A,B]` 逐帧：`AwaitingPinnedHydration` B 规则命中 `front = Recovery{A,B}`（`all_roots_in_query` 真）→ 弹 `Recovery`，`apply_recovery_hydrated_threads` 扣除 A、B 并清空 `expected` → `last_matched_hydrate_permit = None`；`reducer.rs:436-446` 走 `is_partial_recovery=false` 分支，用 `lag_ticket` 对 `hydrated_ids=[A,B]` 执行 `reconcile_local_threads_interactions`（`confirmed_ticket = Some(lag_ticket) ≥ marked`），**B 的锁当帧结算**（B 已解决→清空；B 仍 pending→`Failed`）；`accepted_in_flight_hydrate_batches` 仍保留 `Solicited{ticket,{A}}`，`UiStore` 许可仍 1 条；阶段转 `Idle` 时 `finish_recovery` 仅保留 `Solicited`（`recovery.rs:2702-2706`）。次帧 `[A]` 在 `Idle` C2 命中 `Solicited{A}` → 弹批 → `pump_matched = Some((ticket,{A}))` → `remove_solicited_hydrate_permit_completely` → 两套票据归 `(0,0)`。
- 反向 `[S(A), R(A,B)] → [A] → [A,B]`：首帧 C2 命中 `Solicited{A}`（不弹 `Recovery`，`partial=true`）；`on_pinned_threads_hydrated` 见 `has_in_flight_recovery_hydrate_covering_expected` 为真 → 返回 `None`（零重复下发）；次帧 `[A,B]` B 规则命中 `Recovery{A,B}` 结算并收尾。
- 测试 `m03_overlapping_recovery_and_solicited_hydrate_consume_strictly_one_batch_per_reply`（`cards/tests.rs:8752-9235`，持 guard）：① 正序 + `b_resolved in [true,false]` 双支（首帧后 B 已结算、`(1,1)` 保留、`sent_hydrates.len()==2` 无重复下发、次帧 `(0,0)`）；② 反序；③ 插入单条委派摘要 `[A]`：`Recovery{A,B}` 被弹入 `ambiguous`、续查 `R(B)`、`S(A)` 双侧保留；真 `[A,B]` 由 `ambiguous_single_popped_batches` 吸收（`recovery_ready && g == generation` 成立）且**不触碰** `S(A)`；最后 `[A]` 归 `(0,0)`。

**结论：`M03` 关闭（P1 → 无）。**

---

## 五、`M04`（普通多根部分命中完备结算 + 歧义单条续查）

- **`len >= 2` 部分命中**（`S(A,B,C) → [A,B]`）：`settle_solicited_batch_multi`（`recovery.rs:734-766`）整批移除 `ticket`（`remove_solicited_ticket_from_idle_queues` + `ambiguous` 清理 + `followup_counts` 清理），产出 `covered = queried ∩ hydrated = {A,B}` 与 `confirmed_absent = queried \ hydrated = [C]`。`reducer.rs:420-448`：`remove_solicited_hydrate_permit_completely(ticket)` 整批清 `UiStore` 两表（**零 `{C}` 残片**），`reconcile_local_threads_interactions({A,B}, Some(ticket))` 结算 A/B，`clear_absent_local_thread_interactions([C])` 结算缺席 C。物理队列与 `UiStore` 双侧 `(0,0)`。
- **`len == 1` 歧义单条**（`S(A,C) → [A]`）：`settle_solicited_batch_single`（`recovery.rs:768-806`）整批移除 `ticket`，`unseen = [C]` 记入 `ambiguous_single_popped_batches`（owner `Solicited{ticket}`，`queried={A,C}`），`followup_counts < 4` 时产出 `last_hydrate_followup_ids = Some((ticket,[C]))`；`reducer.rs:455-465` 转为 `EffectRequest::SolicitInteractionReconcile { ticket, local_thread_ids:[C], remote_targets:[] }` → `pump.rs:733-740` 收入 `outcome.solicited_reconciles` → `pump.rs:2791-2798` 调用 `dispatch_solicited_interaction_reconcile`（同票继承 `manual_reconcile_tickets`，`dispatch.rs:449-456`）。续查 `[]` 到达时 `Idle` A 规则 `settle_solicited_batch_empty` 清理 `ambiguous`/`followup_counts` 并清 C 锁。
- **交错防护**：若 `[A]` 实为旁路委派摘要，紧随的 `[A,C]`（`len>=2`）到达时 `front_can_produce` 判定当前队首无法产出 → 命中 `ambiguous_single_popped_batches`（owner `Solicited{ticket}`, `{A,C}`）→ `settle_solicited_batch_multi` 结算 `{A,C}` 且**不弹当前队首**（`recovery.rs:1324-1337` / `1748-1775`）。
- **256 根分块**：`dispatch.rs:441-495` 先去空去重，再 `.chunks(MAX_CORE_HYDRATE_ROOT_BATCH = 256)` 逐块派发；首块沿用 `ticket`，后续块 `next_reconcile_ticket()` 分配新票并在 `is_manual` 时同步 `record_manual_reconcile_ticket`；每块独立 `record_accepted_solicited_hydrate_permit`（同时经 `solicited_hydrate_permit_accepted_hook` 在协调器登记各自 `Solicited` 批），与 Core `MAX_PINNED_ROOT_IDS = 256` 严格 1:1 同构。
- 测试 `m04_solicited_multi_root_partial_hit_settles_without_leaving_remnant_permits`（`cards/tests.rs:9241-9622`，持 guard）：Part 1 `S(A,B,C) → [A,B]`（A→Failed、B→清空、C→清空、两表 `(0,0)`）+ 独立 `S(D) → []` / `S(D) → Error("HydratePinnedThreads")` 双支（各归 D，`(0,0)`）；Part 2 `S(A,C) → [A]` 原批退出、`out_a.solicited_reconciles == [(ticket, [C])]`、续查 `[]` 后 C 清锁、两表 `(0,0)`。

**结论：`M04` 关闭（P1 → 无）。**

---

## 六、`M05` + `M06`（远端写入按 `(interaction_id, attempt_token)` 一对一守恒冲销）

- **`M05`**：`apply_interaction_reconcile_decisions` 的 `to_clear` 分支（`store/mod.rs:5576-5608`）改为先取 `was_accepted_remote = accepted_interaction_attempts.remove(&key).is_some() && key.host_id.is_some()` 与 `attempt_token = shared_interaction_attempt_tokens.remove(&key).unwrap_or(0)`，**只要 `was_accepted_remote` 为真（与 `protected_origin` 完全解耦）** 即调用 `record_unobserved_remote_rpc_attempt(h, t, interaction_id, attempt_token)`。`to_fail`（`5612-5644`）与 `apply_deferred_wire_reconcile_snapshot_if_settled`（`3223-3255`）保持 `was_accepted_remote && protected_origin.is_some()`（与 `DISPATCH.md` §3.2 一致）。`Reconnected` 与同目标 `RemoteThreadOpened` 均经 `to_clear`，两条路径全覆盖。
- **`M06`**：
  - 队列升级为 `unobserved_remote_rpc_attempts: HashMap<(String,String), VecDeque<(String,u64)>>`（每目标上限 16）；`record_unobserved_remote_rpc_attempt`（`store/mod.rs:3084-3110`）**仅当 `attempt_token != 0` 且已存在完全相同的 `(id, token)` 才去重**，同 ID 不同 token 必各自入队（`approval_attempt_seq` 全局单调，天然互异）。
  - 新增单写者 `settle_remote_interaction_resolved`（`store/mod.rs:5820-5841`）：先 `clear_interaction_submissions_matching_detailed` 得 `(removed_locks, removed_accepted_remote)`（同 `(host,thread,id)` 至多 1 个 key，故 `removed_accepted_remote ∈ {0,1}`），**仅当 `removed_accepted_remote == 0`** 才调用 `acknowledge_remote_interaction_rpc_resolved` 弹出最早 1 条匹配未观察条目。`reducer.rs:3928-3937` 只调用该入口，旧的双调用已删除。满足 `Δ(U + I) = -1` 且一条成功回执至多冲销 1 份网络责任。
  - 匿名错误吸收（`store/mod.rs:5947-5970`）按 `(H,T)` 弹出 1 条队首未观察条目并返回空归属（不误杀候选 `Q`）；`Q` 自身终态再正常结算。
- 测试 `m05_m06_remote_write_unconditional_snapshot_protection_and_same_id_retry_conservation`（`cards/tests.rs:9628-10569`，持 guard）：
  - Part 1（M05）：全程无 UI 总线 `Lagged`；`use_opened_snapshot × late_a_is_error × q_succeeds` 8 组合；断言 `protected_remote_writes` 为空仍登记未观察尝试、`Q` 已递补、`A` 迟到错误不误解锁 `Q`、`A` 迟到成功只核销 `A`（`unobserved` 清空且 `Q` 仍 `InFlight`）、`Q` 自身成功/失败终态正确、`sent_writes` 无自动重放。
  - Part 2（M06，真实安装 209）：2a 成功先行→`unobserved.len()==1` 保留→匿名错被吸收→Q→R 依次成功；2b A₁ 错先行→A₂ 仍 `InFlight`→`Resolved(A)` 结算 A₂ 并递补 Q→Q 真错解锁；2c 同 ID 两次人工释放 `unobserved.len()==2` 且 token 互异→A₃ 成功仅冲销 A₃（`len` 仍 2）→两条旧错依次吸收（`2→1→0`）→Q 成功归零。既有 K03/K04 不同 ID α/β 用例仅做字段改名，断言保持等价。

**结论：`M05` 与 `M06` 关闭（P1 → 无）。**

---

## 七、`N09`

- `bridge/pump.rs:6158-6218`（位于持 `LocalPrefsTestGuard` 的既有用例 `g01_and_h10_...` 内）：
  - 偶数代次 `2..=514` 跳过 `100` 填满 256 项；断言 `len == 256`、`is_generation_valid(100) == true`、`is_generation_valid(2) == false`。
  - 逆序插入 `100` 后：`len == 256`、`!is_generation_valid(100)`、**`is_generation_valid(2) == true`（具体受害项为同组最老更老项）**、`!is_generation_valid(514)`（更新项未被误淘汰）。
  - 跨组回退：`Transcript/Older 200..455`（255 项）+ `LibraryInspector/Older 50` 满表 → 插入 `Transcript/Older 100`（同组无更老项）→ 断言 `LibraryInspector 50` 被淘汰、`Transcript 200` 保留。与 `store/mod.rs:513-555` 四级淘汰顺序严格吻合。

**结论：`N09` 关闭。**

---

## 八、工程红线

| 维度 | 结论 | 证据 |
| --- | --- | --- |
| 生产代码新增禁用调用 | **0** | 对 5 份生产文件全部 `+` 行扫描 `.unwrap()` / `.expect(` / `panic!` / `todo!` / `unimplemented!` / `unreachable!()` 均无命中（测试侧新增 1 处 `panic!` + 4 处 `expect`，均在 `#[cfg(test)]` 内） |
| `RefCell` 借用安全 | **通过（静态）** | `reducer.rs` 模型/协调器/`transient` 借用均分块释放后才调用 `record_remote_slot_prefilled_seqs`、`remove_solicited_hydrate_permit_completely`、`reconcile_*`、`clear_absent_*`；`pump.rs:1108-1131` 两处 `transient.borrow_mut()` 作用域不重叠；`dispatch.rs:449-495` 临时借用均于语句末释放；`store/mod.rs` `settle_remote_interaction_resolved` 两次借用分函数作用域 |
| 新增 `PumpDriver` 测试偏好锁 | **5/5 持有 `LocalPrefsTestGuard`** | `m01`（`message_extras/tests.rs:6629`）、`m02_n11`/`m03`/`m04`/`m05_m06`（`cards/tests.rs:8368,8753,9242,9629`）；`N09` 落在既有持锁用例内 |
| UI 字号 ≥ 15px | **不涉及** | 增量无 UI 渲染/字号改动 |
| 流式性能 | **未见回退** | 新增遍历仅发生在分页/非分页重同步/水合事件，`remote_slot_prefilled_seqs` 受 32 槽 × 4096 序号上界约束 |
| 单写者/版本/不重放 | **保持** | `209` 生产观察器仍只调 `settle_card_local_only`（`cards/mod.rs:1130,1142`）；`settle_interaction` 仍 `#[cfg(test)]`；208/213 未改 |

---

## 九、P2 观察项（不阻断放行）

1. **`N-M01a`（预填记录的 pending-dispatch 盲区）**：`record_remote_slot_prefilled_seqs`（`store/mod.rs:896-905`）只检查 `peek_remote_in_flight` 与 `peek_remote_disambiguating_pending`。若某分页命令因背压滞留在 `remote_pending_dispatch_pages`（非 disambiguating）期间，非分页 `Reconnected`/`Lagged` 恰好落地其目标区间，该命令随后被受理并在回包中携带 `has_more = true` 且无新序号时，仍可能被判 `duplicate_noop`。需“背压窗口 + 中间页”双重条件，低频；建议后续把普通 pending 也纳入记录（键不变）。
2. **`N-M03a`（`Idle` A/B 规则对 `Recovery` 队首的静默弹出）**：`recovery.rs:1267-1272` 与 `1319-1325` 以 `if let Some(Solicited{..}) = accepted.pop_front()` 写法，在 `Idle` 阶段若不变式（`finish_recovery` 已 `retain(Solicited)`）被破坏、队首为 `Recovery` 批，该批会被弹出而既不结算也不告警。当前所有进入 `Idle` 的路径均保留不变式（`begin_recovery`/`finish_recovery`/`on_pinned_threads_hydrated`），静态不可达；建议改为 `match` + `debug_assert!`。
3. **`N-M04a`（歧义弹出记录的收尾清理）**：`settle_solicited_batch_single` 在 `unseen.is_empty()`（续查命中）时不清理该 `ticket` 既有的 `ambiguous_single_popped_batches` 条目（`recovery.rs:768-806`），留下一条有界陈旧记录（上限 8）。理论上只有“当前队首不能产出且回包根集恰落在旧 `queried_ids` 内”的协议乱序才会命中，且旧票 `confirmed_ticket` 小于任何新不确定标记、不会误解锁新锁；建议在 `unseen.is_empty()` 分支一并 `retain` 清理。
4. **`N-M04b`（续查链上限后的保守滞留）**：单条歧义续查链超过 `MAX_SOLICITED_HYDRATE_FOLLOWUPS = 4` 后不再续查也不置 `confirmed_absent`，未见根的本地交互锁保持 `InFlight` 直到人工核对。保守方向（绝不误解锁），有界，符合 `DISPATCH.md` §2.3 设计；仅作记录。

另注（非缺陷）：`sync_consume_solicited_hydrate_permit`、`reclaim_front_in_flight_solicited_hydrate_if_front`、`record_accepted_solicited_hydrate_ticket` 在本次收敛后已无生产调用点（作为 `pub` API 保留，lib crate 不触发 dead_code 告警），后续清理可择机降级为 `#[cfg(test)]`。

---

## 十、结论

`M01`~`M06` 与 `N09`/`N11` 六项 P1 + 一项 P2 均有生产路径修复、逐帧代数自洽与对应回归证据；白名单、受保护契约、禁用调用、`RefCell` 借用与偏好锁红线全部通过；无 P0/P1 缺陷。四条低频边角观察记为 P2，不影响放行。

**裁决：`approve_with_notes`（P0: 0 / P1: 0 / P2: 4）。**
