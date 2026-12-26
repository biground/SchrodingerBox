REVIEW 213n a77ce6c46f3c38c93e82de69d0e34d5c907a769c approve_with_notes

# WO-213n Round 1 独立代码审查报告

**裁决：`approve_with_notes`**（`P0: 0, P1: 0, P2: 4`——4 项均为低频边角残余观察，无主路径阻塞；`AUDIT_REPORT_R6.md` 的 `I01`~`I04` 四项 P1 与同文件 `J09`~`J14` 六项 P2 均已实证闭环）。

- 被审工作树：`D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__213n-wave2b-r6-final-closure`
- 被审分支 / 提交：`wo/213n-wave2b-r6-final-closure` @ `a77ce6c46f3c38c93e82de69d0e34d5c907a769c`（单提交 `fix(app-nsh): close Wave2B R6 P1 I01-I04 and P2 J09-J14 (WO-213n)`）
- 增量区间：`5ee841f5934f667ca992554c7dc4676336bdd257..a77ce6c46f3c38c93e82de69d0e34d5c907a769c`
- 审查方式：只读 `git` / `rg` / 文件阅读与逐行静态对抗推导；**未运行任何 `cargo` / `rustc`**；未修改任何业务/测试源码，仅写入本报告。编译与 372/0 三轮单测结果引用主监督 S 的串行实证，本审独立复核了全部生产逻辑与新增测试断言。

---

## 一、白名单与契约保护

| 核验项 | 结果 | 证据 |
| --- | --- | --- |
| 路径白名单 | **通过（9/9 精确命中，零越界）** | `git diff --name-only` 仅含：`crates/app-nsh/src/bridge/{dispatch,pump,recovery,reducer}.rs`、`crates/app-nsh/src/features/cards/tests.rs`、`crates/app-nsh/src/features/commands/{mod,tests}.rs`、`crates/app-nsh/src/features/message_extras/tests.rs`、`crates/app-nsh/src/store/mod.rs`；`crates/core/**`、`contracts/**`、`bridge/mod.rs` 零改动 |
| 受保护结构/枚举 | **通过（零字段/变体增删）** | `ActivePageRequest`（`crates/app-nsh/src/store/mod.rs:301`）、`ReadTrackMeta`（`store/mod.rs:1975`）、`BackpressuredCommand`（`store/mod.rs:3044`）与基线逐行 diff 完全一致；`PageConsumer`（`contracts/intent.rs:150`）、`UiIntent`（`contracts/intent.rs:298`）、`PageOutcomeNotice`（`contracts/ports.rs:665`）所在文件不在增量内 |
| 补丁卫生 | **通过** | `git diff --check` 退出 0；`git status --short` 空；单提交干净；S 已实证 9/9 文件 `rustfmt --edition 2024 --check` 退出 0 |

---

## 二、工程红线

| 维度 | 结果 | 证据 |
| --- | --- | --- |
| 生产代码禁用调用 | **通过（0 新增）** | 对 6 个非测试生产文件的新增行做逐行 diff 扫描及旧/新行多重集比对：新增 `.unwrap()` / `.expect(` / `panic!` / `todo!` / `unimplemented!` / `unreachable!()` 均为 **0**。全区间 7 处命中全部位于测试文件：`features/cards/tests.rs:6375`、`features/commands/tests.rs:3903`、`features/message_extras/tests.rs:5915,5986,6042,6090,6154` |
| UI 字号 `>= 15px` | **通过** | 生产改动全部位于 store/bridge/commands 逻辑层，无任何 `font_size` / `px` / 字重变更；未触碰任何 UI 入口样式 |
| `RefCell` 借用边界 | **通过（零新增重借风险）** | `reducer.rs:2985-3023` 先以独立作用域读 `ui.model.borrow()` 取 `ui_existing_seqs/prev_total` 后即释放，`page_coordinator.borrow_mut()` 块（`3008-3255`）内只做协调器读取/记账，不调用 `reduce`、通知或模型写；`ui.model.borrow_mut().apply_remote_thread_resynced_with_meta(...)` 在协调器借锁块结束后（`3330-3340`）。`store/mod.rs:4129-4150` 仅嵌套两个不可变借（`model.borrow()` + `transient.borrow()`），所有调用点（`reducer.rs:2460`、`dispatch.rs:465,534`）调用时均未持有 `borrow_mut()`。`fail_or_mark_ambiguous_interaction_submissions_on_core_error_detailed`（`store/mod.rs:5560-5607`）全程单次 `transient.borrow_mut()` 内调用自身方法，无回调/通知 |
| `LocalPrefsTestGuard` | **通过（100% 覆盖）** | 3 个新增测试首行均显式持锁：`cards/tests.rs:5320`（I02）、`cards/tests.rs:5747`（I03/I04/J09/J10/J12）、`message_extras/tests.rs:5766`（I01）；修改的 `PumpDriver` 测试 `pump.rs:5733-5734`（J11）沿用原守卫；`commands/tests.rs:3506-3507`（J10/J13/J14 增补段）亦持锁。新增 `#[test]` 3 个，与 369 → 372 计数一致 |

---

## 三、4 项 P1 闭环真伪逐条对抗核查

### I01 · 远端历史页写模型前邻接/守恒校验 + 有界孤立页屏蔽表 —— **闭环有效**

**生产实现**
1. 有界屏蔽表：`store/mod.rs:376` 定义 `isolated_remote_history_seqs: HashMap<(String, String), BTreeSet<i64>>`；`store/mod.rs:801-822` `record_isolated_remote_history_seqs` 强制单目标 `4096` 上限并调用 `prune_remote_aux_maps`，`store/mod.rs:764-798` 纳入 32 目标上限（优先淘汰无活跃槽/无排队页的目标，再做全局兜底）。
2. 清除矩阵齐全：`RemoteThreadOpened`（`reducer.rs:2461-2465`）、`RemoteThreadClosed`（`reducer.rs:3438` → `dispatch.rs:397-406` → `store/mod.rs:1259-1260`）、全量非分页 `RemoteThreadResynced`（`reducer.rs:3379-3382`）、`Lagged` 复位（`pump.rs:1662`）、主机移除/吊销/失效（`reducer.rs:2201,2313,5344` → `store/mod.rs:1197-1198`；`store/mod.rs:6770-6775`）、`drain_remote_pages_except`/`drain_remote_pages_for_hosts`/`drain_all_tracked_requests`（`store/mod.rs:1126-1127,1197-1198,1327`）。
3. **先判定、后写模型**：`reducer.rs:2985-3255` 在触碰 `ui.model` 之前完成：读取 `ui_existing_seqs`/`prev_total` 与 `reported_total = prev_total.max(event_total).max(items.len())`（`2994-3004`）；读取活跃同向槽（`3011-3020`）；按 `p_req.cursor_seq` 计算相邻可解封连续段 `adjacent_unblocked`（`3025-3058`，Older 从 `cursor_seq - 1` 向下连续探，Newer 从 `cursor_seq + 1` 向上对称），得到 `effective_isolated`（`3059-3062`）；`candidate_new` 排除既有与有效屏蔽集（`3063-3072`）。
4. **两条缺口铁证 + 未推进判定**（`3073-3158`）：Older 方向 `total_gap = has_active_remote_view && !has_more && (has_boundary_gap || (below_cursor.is_empty() && !effective_isolated.is_empty())) && ui_existing.len() + below_cursor.len() < reported_total`；`abandoned_gap = has_active_remote_view && (has_abandoned || has_twin) && has_boundary_gap`；`!this_page_satisfies_cursor && (has_abandoned || has_twin || duplicate_noop)`；Newer 对称（`3140-3158`）。无同向活跃槽或异向槽（`3078-3089`、`3215-3232`）一律隔离。隔离分支只记屏蔽表、消费 `abandoned`/`twin`、置 `last_page_event_isolated = true`、`decision = None`，**不写模型、不弹 `p_req`、不发 `EmitPageOutcome`**，并在 `3372-3374` 置 `suppress_isolated_page_observer = true`。
5. **有效页过滤落地**：`reducer.rs:3267-3310` 用 `effective_isolated` 过滤 `items` 得到 `filtered_items`，用过滤后集合计算 `filtered_earliest_seq/filtered_latest_seq/filtered_count` 与 `remaining_isolated_in_dir`，令 `effective_has_more = has_more || remaining_isolated_in_dir`（`3291-3310`）；`observer_clone` 的 `items`/`reason` 同步替换为过滤后版本（`3322-3329`）；模型写入（`3330-3340`）、`EmitPageOutcome(Landed)`（`3354-3364`）均统一使用过滤后数据；被诊断隔离的成功页仅在该分支内对相邻段执行 `remove_isolated_remote_history_seqs`（`3183-3189`）。

**`AUDIT_REPORT_R6.md` §2.1 反例逐帧复推**
- 初始：模型 `121..=160`（40 条）、`prev_total = 160`、`abandoned = 1`、`P1(cursor=121)` 在飞。
- 第 2 步旧累计页 `[1..=40, 121..=160], has_more=false`：`candidate_new=[1..=40]`；`below_cursor=[1..=40]`；`has_boundary_gap: 40+1<121 = true`；`total_gap: 40+40 < 160 = true`；`abandoned_gap = true` → 隔离：屏蔽 `1..=40`、消费 abandoned（1→0）、`P1` 槽保留、模型 `earliest_loaded_seq=Some(121)`/`has_older_history=true` 原封不动、0 次 `EmitPageOutcome` → 210 无 `NoMoreHistory`。
- 第 3 步真 `P1` 累计 `[1..=40, 81..=120, 121..=160], has_more=true`：`effective_isolated={1..=40}`（`cursor=121`，`probe 120` 不在屏蔽集，不解封）；`candidate_new=[81..=120]`；`below_cursor.last=120`，`121<121` 为假 → 无断层；`has_more=true` → `total_gap=false`；`should_isolate=false` → 弹出 `P1`；过滤后仅写入 `81..=160`，`earliest_loaded_seq=Some(81)`；`has_older_history` 因 `effective_isolated.range(..81)` 非空仍为 `true`，从而自动续发 `P2(before_seq=81)`。
- 第 4 步真 `P2` 累计 `[1..=40, 41..=80, 81..=160], has_more=true`：`cursor=81`，`probe 80` 不在屏蔽集，`1..=40` 仍屏蔽；`candidate_new=[41..=80]`；无断层、不隔离 → 过滤掉 `1..=40` 后写入 `41..=160`（含 `seq=60`），`earliest_loaded_seq=Some(41)` 且 `has_older_history=true`。
- 第 5 步请求 `before_seq=41` 的回包：`cursor=41`，`probe 40..1` 全在屏蔽集 → `adjacent_unblocked={1..=40}`，`effective_isolated={}`；`candidate_new=[1..=40]`；`has_more=false` 且 `40+1<41` 为假 → 不隔离；解封并移除 `1..=40` 后写入完整 `1..=160`，`earliest_loaded_seq=Some(1)`、`has_older_history=false`。

**新增测试**：`features/message_extras/tests.rs:5765-6156`（持锁 `5766`）真实挂载 207/208/210/PromptRail/PumpDriver，完整覆盖上述 5 步：`earliest 121 → 81 → 41 → 1`、`revalidate_notices==1`、`SendRemoteAnnotatedPrompt==1`、旧页 0 命令与 0 通知、目标 `seq=60` 可达。断言与实现一致，非空断言。

---

### I02 · 非空部分委派摘要绝不判缺席 + 256 根分块补查 + 上限保守退出 —— **闭环有效**

**生产实现**
1. 常量：`recovery.rs:38` `MAX_CORE_HYDRATE_ROOT_BATCH = 256`，`recovery.rs:40` `MAX_PARTIAL_HYDRATE_REFETCHES = 16`。
2. 状态字段：`recovery.rs:330-343` `queried_recovery_hydrate_batch`、`accumulated_recovery_absent_ids`、`recovery_hydrate_partial_refetch_count`、`last_recovery_hydrate_unconfirmed_exit`；旧 `recovery_hydrate_partial_refetched` 已彻底移除（全仓 0 残留）。
3. 初读分块：`recovery.rs:636-672` `prepare_initial_recovery_hydrate_batch` 将全部 ID 记入 `expected`、扣除 page0、**优先取 off-page expected 前 `<=256` 项**再补足非 expected 项，写入 `queried`，`requested = queried ∪ expected`；`pump.rs:1163-1186` 合并 `collect_local_hydration_ids(prefs) + missing_uncertain_locals` 后经它生成命令。
4. 空回包分支（`recovery.rs:1101-1122`）：仅将 `expected ∩ queried_recovery_hydrate_batch` 确证缺席，推入 `accumulated`；若 `expected` 仍非空（>256 未查块）置 `partial=true`，由 `on_pinned_threads_hydrated`（`1496-1535`）续发下一块 `<=256` 并刷新 `queried`/`requested`，**绝不把未查第 257+ 项判归档**。
5. 非空分支（`recovery.rs:1123-1153`）：只从 `expected` 与 `requested` 同步扣除本次覆盖的 `t.id`，**绝不写入 `absent_ids`**；`expected` 归空才把此前空回包确认的 `accumulated` 交给 `last_recovery_hydrate_absent_ids`；否则若 `partial_refetch_count < 16` 则计数 +1 并置 `partial=true` 触发下一次 `<=256` 补查（`on_pinned_threads_hydrated:1508-1524`）；达到 16 次上限走保守退出（`1136-1152`）：只冲刷已由空回包确证的 `accumulated`，清空 `expected/requested/queried`，置 `last_recovery_hydrate_unconfirmed_exit = true`（未确认项不判缺席）。
6. E04 `requested` 同步移除：`[A]` 处理后 `A` 已从 `requested` 移除，重复 `[A]` 被 `recovery.rs:1043-1052` 的零交集过滤 `DropStale`，不浪费补查次数。
7. `unconfirmed_exit` 贯穿：`pump.rs:1106-1112` 把标志送入 `TransientPayloads.current_frame_recovery_unconfirmed_exit`（`store/mod.rs:2742`）；`reducer.rs:350-355,431-443` 在 `is_unconfirmed_exit` 时跳过 `clear_absent_local_thread_interactions` 与 `tabs.reconcile_with_store`（保留缓存/标签/不确定锁），仅处理确证缺席的 `recovery_absent_ids`。
8. `Lagged`/断连/结束复位：`recovery.rs:1406-1413,1454-1466,1757-1764` 与 `pump.rs` 同步清零新字段。

**时序对抗复推**
- 初读 `[A,B,C]` 受理 → `expected={A,B,C}`、`requested={A,B,C}`；第 1 份摘要 `[A]`：通过过滤（A 在集合），移除 A → `expected={B,C}`、`requested={B,C}`，count=1，`partial=true` → 补查 `[B,C]`（`queried={B,C}`、`requested={B,C}`）。
- 第 2 份摘要 `[B]`：B 命中 `requested` 被接受，移除 B → `expected={C}`、`requested={C}`，count=2，`partial=true` → 补查 `[C]`；**C 全程未进入 `last_recovery_hydrate_absent_ids`**，缓存、标签、交互锁完好。
- 真 `[B,C]`（或原在途 `[A,B,C]`）：因含 C 命中 `requested` 被接受，移除 C 后 `expected` 空 → `absent=[]`、`partial=false` → `on_pinned_threads_hydrated` 干净推进 → `reducer.rs:372-449` 对 C（B/C covered）执行本地锁对账并保留缓存/标签。
- 若 C 真已归档：补查 `[C]` 返回 `threads: []`（Core 单子线程摘要 `emit_delegation_summary` 永不发空集，只有 SQLite `WHERE archived_at_ms IS NULL` 全未命中才返回空集）→ 走空回包分支确证 C 缺席。
- `>256` 边界：257 个目标 → 首批 256 个精确截断，`thr-chunk-257` 留待第 2 块；空回包只确认 256 个并自动续发 `["thr-chunk-257"]`。

**新增测试**：`features/cards/tests.rs:5319-5743`（持锁 `5320`）子场景 A 完整覆盖 `[A]→[B]→[B,C]` 三帧与 C 缓存/标签/锁保全及最终 `Failed` 解锁；子场景 B 覆盖 257 根分块、首批 `len==256` 且不含第 257、空回包后仍在 `AwaitingPinnedHydration`、锁/标签保留并续发 `["thr-chunk-257"]`、第 2 块后 `Idle`。断言与实现一致。

---

### I03 · 手动释放 A 后吸收预算同步扣减 `remote_unsettled_write_counts`，Q 手动刷新可解死锁 —— **闭环有效**

**生产实现**
1. 精确来源枚举：`store/mod.rs:2652-2663` `ProtectedRemoteWriteOrigin::{PreLagUnobservedRpc, AbsorbedAmbiguousError}`；`store/mod.rs:2749` `protected_remote_writes: HashMap<SharedInteractionKey, ProtectedRemoteWriteOrigin>` 全面替换旧 `lag_uncertain_remote_keys`（全仓 0 残留）。
2. `Lagged` 标记：`store/mod.rs:4896-4902` 对 `host_id.is_some()` 的已受理键写入 `PreLagUnobservedRpc`（后续手动/自动快照解锁时才据此预留迟到 RPC 误差预算）。
3. 快照对账规则：`store/mod.rs:5159-5177` `protected_origin.is_some() && !is_manual_ticket` → 自动快照不解锁；手动刷新时 `manual_absorbed_ready = is_manual_ticket && origin == Some(AbsorbedAmbiguousError)`，条件 `(remaining_in_flight == 0 || manual_absorbed_ready) && ticket_ready` 允许 `to_fail`（`5169-5175`）。
4. 决策落地：`store/mod.rs:5277-5299`（`to_clear`）与 `5305-5345`（`to_fail`）仅在 `origin == Some(PreLagUnobservedRpc)` 时对 `abandoned_lag_remote_write_errors[(H,T)]` 加 1（上限 16）；`AbsorbedAmbiguousError` 不再重复加预算。
5. 错误吸收守恒（核心 I03 修复）：`store/mod.rs:5575-5605` 当 `abandoned_lag_remote_write_errors[(H,T)] > 0` 时：`*budget -= 1`（`5581-5586`）；**同步 `remote_unsettled_write_counts[(H,T)]` 减 1 并归零移除**（`5588-5593`）；候选 `Q` 保持 `InFlight`，写入 `protected_remote_writes[Q] = AbsorbedAmbiguousError` 与新 `uncertain` ticket（`5595-5601`），再调用 `reconcile_remote_write_counters_for`（`remaining_accepted=1, unattributed=0`，而 `remote_unsettled` 已不存在 → 保持 0，不会反加，`2860-2916`）。
6. 迟到成功对称抵消：`store/mod.rs:5479-5492` 对未命中任何已受理键的迟到 `RemoteInteractionResolved(H,T,id)` 将 `abandoned_lag_remote_write_errors[(H,T)]` `saturating_sub(1)` 并清理归零键。

**I03 端到端路径复推**
`A` 已受理 + `Q/R` 串行排队 → `Lagged`（A 标 `PreLagUnobservedRpc`，`remote_unsettled` 清零）→ 自动重开快照含 A → 用户手动刷新 A：`to_fail` 命中 `PreLag` → 预算 1；Q 递补受理 → `remote_unsettled[(H,T)] = 1`；仅注入 **1 条** Q 的真实 `Error("ResolveRemoteInteraction(H/T)")`：预算 `1→0`，`remote_unsettled 1→0` 移除，Q 标 `InFlight+uncertain(AbsorbedAmbiguousError)`、`unlocked=0`；随后用户对 Q 手动刷新并喂 `RemoteThreadOpened([A,Q,R])`：`rem=0`、`is_manual=true`、`manual_absorbed_ready=true`、`ticket_ready=true` → `to_fail Q`；`apply` 中 `origin=AbsorbedAmbiguousError` 不再加预算 → Q 置 `Failed(可重试)`，`changed>0` 且无在飞写 → reducer 推 `PumpSerializedRemoteInteraction` → 后继 `R` 递补发送 +1，`R` 真实 `Resolved` 清锁。零永久停队。

**新增测试**：`features/cards/tests.rs:5746-6135` Part 1（持锁 `5747`）全程保持连接不断流，逐项断言：A 手动解锁后 Q 递补（`sent_writes == ["ia-a","ia-q"]`）、仅 1 条 Q 错误后 Q 仍 `InFlight` 且 `is_interaction_uncertain(Q)`、再次手动刷新 Q 后 Q 为 `Failed`、`sent_writes == ["ia-a","ia-q","ia-r"]`、R 为 `InFlight`、R 的 `RemoteInteractionResolved` 后 R 状态清空。断言有效。

---

### I04 · 快照 `to_clear` 移除 A 时同样预留迟到 RPC 预算，保护递补 Q —— **闭环有效**

**生产实现**
- `store/mod.rs:5277-5301` `to_clear` 分支移除被清键时，若 `protected_origin == Some(PreLagUnobservedRpc)` 且该键确有 `shared_interaction_submissions` 记录，则 `abandoned_lag_remote_write_errors[(H,T)] += 1`（上限 16），与 R6 基线只在 `to_fail` 记预算的缺口形成互补。
- 迟到无 ID 错误的吸收分支同 I03（`store/mod.rs:5575-5605`）：A 的迟到错误消耗预算 `1→0`，Q 维持 `InFlight` 且记 `uncertain`，`unlocked=0`（reducer `4246-4253` 仅置 dirty，不触碰 Q 提交状态）。
- 双向终态结算：
  - 分支 1（Q 真成功）：`clear_interaction_submissions_matching`（`store/mod.rs:5440-5478`）命中 accepted 的 Q，`removed_accepted_remote=1`，清 `protected_remote_writes`、清 `accepted/interactions/submissions`、`reconcile_remote_write_counters_for` 因 `remaining_accepted=0` 清计数，不走误减预算的 `removed_accepted_remote==0` 分支。
  - 分支 2（Q 真失败第 2 条 `Error`）：此时预算为 0，走常规单候选分支（`store/mod.rs:5607-5631`）直接置 Q `Failed(message)` 并清锁，`unlocked=1`。
- 若 `A` 的迟到 `RemoteInteractionResolved(A)` 先到：`clear_interaction_submissions_matching` 的 `else if host_id && removed_accepted_remote == 0` 分支（`5479-5492`）对预算做对称 `saturating_sub(1)`，此后 Q 的 1 次真实错误可直接触发单候选失败，语义自洽。

**新增测试**：`features/cards/tests.rs:6138-6290` Part 2 用 `for q_succeeds in [true, false]` 循环覆盖两分支（持锁同测试 `5747`）：A+Q 串行 → `Lagged` → `InitialStateLoaded` → 重开快照仅 `[Q]`（不含 A）→ 断言 A 清锁（状态 None）、`sent_writes == ["ia-a","ia-q"]`、Q `InFlight` → 注入 A 的迟到 `Error` → 断言 Q 仍 `InFlight` → `true` 分支注入 `RemoteInteractionResolved(Q)` 后 Q 清空；`false` 分支注入第 2 条 `Error` 后 Q 为 `Failed("real Q error")`。覆盖完整且非断连掩盖。

---

## 四、同文件 6 项 P2（`J09`~`J14`）逐项核查 —— **全部闭环**

| 项 | 判定 | 实现证据 | 测试/断言证据 |
| --- | --- | --- | --- |
| `J09` 手动票合并/清理 | **通过** | 四处合并均 `remove(old)` + `remove(new)` 并按 `old_manual || new_manual` 重新 `insert(merged)`：`store/mod.rs:4221-4253`（`preserve_remote_reconcile_open_ticket`）、`4554-4589`（`record_accepted_remote_reconcile_open`）、`4155-4166`（`defer_remote_reconcile_ticket`）、`4194-4216`（`defer_queued_remote_reconcile_opens_for_target`）；`dispatch.rs:2233-2235` `retry_backpressured_commands` 的 `queued+deferred` 合并改用 `merge_remote_reconcile_tickets`（`store/mod.rs:4279-4287`）。`dispatch.rs:527-529` 仅对 `host_id.is_some()` 登记手动票；`dispatch.rs:504-507` 断连分支调用 `remove_manual_reconcile_ticket`（`store/mod.rs:4270-4275`） | `cards/tests.rs:6300-6390` 断言：本地手动核对 `manual_reconcile_tickets` 为空；断连远程票清理为 0；`t1` 手动 + `t2` 非手动 `skip=0` 合并后仅 `t2` 持手动权且集合长度 1；`t3` 排队手动 + `t4` deferred 非手动经 `retry_backpressured_commands` 合并后 `t3` 移除、`t4` 持手动权、长度 1；`commands/tests.rs:3833-3925` Part 2b 断言非 uncertain `ActiveBatch A` 完成时排队 B 的 `last_import_dispatch_receipt` 完好保留且 B 仍 queued-unaccepted |
| `J10` 两类交错直接覆盖 | **通过** | 同上 `record_accepted_remote_reconcile_open` / `defer_remote_reconcile_ticket` / `merge_remote_reconcile_tickets`；`dispatch.rs:4570-4588` 与 `4215-4253` 均显式双删再加 | `cards/tests.rs:6335-6390` 直接断言「手动票后接较新非手动 `skip=0`」与「queued 手动 + deferred 非手动」两条交错；`commands/tests.rs:3833-3925` 断言已受理旧 A 的 `ActiveBatch` 与待派 B receipt 共存 |
| `J11` 失效代次满表不自杀 | **通过** | `store/mod.rs:510-537` 先插入 `inserted`，淘汰循环恒以 `**key != inserted` 过滤：优先同 `(consumer, direction)` 中更老项，否则全局代次最小且非 `inserted`；若只剩自身则 `None` 跳出（实际表长 257 时必存在其他项） | `pump.rs:6113-6138` 在 256 项满表后插入 `(LibraryInspector, Older, 1)`，断言表长仍 `== 256`、新项仍在表中、`is_generation_valid(..., 1) == false` |
| `J12` 无显式选择下 `Closed→Opened` | **通过（见 P2-1 备注）** | `reducer.rs:3447-3479` 当 `apply_remote_thread_closed` 前 `was_active_remote && latest_selection.is_none() && accepted_remote_opens_count > 0` 时记录 `reopening_active_remote_without_selection`（`store/mod.rs:2757`）；`store/mod.rs:4129-4150` `is_currently_viewing_remote_thread` 在 `latest_selection == None`、无本地活动线程、且模型活动远端为空时认领该同目标重开；清除点：`reducer.rs:2467-2474`（`RemoteThreadOpened`）、`store/mod.rs:4644-4653`（`on_remote_open_error`）、`store/mod.rs:4119`（清票据）、`4959`（断连/复位）、`store/mod.rs:6776-6783`（主机移除）、`reducer.rs:3473-3478`（非同目标关闭） | `cards/tests.rs:5938-5990`（Part 1，持锁 `5747`）在 `latest_selection == None` 下同批喂入 `RemoteThreadClosed → RemoteThreadOpened(subscription_id=42)`，断言活动视图 `subscription_id == Some(42)` 已刷新 |
| `J13` 迟到导入不覆盖完成文案 | **通过** | `features/commands/mod.rs:541-552` 仅当捕获的 `modal_importing == true` 时才发「当前批次仍在导入中」Toast；`modal_importing` 取自每次观察者调用的最新 `state.import_sessions.borrow().importing`（`526-529`），同批 `[B, A]` 中 B 正常结算后 `importing=false`，A 到达不再弹该文案 | `commands/tests.rs:3655-3668` 在反序 `[B, A]` 断言当前 Toast 不含「当前批次仍在导入中」；同时原 G05 断言仍要求只关闭一次且仅导航到 B |
| `J14` 歧义抵扣额度守恒 | **通过** | `store/mod.rs:5788-5800` 满 16 项淘汰最早 `marked_uncertain` 后，统计剩余 `marked_uncertain` 数并把 `ambiguous_import_terminal_credits` 钳制为 `.min(remaining_uncertain)` | `commands/tests.rs:4091-4120` 构造 16 个 uncertain 批次 + credits=16，再加 1 批后断言剩余 uncertain=15 且 `credits <= 15` |

---

## 五、测试与实证一致性

- S 报告：9/9 白名单文件 `rustfmt --edition 2024 --check` 退出 0；`cargo check -p workbench-app-nsh --bins --tests --locked` 0 告警；连续 3/3 轮 `cargo test -p workbench-app-nsh --locked` 372 passed / 0 failed。新增测试 3 个（`message_extras/tests.rs:5765`、`cards/tests.rs:5319,5746`）+ 既有测试增补（`commands/tests.rs` J10/J13/J14、`pump.rs` J11），计数 369 → 372 自洽。
- 最低复验集对照（`AUDIT_REPORT_R6.md` §八）：
  1. 远端跨视图旧成功（121–160 → 旧 1–40 → 真 81–120 → 真 P2）已由 `i01_...` 覆盖到 `seq=60` 定位、恰好 1 次续验与 1 次实际派发，并保留 G01/G02 既有测试；
  2. 多目标恢复（[A] → [B] → [B,C]，C 缓存/标签/锁保留）与 >256 分块已由 `i02_...` 覆盖，首屏 A + 归档 B 空补查用例保留；
  3. 远端写结果相反顺序（I03 保持连接手动释放 + Q 错误 + 手动复核 + 后继 R 结算；I04 快照仅 Q + A 迟到错误 + Q 成功/失败两分支）已由 `i03_i04_...` 覆盖，全程不断连；
  4. 导入与票据回归（G05 双向同批、G06 撤回、G07 三批歧义、J10 两组交错、J13 文案、J14 额度）均已覆盖。

---

## 六、残余观察（P2 Notes，不影响放行）

1. **P2-1（J12 显式选择切换时未主动清标记）**：`reopening_active_remote_without_selection` 仅在 `RemoteThreadOpened`/`OpenRemoteThread` 错误/主机移除/复位/非同目标 `Closed` 时清除（`reducer.rs:2467-2474,3473-3478`、`store/mod.rs:4644-4653,6776-6783`），显式写入 `latest_selection = Some(...)` 的路径未同步清除。因 `is_currently_viewing_remote_thread`（`store/mod.rs:4129-4133`）优先判 `latest_selection`，该残留标记在存在显式选择时完全惰性；仅当后续选择再次被清为 `None` 且模型无任何活动本地/远端线程时理论上可能短暂多认领一次旧目标。属低频边角，建议后续在 `latest_selection` 被显式改写处顺手清空。
2. **P2-2（I02 保守退出分支缺专项单测）**：`MAX_PARTIAL_HYDRATE_REFETCHES = 16` 触发的 `last_recovery_hydrate_unconfirmed_exit` 分支（`recovery.rs:1136-1152`、`reducer.rs:350-355,431-443`）仅通过静态核对确认不判缺席、保留缓存/标签/锁并跳过 `reconcile_with_store`，本轮未新增 17 帧部分摘要的专项用例。该路径为有界兜底，风险低，建议后续补一条以钉死回归。
3. **P2-3（I04 迟到成功回执抵消预算未按 interaction_id 精确匹配）**：`store/mod.rs:5479-5492` 对任何未命中当前 `accepted_interaction_attempts` 的 `RemoteInteractionResolved(H,T,id)` 都扣减一次 `abandoned_lag_remote_write_errors[(H,T)]`。若同一 `(H,T)` 上存在与已移除 `A` 无关的、重复/迟到历史 resolution（例如事件重放），可能提前抵消 `A` 的迟到错误保护预算，使随后 `A` 的真迟到错误落到在飞 `Q`。Core 正常流每条 resolution 仅发一次，该风险仅在异常重复投递下成立，属低频边角；后续可记录被 `to_clear/to_fail` 移除的 `interaction_id` 以做精确对称抵消。
4. **P2-4（遗留未调用公开辅助方法）**：`RecoveryCoordinator::add_expected_recovery_hydrate_ids`（`recovery.rs:617-624`）与 `mark_initial_page0_covered`（`recovery.rs:627-631`）在切换为 `prepare_initial_recovery_hydrate_batch` 后已无调用方（`rg` 全仓仅定义处命中），属无害死 API 表面；建议后续清理或标注。另注：`prepare_initial_recovery_hydrate_batch` 对 `expected_recovery_hydrate_ids`（`BTreeSet`）按字典序截取前 256 项，功能上均被追踪与分块，仅影响 >256 时的遍历顺序。

---

## 七、最终结论

- **P0: 0 / P1: 0 / P2: 4（均为上述低频残余观察）**
- R6 终审四项 P1（`I01`~`I04`）均以代数完备的实现闭环，且各自配备端到端、不断连、含实发命令/通知/锁状态断言的回归测试；同文件 `J09`~`J14` 六项 P2 全部落地并有直接断言；白名单 9/9、受保护结构零改动、生产代码零新增禁用调用、`RefCell` 借用边界与 `LocalPrefsTestGuard` 全覆盖均通过核查。
- `AUDIT_REPORT_R6.md` 中不在本单 9 文件白名单的保留项（`J01`~`J08`）及 Wave 2C（`214`~`216`）/ Stage 3（`217`~`218`）属期外切片，不计入本单裁决。
- **裁决：`approve_with_notes`**（可放行；4 项 P2 Notes 建议纳入后续收尾观察，不阻塞本单合入）。
