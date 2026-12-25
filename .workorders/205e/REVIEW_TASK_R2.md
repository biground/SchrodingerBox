# 独立代码审查任务书：`R-205e` R2（P1-1 与 7 项高价值边界 P2 闭合增量复核）

## 1. 复核目标与基线

- **工单**：`205e`（Worktree：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench.worktrees\wo__205e-stage1-r4-closure`，分支 `wo/205e-stage1-r4-closure`）
- **上一轮基线**：`404d82efa23faa873c62f2e86651ec8937d5939d`（R1 给出 `request_changes`，0 P0 / 1 P1 / 13 P2）
- **本轮待签收精确 HEAD SHA**：`9c960e2e959ba0fbe670caffba2af4eef7eee115`（增量 `404d82e..9c960e2`，仅 6 个白名单内文件，总范围 `a96ff88..9c960e2` 仍严格仅限 7 个既有共享父文件）
- **增量补丁**：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\205e\REVIEW_DIFF_R2.patch`

## 2. 主监督 S 串行验证事实（审查者严禁运行 cargo/rustc）

- `rustfmt --edition 2024 --check`（7 文件）：`EXIT=0`
- `CARGO_BUILD_JOBS=2 cargo test -p workbench-app-nsh --locked`（连续 3 次默认多线程）：3/3 均为 **`92 passed; 0 failed; 0 ignored`**（~0.28s）
- `CARGO_BUILD_JOBS=2 cargo check -p workbench-app-nsh --bins --tests --locked`：`EXIT=0`，`workbench-app-nsh` **0 warnings**

## 3. 逐项闭合复核清单

1. **P1-1（`R2-03`：`unresolved_expired_remote_creates` 零泄漏 + 零自维持循环）**：
   - `VecDeque<UnresolvedExpiredRemoteCreate>`（上限 16）+ `PendingThreadCreate::observed_tainted_remote_ids`；
   - 核查全部 5 条消耗/结案路径：(a) `CoreEvent::Error` 命中 `CreateRemoteThread`（expired 槽直接清，或槽空时弹出 1 条未决）；(b) `InitialStateLoaded` / `RemoteHostThreadsLoaded` 快照发现新线程时弹出对应未决；(c) `RemoteThreadOpened` 当 `tid` 不在队首 `preexisting_remote_thread_ids` 时弹出（显式选中仍正常打开；命中新 Y 的 `preexisting` 不碰 Y；歧义时仅补摘要、不清 v2、不改选，并把 `tid` 记入在途 `Y.observed_tainted_remote_ids`）；(d) `Y` 超时检查见 `!observed_tainted_remote_ids.is_empty()` 直接对账结案清槽且不追加未决，零自维持循环；
   - 核查 `r4_r2_03_*` 新增 Scene E 的全部 5 条回归断言是否与实现严格一致。
2. **7 项高价值边界 P2 闭合核验**：
   - R2-04 P2-1：同批 `[Lagged, InitialStateLoaded, Lagged]` 剪除本批已推入 tracked read + 派发入口栅栏守卫 + 新增回归断言；
   - R2-04 P2-2：无请求协调器不误写 `last_error` + 栅栏正常解除清提示；
   - R2-04 P2-3：前向 `AcceptedWithGap` 同样布防 FIFO 读栅栏；
   - R2-04 P2-4：`has_pending_mutating` 早退保留 `recovery`/`read_track` 元数据；
   - R2-04 P2-5：`retry_backpressured_commands` 在 `!has_live_command_transport` 时排空并显式失败交付读请求；
   - R2-05 P2-1 & P2-3：`recovery.rs` 注释引证 Core `crates/core/src/command/remote_views.rs:945-947` 的 `active_gen` 严格保序证明 + `r4_r2_05_*` 新增本地超时回 Idle 迟到 `ThreadSelected(T)` 拦截断言；
   - R2-06 P2-2：`consume_pending_recovery_target_in_batch` 同目标重复通知防误提前完成或重复补发。

## 4. 纪律与输出要求

- 严格只读（禁止运行 `cargo`/`rustc`/`rustfmt` 或改动源码/Git 状态）；
- 报告落盘路径：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\205e\REVIEW_R2.md`
- 顶部明确给出 `verdict`（`approve` / `approve_with_notes` / `request_changes`）、`checked_commit_sha: 9c960e2e959ba0fbe670caffba2af4eef7eee115` 与 P0/P1/P2 计数。
