# 独立代码审查任务书：`R-205d`（工单 `205d` — F-Stage1 Round 3 共享层最终收口）

## 1. 审查目标与基线
- **被审分支与精确 Commit SHA**：`wo/205d-stage1-r3-closure` @ `cb6b538f50b142818da7e8e6391cd26f92aa8832`
- **工作区目录（只读审查）**：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench.worktrees\wo__205d-stage1-r3-closure`
- **对比基准**：`feat/nsh-migration @ 06be8d5cd53e945226d34c8cfa1c41d14c0ae7c2`
- **完整增量补丁**：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\205d\REVIEW_DIFF.patch`
- **任务书与上游阻断报告**：
  - `C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\205d\DISPATCH.md`
  - `C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\F-Stage1\AUDIT_REPORT_R3.md`
- **主监督 S 已实证通过的串行验证**：
  - 仅改动 `crates/app-nsh/src/` 下 7 个既有共享父文件（`bridge/{dispatch,mod,pump,recovery,reducer}.rs`、`contracts/viewport.rs`、`store/mod.rs`；`205a` 全量路径零改动）；
  - `rustfmt --edition 2024 --check` 退出码 `0`；
  - `cargo test -p workbench-app-nsh --locked` 连续 2 轮多线程运行均 **86 passed / 0 failed / 0 ignored**；
  - `cargo check -p workbench-app-nsh --bins --tests --locked` 退出码 `0`，`workbench-app-nsh` **0 告警**。

## 2. 审查纪律（绝对红线）
- **严禁运行任何 `cargo` / `rustc` 命令**！
- **严禁修改任何业务源码、Git 状态或 worktree 文件**！仅读取源码/补丁/报告，并将完整审查报告写入：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\205d\REVIEW_R1.md`。
- 必须以**极端对抗式反例推演**检查以下每一项，提前帮我们挖出 GPT 6.3 Astra Ultra `F-Stage1` Round 4 可能挑出的任何竞态、错归属或退化！

## 3. 逐项对抗审查重点
1. **`R2-03`（Delegation 隔离 + 切走零驱逐 + 3 态创建与写队列原子同步）**：
   - `PromptSubmitted { created_new_thread: true }` 是否严格核对 `origin.is_user()`，让 `SubmitOrigin::Delegation` / `WatchWake` 绝不消费 `pending_thread_create` 或篡改 `latest_selection`/恢复目标/活动标签？
   - 切走到已加载会话 `B` 后收到 `A` 的迟到 `PromptSubmitted` / `ThreadCreated` 时，是否真的走非驱逐路径、100% 保留 `B` 的 transcript 条目、`active_thread_item_seqs`、草稿、过滤态与焦点（对照 `crates/core/src/model/mod.rs:7027-7135, 4613-4648`）？
   - `PendingCreateLifecycle::{QueuedUnaccepted, AcceptedAwaitingReply}`：未受理在写队列期间是否绝不触发 15s 超时？仅受理后才起算 15s？取消排队命令或未受理遇 `Disconnected` 时是否原子清理 `pending_thread_create`？跨 host 与本地/远端连续创建是否严格单槽串行、绝不会让旧排队创建与用户重试在队列中共存？
2. **`R2-04`（搜索/分页受控单飞 + 拒收耗尽/断连/Lagged 释放推进 + `DispatchCore(SearchThreads)` 纳管）**：
   - 区分 `pending_dispatch`（等容量）与 `in_flight`（Core 已受理等回包）：5 次幂等自动重试耗尽或 `Disconnected` 时是否精准释放对应槽位、并在容量恢复时真实派发有效后继（无需伪造前驱回包）？覆盖 `SearchThreads`、`LoadOlderTranscriptPage`、`LoadNewerTranscriptPage`、`LoadTranscriptUntilSeq`？
   - `reducer` 推进的后继命令（`pump.rs`）是否走同一受控受理入口？`Lagged` 恢复边界是否释放可能丢失在缺口中的在途槽位、丢弃过期晚包并重新派发最新有效请求？`DispatchCore(SearchThreads)` 是否彻底堵住旁路？
3. **`R2-05`（连续溢出疑义包有界确认补取 + 背压未受理与 Idle 晚包拦截）**：
   - 当前代恢复命令仍在背压未受理时，先到同型快照/补页是否 100% 先于 `reduce()` `DropStale`？
   - 恢复失败/超时转回 `Idle` 后，迟到的旧 `InitialStateLoaded` / `PinnedThreadsHydrated` 是否先于 `reduce()` 拦截，绝不覆写模型？
   - 连续两次 `Lagged` 时：① 旧+新两包各到一份 → 旧包绝不改模型，新包成功推进；② 旧包在二次溢出中被跳过丢失、仅新包到达 → 丢弃首份疑义包并触发有界确认补取，确认包到达后代 2 成功恢复（绝不 6s 假超时）！且是否有界防无限循环？`HydratePinnedThreads` 阶段是否同口径保护？
4. **`R2-06`（归档/撤权单一活动目标收敛 + 64 满容空高亮 + 远端受阻先守卫后落盘）**：
   - `[A, B, C]` 归档 `A`（相邻 `B` vs 最近更新 `C`）后，活动标签、模型 `active_thread_id`、`latest_selection`、恢复目标、持久化偏好与重启结果是否六处 100% 收敛到同一目标，且未驻留时仅派发一次加载？无剩余合法标签时是否统一落回空白新稿？
   - 撤权/移除当前活动远端主机后，是否同步切离 `latest_selection` 与恢复目标（后续 `Lagged` 零重取被撤主机）？
   - 满 64 标签切入第 65 个会话是否明确 `session_tab_active = None`（绝不高亮旧标签展示新正文）？`switch_to_session_tab_key` 是否先过待创建守卫再持久化/改高亮？
5. **`Prep-B` / `Prep-E` / 退出封口 / 零可见行守卫**：
   - `Prep-B`：真实 `SendDraft` 返回 `NeedPage`/`Loading` 时是否在 `store.transient.pending_preflight_review` 暴露真实 `request_id`，编辑/切换/就绪时失效清理，且双通知只触发一次？
   - `Prep-E`：`invalidate_on_window_blur`、`set_window_active(false)`、`set_window_occluded(true)`、`set_expected_window_id` 是否同时清空 `pending_by_owner` 与 `presented_by_owner` 并提升有效帧下界？失焦前旧回执在重新聚焦后是否 100% 被拒？
   - 退出封口是否拦截迟到 `MutateDraft` 且不破坏 `R2-01` 既有 250ms 等待与内部刷稿？`VisibleContentScope::matches` 在 `visible_item_ids.is_empty()` 时是否严格返回 `false`？
6. **防回归核验**：确认本增量未破坏 `F-Stage1` R3 已解除的 `R2-01`/`R2-02`/`R2-07` 与 `Prep-A`/`C`/`D`！

## 4. 报告格式要求
将审查报告写入 `C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\205d\REVIEW_R1.md`，顶部必须给出明确结构化裁决：
- `verdict`: `approve` | `approve_with_notes` | `request_changes`
- `checked_commit_sha`: `cb6b538f50b142818da7e8e6391cd26f92aa8832`
- 分级列出所有发现的问题（`P0` / `P1` / `P2`，均需附精确文件路径、行号与可复现反例路径）。
