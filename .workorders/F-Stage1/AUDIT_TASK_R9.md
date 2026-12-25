# F-Stage1 增量终审任务书（Round 9）

## 1. 审计目标与基线跃迁
- **主分支最新冻结候选 SHA**：`209552c55e367bcc871d5cdb8b0133e024a56af9`（`feat/nsh-migration`，`--no-ff` 合入 `wo/205i-stage1-r8-closure @ d6cbebfe7e453e14e482ab9c3eec6dcb1a8045b8`）
- **相对 Round 8 基线（`e3c1f9594f8f1ed3372be2415eaf7366075bba0b`）变更范围**：
  - **仅 2 个文件**：`crates/app-nsh/src/bridge/reducer.rs`（+131 / −55）与 `crates/app-nsh/src/bridge/mod.rs`（仅限 `#[cfg(test)] mod tests` 区域，生产导出区 0 改动）；
  - 其余 **40 份冻结父文件**（含 `store/mod.rs`、`bridge/{dispatch,pump,recovery}.rs`、`contracts/**`、`features/mod.rs`、`shell/**`、`theme/**`、`window/**`、`Cargo.toml`、`Cargo.lock`、`build.rs`）零字节变动；
  - 已生成最新 42 文件三口径清单：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\F-Stage1\FROZEN_BASELINE_SHA256.json`（`42/42` `allLfNormalizedMatchGitBlob=true`）。
- **前置材料**：
  - 上轮终审报告：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\F-Stage1\AUDIT_REPORT_R8.md`（已签收 `R2-05`，仅余 3 项 P1：`R2-03`、`R2-04`、`R2-06`）
  - 205i 派工单：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205i\DISPATCH.md`
  - 205i 全量 Diff：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205i\REVIEW_DIFF_R2_FULL.patch`
  - DeepSeek R-205i 审查报告：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205i\REVIEW_R1.md` & `REVIEW_R2.md`（R2 结论：`Verdict: approve_with_notes`, `0 P0 / 0 P1`，并验证 `P2-1` 单请求负例真实命中新守卫）
  - 205i 交付凭证：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205i\DELIVERY.json`

## 2. 主监督 S 已验证的确定性事实
1. **Merge 树零偏差**：`git diff d6cbebfe7e453e14e482ab9c3eec6dcb1a8045b8 209552c55e367bcc871d5cdb8b0133e024a56af9 -- crates/` 为空（0 行）。
2. **格式与编译**：`rustfmt --edition 2024 --check` 退出码 `0`；`cargo check -p workbench-app-nsh --bins --tests --locked` 退出码 `0`（`workbench-app-nsh` 0 告警）。
3. **测试稳定性**：worktree 5/5 + 合入主仓 3/3 = 累计 **8/8 连续多线程 `cargo test -p workbench-app-nsh --locked`** 全部 `103 passed; 0 failed`（新增 3 组 R8 反例回归测试，既有断言 0 弱化）。
4. **依赖单副本与零回流**：`nsh-core v0.11.0` 单副本，`321` 唯一 crate，`0` GPUI / `0` QuickJS。
5. **14/14 Stage 1 祖先链完整**：`201 / 202 / 203 / 204 / 205 / 205a / 205b / 205c / 205d / 205e / 205f / 205g / 205h / 205i` 交付 SHA 全部为 `209552c55e367bcc871d5cdb8b0133e024a56af9` 的严格祖先。

## 3. Round 9 增量核查清单
请基于 `209552c55e367bcc871d5cdb8b0133e024a56af9` 核验 Round 8 仅余的 3 项 P1 是否全部按数学终结不变量彻底闭合：
1. **R2-03（`Error("RemoteThreadStream")` 永不扣减 `accepted_remote_opens`）**：
   - 验证 `reducer.rs` 中 `base_op == "RemoteThreadStream"` 彻底不再调用 `consume_accepted_remote_open`（彻底消除“UI 6 表为空即旧流已死”的假设），`base_op == "OpenRemoteThread"` 保留精确 1:1 扣减；
   - 验证 `r8_r2_03_unobserved_auto_open_stream_error_after_ack_v_preserves_x_and_y_v2` 完整复现 `V → Lagged 丢 U0 → ack(V) → X → U0 Error("RemoteThreadStream") → U1/U2 → Closed → Opened → Y(v2) → 迟到 X → ack(X) → Z` 全链路且断言完整。
2. **R2-04（已知请求窗口外侧跳段旧游标拒收 + 排队提升刷新）**：
   - 验证 `is_older_page_monotonic_for_thread`（`req.cursor_seq < cur_earliest` 拒收）与 `is_newer_page_monotonic_for_thread`（`req.cursor_seq > cur_latest` 拒收）拦住 R8 §3 全表 4 组非空跳段页与 `LoadTranscriptUntilSeq(before=30)`，同时完整保留向内侧合法重叠（`before=47` / `after=84`）、精确边界（`before=42` / `after=89`）、空页、稀疏序号库及 `LoadTranscriptUntilSeq(before=42)`；
   - 验证 `r8_r2_04` 同时覆盖 `with_queued_followup = false`（显式断言 `req.generation == current_generation` 直接命中新守卫！）与 `with_queued_followup = true`（排队提升并刷新游标至 `42`/`89`）。
3. **R2-06（迟到 `RemoteThreadOpened` 与 `RemoteHostThreadsLoaded` 归约入口复核权威配对）**：
   - 验证 `RemoteThreadOpened` 与 `RemoteHostThreadsLoaded` 顶部 `!ui.is_remote_host_valid_for_open` 早退确保失效主机 0 摘要、0 活动视图、0 标签/偏好、0 `RebindRemoteStreamScope`、0 创建槽/未决队列副作用，同时保留启动未知态兼容、恢复可推进与合法在途 `B` 正常落地。
4. **42 文件冻结基线与 Stage 2 并发放行裁定**：
   - 核验 `FROZEN_BASELINE_SHA256.json` 对应 `209552c55e367bcc871d5cdb8b0133e024a56af9`；
   - 若确认 0 P0 / 0 P1，给出 **`Verdict: go`** 并确认 `209552c55e367bcc871d5cdb8b0133e024a56af9` 为 Stage 2 并发冻结基线！

## 4. 审计报告输出要求
- **只读审计，严禁修改任何业务源码，严禁运行 `cargo` / `rustc` / `rustfmt`，严禁派生子会话**；
- 将 Round 9 终审报告写入：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\F-Stage1\AUDIT_REPORT_R9.md`；
- 报告开头必须明确给出 `Verdict: go` 或 `Verdict: hold`，并附精确文件行号证据。
