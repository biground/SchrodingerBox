# 独立代码审查任务书：`R-205e` R3（R2 唯一 P1 与 8 项 P2 闭合增量复核）

## 1. 复核目标与基线

- **工单**：`205e`（Worktree：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__205e-stage1-r4-closure`，分支 `wo/205e-stage1-r4-closure`）
- **上一轮基线**：`9c960e2e959ba0fbe670caffba2af4eef7eee115`（R2 给出 `request_changes`，0 P0 / 1 P1 / 8 P2）
- **本轮待签收精确 HEAD SHA**：`e41abc7c1801f3124f05254ee708121b0def435a`（增量 `9c960e2..e41abc7`，仅 5 个白名单内文件：`bridge/{dispatch,mod,recovery,reducer}.rs`、`store/mod.rs`；总范围 `a96ff88..e41abc7` 仍严格仅限 7 个既有共享父文件）
- **增量补丁**：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205e\REVIEW_DIFF_R3.patch`（与 `git diff 9c960e2..e41abc7` 一致）

## 2. 主监督 S 串行验证事实（审查者严禁运行 cargo/rustc）

- `rustfmt --edition 2024 --check`（全部 7 个共享父文件）：`EXIT=0`
- `CARGO_BUILD_JOBS=2 cargo check -p workbench-app-nsh --bins --tests --locked`：`EXIT=0`，`workbench-app-nsh` **0 warnings**
- `CARGO_BUILD_JOBS=2 cargo test -p workbench-app-nsh --locked`（连续 3 次默认多线程）：3/3 均为 **`92 passed; 0 failed; 0 ignored`**（~0.27s）

## 3. 逐项闭合复核清单（对照 `.workorders/205e/REVIEW_R2.md` §2.1 & §4）

1. **P1-1（`R2-03`：Y 先到 → X 后到 & 快照含 Y / 已消费线程误弹未决队列）**：
   - `PendingThreadCreate::tainted_at_creation` 铁律（创建 Y 时同 `(H,W)` 未决队列非空即标记）+ `RemoteThreadOpened` 认领路径校验 `!p.tainted_at_creation && p.observed_tainted_remote_ids.is_empty()`：一旦在途创建受污染或已消费歧义回包，后续任何 `RemoteThreadOpened` 均不得认领它、不得清 v2 草稿或切换活动视图/选择，仅更新摘要并记入 `observed_tainted_remote_ids`，由 15s `ReconciledViaObservedTainted` 安全结案；
   - `maybe_reconcile_expired_remote_create_from_model` 快照 drain 收紧：当存在同 `(H,W)` 在途 `AcceptedAwaitingReply` 时跳过该键自动弹出，并配合有界 `UiStore::reconciled_expired_remote_ids` 防止历史已消费线程 ID 重复弹出未决队列中下一条；
   - `CoreEvent::Error` 弹出未决项放宽：未命中当前槽时（即使槽被其他 `(H,W)` 占用）亦按 `(H,W)` 弹出未决条目；
   - 核查 `bridge/mod.rs` 新增反例回归：`Y 先到 → X 后到`、`finish X → 提交 Y → RemoteHostThreadsLoaded 含 Y → 迟到 X`、`未决队列 2 条 + 快照含已消费线程`、`Error` 槽被他键占用时正确弹出。
2. **全部 8 项 R2 P2 收口核验**：
   - P2-1/2（快照 drain + `CoreEvent::Error` 未决弹出放宽）；
   - P2-3（未决队列达上限 16 时保守拒绝 `finish_expired_pending_create_verification` 而非静默 `pop_front` 丢弃最旧条目）；
   - P2-4（`retry_backpressured_with` 补齐 `is_read_track_fenced` 校验）；
   - P2-5（abort/解除栅栏时清理过期 Lagged 提示）；
   - P2-6（补齐 `AcceptedWithGap` 栅栏、`has_pending_mutating` 元数据保留、无通道 `retry_backpressured_commands` 排空与 `R2-06 P2-2` 同目标重复通知专项回归）；
   - P2-7（移除未使用的 `expired_at` 字段）；
   - P2-8（`recovery.rs` `active_gen` 保序注记明确不覆盖 `CreateRemoteThread` 路径）。

## 4. 纪律与输出要求

- 严格只读（禁止运行 `cargo`/`rustc`/`rustfmt` 或改动业务源码/Git 状态；严禁调用交互提问工具）；
- 报告落盘路径：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205e\REVIEW_R3.md`
- 顶部明确给出三级机读裁决首行 `REVIEW 205e e41abc7c1801f3124f05254ee708121b0def435a approve | approve_with_notes | request_changes`、`checked_commit_sha: e41abc7c1801f3124f05254ee708121b0def435a` 与 P0/P1/P2 计数。
