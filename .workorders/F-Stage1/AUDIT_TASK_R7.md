# F-Stage1 增量终审任务书（Round 7）

## 1. 审计目标与基线跃迁
- **主分支最新冻结候选 SHA**：`c18b4769d981dfbff3f93b71c8ff8f36f8548111`（`feat/nsh-migration`，`--no-ff` 合入 `wo/205g-stage1-r6-closure @ 45f1cf76ad2ac19496551121695c5e3253eaa97b`）
- **相对 Round 6 基线（`f2415ffceb74cfbe082afeaafdeaadf19109477e`）变更范围**：
  - 仅 6 个共享父文件（`crates/app-nsh/src/bridge/{dispatch,mod,pump,recovery,reducer}.rs`、`crates/app-nsh/src/store/mod.rs`），其中 `bridge/mod.rs` 仅修改 `#[cfg(test)] mod tests`；
  - 其余 36 份冻结父文件（含 `contracts/**`、`features/mod.rs`、`shell/**`、`theme/**`、`window/**`、`Cargo.toml`、`Cargo.lock`、`third_party/nsh/README.md`）零字节变动；
  - 已生成最新 42 文件三口径清单：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\F-Stage1\FROZEN_BASELINE_SHA256.json`（`allLfNormalizedMatchGitBlob: true`）。
- **前置材料**：
  - 上轮审计报告：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\F-Stage1\AUDIT_REPORT_R6.md`
  - 205g 派工单：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205g\DISPATCH.md`
  - 205g 完整 Diff：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205g\REVIEW_DIFF_R1.patch`
  - DeepSeek R-205g 独立审查报告：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205g\REVIEW_R1.md`（`Verdict: approve_with_notes`, `0 P0 / 0 P1 / 8 P2`）
  - 205g 交付凭证：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205g\DELIVERY.json`

## 2. 主监督 S 已验证的确定性事实
1. **Merge 树零偏差**：`git diff 45f1cf76ad2ac19496551121695c5e3253eaa97b c18b4769d981dfbff3f93b71c8ff8f36f8548111 -- crates/` 为空（0 行）。
2. **格式与编译**：`rustfmt --edition 2024 --check` 全部 6 文件退出码 `0`；`cargo check -p workbench-app-nsh --bins --tests --locked` 退出码 `0`（`workbench-app-nsh` 0 告警）。
3. **测试稳定性**：worktree 5/5 + 合入主仓 3/3 = 累计 **8/8 连续多线程 `cargo test -p workbench-app-nsh --locked`** 全部 `96 passed; 0 failed`（含 4 条新增 R6 精确反例回归测试，92 条既有测试断言零弱化）。
4. **依赖单副本与零回流**：`nsh-core v0.11.0` 单副本，`workbench-app-nsh` 依赖树 0 GPUI / 0 QuickJS。
5. **12/12 Stage 1 祖先链完整**：`201 / 202 / 203 / 204 / 205 / 205a / 205b / 205c / 205d / 205e / 205f / 205g` 交付 SHA 全部为 `c18b4769d981dfbff3f93b71c8ff8f36f8548111` 的严格祖先。

## 3. Round 7 增量核查清单
请基于 `c18b4769d981dfbff3f93b71c8ff8f36f8548111` 对 Round 6 遗留的 4 项 P1 根因逐一做严格实证核查：
1. **R2-03（远端打开来源区分、过期新建污染守卫与键控提醒）**：
   - 验证 `in_flight_remote_opens` + `accepted_remote_opens` 区分已知显式打开与候选新建，覆盖全部 6 条显式打开路径及背压/重试/断开/移除守恒；
   - 验证 `RemoteThreadOpened` 对 `from_known_open` 严格跳过 `reconciled_expired`、未决扣减、`tainted` 认领与槽释放；
   - 验证中文字串匹配 `is_remote_create_verification_reminder` 已彻底清除，改由类型化 `TransientPayloads.remote_create_verification_notice: Option<(String, String)>` 按键隔离。
2. **R2-04（同线程 `target_seq` 窗口切换与分页单调性）**：
   - 验证 `ActivePageRequest.origin_window_earliest` / `origin_window_latest`、`reconcile_transcript_pagination_on_window_replace` 与 `is_older/newer_page_monotonic_for_thread` 双重阻断旧窗口错位分页（如 `251..=260` 落入 `42..=89`），同时不破坏同窗口显式游标分页。
3. **R2-05（本地 ABA `target_seq` 二次确认拉取窗口保真）**：
   - 验证 `target_local_seq` 全链路贯通 `LatestSelectionTarget` → `active_reload_targets` → `begin_resync_at` → `RecoveryCommandMeta` → `query_active_reload_recovery_meta` → `build_local_select_command`，`A -> B -> A(50)` 补取严格发 `SelectThreadAtSeq(A, 50)` 且不退化为 `SelectThread(A)`，`idle_extra_local_reload_to_drain` 正确吸收迟到补取回包。
4. **R2-06（权威空配对收敛与陈旧标签防误杀）**：
   - 验证 `paired_peers_authoritative` 区分启动未知与权威空表，`InitialStateLoaded` 先 `reconcile_authoritative_paired_peers` 再 `flush_pending_recovery_target` 再 `on_initial_state_loaded`，确保 `Lagged` 吞掉 `PairedPeerRemoved/Revoked` 后不再对失效主机发 `OpenRemoteThread`；
   - 验证 `has_valid_explicit_active` 防止陈旧远端标签误杀当前合法会话/远端新建草稿，同时不漏收敛真正失效的活动远端目标。
5. **42 文件冻结基线与 Stage 2 并发放行裁定**：
   - 核验 `FROZEN_BASELINE_SHA256.json` 对应 `c18b4769d981dfbff3f93b71c8ff8f36f8548111`；
   - 结合 `R-205g` 提到的 P2 观察项，明确裁定是否存在任何阻断 Stage 2 并发放行的 P0/P1；若无阻断，给出 **`Verdict: go`** 并确认最新冻结基线 SHA 与 Stage 2 零冲突并行放行规则（先并行 `206/207/208/209` + 独立零冲突域 `211/212/213/214/216`；`210` 等 `207` 合入、`215` 等 `208` 合入；每单必过 `R-*`，每波必过 `F-*`）。

## 4. 审计报告输出要求
- **只读审计，严禁修改任何代码文件，严禁运行 `cargo` / `rustc`**；
- 将 Round 7 审计报告写入：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\F-Stage1\AUDIT_REPORT_R7.md`；
- 报告开头必须明确给出 `Verdict: go` 或 `Verdict: hold`，并附精确文件行号证据与（如放行）Stage 2 冻结基线确认。
