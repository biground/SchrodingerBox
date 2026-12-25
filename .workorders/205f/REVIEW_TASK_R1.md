# 独立代码审查任务书：`R-205f` R1（F-Stage1 Round 5 四组残余 P1 收口全量审查）

## 1. 复核目标与基线

- **工单**：`205f`（Worktree：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__205f-stage1-r5-closure`，分支 `wo/205f-stage1-r5-closure`）
- **基线 SHA**：`36ddfc3f299a2bd87fec7e8d72d65efb0542a812`（`F-Stage1` Round 5 审计目标）
- **本轮待签收精确 HEAD SHA**：`3416adf68181f930a304e4bf2a81df97edc08239`
- **白名单范围**：仅 6 个共享父文件（`bridge/{dispatch,mod,pump,recovery,reducer}.rs`、`store/mod.rs`，其中 `bridge/mod.rs` 仅改动 `#[cfg(test)] mod tests`）
- **完整增量补丁**：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205f\REVIEW_DIFF_R1.patch`（与 `git diff 36ddfc3..3416adf` 一致）

## 2. 主监督 S 串行验证事实（审查者严禁运行 cargo/rustc）

- `rustfmt --edition 2024 --check`（全部 6 个共享父文件）：`EXIT=0`
- `CARGO_BUILD_JOBS=2 cargo check -p workbench-app-nsh --bins --tests --locked`：`EXIT=0`，`workbench-app-nsh` **0 warnings**
- `CARGO_BUILD_JOBS=2 cargo test -p workbench-app-nsh --locked`（连续 **5 次**默认多线程）：**5/5 均为 `92 passed; 0 failed; 0 ignored`**（~0.59s）

## 3. 逐项闭合核查清单（严格对照 `.workorders/F-Stage1/AUDIT_REPORT_R5.md §2`）

1. **`R2-03`（翻页/列表快照禁止自动清除过期创建槽或弹出未决队列 + `Custom` 确认入口）**：
   - `reducer.rs`：`maybe_reconcile_expired_remote_create_from_model` 不再自动清 `ExpiredAwaitingVerification` 槽，也不再自动 `pop_front()` `unresolved_expired_remote_creates`（亦不污染 `reconciled_expired_remote_ids`），仅提示核验；
   - `dispatch.rs`：`UiIntent::Custom` 补齐 `domain == "composer" && action == "acknowledge_unresolved_remote_creates"` 分派；
   - `bridge/mod.rs`：双场景（过期槽仍在 & 已 `finish` 入队列）注入追加页老会话 `U` → 提交 `Y`(v2 含脏标记) → 迟到 `X` → `Y` 失败，核查发送数、Y 槽、v2 正文与脏标记、无虚假 `DraftSaved`、选择/活动视图完好，以及 `UiIntent::Custom` 显式确认后 `Z` 正常认领与 Scene 9a/9b 保留。
2. **`R2-04`（分离旧包排清边界与活动正文重载边界 + 未确认超时边界 + 全路径断连排空）**：
   - `store/mod.rs` / `recovery.rs` / `pump.rs` / `reducer.rs` / `dispatch.rs`：
     - `InitialStateLoaded` 确认后 `Search` 立即解栅栏；对仍处于 `AwaitingPinnedHydration` / `AwaitingActiveThreadReload` 的本地目标 `T`，延后 `Transcript` 分页至 `ThreadSelected(T)` 落地且恢复 `Idle` 后按最新游标提升派发；
     - 非断连超时 abort 清工作与旧提示，但保持 `unconfirmed_live_channel_lag = true` 拦截未跨过新确认快照的旧页（`10..=19` 不可抢占新 `before=50` 槽），新读请求经受控排队并触发重同步；
     - 任意命令（含非读命令）命中 `CommandSendError::Disconnected` 与 `Idle` 期事件通道关闭均无条件调用 `fail_all_reads_on_disconnect`；
   - `bridge/mod.rs`：含本地标签与无标签真实 FIFO 顺序（`Older`/`UntilSeq`/`Newer`，`40..=89` 完整连续且仅交付 1 次）、超时 abort 后重读遇旧页拦截、非读断连与 `Idle` 期通道关闭排空回归。
3. **`R2-05`（恢复期间普通切换接入统一恢复受理与背压跟踪）**：
   - `recovery.rs` / `store/mod.rs` / `pump.rs` / `dispatch.rs`：新增 `RecoveryCoordinator::active_reload_meta()`、`recovery_active_reload_meta_hook`、`install_driver_recovery_hooks`、`query_active_reload_recovery_meta`、`dispatch_navigation_command`，使 `UiIntent::SelectThread` / 标签切换 / `DispatchCore(OpenRemoteThread)` 自动附着匹配 `RecoveryCommandMeta`，共享 `recovery_accepted_hook` 与 `DropAmbiguousAndRefetch`；
   - `bridge/mod.rs`：真实 `UiIntent::SelectThread` + 生产钩子驱动远端与本地 `A -> B -> A` 快速切换，旧流取消仅交付最终 A，触发有界确认补取并最终收敛到 A 正文完整、`Idle`、无 6s 假超时。
4. **`R2-06`（目标失效同步剪枝并在重试前拦截 `pending_backpressure` 中的失效普通导航命令）**：
   - `dispatch.rs` / `reducer.rs` / `store/mod.rs`：`is_ordinary_navigation_command_valid` + `prune_invalid_navigation_backpressure` 在撤权/移除配对/归档/切目标时同步清理失效普通 `OpenRemoteThread`/`SelectThread`/`SelectThreadAtSeq`（同步清 `in_flight_remote_opens`、不干扰写队列与无关命令），且 `retry_backpressured_with` 发送前再次校验拦截；
   - `bridge/mod.rs`：4 组（撤权/移除/归档 `OpenRemoteThread`/`SelectThread`/`SelectThreadAtSeq`）×（B 驻留/未驻留）真实背压 + 无关写命令保序 + 批尾重试与定时重试回归，断言旧目标输出/队列/发送均为 0，无关写命令保序发送 1 次。

## 4. 纪律与输出要求

- 严格只读（禁止运行 `cargo`/`rustc`/`rustfmt` 或改动业务源码/Git 状态；严禁调用交互提问工具）；
- 报告落盘路径：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205f\REVIEW_R1.md`
- 顶部及最终回复首行输出三级机读裁决：`REVIEW 205f 3416adf68181f930a304e4bf2a81df97edc08239 <approve|approve_with_notes|request_changes>` 与精确 P0/P1/P2 计数。
