# 独立代码审查任务书：`R-205e` R4（R3-1 守恒律与全部 6 项 P2 闭合增量复核）

## 1. 复核目标与基线

- **工单**：`205e`（Worktree：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__205e-stage1-r4-closure`，分支 `wo/205e-stage1-r4-closure`）
- **上一轮基线**：`e41abc7c1801f3124f05254ee708121b0def435a`（R3 给出 `request_changes`，0 P0 / 1 P1 / 6 P2）
- **本轮待签收精确 HEAD SHA**：`e805b7b55c9a6576354ec1b23b5f1a1602d3279f`（增量 `e41abc7..e805b7b`，包含 `7ac621a` R3-1 + 6 P2 修复与 `e805b7b` 全量 `bridge/mod.rs` 21 个测试补齐 `PrefsTestGuard` 锁；总范围 `a96ff88..e805b7b` 仍严格仅限 7 个既有共享父文件）
- **增量补丁**：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205e\REVIEW_DIFF_R4.patch`（与 `git diff e41abc7..e805b7b` 一致）

## 2. 主监督 S 串行验证事实（审查者严禁运行 cargo/rustc）

- `rustfmt --edition 2024 --check`（全部 7 个共享父文件）：`EXIT=0`
- `CARGO_BUILD_JOBS=2 cargo check -p workbench-app-nsh --bins --tests --locked`：`EXIT=0`，`workbench-app-nsh` **0 warnings**
- `CARGO_BUILD_JOBS=2 cargo test -p workbench-app-nsh --locked`（连续 **5 次**默认多线程）：**5/5 均为 `92 passed; 0 failed; 0 ignored`**（~0.59s）

## 3. 逐项闭合复核清单（对照 `.workorders/205e/REVIEW_R3.md` §2.2 & §4）

1. **P1（`R3-1`：精确守恒律 + 显式点击不误弹 + 显式确认退场）**：
   - `bridge/reducer.rs`：`explicitly_selected_remote == true` 绝不 `pop_front()` 未决队列；存在同 `(H,W)` 在途 `AcceptedAwaitingReply` 且受污染或未决队列非空时，吸收 `tid` 到 `Y.observed_tainted_remote_ids`、`reconciled_expired_remote_ids` 与未决队列所有条目的 `preexisting_remote_thread_ids`，仅当本次新增使 `observed_tainted_remote_ids.len() >= 2` 时才 `pop_front()` 抵扣 1 条未决过期创建（首次 `m==1` 只吸收不弹队列），严格抑制认领；无同键在途创建时单条 `pop_front()`；
   - `bridge/dispatch.rs` & `store/mod.rs`：`ReconciledViaObservedTainted` 清槽且不追加新未决（无自维持增长），新增公开 `acknowledge_unresolved_remote_creates(ui, host_id, shared_workspace_id) -> usize` 供人工确认残留已消后显式退场；
   - `bridge/mod.rs`：新增 **Scene 9a**（`finish X -> Y(m=1) -> 超时 -> Z(v3) -> 迟到 X 不认领/不清稿/不改选 -> Z(m=2) 弹出 X 归 0`）与 **Scene 9b**（`finish X -> 显式点击不弹 X -> Z(v3) 受保护 -> 迟到 X 仅入摘要`），同步校准 Scene B/E/6/7。
2. **全部 6 项 R3 P2 清零**：
   - P2-1（清理 `reducer.rs` 陈旧 `expired_at` 注释）；
   - P2-2（`store/mod.rs` `ReconciledExpiredRemoteIdRing` 确定性 FIFO 256 淘汰 + 回归断言）；
   - P2-3（`shared_workspace_id.as_deref().unwrap_or("")` 统一保守键与边界注释）；
   - P2-4（`matched_slot_triple` 跳过已对账 ID 的有意保守注释）；
   - P2-5（`SearchCoordinatorState` / `PageCoordinatorState` 新增 `pub fence_notice_active: bool` 替换中文子串匹配 + 断言）；
   - P2-6（`ReconciledViaObservedTainted` 诚实告警文案与 `ToastTone::Warning`）。
3. **测试锁加固（`e805b7b`）**：
   - 仅修改 `bridge/mod.rs` `#[cfg(test)]` 模块（+21/-0），给全部 21 个遗漏的 `UiStore`/全局偏好测试补齐 `PrefsTestGuard` 且严格先于 `LatencyTestGuard`。

## 4. 纪律与输出要求

- 严格只读（禁止运行 `cargo`/`rustc`/`rustfmt` 或改动业务源码/Git 状态；严禁调用交互提问工具）；
- 报告落盘路径：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205e\REVIEW_R4.md`
- 顶部及最终回复首行输出三级机读裁决：`REVIEW 205e e805b7b55c9a6576354ec1b23b5f1a1602d3279f <approve|approve_with_notes|request_changes>` 与精确 P0/P1/P2 计数。
