# R-205h 独立代码审查任务（Round 1）

## 1. 审查对象与基线
- **工单**：`205h`（Stage 1 `F-Stage1` Round 7 剩余四组根因不变量闭合：`R2-03` / `R2-04` / `R2-05` / `R2-06` + `P2-1/4/6` 收口）
- **Worktree 路径**：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__205h-stage1-r7-closure`
- **分支**：`wo/205h-stage1-r7-closure`
- **基线 SHA**：`c18b4769d981dfbff3f93b71c8ff8f36f8548111`（`feat/nsh-migration` 合并 `205g` 后）
- **被审提交 SHA**：`250a43c9505a89c80221da6cc70afbb13cc741e0`
- **完整 Diff 文件**：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205h\REVIEW_DIFF_R1.patch`
- **参考规范与上游清单**：
  - `D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\F-Stage1\AUDIT_REPORT_R7.md`
  - `D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205h\DISPATCH.md`

## 2. 主监督 S 已完成的串行编译测试事实
- `git diff --name-status c18b4769..250a43c9` 仅修改 5 个白名单文件：`crates/app-nsh/src/bridge/{dispatch,mod,pump,reducer}.rs`、`crates/app-nsh/src/store/mod.rs`（`mod.rs` 仅限 `#[cfg(test)] mod tests`）；
- `rustfmt --edition 2024 --check` 全部 6 个白名单文件退出码 `0`；
- `cargo check -p workbench-app-nsh --bins --tests --locked` 退出码 `0`（`workbench-app-nsh` 0 告警）；
- 连续 5 次多线程 `cargo test -p workbench-app-nsh --locked` 全部 `100 passed; 0 failed`（含 4 组新增 R7 真实路径回归测试）。

## 3. 对抗性审查重点（务必按 GPT 6.3 Astra Ultra 的严苛标准反向找漏洞！）
1. **R2-03（同键重复打开计数守恒 + P2-1 + P2-6）**：
   - `accepted_remote_opens` / `backpressured_remote_opens` / `pending_effect_remote_opens` 与派生视图 `in_flight_remote_opens` 是否在全部 6 条显式打开路径、背压、重试成功、重试耗尽、剪枝、断开、`RemoteThreadOpened`、`Error(OpenRemoteThread | RemoteThreadStream)`、`PairedPeerRemoved`/`Revoked`/`reconcile` 中精确守恒（不双计、不漏计、不负数、不误清）？
   - R7 反例 `U1`、`U2` 两次受理打开 → `Opened(U1)` → 切回 `NewThread` → `Closed(U)` → `Opened(U2)` → 提交 `Y(v2)` → 迟到 `X` → `Y` 失败，以及首个回包为 `Error(OpenRemoteThread)` / `Error(RemoteThreadStream)` 的变体，是否全部彻底阻断 `X` 被误弹、`v2` 被误清？
   - **特别检查**：若 `U1` 受理后被 Core 静默取消（无终态回包）、仅 `U2` 到达，残留计数 `1` 会不会影响同主机其他新线程 `Z`，或者导致后续边界回归？若 `pending_effect_remote_opens` 在 `pump` 剪枝/派发之间出现异常顺序，会不会残留或双计？
   - **P2-6**：`acknowledge_unresolved_remote_creates` 在 `cleared > 0` 与 `cleared == 0` 下是否都严格按键匹配 `remote_create_verification_notice`，绝不误清无关错误或其他键的提醒？
2. **R2-04（去重感知逐项严格单调守卫 + P2-3/P2-4）**：
   - `is_older_page_monotonic_for_thread` / `is_newer_page_monotonic_for_thread` 的去重键是否与 `crates/core/src/model/mod.rs` 的 `apply_older_transcript_page` / `apply_newer_transcript_page` **完全同口径**？是否存在 Core 按某字段去重而 NSH 用不同 ID 提取导致误判的漏口？
   - 换窗 `42..=89` 后带在途请求发 `Older(261)` 得 `251..=260`、或发 `Newer(40)` 得 `41..=50`，是否严格拒收且不污染 `transcript`、`earliest_loaded_seq`、`latest_loaded_seq`、`has_older_history`、`has_newer_history`，同时正确释放单飞槽不卡死后续分页？
   - 合法重叠 `before=47`（含对侧 `latest_loaded_seq` 变化）与 `after=84`（含对侧 `earliest_loaded_seq` 变化）是否都能正确合入？
3. **R2-05（普通本地导航背压剪枝与重试精确匹配 `target_local_seq`）**：
   - `is_ordinary_navigation_command_valid` 是否严格区分 `SelectThread`（`None`）与 `SelectThreadAtSeq`（`Some(seq)`）？
   - 是否存在任何一条更新 `latest_selection` 的路径漏掉 `prune_invalid_navigation_backpressure` 或在 `retry_backpressured_with` 中绕过 `is_ordinary_navigation_command_valid`？写命令严格 FIFO 是否保持不变？
4. **R2-06（失效主机撤销栈净化 + 首发前配对校验 + 保留合法在途选择 `B`）**：
   - `reconcile_authoritative_paired_peers`、`PairedPeerRevocationUpdated(revoked)`、`PairedPeerRemoved` 三处是否都按主机净化了 `closed_stack`（即便当前打开标签不含该主机！）？
   - `reopen_closed_session_tab_authoritative` 在写偏好、改选、激活之前是否就丢弃失效远端主机候选，并能跳过失效项继续恢复底层的合法本地/远端关闭标签？当已达 64 标签上限时是否不误删合法候选？
   - `dispatch_core_command_with_tracking` 首发前配对门禁是否拦截 `Idle` 下普通 `OpenRemoteThread(invalid_host)` 且在启动未知期 `!paired_peers_authoritative` 保持兼容？
   - 当旧远端视图 `active_remote_thread = Some(H/T)` 驻留且用户已选中不在标签中的合法本地 `B`（在途未回包）时，清理旧视图 + `ClearRemoteStreamScope` 是否严格保留 `latest_selection = B` 不被覆写为空稿，同时若 `latest_selection` 本身失效仍正常收敛？
5. **白名单与既有测试完整性**：
   - 确认 5 文件外 0 改动、`mod.rs` 仅 `mod tests` 内有变动；确认既有 96 条测试断言无弱化，新增 4 组测试走真实生产路径。

## 4. 审查输出要求
- **只读审查，严禁修改任何业务源码，严禁运行 `cargo` / `rustc`**；
- 将完整对抗性审查报告写入：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205h\REVIEW_R1.md`；
- 报告开头必须明确给出 `Verdict: approve` / `Verdict: approve_with_notes` / `Verdict: request_changes`，并按 `P0` / `P1` / `P2` 附精确文件行号证据。
