# 工单 `205h`：F-Stage1 Round 7 剩余四组根因不变量闭合（R2-03/04/05/06）

- **状态**：`in_progress`
- **基线**：`feat/nsh-migration @ c18b4769d981dfbff3f93b71c8ff8f36f8548111`
- **分支 / Worktree**：`wo/205h-stage1-r7-closure` / `D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__205h-stage1-r7-closure`
- **白名单（6 文件，与 205g 严格一致）**：
  - `crates/app-nsh/src/store/mod.rs`
  - `crates/app-nsh/src/bridge/dispatch.rs`
  - `crates/app-nsh/src/bridge/pump.rs`
  - `crates/app-nsh/src/bridge/recovery.rs`
  - `crates/app-nsh/src/bridge/reducer.rs`
  - `crates/app-nsh/src/bridge/mod.rs`（仅限 `#[cfg(test)] mod tests`）
- **上游依据**：`.workorders/F-Stage1/AUDIT_REPORT_R7.md`（0 P0 / 4 P1，顺手清零 P2-1/P2-4/P2-6）
