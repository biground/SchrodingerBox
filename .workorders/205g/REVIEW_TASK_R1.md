# R-205g 独立代码审查任务（Round 1）

## 1. 审查对象与基线
- **工单**：`205g`（Stage 1 `F-Stage1` Round 6 剩余 4 项根因收官：`R2-03` / `R2-04` / `R2-05` / `R2-06`）
- **Worktree 路径**：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__205g-stage1-r6-closure`
- **分支**：`wo/205g-stage1-r6-closure`
- **基线 SHA**：`f2415ffceb74cfbe082afeaafdeaadf19109477e`（`feat/nsh-migration` 合并 `205f` 后）
- **被审提交 SHA**：`45f1cf76ad2ac19496551121695c5e3253eaa97b`
- **完整 Diff 文件**：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205g\REVIEW_DIFF_R1.patch`
- **参考规范与上游清单**：
  - `D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\F-Stage1\AUDIT_REPORT_R6.md`
  - `D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205g\DISPATCH.md`

## 2. 主监督 S 已完成的串行编译测试事实
- `git diff --name-status f2415ff..45f1cf7` 仅修改 6 个白名单文件：`crates/app-nsh/src/bridge/{dispatch,mod,pump,recovery,reducer}.rs`、`crates/app-nsh/src/store/mod.rs`；
- `rustfmt --edition 2024 --check` 全部 6 文件退出码 `0`；
- `cargo check -p workbench-app-nsh --bins --tests --locked` 退出码 `0`（`workbench-app-nsh` 0 告警）；
- 连续 5 次多线程 `cargo test -p workbench-app-nsh --locked` 全部 `96 passed; 0 failed`（含 4 条新增 R6 回归测试，0 条既有断言被弱化）。

## 3. 对抗性审查重点（逐项核查潜在 P0 / P1 / P2）
1. **R2-03（远端打开来源区分、过期新建污染守卫与键控确认提醒）**：
   - `in_flight_remote_opens` 与 `accepted_remote_opens` 在 `Queued`/`Coalesced`、`Backpressure`、`Disconnected`、`prune_invalid_navigation_backpressure`、`RemoteThreadOpened`、`PairedPeerRemoved`/`Revoked`、以及无匹配失败路径下是否守恒、是否存在泄漏或误清？
   - `RemoteThreadOpened` 被归类为“已知显式打开” vs “候选新建认领”时，若同 `(host, tid)` 既在 `accepted_remote_opens` 又发生并发新建/过期，边界是否正确？
   - `remote_create_verification_notice`（含 `payload: None` 与 `payload: Some(...)`）是否严格按 `(host_id, shared_workspace_id)` 隔离且不会误清无关错误？
2. **R2-04（同线程 `target_seq` 窗口切换、分页单调性与 `ActivePageRequest.origin_window_*`）**：
   - 切到同线程的新 `target_seq` 窗口时，`ActivePageRequest` 的 `origin_window_earliest`/`origin_window_latest`、`generation`、`epoch`、以及 `is_older_page_monotonic_for_thread` / `is_newer_page_monotonic_for_thread` 是否彻底阻断旧窗口迟到分页，同时不误杀窗口未变时的显式游标分页（`r2_04` 用例）？
   - `LoadOlderTranscript` / `LoadNewerTranscript` / `LoadTranscriptUntilSeq` 在排队、放行（`pump` / `dispatch`）、`Lag` / `Reset` 后的边界是否完全一致？
3. **R2-05（本地 ABA `target_seq` 二次确认拉取窗口保真）**：
   - `RecoveryCommandMeta.target_local_seq` 与 `query_active_reload_recovery_meta`、`SelectThread` vs `SelectThreadAtSeq`、`notify_recovery_target` 在发生本地同线程 `target_seq` 切换及 `Lagged` / 二次确认回拉时，是否不会错误回退到无 `target_seq` 的普通 `SelectThread` 或把旧 `target_seq` 当作匹配？
   - 切离该线程、切去远端、或 `converge_active_target_after_removal` 时是否重置 `target_local_seq`？
4. **R2-06（`paired_peers_authoritative`、`has_valid_explicit_active` 与陈旧远端标签收敛）**：
   - `InitialStateLoaded` 建立权威 `paired_peers_authoritative = true` 后，被移除或吊销的 peer（包括 `paired_peers` 为空列表的情况）是否都能正确清理标签、偏好、在途打开、背压导航与恢复命令？
   - `has_valid_explicit_active` 在 `reconcile_authoritative_paired_peers` / `PairedPeerRevocationUpdated` / `PairedPeerRemoved` 三处是否既防止“残留旧标签误杀用户当前合法活动会话/远端草稿”，又不会漏掉“当前活动会话/草稿本身属于已移除/已吊销 peer”的收敛？
5. **白名单与既有测试完整性**：
   - 确认 6 文件外 0 改动；确认 92 条既有测试未弱化，4 条新增回归测试真正命中生产路径而非 mock 自嗨。

## 4. 审查输出要求
- **只读审查，严禁修改任何代码文件，严禁运行 `cargo` / `rustc`**；
- 将完整审查报告写入：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205g\REVIEW_R1.md`；
- 报告开头必须明确给出结论行之一：`Verdict: approve` / `Verdict: approve_with_notes` / `Verdict: request_changes`，并按 `P0` / `P1` / `P2` 逐条附带精确文件行号与复现推理。
