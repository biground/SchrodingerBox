# 独立代码审查报告：`R-205e` R2（增量复核 `404d82e..9c960e2`）

```text
verdict: request_changes
checked_commit_sha: 9c960e2e959ba0fbe670caffba2af4eef7eee115
base_sha: 404d82efa23faa873c62f2e86651ec8937d5939d
total_base_sha: a96ff8887b911b8b4d9ca744979c87f78a140f1a
branch: wo/205e-stage1-r4-closure
worktree: C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench.worktrees\wo__205e-stage1-r4-closure
P0: 0
P1: 1（R2-03 残留：远端新建回包先到后，迟到的 expired X 仍会认领 pending Y、清掉 v2 草稿并切到 X；快照对账也可提前弹空未决条目触发同一路径）
P2: 8（见 §4；其中 P2-1/P2-2 与 P1 同源）
```

审查方式：严格只读静态审查。未运行 `cargo` / `rustc` / `rustfmt` / 测试 / 应用，未修改源码或 Git 状态，仅写入本报告；编译与 92 项测试结论引用主监督 S 在任务书中提供的串行实证。

## 1. 身份、范围与补丁核验

| 核验项 | 结果 |
|---|---|
| HEAD | `9c960e2e959ba0fbe670caffba2af4eef7eee115`（`git rev-parse HEAD`） |
| 分支 / 工作区 | `wo/205e-stage1-r4-closure`，`git status --porcelain` 为空 |
| 增量提交 | `719c659`（P1-1 与 P2 收口）→ `9c960e2`（`finish_expired_pending_create_verification` 部分移动修复） |
| 增量范围 | 6 文件：`bridge/{dispatch,mod,pump,recovery,reducer}.rs`、`store/mod.rs`；+1042 / −111。`a96ff88..9c960e2` 总范围仍严格为 7 个白名单文件（+4673 / −445），无越界 |
| 补丁一致性 | 去除 BOM/CRLF 后 `REVIEW_DIFF_R2.patch` 与 `git diff 404d82e..9c960e2` 逐字节相同（`diff -q` 一致） |
| `bridge/mod.rs` | 改动全部位于 `#[cfg(test)] mod tests`（最早 hunk 第 5448 行）；未新增测试函数，92 项总数与 S 报告一致 |

## 2. P1-1 复核：`unresolved_expired_remote_creates` 零泄漏 + 零自维持循环

### 2.1 已确认修复的部分

- 数据结构升级为 `BTreeMap<(String,String), VecDeque<UnresolvedExpiredRemoteCreate>>`（`store/mod.rs:454-465,948-950`），每项保留 `preexisting_remote_thread_ids` 与 `expired_at`，每工作区上限 16；`PendingThreadCreate` 新增 `observed_tainted_remote_ids`（`store/mod.rs:492`）。
- `finish_expired_pending_create_verification`（`dispatch.rs:3090-3122`）入队未决项，先取 `expired_at` 再部分移动字段，满 16 时 `pop_front` 后入队。
- **路径 (a) `CoreEvent::Error`**：`reducer.rs:2699-2745` 仍负责命中槽（含 `ExpiredAwaitingVerification`）直接清槽；新增 `reducer.rs:2775-2803` 在 `!cleared && base_op == "CreateRemoteThread" && pending_thread_create.is_none()` 时按 `H/W`（或唯一键）弹出 1 条未决项。Scene E(1)(2) 覆盖。
- **路径 (b) 权威快照**：`maybe_reconcile_expired_remote_create_from_model`（`reducer.rs:2952-3010`）既清 expired 槽（`reducer.rs:2954-2977`），也遍历 `unresolved_expired_remote_creates` 按 `front.preexisting_remote_thread_ids` 与 `shared_workspace_id` 弹出匹配条目（`reducer.rs:2978-3008`）。`InitialStateLoaded`（`reducer.rs:232`）与 `RemoteHostThreadsLoaded`（`reducer.rs:1878`）均调用。Scene E(3) 覆盖。
- **路径 (c) `RemoteThreadOpened`**：`reducer.rs:1958-1979` 仅当 `tid` 不在队首 `preexisting_remote_thread_ids` 时弹出一条；显式选中（`explicitly_selected_remote`）或已进入新 Y `preexisting`（`is_preexisting_for_active_pending`）时仍走原打开/摘要分支；歧义时只写 `remote_host_states` 摘要并把 `tid` 记入在途 `Y.observed_tainted_remote_ids`（`reducer.rs:1981-2000`），不认领 Y、不清草稿、不改选。Scene E(4a)(4b) 覆盖。
- **路径 (d) 自维持循环**：`check_pending_thread_create_timeout`（`dispatch.rs:2992-3050`）对 `Remote && !observed_tainted_remote_ids.is_empty()` 的超时 Y 直接清槽并返回 Info 提示（`ReconciledViaObservedTainted`），不追加未决项、不清草稿。Scene E(5) 断言超时后槽空、未决队列空、v2 草稿仍在、下一次创建 Z 首包即被认领。
- Scene E 的 5 组断言与实现逐条核对一致（未发现断言弱于实现）。

### P1-1（残留，阻断）：Y 的回包先到时未决条目被提前弹出，随后迟到的 X 仍会认领 Y 并清掉 v2 草稿

**根因**

1. `RemoteThreadOpened(Y)` 到达时（此时未决队列队首是过期 X 的条目），`reducer.rs:1958-1975` 只判断 `Y.tid ∉ X.preexisting_remote_thread_ids`，于是把 **X 的未决条目弹出**并判定 `consumed_unresolved_taint == true`，仅写摘要并把 `Y.tid` 记入 `Y.observed_tainted_remote_ids`。队列变空。
2. `observed_tainted_remote_ids` 只在超时路径（`dispatch.rs:3004`）被读取；**认领路径 `reducer.rs:2003-2030` 完全没有检查它**。
3. 随后迟到的 `RemoteThreadOpened(X)` 到达时，未决队列已空 → `popped_unresolved == false` → `consumed_unresolved_taint == false` → 进入正常认领：
   - `matches_target`（`reducer.rs:2007-2013`）只看 `origin == Remote && is_accepted() && host/sw 匹配 && !p.preexisting_remote_thread_ids.contains(&X_tid)`。X 是未完成的旧创建，从未进入 Y 提交时的侧栏/`in_flight_remote_opens`，故 X 不在 `Y.preexisting_remote_thread_ids` 中 → **条件成立**；
   - `still_on_new_thread` 只看 `latest_selection.is_new_thread_with_gen(Y.selection_gen)`（用户仍在 Y 的新稿页）→ 成立；
   - 于是 `slot.take()` 取走 Y 的等待槽，`apply_remote_thread_opened_with_pending(H, X, …)` 把 X 设为活动远端视图，并按 `p.draft_version`（Y 的 v2 版本）调用 `model.clear_draft_if_version_matches(owner, v2)` 清掉 v2 草稿并写入保存回执（`reducer.rs:2072-2087`），再把 `latest_selection` 切到 X、激活 X 的标签与流（`reducer.rs:2090-2125`）。

**真实 Core 可达性（非测试专用注入）**

- `CreateRemoteThread` 在 `core/src/command/remote_views.rs:190-236` 每次独立 `spawn` 异步 RPC，完成顺序不保证；X 先发出但可晚于 Y 完成。
- `RemoteThreadCreated(Ok)` 在 `core/src/command/driver.rs:622-635` 无条件调用 `dispatch_open_remote_thread`（`remote_views.rs:876-925`）：先取消上一个流并递增 `remote_stream_gen`，再为新线程起流并最终 `emit(RemoteThreadOpened)`。因此 **Y 先完成会先发 `RemoteThreadOpened(Y)`；X 后完成会再发 `RemoteThreadOpened(X)`**（中间夹一条 `RemoteThreadClosed(Y)`，其 reducer 分支 `reducer.rs:2263-2276` 不触碰 `pending_thread_create`）。R2-05 注释引用的 `active_gen` 保序（`remote_views.rs:945-947`）只抑制被取代的旧流信号，不抑制后完成创建触发的新一次 `dispatch_open_remote_thread`，因此不覆盖本路径。

**反例序列**

1. (H,W) 上 v1 创建 X 已受理 → 15s 超时进入 `ExpiredAwaitingVerification`（或恢复不明进入）。
2. 用户 `finish_expired_pending_create_verification` → 未决队列 `[(H,W)] = [X(P_X)]`，槽空。
3. 用户编辑 v2 并提交同 (H,W) 创建 Y → `pending Y = AcceptedAwaitingReply`（`P_Y` 不含 X）。
4. Y 的创建先完成 → `RemoteThreadOpened(Y)`：弹出 X 条目、`consumed_unresolved_taint = true`、`Y.observed_tainted_remote_ids.insert(Y_tid)`、仅写摘要（v2 草稿此时尚在）。队列空。
5. X 的创建随后完成 → `RemoteThreadClosed(Y)` → `RemoteThreadOpened(X)`：队列空 → 认领路径命中 `pending Y` → `clear_draft_if_version_matches(rkey, v2版本)` 清空 v2 草稿、记录 `DraftSaved`、`latest_selection` 改为 X、激活 X。
6. 结果：v2 草稿被误清并回执为“已保存”，活动会话/标签/流全部指向 X。这正是 `AUDIT_REPORT_R4.md §2.1` 的原始 P1 反例（“迟到 X 取走 Y 的等待项，按 Y 的键与 v2 清稿并选中 X”），只是入口换成了人工 `finish` 之后的 Y-first 顺序。

**同源快照路径（`maybe_reconcile` 也会提前弹空未决条目）**

- `reducer.rs:2980-3006` 的 drain 以“模型里任意 `shared_workspace_id == sw` 且不在 `front.preexisting_remote_thread_ids` 且不在本次 `matched_ids` 的线程”为匹配条件，**不排除在途 Y 自己的新线程，也不排除前一次已对账消费过的线程**，且 `UnresolvedExpiredRemoteCreate.expired_at`（`store/mod.rs:461`）从未被使用。
- 序列：finish X → 提交 Y（pending）→ `LoadRemoteHostThreads` 返回的列表包含 Y 的线程（Core 侧 `remote_views.rs:40-95` 独立异步 RPC，可能早于 Y 的 `RemoteThreadOpened` 到达）→ `maybe_reconcile` 用 Y 的线程弹掉 X 的未决条目 → 随后 X 的 `RemoteThreadOpened` 直接走认领路径命中 pending Y，清 v2 并切到 X。即使 Y 的回包从未先到，只要快照先收录 Y，同样触发。
- 另有已消费线程误配：未决队列 `[X, Y]`（两个过期创建）时 X 的回包先弹出 X 并写入模型；随后快照包含 X 时，队首 Y 的 `preexisting` 若不含 X（Y 提交早于 X 回包），drain 会用 X 再弹掉 Y，使迟到的 Y 回包可认领之后的新 Z。

**修复方向（供执行侧参考，非本人实施）**

- 认领路径必须检查 `p.observed_tainted_remote_ids.is_empty()`：一旦该 pending 已消费过一条歧义回包（无论是 X 先还是 Y 先），后续任何 `RemoteThreadOpened` 都不得认领它；只更新摘要并记录，等待 15s `ReconciledViaObservedTainted` 超时结案（草稿与选择始终不受损）。
- 快照 drain 不得用“在途 pending create 自身的新线程”或已消费过的线程去弹出未决条目：至少应排除当前 `pending_thread_create` 的 H/W 下未确认的新线程、排除历史已匹配/已消费过的线程 ID，并结合 `expired_at` 与线程时间戳做更严格判定；或改为仅在“已确认无在途同 (H,W) 创建”时才允许快照弹队列。
- 补回归断言：`Y 回包先到 → X 回包后到`（断言 v2 草稿与保存回执完好、选择仍为 Y/NewThread、X 仅入摘要、Y 超时对账不追加未决）；`finish X → 提交 Y → RemoteHostThreadsLoaded 含 Y → 迟到 X`（同上）；`未决队列 2 条 + 快照含已消费线程` 不误弹下一条。

## 3. 7 项高价值边界 P2 闭合核验

| 项 | 结论与证据 |
|---|---|
| R2-04 P2-1 同批 `[Lagged, InitialStateLoaded, Lagged]` 读逃逸 | **闭合**。`pump.rs:1198-1345` `reset_in_flight_reads_on_lagged(ui, effects, outcome)` 除原回收/重排外，`effects.retain` 删除全部 `DispatchTrackedRead`（`pump.rs:1328`），并在存在 tracked meta 时成对重建 `outcome.commands`/`command_read_metas` 丢弃带 meta 命令（`pump.rs:1329-1344`）；`dispatch.rs:187-196` `is_read_track_fenced` 同时守卫 `dispatch_tracked_read_command_with`（`dispatch.rs:212-214`）与 `dispatch_core_command_with_tracking`（`dispatch.rs:668-677`）。新增测试 `[Lagged, InitialStateLoaded, Lagged]` 与 `[InitialStateLoaded, Lagged]` 断言 `commands` 为空、栅栏仍在、`pending_dispatch` 为空、`queued_palette` 回滚存在，并验证直接派发在栅栏下返回 Err 且 `sent` 为空。 |
| R2-04 P2-2 无请求协调器不误写 `last_error` + 正常解除清提示 | **基本闭合（有残留 P2）**。`store/mod.rs:197-214,282-308` `clear_all_with_error` 返回 `had_work`，仅在 `has_pending_work()` 为真时写 `last_error`；`dispatch.rs:161-185` 仅对有工作的协调器提交 dirty；`pump.rs:1357,1394` 在栅栏正常解除时清 `last_error`。测试验证仅搜索有工作时 Page 协调器 `last_error.is_none()`。残留：若协调器在 Lagged 时释放了 in-flight（此时已无 pending work 但 `last_error` 被写入“已暂停读后继…”），随后恢复 abort 且无排队后继，`clear_all_with_error` 因 `had_work == false` 不会清掉这条已过期的 Lagged 提示（见 §4 P2-5）。 |
| R2-04 P2-3 前向 `AcceptedWithGap` 布防 FIFO 栅栏 | **闭合（缺专项测试）**。`pump.rs:404-431` 在 `!is_recovering()` 的 gap 分支先调用 `reset_in_flight_reads_on_lagged(ui, &mut effects, &mut outcome)` 再 `begin_resync`，栅栏由后续 `InitialStateLoaded` 或失败/超时解除；未加独立测试（见 §4 P2-6）。 |
| R2-04 P2-4 `has_pending_mutating` 保留 `recovery`/`read_track` 元数据 | **闭合（缺专项测试）**。`dispatch.rs:698-712` 早退分支改为 `recovery, read_track, pending_create_id` 原样入队，后续 `retry_backpressured_with` 可按 `is_recovery_meta_valid` 重验并回调 `recovery_accepted_hook`。 |
| R2-04 P2-5 `retry_backpressured_commands` 无通道排空读 | **闭合（边界残留）**。`dispatch.rs:834-846` 在 `!has_live_command_transport` 时检查 `pending_backpressure` 的 `read_track` 及两个协调器 `has_pending_work()`，有则 `fail_all_reads_on_disconnect` 清空并写错误后返回 0。残留：若仅有 `pending_backpressure` 读条目而协调器本身无 pending work（生产正常路径不会出现，仅直接注入测试会出现），`clear_all_with_error` 的 `had_work` 为 false 不会写 `last_error`；`retry_backpressured_with` 内部重试读条目时仍未调用 `is_read_track_fenced`（生产路径在 Lagged 时已从队列移除，见 §4 P2-4）。 |
| R2-05 P2-1 远端 `active_gen` 保序注记 | **闭合（注记有效，范围需限定）**。`recovery.rs:797-804` 引用的 `crates/core/src/command/remote_views.rs:945-947` 已核对：`Opened` 信号若 `active_gen != Some(generation)` 直接 return；且 `dispatch_open_remote_thread`（`:876-925`）先 `close_active_remote_thread_view()` 取消旧流并递增 `remote_stream_gen`，故 Gen1 的 `RemoteThreadOpened` 不会晚于 Gen2 的 `OpenRemoteThread` 之后发出。需注意该保序只覆盖 `OpenRemoteThread` 流代，不覆盖 `CreateRemoteThread` 完成后的 `dispatch_open_remote_thread`（见 P1-1 与 §4 P2-8）。 |
| R2-05 P2-3 本地 Idle 迟到 `ThreadSelected` 镜像测试 | **闭合**。`mod.rs` 新增（`r4_r2_05_*` 第 3 段末尾）本地 active reload 超时回 Idle 后迟到 `ThreadSelected("thr-idle-block")` 被 `block_unsolicited_idle_local_reload` 消费并丢弃，断言 `model.active_thread_id.is_none()`。 |
| R2-06 P2-2 同目标重复通知防误完成/重复补发 | **闭合（缺专项测试）**。`pump.rs:107-133,167,202` 计算 `target_changed` 与 `pruned_old_recovery`，无 `had_plain_load` 时仅在 `(target_changed || pruned_old_recovery) && !already_in_recovery` 才执行驻留完成或补发恢复命令；同目标重复通知且无裁剪时不再提前 `complete_active_reload_already_resident` 或重复 `build_active_reload_command`。 |

## 4. 残留 P2 清单

1. **`maybe_reconcile_expired_remote_create_from_model` 的队列 drain 启发式不严密**（`reducer.rs:2978-3008`）：以“任意不在 `front.preexisting` 的同工作区线程”匹配，忽略 `UnresolvedExpiredRemoteCreate.expired_at`（`store/mod.rs:461` 存而未用），不排除在途 pending create 自身的新线程，也不排除前次已消费/已对账过的线程（`matched_ids` 仅单次调用内去重）。可与 P1-1 同源地提前弹空未决条目，使迟到的 X/Y 重新具备认领能力。
2. **`CoreEvent::Error` 弹出未决项被 `pending_thread_create.is_none()` 过度限制**（`reducer.rs:2779-2781`）：当槽被**其他 host/workspace** 的创建占用时，`CreateRemoteThread(H/W)` 的迟到 Error 既不命中槽（target 不匹配）也不弹未决队列，未决条目永久残留；当槽是同 `(H,W)` 的 accepted/expired Y 时，该 Error 会先把 Y 的槽清掉（`matches_pending` 的既有歧义），Y 的回包随后又会被 X 的未决条目当作 taint 吞掉（Y 不被认领、草稿保留但未清、功能降级）。建议 Error 分支在“未命中当前槽”时始终按 `(H,W)` 弹未决队列，而不是要求槽必须为空。
3. **未决队列 16 上限 `pop_front` 静默丢弃最旧条目**（`dispatch.rs:3111-3113`）：最旧过期创建迟到的 `RemoteThreadOpened` 失去消歧保护，可能重新认领后续新创建并清稿；与 `MAX_STALE_DRAIN_PER_STAGE` 同类的有界取舍，但应显式记录并在达到上限时采用保守策略（如同时阻止后续新创建或保留 oldest 而非丢弃）。
4. **`retry_backpressured_with` 未做栅栏校验**（`dispatch.rs:868-1010`）：读条目重试仅检查 `is_read_track_valid`，不检查 `is_read_track_fenced`。生产路径中带 `read_track` 的背压条目在 Lagged 时均会因协调器 `pending_dispatch` 匹配被 `reset_in_flight_reads_on_lagged` 移除，故当前仅影响“直接注入且无 `pending_dispatch`”的条目；与新增 `dispatch_tracked_read_command_with` 栅栏守卫语义不一致，建议统一。
5. **abort 后协调器残留过期 Lagged `last_error`**：Lagged 释放 in-flight 时写入“事件通道 Lagged 溢出，已暂停读后继直至恢复快照确认”；若随后恢复超时/失败且无排队后继，`fail_all_reads_on_disconnect` 的 `clear_all_with_error` 因 `had_work == false` 不覆盖也不清除该字段，恢复失败后 UI 可能仍显示“已暂停读后继…”而非恢复错误。建议 `clear_all_with_error` 在清除栅栏时同步清理栅栏期提示（或区分 fence notice 与真实错误）。
6. **缺失专项回归测试**：R2-04 P2-3 `AcceptedWithGap` 栅栏、P2-4 `has_pending_mutating` 元数据保留、P2-5 `retry_backpressured_commands` 无通道排空、R2-06 P2-2 同目标重复通知，以及 P1-1 的 `Y 先到、X 后到` 与“快照含 Y 后迟到 X”反例均无断言；当前 Scene E 只覆盖 X-first / X-vanished / X-Error / X-snapshot / X-preexisting / 显式打开 X。
7. **`UnresolvedExpiredRemoteCreate.expired_at` 存而未用**（`store/mod.rs:461`）：当前无任何路径比较该时间戳，快照 drain 与 RemoteThreadOpened 均未用它排除过期前已存在的线程；要么补齐判定要么移除字段以免误导。
8. **R2-05 保序注记范围需写明**：`recovery.rs:797-804` 的 `active_gen` 引证对 `OpenRemoteThread` 流成立，但 `CreateRemoteThread` 完成回调会无条件 `dispatch_open_remote_thread`（`core/src/command/driver.rs:622-635`），后完成的旧创建仍会发出更晚的 `RemoteThreadOpened`；建议注释明确该证明不适用于创建路径，以免后续误用。

## 5. 结论与最小复审范围

**Verdict：`request_changes`（针对 `9c960e2e959ba0fbe670caffba2af4eef7eee115`）**。

- P0：0。
- **P1（1 项，阻断）**：R2-03 的 `observed_tainted_remote_ids` 未在认领路径校验；`finish` 放行后若 Y 的 `RemoteThreadOpened` 先到，未决 X 条目被弹出并记入 `Y.observed_tainted_remote_ids`，随后迟到的 X（真实 Core 可通过 `RemoteThreadCreated → dispatch_open_remote_thread` 后发）仍命中 `matches_target` 取走 Y 的等待槽、清掉 v2 草稿并记录保存回执、把选择与活动视图切到 X；同源的快照 drain 也可用 Y 自身线程或已消费线程提前弹空未决条目触发同一路径。
- 其余 7 项 P2 修复已核对生效（R2-04 P2-1/P2-3/P2-4/P2-5、R2-05 P2-1/P2-3、R2-06 P2-2），但其中 4 项无专项测试；另有 §4 的 8 条残留 P2（优先 P2-1/P2-2）。

最小复审范围：`bridge/reducer.rs`（`RemoteThreadOpened` 认领路径与 `observed_tainted_remote_ids` 守卫、`maybe_reconcile_expired_remote_create_from_model` drain、`CoreEvent::Error` 未决弹出条件）以及 `bridge/mod.rs` 的 `r4_r2_03_*` 新增反例断言；P2 项可一并复核或登记为后续共享层观察。
