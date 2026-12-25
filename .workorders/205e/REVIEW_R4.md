# 独立代码审查报告：`R-205e` R4（增量复核 `e41abc7..e805b7b`）

```text
REVIEW 205e e805b7b55c9a6576354ec1b23b5f1a1602d3279f approve_with_notes
verdict: approve_with_notes
checked_commit_sha: e805b7b55c9a6576354ec1b23b5f1a1602d3279f
base_sha: e41abc7c1801f3124f05254ee708121b0def435a
total_base_sha: a96ff8887b911b8b4d9ca744979c87f78a140f1a
branch: wo/205e-stage1-r4-closure
worktree: D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__205e-stage1-r4-closure
P0: 0
P1: 0（R3-1 反例已闭合；无阻断项）
P2: 4（见 §4：acknowledge 无生产调用入口导致"显式退场"不可达 / acknowledge 不清在途 pending 的 taint / 守恒律残留的不可归因扣减 / 已对账环形集合不做生命周期清理）
```

审查方式：严格只读静态审查。未运行 `cargo` / `rustc` / `rustfmt` / 测试 / 应用，未修改任何源码或 Git 状态，仅写入本报告；编译、0 warning 与 92 项测试 5/5 通过结论引用主监督 S 在任务书中提供的串行实证。

---

## 1. 身份、范围与补丁核验

| 核验项 | 结果 |
|---|---|
| HEAD | `e805b7b55c9a6576354ec1b23b5f1a1602d3279f`（`git rev-parse HEAD`） |
| 分支 / 工作区 | `wo/205e-stage1-r4-closure`，`git status --porcelain` 为空 |
| 增量提交 | `7ac621a`（R3-1 守恒律 + 6 项 P2）→ `e805b7b`（21 个测试补齐 `PrefsTestGuard`） |
| 增量范围 | 5 文件：`bridge/{dispatch,mod,pump,reducer}.rs`、`store/mod.rs`；+793 / −150，全部在白名单内 |
| 总范围 | `a96ff88..e805b7b` 仍严格为 7 个既有共享父文件，无越界 |
| 补丁一致性 | 去除 BOM/CRLF 后 `REVIEW_DIFF_R4.patch` 与 `git diff e41abc7..e805b7b` 逐字节相同（`diff -q` 一致，1541 行） |
| 生产逻辑改动位置 | 仅 `dispatch.rs` / `pump.rs` / `reducer.rs` / `store/mod.rs`；`bridge/mod.rs` 改动全部在 `#[cfg(test)] mod tests` 与顶部 `pub use` 重导出（+1 个符号） |

---

## 2. R3-1 复核（R3 §2.2 反例与守恒律）

### 2.1 R3 报告的反例序列已闭合（逐条核对实现，断言强于等于实现）

| 场景 | 实现路径 | 结论 |
|---|---|---|
| **9a：`finish X → 提交 Y(tainted) → Y 回包(m=1) → 超时 → 提交 Z → 迟到 X`**（`mod.rs:10317`） | `reducer.rs:2006-2054` 活动创建分支：`Y` 的到达首次（`observed_count == 1`）只把 `tid` 记入 `pending.observed_tainted_remote_ids` 并吸收进未决队列所有条目的 `preexisting_remote_thread_ids`，**不** `pop_front()`（`reducer.rs:2046` 要求 `observed_count >= 2`）；`dispatch.rs:3015-3021` 超时走 `ReconciledViaObservedTainted` 只清槽不追加未决 → 队列保持 1；提交 Z 时 `tainted_at_creation == true`（`dispatch.rs:2867-2877` 按队列非空判定）→ 迟到 X 仅使 Z 的 `observed_count` 变为 1，仍抑制认领；Z 自身回包使 `observed_count == 2` 才弹 1 条 | **闭合**（断言覆盖：Z `tainted_at_creation == true`、v3 草稿完好、`confirmed_draft_versions` 无回执、`latest_selection` 不变、`active_remote_thread` 为空、X 仅入侧栏摘要、队列 1 → Z 回包后 0） |
| **9b：`finish X → 显式点击不弹 X → 提交 Z → 迟到 X`**（`mod.rs:10485`） | `reducer.rs:1977-1979`：`explicitly_selected_remote == true` 直接 `suppress = false` 且**不触碰**未决队列；随后 `matches_target` 因槽为空不成立，按选择正常打开点击目标 | **闭合**（断言队列保持 1、点击线程正常打开、Z 仍 `tainted_at_creation == true`、迟到 X 仅入摘要且不改选/不清稿） |
| **Scene 7 校准**（`mod.rs:10071+`） | 迟到 X 到达时 `observed_count == 1` → 队列保持 1；Y 超时清槽后补发 `RemoteThreadOpened(rem-f2-y-in-snap)`，此时无活动创建走 `else` 分支（`reducer.rs:2056-2087`）弹掉最后 1 条 | **闭合**（断言队列 1 → 0，逻辑自洽） |
| **Scene 5 校准**（`mod.rs:9700+`） | 消失的 X 不被 Y 的首次回包消耗（队列保持 1）；超时不清队列（零自维持增长）；`acknowledge_unresolved_remote_creates` 后队列 0，Z 首包即认领 | **闭合**（含"零增长"与诚实告警文案断言） |

### 2.2 守恒律本身的一致性核对

- **"每次 pending 只贡献 1 次到达"**：`observed_tainted_remote_ids` 随 pending 生命周期累计，`observed_count >= 2` 才抵扣 1 条未决条目，且 `already_reconciled` 的重复到达不计数（`reducer.rs:2028-2039`）。因此一个"真正消失"的过期创建不会被后续创建各自的首包逐次消耗——这正是 R3-1 的根因，已消除。
- **显式点击不再消耗保护**：`explicitly_selected_remote` 分支完全跳过队列操作（`reducer.rs:1977`），闭合了 R3 报告 §4 的"点击即弹出"路径。
- **认领路径守卫仍在**：`!p.tainted_at_creation && p.observed_tainted_remote_ids.is_empty()`（`reducer.rs:2105-2106`）与 `preexisting` 过滤同时生效。
- **无自维持循环**：`ReconciledViaObservedTainted` 仍只清槽不入队（`dispatch.rs:3015-3021`），未决队列上限 16 的保守拒绝（`dispatch.rs:3110-3145`）保持不变。

---

## 3. 6 项 R3 P2 与测试锁加固核验

| 项 | 结论与证据 |
|---|---|
| **P2-1**（清理陈旧 `expired_at` 注释） | **闭合**。`reducer.rs:1875-1880` 已改为"non-preexisting, not-yet-reconciled thread"，`grep expired_at crates/app-nsh/src/bridge` 无残留引用。 |
| **P2-2**（确定性 FIFO 256 淘汰） | **闭合**。`store/mod.rs:485-514` 新增 `ReconciledExpiredRemoteIdRing`（`VecDeque` 顺序 + `HashSet` 判重，`while order.len() >= max_len` 弹最旧）；`record_reconciled_expired_remote_id`（`store/mod.rs:1336-1347`）改为调用 `insert`；Scene 9 末段（`mod.rs:10603-10633`）断言 261 次插入后仅保留 `id-5..id-260`、重复插入不触发误淘汰。逻辑核对：`insert` 先查 `set.contains` 再淘汰，`order`/`set` 始终同步，不会出现"淘汰刚插入项"。 |
| **P2-3**（无 `shared_workspace_id` 的保守键） | **闭合**。`dispatch.rs:2867-2877`（`tainted_at_creation`）、`3110-3127`（`at_cap`）、`3160-3166`（入队 `unwrap_or_default()`）、`reducer.rs:1914/1973/1993/2109/2883/3091/3125`（`unwrap_or("")`）全链路统一为 `(host, sw.unwrap_or(""))`，并附 `build_submit_command` 拒绝空值的说明注释。 |
| **P2-4**（`matched_slot_triple` 保守注释） | **闭合**。`reducer.rs:3085-3089` 明确记录"跳过已对账 ID 属有意保守，可能延后槽清理"。 |
| **P2-5**（`fence_notice_active` 替代中文子串） | **闭合**。`store/mod.rs:166,207,213,289,309,319` 新增字段并在 `clear_all_with_error` 中以 `was_fenced && had_fence_notice` 判定；写入点 `pump.rs:1223,1261,1279`，清除点 `pump.rs:1360,1398`、`dispatch.rs:286,314,348,414`、`reducer.rs:2934,2971,3008`。逐点核对全部 11 处 `last_error` 写/清位置（`grep -n last_error`）无一处遗漏，不存在 flag 与 `last_error` 失配；生产代码中已无 `contains("已暂停读后继")` 匹配。测试改为断言 `fence_notice_active` 真→假（`mod.rs:11663,11680`）。 |
| **P2-6**（诚实告警文案 + 严重级别） | **闭合**。`dispatch.rs:3040-3046` 改为 `ToastTone::Warning` + "远端工作区仍有未确认的旧创建结果；已保留当前草稿，请核对侧栏新增会话并确认无残留后再新建"；Scene 5 断言 `last_submit_rejection` 含"未确认的旧创建结果"。 |
| **测试锁加固（`e805b7b`）** | **闭合**。脚本核对 `bridge/mod.rs` 共 42 个 `#[test]`：41 个带 `PrefsTestGuard::with_prefs`；唯一未带者 `r4_prep_e_same_key_reregister_invalidation_generation_guard`（`mod.rs:12762`）只用 `GhostPresentTracker`，不触碰 `UiStore`/全局偏好，可接受。**无锁序倒置**：所有同时使用两把锁的测试均为 `PrefsTestGuard` 先于 `LatencyTestGuard`。所有含 `UiStore::new` / `make_test_ui_store` 的测试均已带 `PrefsTestGuard`。 |

---

## 4. 残留 P2 清单（均不阻断，建议随 R5 或后续共享层观察处理）

1. **`acknowledge_unresolved_remote_creates` 无任何生产调用入口，导致"显式退场"对用户不可达（本清单最高优先）**
   - 全仓 `grep acknowledge_unresolved_remote_creates` 仅命中定义（`dispatch.rs:3183`）、`bridge/mod.rs:21` 重导出、`store/mod.rs:1591` 包装与两处测试断言；`contracts/` 无对应 `UiIntent`，`handle_intent` 的 `UiIntent::Custom` 分派（`dispatch.rs:1856-1861`）只挂了 `finish_expired_create_verification`，`intent_handlers` 也无注册。
   - 但 R4 的守恒律使未决条目**不再**被后续创建的首包自动消耗（`observed_count >= 2` 才抵扣），因此"某个过期远端创建真正消失"后，该 `(host, shared_workspace)` 上的队列条目会长期驻留，此后每次新建都会被 `tainted_at_creation` 抑制 → 不自动打开、15s 后弹 Warning，直到侧栏快照出现一条**全新**线程（被吸收过的 Y/Z 不会触发 drain）或同 host 另一工作区的 `Error` 才退出。
   - 新文案"请核对侧栏新增会话并确认无残留后再新建"要求用户做一个代码未提供入口的动作，属文案与能力不匹配的功能缺口（无数据丢失，故列 P2）。
   - 建议：在 `dispatch.rs:1856-1861` 同位置补一条 `UiIntent::Custom { domain: "composer", action: "acknowledge_unresolved_remote_creates" }` 分派（含 `host_id`/`shared_workspace_id` 载荷解析），该改动完全在白名单文件内。

2. **`acknowledge_unresolved_remote_creates` 不清在途 pending 的污染标记**（`dispatch.rs:3183-3201`）：只 `remove` 队列键，不动 `pending_thread_create` 的 `tainted_at_creation` / `observed_tainted_remote_ids`。因此若用户在该工作区已有一个 `AcceptedAwaitingReply` 的创建，即使显式确认清空队列，该创建的回包仍被抑制并等到 15s 超时。建议在清除队列时同步复位同 `(H,W)` 在途 pending 的两个污染字段（仅当其 `observed` 为空或用户已显式确认时）。

3. **守恒律残留的"不可归因扣减"**（无关联 ID 时的固有限制，建议至少收窄）：
   - (a) `reducer.rs:1980-2005` 的 `is_preexisting_for_active_pending` 分支会为"Y 提交前已在侧栏"的 `tid` 弹出 1 条未决条目；但任何在 X 提交之后、Y 创建之前被加入侧栏的线程（另一设备创建、快照刷新）同样满足 `tid ∉ P_X`，并非 X 的回包。
   - (b) `reducer.rs:2056-2087` 的 `else` 分支（无活动创建）对任意非显式选中到达弹出 1 条；典型可达路径是"用户点击侧栏远端线程（发 `OpenRemoteThread`）后立刻切到 NewThread"，回包到达时 `explicitly_selected_remote == false`。
   - (c) `reducer.rs:2880-2920` 的 `CoreEvent::Error` 在 `target_arg` 仅含 host 时按 `arg == k.0` 兜底匹配，可能弹出同 host 另一工作区的条目。
   - (d) `observed_count >= 2` 统计的是 pending 存活期内的**不同到达数**，不校验这些 `tid` 是否真的来自在途创建。
   - 以上任一情况都可能在 X 仍可能在途时把队列清空，从而让后续新建 `tainted_at_creation == false`，重新打开 R3-1 危害（需要额外一次无关到达，概率远低于 R3-1 原始序列，故列 P2）。建议：把扣减限定在 `tid ∉ front.preexisting_remote_thread_ids` 且（可选）为每个 `(H,W)` 增加"自上次权威 `RemoteHostThreadsLoaded` 以来曾存在未结清过期创建"的粘性标记，由快照刷新统一复位。

4. **`ReconciledExpiredRemoteIdRing` 无生命周期清理**（`store/mod.rs:485-514,1336-1347`）：条目只在 256 上限时被 FIFO 淘汰，不随远端 host 移除 / 工作区切换 / 会话重置清理；叠加 `matched_slot_triple` 的过滤（`reducer.rs:3091-3099`），若某个过期槽自身的线程 ID 此前已被记为已对账，该槽会保持 `ExpiredAwaitingVerification` 直到人工 `finish` 或后续事件。属保守方向，建议在 host 被移除（`converge_active_target_after_removal`）或空页快照时按 host 清理。

---

## 5. 结论与最小复审范围

**Verdict：`approve_with_notes`（针对 `e805b7b55c9a6576354ec1b23b5f1a1602d3279f`）**

- P0：0；**P1：0**。R3-1 报告的精确反例（`finish X → Y 抑制 → 超时 → Z → 迟到 X` 清稿/劫持选择）已由"首达只吸收、`m ≥ 2` 才抵扣 1 条"的守恒律闭合，并新增 Scene 9a/9b 两组断言；显式点击路径不再消耗未决保护；认领路径双重守卫与零自维持循环保持不变。
- 6 项 R3 P2（陈旧注释、FIFO 256 淘汰、无共享工作区保守键、`matched_slot_triple` 注释、`fence_notice_active` 替换中文子串、诚实告警文案）全部核对闭合；`fence_notice_active` 与 `last_error` 的 11 处写/清位置无失配。
- `e805b7b` 测试锁加固核对通过：42 个测试中 41 个带 `PrefsTestGuard`（剩余 1 个不触碰 `UiStore`/偏好），无 `Prefs → Latency` 锁序倒置，所有 `UiStore` 测试均受保护。
- 4 项 P2 见 §4，其中 **P2-1（acknowledge 无 UI/Intent 入口）** 建议优先处理：它是本轮守恒律引入的"保护只进不出"副作用的唯一人工出口，且修复位置在白名单内（`dispatch.rs` 的 `UiIntent::Custom` 分派）。

最小复审范围（R5，如执行 P2-1/P2-2）：`bridge/dispatch.rs`（`UiIntent::Custom` 新增 `acknowledge_unresolved_remote_creates` 分派 + 清队列时复位在途 pending 污染标记）与 `bridge/mod.rs` 对应一条 `UiIntent::Custom` 回归断言；§4 的 P2-3/P2-4 可登记为后续共享层观察。
