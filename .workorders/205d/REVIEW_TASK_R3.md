# 独立代码审查任务书 `R-205d` R3（精确 SHA 增量复核：`30ce699..780e06c`）

## 1. 背景与审查目标

- **对应工单**：`205d`（分支 `wo/205d-stage1-r3-closure`，worktree：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench.worktrees\wo__205d-stage1-r3-closure`）
- **上一轮签收**：你在 R2（`.workorders/205d/REVIEW_R2.md`）已对 `30ce699c7bc56e36d1a7a297a7bab913c40d4936` 给出 `approve_with_notes`（0 P0 / 0 P1 / 0 P2）。
- **本轮增量原因**：合入后默认多线程 `cargo test -p workbench-app-nsh --locked` 暴露 `r3_prep_b_e`（`bridge/mod.rs:8030`）在并发执行时因共享进程全局 `LATENCY_STATE` 出现偶发竞态（`samples.len() == 2` 而非 `1`）。主监督 S 立即回滚主集成分支并派执行子会话仅在测试代码中补齐进程级 `GLOBAL_LATENCY_TEST_LOCK` / `LatencyTestGuard`。
- **本轮最新待签收 SHA**：`780e06c967805f0080f22c17497f956e9c219627`
- **增量范围（`30ce699..780e06c`）**：仅 2 个既有白名单文件（`+57 / -0`），全部位于 `#[cfg(test)]` 测试范围：
  1. `crates/app-nsh/src/contracts/viewport.rs`（+18 行）
  2. `crates/app-nsh/src/bridge/mod.rs`（+39 行）
- **补丁文件**：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\205d\REVIEW_DIFF_R3.patch`

## 2. 主监督 S 串行验证事实（供核对，审查者禁止运行 cargo/rustc）

- `rustfmt --edition 2024 --check`（全部 7 个文件）：`EXIT=0`
- `CARGO_BUILD_JOBS=2 cargo test -p workbench-app-nsh --locked`（**连续 3 次默认多线程实跑**）：3/3 均 `87 passed; 0 failed; 0 ignored`
- `CARGO_BUILD_JOBS=2 cargo check -p workbench-app-nsh --bins --tests --locked`：`EXIT=0`，`workbench-app-nsh` **0 warnings**

## 3. 本轮审查重点（极简快速核查）

1. **零生产代码改动核验**：确认 `30ce699..780e06c` 全部变更均在 `#[cfg(test)]` 内，未修改任何生产逻辑或既有测试断言强度。
2. **双锁防死锁锁序核验**：确认 `GLOBAL_PREFS_TEST_LOCK`（`PrefsTestGuard`）与 `GLOBAL_LATENCY_TEST_LOCK`（`LatencyTestGuard`）在同时获取的测试中锁序完全一致（先 `PrefsTestGuard` 后 `LatencyTestGuard`），不会造成测试死锁。
3. **全局延迟/视口状态覆盖核验**：确认读写 `LATENCY_STATE`、`replay_enqueue_time_lookup`、`render_latency_sink`、`table_viewport_*_hook` 或经 `PumpDriver` 写入 `record_render_latency` 的测试均已持锁并清理。
4. **精确 SHA 与白名单核验**：确认 `git -C <worktree> rev-parse HEAD` 为 `780e06c967805f0080f22c17497f956e9c219627`，且 `06be8d5..780e06c` 仍仅限 7 个共享父文件。

## 4. 纪律与输出要求

- **严格只读**：严禁修改任何业务代码、Git 状态或运行 `cargo`/`rustc`/格式化器。
- **报告落盘路径**：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\205d\REVIEW_R3.md`
- **头部必须明确给出**：`verdict`（`approve` / `approve_with_notes` / `request_changes`）、`checked_commit_sha: 780e06c967805f0080f22c17497f956e9c219627`、P0/P1/P2 计数。
