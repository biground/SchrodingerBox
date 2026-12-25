# 独立代码审查报告：`R-205e` R3（增量复核 `9c960e2..e41abc7`）

```text
REVIEW 205e e41abc7c1801f3124f05254ee708121b0def435a request_changes
verdict: request_changes
checked_commit_sha: e41abc7c1801f3124f05254ee708121b0def435a
base_sha: 9c960e2e959ba0fbe670caffba2af4eef7eee115
total_base_sha: a96ff8887b911b8b4d9ca744979c87f78a140f1a
branch: wo/205e-stage1-r4-closure
worktree: D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__205e-stage1-r4-closure
P0: 0
P1: 1（R3-1：R2 P1-1 的"Y 先到 → 迟到 X"反例在"Y 回包已被抑制 + 15s 对账结案"之后再新建 Z 时仍可复现——X 的未决队列条目被 Y 的回包消费后，工作区"污染"状态被丢弃，迟到的 X 仍会认领 Z、清掉 Z 的 v2 草稿并记录 DraftSaved、把选择/活动视图切到 X）
P2: 6（见 §4；均不阻断，含 1 项 R2 残留注释未清理）
```

审查方式：严格只读静态审查。未运行 `cargo` / `rustc` / `rustfmt` / 测试 / 应用，未修改任何源码或 Git 状态，仅写入本报告；编译、0 warning 与 92 项测试 3/3 通过结论引用主监督 S 在任务书中提供的串行实证。

---

## 1. 身份、范围与补丁核验

| 核验项 | 结果 |
|---|---|
| HEAD | `e41abc7c1801f3124f05254ee708121b0def435a`（`git rev-parse HEAD`） |
| 分支 / 工作区 | `wo/205e-stage1-r4-closure`，`git status --porcelain` 为空 |
| 增量提交 | `86a9ac1`（P1-1 铁律 + 8 项 P2）→ `997872e`（测试 stub 修正）→ `e41abc7`（R2-06 P2-2 测试前置条件修正） |
| 增量范围 | 5 文件：`bridge/{dispatch,mod,recovery,reducer}.rs`、`store/mod.rs`；+1018 / −84，全部在任务书白名单内 |
| 总范围 | `a96ff88..e41abc7` 仍严格为 7 个既有共享父文件（`bridge/{dispatch,mod,pump,recovery,reducer}.rs`、`contracts/viewport.rs`、`store/mod.rs`），无越界 |
| 补丁一致性 | 去除 BOM/CRLF 后 `REVIEW_DIFF_R3.patch` 与 `git diff 9c960e2..e41abc7` 逐字节相同（`diff -q` 一致，1417 行） |
| `bridge/mod.rs` 改动位置 | 全部位于 `#[cfg(test)] mod tests`（最早 hunk 第 5448 行），无生产逻辑 |

---

## 2. P1-1 复核（R2 §2.1 / R3 任务书 §3.1）

### 2.1 R2 两个指定反例已闭合（逐条核对实现，未发现断言弱于实现）

| R2 反例 | 实现路径 | 结论 |
|---|---|---|
| **Y 先到 → X 后到**（Scene 6，`mod.rs:9767`） | `tainted_at_creation` 在 `handle_submit_draft`（`dispatch.rs:2863-2873`）按"创建时同 `(H,W)` 未决队列非空"打标；`RemoteThreadOpened(Y)` 弹出队首 X 条目并 `record_reconciled_expired_remote_id(H,W,Y)`（`reducer.rs:1973-1996`），`suppress_tainted_claim`（`reducer.rs:1997-1999`）为真 → 仅写摘要 + 把 Y 记入 `Y.observed_tainted_remote_ids`（`reducer.rs:2001-2016`），不动草稿/选择/活动视图；迟到 X 时队列已空但 `active_pending_is_tainted_for_target`（`reducer.rs:1962-1970`）因 `tainted_at_creation` 仍为真 → 继续抑制，并记入 `observed`；认领路径新增 `!p.tainted_at_creation && p.observed_tainted_remote_ids.is_empty()` 双重守卫（`reducer.rs:2031-2032`）；15s 超时走 `ReconciledViaObservedTainted`（`dispatch.rs:3015-3021`），槽清空、不追加未决项、草稿保留 | **闭合**（含 v2 草稿文本、`confirmed_draft_versions` 无回执、`latest_selection` 不变、`active_remote_thread` 为空、超时后队列为空、后续 Z 首包即认领等断言） |
| **finish X → 提交 Y → 快照含 Y → 迟到 X**（Scene 7，`mod.rs:9910`） | `maybe_reconcile_expired_remote_create_from_model` 新增 `active_pending_remote_key`（`reducer.rs:3038-3050`）并在 drain 循环首行 `continue`（`reducer.rs:3057-3059`），同 `(H,W)` 有在途 `QueuedUnaccepted`/`AcceptedAwaitingReply` 时不弹未决队列 | **闭合**（断言队列长度保持 1、迟到 X 被抑制、草稿完好、超时后槽与队列均空） |
| **未决队列 2 条 + 快照含已消费线程**（Scene 8，`mod.rs:9988`） | `reconciled_expired_remote_ids`（`store/mod.rs:975-984,1274-1315`）在 `reconciled_expired` 槽对账（`reducer.rs:1925`）、`popped_unresolved`（`reducer.rs:1994-1996`）、`matched_slot_triple`（`reducer.rs:3031-3036`）、drain 匹配（`reducer.rs:3066-3073`）四处写入；drain 与 `matched_slot_triple` 均以 `!is_reconciled_expired_remote_id(...)` 过滤 | **闭合**（断言已消费 X1 在快照中不再弹掉队首 X2） |
| **`CoreEvent::Error` 槽被他键占用时仍按 `(H,W)` 弹出**（Scene 8 中段） | `reducer.rs:2795-2845`：`!cleared && base_op == "CreateRemoteThread"` 时计算 `active_slot_remote_key` 并作为 `is_excluded` 排除（不再要求槽为空），`target_arg` 精确匹配 `H/W` 优先、`H` 次之，`None` 仅在唯一候选时弹出 | **闭合**（断言 H1 未决被弹、H2 槽与 `Accepted` 状态不受影响） |

### 2.2 新增 P1（阻断）：R3-1 —— 未决队列条目被"非本创建的迟到回包"消费后，工作区污染状态丢失，迟到 X 仍会认领后续新建 Z

**根因（同一 P1 家族，比 R2 反例只多一步合法用户操作）**

污染状态唯一的载体是 `unresolved_expired_remote_creates[(H,W)]` 是否非空（`dispatch.rs:2863-2873`），以及 `pending.observed_tainted_remote_ids` 是否非空（仅存活于当前 `pending_thread_create` 槽）。但该队列条目会在**无法证明任何关于 X 的事实**的情况下被删除：

- `reducer.rs:1973-1996`：任意一条 `RemoteThreadOpened(tid)`（`tid ∉ front.preexisting_remote_thread_ids`）都会 `pop_front()` 队首条目并记录 `reconciled(H,W,tid)` —— 记录的是**到达的 tid**，不是被弹掉的 X；
- `dispatch.rs:3015-3021`：`observed_tainted_remote_ids` 非空的超时走 `ReconciledViaObservedTainted`，直接 `slot.take()` 清槽（`observed` 随槽销毁）；
- 两者叠加后，`(H,W)` 在 `unresolved_expired_remote_creates` 与 `reconciled_expired_remote_ids` 中都不再持有 X 的任何"仍未结清"痕迹（`reconciled` 里只有 Y），于是下一次创建 `tainted_at_creation == false`，而 X 的迟到回包可再次命中认领路径。

**反例序列（真实 Core 可达）**

1. (H,W) 上 v1 创建 X 已受理但远端 RPC 长时间未返回 → 15s 超时进入 `ExpiredAwaitingVerification`。
2. 用户 `finish_expired_pending_create_verification` → 队列 `[(H,W)] = [X(P_X)]`。
3. 用户提交 v2 创建 Y → `tainted_at_creation = true`（正确）。
4. Y 的创建先完成 → `RemoteThreadOpened(Y)`：弹出 X 条目（`reducer.rs:1985-1992`）、`record_reconciled_expired_remote_id(H,W,"Y")`、抑制认领、`Y.observed = {Y}`、仅写摘要。队列变空，X 的 fate 从此无人跟踪。
5. 15s 超时 → `ReconciledViaObservedTainted`（`dispatch.rs:3015-3021`）：槽清空、不追加未决项，并弹出提示"新建远端会话期间已发现新增远端会话，已自动对账结案并完整保留当前草稿"——UI 明确引导用户重新发送。
6. 用户按提示编辑 v3 并提交同 (H,W) 创建 Z：`unresolved_expired_remote_creates[(H,W)]` 已空 → `tainted_at_creation = false`（`dispatch.rs:2863`），`P_Z` 仅含侧栏线程（含 Y，不含从未回包的 X）。
7. X 的迟到 `RemoteThreadOpened(X)` 到达：
   - `reconciled_expired` 假（槽是 `Accepted` 的 Z）；
   - `popped_unresolved` 假（队列空）；
   - `active_pending_is_tainted_for_target` 假（`Z.tainted_at_creation == false` 且 `observed` 空，`reducer.rs:1962-1970`）；
   - `suppress_tainted_claim` 假 → 进入认领路径；
   - `matches_target` 全部成立（`reducer.rs:2026-2035`：Remote / accepted / `!tainted_at_creation` / `observed` 空 / host+sw 匹配 / `X ∉ P_Z`）；
   - `still_on_new_thread` 成立（选择仍是 Z 的 `NewThread{selection_gen}`）→ `slot.take()`；
   - `apply_remote_thread_opened_with_pending(H, X, …)` 把活动远端视图设为 X，并按 `Z.draft_version` 调用 `clear_draft_if_version_matches(rkey, v3)` → **清空 v3 草稿并 `record_draft_saved` 写下"已保存"回执**，随后 `latest_selection` 切到 X、激活 X 的标签与流（`reducer.rs:2066-2125`）。

结果与 `AUDIT_REPORT_R4.md §2.1` 的原始 P1 危害完全一致（静默丢失用户输入 + 虚假保存回执 + 选择/活动视图被劫持），只是入口从"finish 后第一次创建"变成"对账结案提示引导下的第二次创建"。

**可达性说明（为何不是理论构造）**

- 步骤 4/5 是本轮新增机制的正常工作路径，且第 5 步提示语直接诱导用户再次发送（`dispatch.rs:3027-3030`）；
- X 的迟到回包在真实 Core 中由 `CreateRemoteThread` 的独立异步 RPC 完成顺序决定（`crates/core/src/command/remote_views.rs:190-236`、`driver.rs:622-635` 无条件 `dispatch_open_remote_thread`），本轮 P1 修复本身即以此为前提；
- 无需任何测试专用注入；`is_reconciled_expired_remote_id(H,W,"X")` 为假（步骤 4 记的是 `"Y"`），因此现有 `reconciled_expired_remote_ids` 对该序列不构成任何防护。

**最小修复方向（供执行侧参考，非本人实施）**

核心不变量应为："只要 `(H,W)` 上存在 fate 未定的过期远端创建，该工作区的任意 `RemoteThreadOpened` 都不得认领在途创建"。做法（择一，均在有界范围内）：

- **吸收而非弹出**：`reducer.rs:1985-1992` 在 `popped_unresolved` 时不要 `pop_front()` 删除条目，而是把到达的 `tid` 写入 `front.preexisting_remote_thread_ids`（"吸收"），条目继续存活以维持 `unresolved_expired_remote_creates[(H,W)]` 非空（即 `tainted_at_creation` 保持为真）。条目最终只由"自身 `tid` 到达"（`tid ∉ 吸收集` 仍可命中）、`CoreEvent::Error` 或权威快照 drain 退场；`MAX_UNRESOLVED_EXPIRED_REMOTE_CREATES_PER_WORKSPACE = 16` 已给出上界。
- 或**独立存活计数**：新增 `outstanding_expired_remote_creates: BTreeMap<(H,W), usize>`，`finish` 时 `+1`，仅在"可归因于该创建的证据"（自身 tid 到达 / 命名该创建的 Error / 该工作区权威快照刷新）时 `-1`；`tainted_at_creation` 与 `suppress_tainted_claim` 的判定改为"队列非空 **或** 计数 > 0"。

并补两条回归断言（Scene 9）：① `finish X → 提交 Y（tainted）→ Y 回包（抑制）→ 超时对账 → 提交 Z → 迟到 X`，断言 Z 仍 `Accepted`、v3 草稿与 `confirmed_draft_versions` 完好、`latest_selection` 仍为 Z 的 `NewThread`、`active_remote_thread` 为空、X 仅入摘要；② 同序列但步骤 4 换成"用户点击侧栏另一条同 `(H,W)` 线程（`explicitly_selected_remote`）弹出 X 条目"，断言后续 Z 同样不被迟到 X 认领。

> 说明：R3 已按 R2 §2.1 的"修复方向"逐条实现（`observed_tainted_remote_ids` 认领守卫、快照 drain 收紧、已消费 ID 去重），上述残留是这些机制"污染载体生命周期"未闭合导致的同一危害再现，而非 R3 引入的回归。

---

## 3. 8 项 R2 P2 收口核验

| 项 | 结论与证据 |
|---|---|
| **P2-1**（快照 drain 收紧） | **基本闭合（见 §2.2 R3-1）**。`reducer.rs:3038-3059` 同 `(H,W)` 在途创建期间跳过 drain；`reducer.rs:3022-3023,3066-3069` 以 `reconciled_expired_remote_ids` 排除已消费线程；Scene 7/8 断言齐备。残留：drain 跳过期间条目存活，但条目一旦被无关回包弹出（R3-1）即失去保护。 |
| **P2-2**（`CoreEvent::Error` 弹出放宽） | **闭合**。`reducer.rs:2802-2845` 去掉 `pending_thread_create.is_none()` 前置条件，改为排除当前槽自身 `(H2,W2)`；`None` 目标仅在唯一候选时弹出。Scene 8 跨 host 反例断言通过。 |
| **P2-3**（队列达 16 保守拒绝） | **闭合**。`dispatch.rs:3104-3141` 在放行前计算 `at_cap`，达上限时写 `last_submit_rejection` + Warning toast + `commit_dirty` 并返回 `false`，槽保持 `ExpiredAwaitingVerification`；`dispatch.rs:3160-3166` 已移除 `pop_front` 静默丢弃。Scene 8 末段断言返回 false、队列仍 16、最旧条目（`cap-pre-0`）保留、槽仍为 expired。 |
| **P2-4**（`retry_backpressured_with` 栅栏校验） | **闭合**。`dispatch.rs:893-902` 对带 `read_track` 的条目先 `is_read_track_fenced` → `continue`（不发、不计入 `stale_reads_dropped`、不通知），再 `is_read_track_valid`；与 `dispatch_tracked_read_command_with` / `dispatch_core_command_with_tracking`（`dispatch.rs:669-677`）语义一致。新增断言（`mod.rs:11208+`）验证栅栏下 `n == 0`、`sent == 0`、队列清空。 |
| **P2-5**（abort 清过期 Lagged 提示） | **闭合**。`store/mod.rs:201-220`（Search）/`303-328`（Page）`clear_all_with_error` 记录 `was_fenced`，`had_work == false && was_fenced && last_error` 含"已暂停读后继"时清空并返回 `cleared_fence_notice` 参与 `had_work \|\| cleared_fence_notice` 的 dirty 提交；`pump.rs:230-233` 恢复超时路径经 `fail_fenced_reads_on_recovery_abort` → `fail_all_reads_on_disconnect` 触发。新增断言（`mod.rs:11128+`）覆盖"forward gap 布防 → 超时 abort → fence 解除且 `last_error` 为 None"。 |
| **P2-6**（4 项专项测试补齐） | **闭合**。① `AcceptedWithGap` 栅栏（`mod.rs:11128+`，断言 `lagged_fence_until_initial_snapshot == true`、`in_flight == None`、提示已写入）；② `has_pending_mutating` 元数据保留（`mod.rs:11208+`，断言 `bp[1].recovery == Some(&rec_meta)`、`bp[2].read_track == Some(&rmeta)`）；③ 无通道 `retry_backpressured_commands` 排空（同段，断言返回 0、队列空、`has_pending_work() == false`、`last_error.is_some()`）；④ R2-06 P2-2 同目标重复通知（`mod.rs:12184+`，同时覆盖批内 `consume_pending_recovery_target_in_batch` 与下一 tick `process_frames`，断言 stage 仍为 `AwaitingActiveThreadReload` 且 `recovery_commands` 为空）。实现侧对应 `pump.rs:107-205`（`target_changed \|\| pruned_old_recovery` 门控），静态核对一致。 |
| **P2-7**（移除 `expired_at`） | **闭合**。`store/mod.rs:481-484` 已删字段，`dispatch.rs:3157-3163` 入队不再携带；全仓 grep 无残留引用（`PendingThreadCreate::expired_at()` 方法属另一类型，保留正确）。仅 `reducer.rs:1879` 注释仍提 `expired_at`（见 §4 P2-1）。 |
| **P2-8**（`active_gen` 注记范围） | **闭合**。`recovery.rs:797-811` 明确该保序仅覆盖 `OpenRemoteThread` 流代，并写明 `CreateRemoteThread` 完成回调走 `driver.rs:622-635` 不受其约束、由 `tainted_at_creation` + `unresolved_expired_remote_creates` 独立防护；与 R2 §4-8 要求逐字一致。 |

---

## 4. 残留 P2 清单（均不阻断，建议随 R4 一并处理或登记）

1. **陈旧注释**：`reducer.rs:1877-1879` 仍写"reveals a newly created thread on `(H, W)` after `expired_at`"，但 `UnresolvedExpiredRemoteCreate.expired_at` 已在 P2-7 删除，注释与实现不符。
2. **`reconciled_expired_remote_ids` 淘汰策略非确定**：`store/mod.rs:1308-1311` 用 `HashSet::iter().next()` 取"任意"元素淘汰，可能淘汰刚写入的 ID 而留下最旧 ID；在超过 256 条（需 256 个不同线程被消费）后，被淘汰 ID 再次出现在快照中即可错误弹掉队首条目。建议改用 `VecDeque`/`BTreeSet` 或带序号环形队列实现 FIFO 淘汰。
3. **`shared_workspace_id == None` 的远端创建完全没有保护**：`dispatch.rs:2863-2873`（`tainted_at_creation` 需 `host_id.zip(shared_workspace_id)`）与 `dispatch.rs:3158-3165`（`finish` 需 `(Some(host_id), Some(sw_id))`）在该形态下均静默跳过，未决条目不入队、永不 taint，`RemoteThreadOpened` 认领路径也因 `p.shared_workspace_id == Some(sw_id)` 无法命中（`reducer.rs:2033`）。属 R2 之前既有边界，但本轮"铁律"文档未标注该例外，建议在注释中写明或对无共享工作区的远端创建做显式保守处理。
4. **`matched_slot_triple` 被 `reconciled_expired_remote_ids` 过滤后可能延迟槽对账**：`reducer.rs:3019-3024` 若快照中唯一"新"线程此前已被记为 reconciled（例如曾被抑制认领并记入），`ExpiredAwaitingVerification` 槽不会被该快照清掉，只能等后续事件或人工 `finish`。属保守方向（不会误清），但建议在注释中标注该行为以免误判为漏对账。
5. **栅栏提示清理依赖中文子串匹配**：`store/mod.rs:213-218,319-324` 以 `e.contains("已暂停读后继")` 识别栅栏期提示，与 `pump.rs:1222,1259,1276` 的字面量耦合；任一处文案调整都会让 P2-5 静默失效。建议改为协调器内独立字段（如 `fence_notice: Option<String>`）或共享常量。
6. **对账结案提示与真实歧义不一致（用户体验向）**：`dispatch.rs:3027-3030` 的 `ReconciledViaObservedTainted` 提示语为"已自动对账结案并完整保留当前草稿"，但此时被抑制的 pending 其创建结果实际已成功（线程已在侧栏）且仍可能有更早的过期创建在途（即 R3-1 的诱因）。建议文案改为"结果仍不明确，请确认侧栏新增会话后再新建"，或在结案时自动选中侧栏中已插入的该线程，降低用户重复提交的动机。

---

## 5. 结论与最小复审范围

**Verdict：`request_changes`（针对 `e41abc7c1801f3124f05254ee708121b0def435a`）**

- P0：0。
- **P1（1 项，阻断）**：**R3-1**。R2 §2.1 的两个指定反例、快照收紧、`CoreEvent::Error` 放宽与已消费 ID 去重均已正确实现并有断言；8 项 R2 P2 全部闭合（P2-1 仅残留 R3-1 同源问题）。但"污染状态"唯一载体是未决队列条目与该次 pending 的 `observed_tainted_remote_ids`：`RemoteThreadOpened(Y)` 弹出 X 的队首条目（`reducer.rs:1985-1992`）后，队列已空；`ReconciledViaObservedTainted` 超时清槽（`dispatch.rs:3015-3021`）后 `observed` 也随之销毁。此后按提示重新提交的 Z 得到 `tainted_at_creation == false`，X 的迟到回包仍完整命中认领路径（`reducer.rs:2026-2035`），清空 Z 的草稿、写入虚假"已保存"回执并把选择与活动视图切到 X——与原始 P1 危害一致，且无需任何测试注入。
- P2：6 项（§4）。

最小复审范围（R4）：`bridge/reducer.rs`（`RemoteThreadOpened` 弹出/吸收未决条目的语义、`tainted_at_creation` 判定源）、`bridge/dispatch.rs`（`tainted_at_creation` 与 `finish` 入队/`ReconciledViaObservedTainted` 的污染存活期）以及 `bridge/mod.rs` 新增 Scene 9 两条反例断言；§4 的 6 项 P2 可一并处理或登记为后续共享层观察。
