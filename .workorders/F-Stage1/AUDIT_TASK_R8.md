# F-Stage1 增量终审任务书（Round 8）

## 1. 审计目标与基线跃迁
- **主分支最新冻结候选 SHA**：`e3c1f9594f8f1ed3372be2415eaf7366075bba0b`（`feat/nsh-migration`，`--no-ff` 合入 `wo/205h-stage1-r7-closure @ 592c2fbaf98d19b576d70de8241c0e07de772a59`）
- **相对 Round 7 基线（`c18b4769d981dfbff3f93b71c8ff8f36f8548111`）变更范围**：
  - 仅 5 个共享父文件（`crates/app-nsh/src/store/mod.rs`、`crates/app-nsh/src/bridge/{dispatch,pump,reducer,mod}.rs`），其中 `bridge/mod.rs` 仅修改 `#[cfg(test)] mod tests`（生产导出区 0 改动）；
  - 其余 37 份冻结父文件（含 `bridge/recovery.rs`、`contracts/**`、`features/mod.rs`、`shell/**`、`theme/**`、`window/**`、`Cargo.toml`、`Cargo.lock`、`build.rs`）零字节变动；
  - 已生成最新 42 文件三口径清单：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\F-Stage1\FROZEN_BASELINE_SHA256.json`（`42/42` `allLfNormalizedMatchGitBlob=true`）。
- **前置材料**：
  - 上轮终审报告：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\F-Stage1\AUDIT_REPORT_R7.md`
  - 205h 派工单：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205h\DISPATCH.md`
  - 205h 全量 Diff：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205h\REVIEW_DIFF_R4_FULL.patch`
  - DeepSeek R-205h 四轮独立对抗审查报告：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205h\REVIEW_R{1,2,3,4}.md`（R4 结论：`Verdict: approve_with_notes`, `0 P0 / 0 P1 / 6 P2`）
  - 205h 交付凭证：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205h\DELIVERY.json`

## 2. 主监督 S 已验证的确定性事实
1. **Merge 树零偏差**：`git diff 592c2fbaf98d19b576d70de8241c0e07de772a59 e3c1f9594f8f1ed3372be2415eaf7366075bba0b -- crates/` 为空（0 行）。
2. **格式与编译**：`rustfmt --edition 2024 --check` 全部 6 个白名单文件退出码 `0`；`cargo check -p workbench-app-nsh --bins --tests --locked` 退出码 `0`（`workbench-app-nsh` 0 告警）。
3. **测试稳定性**：worktree 5/5 + 合入主仓 3/3 = 累计 **8/8 连续多线程 `cargo test -p workbench-app-nsh --locked`** 全部 `100 passed; 0 failed`（含 4 组覆盖 R7 四项反例 + R-205h R1–R4 全部加固场景的真实路径回归测试，既有断言 0 删除/0 弱化）。
4. **依赖单副本与零回流**：`nsh-core v0.11.0` 单副本，`321` 唯一 crate，`0` GPUI / `0` QuickJS。
5. **13/13 Stage 1 祖先链完整**：`201 / 202 / 203 / 204 / 205 / 205a / 205b / 205c / 205d / 205e / 205f / 205g / 205h` 交付 SHA 全部为 `e3c1f9594f8f1ed3372be2415eaf7366075bba0b` 的严格祖先。

## 3. Round 8 增量核查清单
请基于 `e3c1f9594f8f1ed3372be2415eaf7366075bba0b` 逐一核验 Round 7 四项 P1 是否已按不变量彻底闭合：
1. **R2-03（同键重复打开精确计数、post-open 流错误区分、512 保守环与镜像不确定守卫 + P2-1/P2-6）**：
   - `accepted_remote_opens` / `backpressured_remote_opens` / `pending_effect_remote_opens` 精确计数（全部 6 条打开路径唯一记账、无双计），`U1`/`U2` 重复打开（含 `Opened(U1) -> Closed(U) -> Opened(U2)`、首包 `Error(OpenRemoteThread | RemoteThreadStream)`、以及 `Opened(U1) -> Error(RemoteThreadStream)` / 已有活动流 `U0` 报错）下不丢来源标记、不误弹未决 `X`、不破坏 `Y(v2)`；
   - `opened_unclosed_streams` + `uncertain_opened_streams` + `remote_stream_mirror_uncertain` 覆盖 `Lagged`、`SeqCheck::AcceptedWithGap`、`request_unconfirmed_read_resync`、`DropStale`、`DropAmbiguousAndRefetch` 全部丢帧路径；
   - `MAX_ACCEPTED_REMOTE_OPEN_KEYS = 512` 保护全部活跃/选中/在途/有待决创建主机键，无强删受保护键兜底，非保护键淘汰入 `evicted_remote_open_keys` 保守环并在 `RemoteThreadOpened` 与 `preexisting_remote_thread_ids` 闭环；
   - P2-6：`acknowledge_unresolved_remote_creates` 无论 `cleared > 0` 或 `== 0` 均严格按键匹配 `remote_create_verification_notice`。
2. **R2-04（去重感知逐项严格单调守卫 + 精确边界空页 + P2-3/P2-4）**：
   - `is_older_page_monotonic_for_thread` / `is_newer_page_monotonic_for_thread` 与 Core `item.id()` 去重口径完全一致；删除 `origin_window_*` 显式游标豁免；带在途请求的 `Older(261) -> 251..=260` 与 `Newer(40) -> 41..=50` 严格拒收且不污染顺序和元数据；合法重叠 `before=47` / `after=84`（含对侧边界变化）正常合入；错位空页（`before=30` / `after=100`）拒收、精确边界空页（`before=42` / `after=89`）正常更新历史标志。
3. **R2-05（普通本地导航背压剪枝与重试精确匹配 `target_local_seq`）**：
   - `is_ordinary_navigation_command_valid` 严格拆分 `SelectThread`（`None`）与 `SelectThreadAtSeq`（`Some(seq)`）；全部 `latest_selection` 更新路径触发剪枝；覆盖 `Idle` / `AwaitingInitialState` / `AwaitingPinnedHydration` 三态与写命令 FIFO 守恒。
4. **R2-06（失效主机撤销栈净化 + 恢复前与首发前配对校验 + 保留合法在途选择 `B`）**：
   - `reconcile_authoritative_paired_peers`、`PairedPeerRevocationUpdated`（并集事件 `host_id`）、`PairedPeerRemoved` 三处按主机净化 `session_tabs` 与 `closed_stack`；
   - `reopen_closed_session_tab_authoritative_with_change` 写偏好前丢弃失效远端项并跳过恢复底层合法项（64-cap 不误删，仅清理也置 dirty）；
   - `handle_intent(SelectThread)` 选前校验 + `dispatch_core_command_with_tracking` 首发门禁阻断权威态失效主机 `OpenRemoteThread`（保留启动未知期 `!paired_peers_authoritative` 兼容）；
   - 清理失效旧远端视图时保留合法在途选择 `B`，仅在 `latest_selection` 失效或缺失时触发 `converge_active_target_after_removal`。
5. **冻结基线与 Stage 2 并发放行裁定**：
   - 核验 `FROZEN_BASELINE_SHA256.json` 对应 `e3c1f9594f8f1ed3372be2415eaf7366075bba0b`；
   - 给出明确 **`Verdict: go`** 或 **`Verdict: hold`** 裁定，若 `go`，确认 `e3c1f9594f8f1ed3372be2415eaf7366075bba0b` 作为 Stage 2 并发冻结基线（立即并行启动 `206/207/208/209` + 零冲突域 `211/212/213/214/216`；`210` 等 `207` 合入、`215` 等 `208` 合入；每单必过 `R-*`，每波必过 `F-*`）。

## 4. 审计报告输出要求
- **只读审计，严禁修改任何业务源码，严禁运行 `cargo` / `rustc`**；
- 将 Round 8 终审报告写入：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\F-Stage1\AUDIT_REPORT_R8.md`；
- 报告开头必须明确给出 `Verdict: go` 或 `Verdict: hold`，并附精确文件行号证据。
