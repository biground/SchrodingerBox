# R-205i 独立对抗性代码审查任务（Round 1）

## 1. 审查对象与基线
- **工单**：`205i`（Stage 1 `F-Stage1` Round 8 最终三项不变量封口：`R2-03` / `R2-04` / `R2-06`；`R2-05` 已于 R8 签收）
- **Worktree 路径**：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__205i-stage1-r8-closure`
- **分支**：`wo/205i-stage1-r8-closure`
- **基线 SHA**：`e3c1f9594f8f1ed3372be2415eaf7366075bba0b`（`feat/nsh-migration` 合并 `205h` 后）
- **被审提交 SHA**：`e36327fc86ab467d6138d73ac7169bacb382bbdb`
- **完整 Diff 文件**：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205i\REVIEW_DIFF_R1.patch`
- **参考规范与上游清单**：
  - `D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\F-Stage1\AUDIT_REPORT_R8.md`
  - `D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205i\DISPATCH.md`

## 2. 主监督 S 已完成的串行编译测试事实
- `git diff --name-status e3c1f959..e36327fc` 仅修改 2 个白名单文件：`crates/app-nsh/src/bridge/reducer.rs`、`crates/app-nsh/src/bridge/mod.rs`（`mod.rs` 仅限 `#[cfg(test)] mod tests`）；
- `rustfmt --edition 2024 --check` 全部修改文件退出码 `0`；
- `cargo check -p workbench-app-nsh --bins --tests --locked` 退出码 `0`（`workbench-app-nsh` 0 告警）；
- 连续 5 次多线程 `cargo test -p workbench-app-nsh --locked` 全部 `103 passed; 0 failed`（含 3 组新增 R8 精准反例回归测试）。

## 3. 对抗性审查重点（务必按 GPT 6.3 Astra Ultra Round 9 终审标准严苛核查）
1. **R2-03（`Error("RemoteThreadStream")` 永不扣减 `accepted_remote_opens`）**：
   - `CoreEvent::Error` 中 `base_op == "RemoteThreadStream"` 是否彻底不再调用 `consume_accepted_remote_open`，同时 `base_op == "OpenRemoteThread"` 保留严格 1:1 扣减？
   - R8 §2 完整反例 `V -> Lagged 丢 U0 -> finish(V) -> ack(V) -> X(不含 U) -> finish(X) -> 列表出 U -> U0 Error("RemoteThreadStream") -> U1/U2 受理 -> Closed -> Opened(U1)/(U2)` 是否彻底闭合，不再依赖“空表即旧流已死”的假设？
   - `r7_r2_03` 的 `first_reply_kind == 2` 调整是否仅更新内部计数预期且业务断言零弱化？
2. **R2-04（窗口外侧跳段旧游标拒收 + 排队提升边界刷新）**：
   - `is_older_page_monotonic_for_thread` 对已知请求 `req.cursor_seq < cur_earliest` 及 `is_newer_page_monotonic_for_thread` 对 `req.cursor_seq > cur_latest` 是否彻底拦截 R8 §3 全表 4 组非空跳段页与 `LoadTranscriptUntilSeq(before=30)`，同时完整保留向内侧合法重叠（`before=47` / `after=84`）、精确边界（`before=42` / `after=89`）、空页、稀疏序号库（`[10, 20, 42, 89]`）与 `LoadTranscriptUntilSeq(before=42)`？
   - **重点检查**：`OlderTranscriptPageLoaded` / `NewerTranscriptPageLoaded` 中把 `next_queued` 提升移至校验并应用回包之后并刷新排队外侧游标，是否与 `PageConsumer::LibraryInspector` 隔离、代数匹配、以及 `LoadTranscriptUntilSeq`（尤其 `new_earliest <= target_seq` 已满足时丢弃还是刷新）完全一致，无任何引入的新边界 bug？
3. **R2-06（迟到 `RemoteThreadOpened` 与 `RemoteHostThreadsLoaded` 归约入口复核权威配对）**：
   - `CoreEvent::RemoteThreadOpened` 顶部 `!ui.is_remote_host_valid_for_open(&host_id)` 早退是否确保失效主机 0 摘要、0 活动视图、0 标签/偏好、0 `RebindRemoteStreamScope`、0 创建槽/未决队列副作用，同时保留合法在途 `B` 落地、恢复阶段可推进与启动未知态（`!paired_peers_authoritative`）兼容？
   - `CoreEvent::RemoteHostThreadsLoaded` 顶部早退是否同样无副作用且不破坏既有测试（包括非权威启动态）？
4. **白名单与既有测试完整性**：
   - 确认 2 文件外 0 改动、`mod.rs` 生产区 0 改动、既有断言无弱化、新增 3 组 R8 回归测试走真实路径。

## 4. 审查输出要求
- **只读审查，严禁修改任何业务源码，严禁运行 `cargo` / `rustc`**；
- 将完整审查报告写入：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205i\REVIEW_R1.md`；
- 报告开头必须明确给出 `Verdict: approve` / `Verdict: approve_with_notes` / `Verdict: request_changes`，并按 `P0` / `P1` / `P2` 附精确文件行号证据。
