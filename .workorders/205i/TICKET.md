# 工单 `205i`：F-Stage1 Round 8 最终三项不变量封口（R2-03 / R2-04 / R2-06）

- **状态**：`in_progress`
- **基线**：`feat/nsh-migration @ e3c1f9594f8f1ed3372be2415eaf7366075bba0b`
- **分支 / Worktree**：`wo/205i-stage1-r8-closure` / `D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__205i-stage1-r8-closure`
- **白名单（至多 3 文件）**：
  - `crates/app-nsh/src/bridge/reducer.rs`
  - `crates/app-nsh/src/store/mod.rs`（仅在需要消除无用函数/字段告警时微调）
  - `crates/app-nsh/src/bridge/mod.rs`（仅限 `#[cfg(test)] mod tests`）
- **上游依据**：`.workorders/F-Stage1/AUDIT_REPORT_R8.md`（0 P0 / 3 P1，`R2-05` 已签收）
