# 工单 `205e`：F-Stage1 Round 4 四组残余 P1 + Prep-E 失效代最终收口单

- **类型**：`heavy`（Stage 1 共享层最终闭环收口）
- **基线**：`feat/nsh-migration @ a96ff8887b911b8b4d9ca744979c87f78a140f1a`
- **分支 / Worktree**：`wo/205e-stage1-r4-closure`（`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench.worktrees\wo__205e-stage1-r4-closure`）
- **执行模型**：`agy / gemini-4-neon / high`
- **独立审查**：`pi / magpie/group/deepseek-flash / high`（`R-205e`）
- **终审放行**：`codex / gpt-6.3-astra / ultra`（`F-Stage1` Round 5）
- **来源依据**：`.workorders/F-Stage1/AUDIT_REPORT_R4.md` §2.1–§2.4、§3、§4
- **严格可写白名单（仅限以下 7 个既有共享父文件）**：
  1. `crates/app-nsh/src/store/mod.rs`
  2. `crates/app-nsh/src/bridge/dispatch.rs`
  3. `crates/app-nsh/src/bridge/pump.rs`
  4. `crates/app-nsh/src/bridge/recovery.rs`
  5. `crates/app-nsh/src/bridge/reducer.rs`
  6. `crates/app-nsh/src/contracts/viewport.rs`
  7. `crates/app-nsh/src/bridge/mod.rs`（`#[cfg(test)]` 回归测试）
