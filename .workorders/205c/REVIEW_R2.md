# 增量复核报告 · `R-205c` Round 2（`b7908a7..5c30c39`，P2 收口复核）

```
verdict: approve_with_notes
checked_commit_sha: 5c30c39fe75c1bafd0829f16c8d72fcd65ea9521
baseline_of_increment: b7908a7bbcf93de5c812aa92a418e9563a6e046e
branch: wo/205c-stage1-r2-closure
increment: 9 files, +1131 / -116, all under crates/app-nsh/src/
```

**复核方式**　只读增量审查：`git log/diff --stat/--name-only`、逐文件阅读 `b7908a7..5c30c39` 补丁与当前源码，并按 `REVIEW_R1.md` 的 16 项 P2（P2-01..P2-16、P2-18）逐条构造反例复推。**未运行任何 `cargo` / `rustc` / 测试 / 格式化器**，未修改源码、清单、锁文件或 Git 状态（复核结束 `git status --porcelain` 为空），仅写入本报告。编译/测试/格式结论引用任务书给出的主监督 S 验证记录（81 passed / 0 failed / 0 ignored，`cargo check --bins --tests` 0 告警，`rustfmt --edition 2024 --check` 退出码 0），本人未独立复现。

---

## 一、范围核验

`git diff --name-only b7908a7..5c30c39` 共 9 个文件，全部位于 `crates/app-nsh/src/` 共享层（均属 `.workorders/F-Stage1/FROZEN_BASELINE_SHA256.json` 的父文件）：

`bridge/{dispatch,mod,pump,recovery,reducer}.rs`、`contracts/ports.rs`、`platform_open.rs`、`shell/mod.rs`、`store/mod.rs`。

- `Cargo.toml`、`Cargo.lock`、`crates/app-nsh/Cargo.toml`、`build.rs`、`third_party/**`、`features/**`、`crates/{app,core,cli,relay}/**`：**零改动**。
- 无越界、无新增依赖、无锁文件变更。

---

## 二、16 项 P2 逐条闭合核验

| 编号 | 状态 | 复核证据 |
|---|---|---|
| **P2-01** 远端待创建被同共享工作区另一 `RemoteThreadOpened` 误认领 | **部分闭合（残留见 R2-P2-01）** | `dispatch.rs:1254-1277`（`SelectThread` 远端分支）与 `:2036-2056`（`DispatchCore(OpenRemoteThread)`）在 `pending_thread_create` 为同 `(host, shared_workspace)`（`shared_workspace_id=None` 时保守按 host）时阻止发送并弹提示；`reducer.rs:1516-1545` 增加 `!already_known_remote` 且 `latest_selection` 仍为本次 `NewThread{selection_gen}` 才认领，切走时 `released_switched_create` 只释放锁不抢焦。新开竞态已堵住，但"创建前已发出、尚未回包的异步 `OpenRemoteThread(X)`"（X 未在 `remote_host_states` 中）仍可在 pending 登记后被认领；另有 `already_known_remote` 对已刷新进列表的新建线程反向误伤与切走分支不清稿两处残留。 |
| **P2-02** `finish_recovery` 不清 stale 计数 | **闭合（新残留见 R2-P2-02）** | `recovery.rs:823-828` 在 `finish_recovery()` 清空 `stale_initial_to_drain/stale_hydrate_to_drain/stale_local_to_drain/stale_remote_to_drain`；`recovery.rs:419-423` 非恢复期直接 `Accept`。原"计数泄漏吞掉下一次合法响应"已消除；新残留为恢复失败/超时后迟到的旧 `InitialStateLoaded`/`PinnedThreadsHydrated` 现在会在 Idle 被归约。 |
| **P2-03** `Disconnected` 后重试定时器不停止 | **闭合** | `store/mod.rs:681,897` 新增 `transport_disconnected`；`dispatch.rs:285,293,435,444` 成功/背压清假，`:319,475` Disconnected 置真；`pump.rs:1338-1343` 断连时跳过重试；`pump.rs:1436-1444` 断连即 cancel 定时任务；`pump.rs:1465-1471` 定时循环遇断连立即 break。测试断言 hook 计数 0 且随后成功发送清假。 |
| **P2-04** 远端 `ThreadStateUpdated` 不产 `ThreadTransitionRecord` | **闭合** | `reducer.rs:1644-1704` 在 `RemoteThreadUpdated` 非 delta 分支先取 `active_remote_thread`/`remote_host_states` 前态，构造 `ThreadTransitionRecord{host_id: Some(..), was_user_stop:false}` 并 `record_thread_transition` + `emitted_transition`（随 `NotifyObservers` 交付）；测试验证 `peer-tr/rem-tr-1` 由 Running→Completed 被记录。 |
| **P2-05** `InitialStateLoaded` 非 hydrate 路径只裁内存 | **闭合** | `reducer.rs:200-224`：`!awaiting_hydration` 时 `reconcile_with_store`，在模型有权威数据（threads/archived_threads/paired_peers 非空）时把结果经 `retain_session_tabs_preference` 落回权威偏好并重新 `sync_preferences_from_authoritative`/`sync_from_preferences`；空模型保守不落盘。测试验证撤销 peer 的远端标签被持久化移除。 |
| **P2-06** `start_in_new_thread_mode` 生产无写入点 | **闭合（按最小修复口径）** | `store/mod.rs:951-963` 新增 `with_start_in_new_thread_mode` / `set_start_in_new_thread_mode`，并在字段注释明确 `LaunchConfig` 暂无 `--new-thread` 启动参数、后续启动标志须经这两个入口接线；既有测试改为 `with_start_in_new_thread_mode(true)` 走公开 API。当前无生产启动标志可接，文档与入口已闭环。 |
| **P2-07** Inspector 关闭不作废 / `DispatchCore` 绕过单飞 | **闭合** | `dispatch.rs:2006-2035` 把 `DispatchCore(LoadOlderTranscriptPage/LoadNewerTranscriptPage)` 也路由到 `enqueue_or_dispatch_page(PageConsumer::Transcript,..)`；`OpenRightRoute` 离开 `Files(Library)`（`:1477-1487`）、`CloseRightPanel`（`:1508-1511`）、`ToggleSidebar` 窄屏开抽屉（`:1527-1530`）、`DismissOverlay(ResponsiveDrawer)`（`:1618-1621`）均 `invalidate_consumer(LibraryInspector)`。测试验证裸派发被单飞排队且关闭右抽屉后旧检查器回包被丢弃。 |
| **P2-08** `Error` 清 `pending_thread_create` 条件过宽 | **闭合** | `reducer.rs:2135-2196`：远端 pending 仅匹配 `CreateRemoteThread` 且目标参数为 host 或 `host/sw`；本地 pending 仅匹配 `CreateThread/SubmitPrompt*`、`target_arg` 为空且 `latest_selection` 仍为本次 `NewThread{selection_gen}`。测试验证无关 `SubmitPrompt` 错误不清远端 pending。 |
| **P2-09** `pending_thread_create` 无超时/结果不明确清理 | **闭合（残留见 R2-P2-03）** | `store/mod.rs:325-357` 增加 `PENDING_THREAD_CREATE_TIMEOUT=15s`、`created_at`、`is_timed_out`；`dispatch.rs:2223-2249` `check_pending_thread_create_timeout` 在泵每批结束（`pump.rs:397`）、`SelectThread`/`OpenRemoteThread` 守卫与 `handle_submit_draft` 入口被调用；`dispatch.rs:2251-2272` + `pump.rs:392-396` 在 Lagged 恢复结束回到 Idle 时释放未决创建并提示"结果不明确"，全程保稿不自动重发。测试覆盖超时与恢复后释放。残留：恢复结束释放对所有 pending 一视同仁，可能早释恢复期间新提交的创建。 |
| **P2-10** 超时定时器早醒后不重排 | **闭合** | `pump.rs:1385-1428` 改为循环：每次 `timer(wait).await` 后若 `check_recovery_timeout` 返回 `None` 则读取 `drv.recovery.stage_deadline()` 重新计算剩余等待（借用冲突时 1ms 重试），仅当返回 `Some` 或 deadline 清空才退出；测试验证早醒时 deadline 保留。 |
| **P2-11** `begin_graceful_quit_rc(false)` 只登记不关停 | **闭合** | `dispatch.rs:891-895` 在 `!call_nsh_quit` 时直接委托完整同步路径 `begin_graceful_quit(ui, false)`（含 250ms 回执等待 + `shutdown_core` 至多一次），不再只 `claim_core_shutdown_once`；测试断言 `core_shutdown_runner` 计数 1、`core_shutdown_invoked=true`、`quit_emitted=false`。 |
| **P2-12** 恢复命令被非恢复项堵住时不报断连 | **闭合** | `dispatch.rs:472-489`：本轮 `disconnected` 时扫描 `remaining` 与重新并入槽位的条目，任一含 `recovery.is_some()` 即置 `recovery_disconnected`，随后走 `CoreDisconnected` 恢复失败 hook；测试用 `[SearchThreads(非恢复), SelectThread(恢复)]` 断言立即上报 `["CoreDisconnected"]`。 |
| **P2-13** `R2-01` 测试镜像生产关闭接线 | **闭合** | `shell/mod.rs:198-227` 抽出 `pub(crate) fn handle_workbench_window_open_change(ui, open)`，生产 `render_app_root`（`:421-426`）与真实根测试 `R201RealQuitRoot`（`bridge/mod.rs:2570-2574`）共用同一实现；测试不再复制关闭分支。 |
| **P2-14** `UpdatePreferences` 整份覆盖可回退标签 | **闭合** | `dispatch.rs:1844-1856` 在整份替换前保存当前权威 `session_tabs`/`session_tab_active` 并在替换后恢复；测试验证打开新标签后收到旧快照不丢标签且活动键保持。 |
| **P2-15** `thread_transitions` 无界增长 | **闭合** | `store/mod.rs:325,1129-1139` 新增 `MAX_QUEUED_THREAD_TRANSITIONS=256`，超限时从最旧条目 `drain` 后入队；测试写入 276 条断言仅保留最近 256 且末条为 `thr-275`。 |
| **P2-16** 组合复查器不按批注类别过滤 | **闭合** | `contracts/ports.rs:346-380`：`message_annotations` 槽只接收非 diff 批注（为空则跳过调用）、`diff_annotations` 槽只接收 diff 批注（为空则跳过）、其它/`default` 槽仍收全量请求；原有"缺类别复查器 fail-closed"前置检查保留。测试验证消息单类只调 210、混合时两槽各收到 1 条本类批注。 |
| **P2-18** `platform_open.rs` 注释过期 | **闭合** | `platform_open.rs:702-703` 注释改为 Windows `GetLocalTime` / Unix `libc::localtime_r`。 |

**闭合统计**：完全闭合 13 项（P2-03/04/05/06/07/08/10/11/12/13/14/15/16/18 中的 14 项，含 P2-06 按最小修复口径）；主问题闭合但存在窄条件残留 3 项（P2-01、P2-02、P2-09）。无一项被回退或引入 P0/P1 级回归。

---

## 三、新引入或残留的边界问题（P2，均不阻断）

**R2-P2-01　P2-01 残留：创建前已在途的未知远端线程 `OpenRemoteThread(X)` 仍可在 pending 登记后被 `RemoteThreadOpened(X)` 认领**
- 位置：`crates/app-nsh/src/bridge/reducer.rs:1516-1545`（`already_known_remote` 只排除已存在于 `remote_host_states` 的线程；`still_on_new_thread` 只核对 `latest_selection`）、`bridge/dispatch.rs:1254-1277`（仅在 `SelectThread`/`DispatchCore` 派发时拦截，无法撤回已发出的 `OpenRemoteThread`）。
- 反例：用户在慢速 peer `peer-r/sw-r` 上点开尚未进入本地列表的远端线程 `X`（`OpenRemoteThread(X)` 已受理，`crates/core/src/command/remote_views.rs` 中该命令异步连接、`RemoteThreadOpened` 延迟发回）；随后在同一 `(peer-r, sw-r)` 发起远端新建并发送（登记 pending，`latest_selection=NewThread{gen}`）。若 `RemoteThreadOpened(X)` 先到：`already_known_remote=false`、`(host,sw)` 匹配、`latest_selection` 仍为 `NewThread{gen}` → 被认领为新建结果，`latest_selection` 改为 `Thread(peer-r, X)` 且按版本清稿；真正的新建线程 `T` 的 `Opened` 到达时 pending 已空且不匹配 `Thread(X)` → 只进侧栏。
- 建议：认领时再要求 `tid` 不属于本次创建之前已发出的任何 `OpenRemoteThread`（可在 `UiStore` 记录最近派发的远端打开 `(host, tid)` 集合，或在远端创建 pending 时记录"创建开始后才允许被认领"的基线时间/序号并核对 `RemoteThreadOpened` 的 `subscription_id` 单调性）；或创建 pending 期间把远端打开改成"排队待创建完成后再发"，而不是仅拦截后丢弃。

**R2-P2-02　P2-01 残留：`SelectThread` 被 pending 创建拦截时仍先改写 `latest_selection`/恢复目标，且切走分支不再按版本清稿**
- 位置：`dispatch.rs:1226-1277`（`latest_selection` 与 `notify_recovery_target` 在拦截判断之前写入，被拦后不发 `OpenRemoteThread`）；`reducer.rs:1546-1555,1578-1585`（`released_switched_create` 时 `matched_pending_create=None`，版本匹配清稿分支被跳过）。
- 反例 A：远端创建 pending 期间用户点开同共享工作区线程 `X`：`latest_selection` 变为 `Thread(X)`、恢复目标变为 `X`，但 `OpenRemoteThread(X)` 未发送，模型仍显示旧会话；随后创建结果 `T` 到达时因 `latest_selection` 已是 `X` 被当作"已切走"释放 pending，`T` 只进侧栏、`X` 也未打开，界面选中态与视图不一致（需再点一次）。若当时处于恢复期，`update_user_target(X)` 还会把恢复目标改成一个未派发重载的目标。
- 反例 B（相对 `b7908a7` 的行为回退）：用户提交远端新建后切到 `B`，期间未再编辑（草稿版本仍等于 `draft_version`）；创建成功回包到达 → `released_switched_create=true` 释放 pending，但 `matched_pending_create` 为 `None`，原草稿**未**按版本清理（`b7908a7` 在非抢占分支会清）。消息实际已发送，用户回到新稿界面会看到已发送文本，存在重复发送风险。
- 建议：把 `is_remote_open_blocked_by_pending_create` 判定移到写入 `latest_selection`/`notify_recovery_target` 之前（被拦时不改选择意图）；`released_switched_create` 时保留被释放的 `PendingThreadCreate` 用于版本匹配清稿（仍不抢焦、不绑流）。

**R2-P2-03　P2-02 残留：恢复超时/失败结束（Idle）后迟到的旧代 `InitialStateLoaded`/`PinnedThreadsHydrated` 会被正常归约**
- 位置：`crates/app-nsh/src/bridge/recovery.rs:419-423`（`!is_recovering()` 直接 `Accept`）、`:823-828`（`finish_recovery` 清空 stale 计数）。
- 反例：代 1 `LoadInitialState` 已受理，新 `Lagged` 开启代 2（`stale_initial_to_drain=1`）；代 2 在 6s 内无回复触发 `RecoveryTimeout` → `finish_recovery()` 清计数进入 Idle；随后代 1 的旧 `InitialStateLoaded` 到达 → `classify_incoming_event` 因非恢复期返回 `Accept` → `reduce` 直接以旧快照覆盖 `WorkbenchStore`（线程列表/活动会话/偏好保留集），可能抹掉超时前后已应用的增量更新。`ThreadSelected`/`RemoteThreadOpened` 有 `latest_selection` 兜底，`InitialStateLoaded`/`PinnedThreadsHydrated` 没有。
- 建议：保留"代际/阶段"标记而不是仅靠 `is_recovering()`：恢复失败退出后仍把已知在途旧响应（按类型计数或按代标记）在短窗口内丢弃，或对 Idle 状态下的 `InitialStateLoaded`/`PinnedThreadsHydrated` 增加"是否早于最后一次恢复失败"的序号核对。

**R2-P2-04　P2-09 残留：`release_ambiguous_pending_create_after_recovery` 对恢复期间新提交的创建也会提前释放**
- 位置：`pump.rs:392-396`（只要本批 `was_recovering && !is_recovering` 就无条件释放）；`dispatch.rs:2251-2272`。
- 反例：恢复进行中（如 `AwaitingActiveThreadReload`）用户提交远端新建，`pending_thread_create` 登记；紧接着当前恢复阶段回包完成、阶段回到 Idle → 同一/下一批 `was_recovering=true && !is_recovering` 触发释放，把尚未超时、正常在途的创建标成"结果不明确"；随后真正的 `RemoteThreadOpened(T)` 到达时 pending 已空且 `latest_selection` 仍为 `NewThread`（不匹配任何 `Thread`）→ `T` 只进侧栏，不被激活、草稿不清理。
- 建议：释放前比较 `pending.created_at` 与本次恢复开始时刻（仅释放早于恢复开始的 pending），或仅在 `Lagged` 导致可能丢事件的那一代内登记的 pending 才释放。

**R2-P2-05　P2-01 反向误伤：新建线程若先经 `RemoteHostThreadsLoaded` 进入 `remote_host_states`，其 `RemoteThreadOpened` 不再被 pending 认领**
- 位置：`reducer.rs:1516-1528`（`already_known_remote` 为真即 `matches_target=false`）。
- 反例：`CreateRemoteThread` 已受理、`RemoteThreadOpened(T)` 尚未到达期间，侧栏/其他路径触发 `LoadRemoteHostThreads` 且结果已包含 `T`（`CoreEvent::RemoteHostThreadsLoaded` 写入 `remote_host_states`）；随后 `RemoteThreadOpened(T)` 到达时 `already_known_remote=true` → 不认领 pending，`latest_selection` 仍是 `NewThread` → `accept_active=false` → `T` 只进侧栏，不切换活动视图、不绑流、不清稿，pending 只能等 15s 超时释放。
- 建议：`already_known_remote` 只在 `latest_selection` 已指向该 `tid` 的 `Thread` 或该线程不是"本次创建窗口内新出现"时才作为排除条件（例如记录创建登记时刻已知的线程集合，只有创建前已存在的线程才算 known）。

**R2-P2-06　P2-03 观察项：`transport_disconnected` 只在后续成功发送/背压时清除，无主动恢复触发**
- 位置：`dispatch.rs:285,293,435,444`（仅发送路径清假）；`pump.rs:1338`（断连期间不再重试 pending）。
- 说明：通道一旦断开，`CoreHandle` 不会重连，故实际无主line影响；若未来引入重连，需在重连事件中清零该标志并重新 arm 重试。记录备查。

**R2-P2-07　P2-09 观察项：15s 超时是惰性判定，仅在泵处理到新帧或相关意图时触发**
- 位置：`pump.rs:397`、`dispatch.rs:1258,2038,2151`。
- 说明：提交创建后若通道完全静默且无任何新事件/用户操作，超时提示不会准点出现（下一次事件到达时才触发）。可接受（无自动重发、草稿始终保留），仅记录。

---

## 四、回归与测试核验（只读）

- 新增 `r_205c_p2_boundary_regression_suite`（`bridge/mod.rs:5170-5753`）覆盖：P2-01 并发 `DispatchCore(OpenRemoteThread)` 拦截 + 已知线程不劫持；P2-08 无关 `SubmitPrompt` 错误不清 pending；P2-09 超时释放与恢复后释放；P2-02/P2-10 计数清理与早醒保留 deadline；P2-03/P2-12 断连停表与恢复失败即时上报；P2-04/P2-15 远端转换与队列上限；P2-05/P2-14 非 hydrate 持久化与 `UpdatePreferences` 保标签；P2-07 裸派发单飞与关闭抽屉作废；P2-11 `begin_graceful_quit_rc(false)` 真正执行关停；P2-16 组合复查器按类别分流。
- 既有测试适配核对：`R201RealQuitRoot` 改为调用生产 `handle_workbench_window_open_change`（P2-13）；`r2_06` 新稿用例改用 `with_start_in_new_thread_mode(true)`；`r2_03` 切走用例仍断言"期间新编辑保留"（与新的不清稿分支兼容，未失败）。
- 静态核对：无新增 `unsafe`、无新增跨模块循环依赖、无 `RefCell` 借用跨回调（`record_thread_transition` 内部仅操作 `transient`；`check_pending_thread_create_timeout` 先取后弹提示再 `commit_dirty`；`CompositePreflightReviewPort` 仍先快照后回调）；`PreflightReviewRequest` 具备 `Clone`（`contracts/ports.rs:132`）。
- 未独立验证：编译、测试、格式、clippy、真实 GUI/IME/DPI/Explorer、真实 compositor Present（沿用 S 记录与既有归属）。

---

## 五、裁决

`verdict = approve_with_notes`，`checked_commit_sha = 5c30c39fe75c1bafd0829f16c8d72fcd65ea9521`。

- `REVIEW_R1.md` 指出的 16 项 P2 全部有对应代码改动与回归断言：14 项完全闭合（P2-06 按"提供公开入口 + 明确文档"的最小修复口径闭合），3 项主路径闭合但留有窄条件残留（P2-01、P2-02、P2-09，见 R2-P2-01..05）。
- 未发现 P0/P1 级问题，未发现对 `REVIEW_R1.md` 已签收的 `R2-01..R2-07`、`Prep-A..E` 主路径的回归；新增问题均为窄条件竞态/状态一致性/观察项（6 项 P2 + 1 项观察项）。
- 不阻断从 `5c30c39fe75c1bafd0829f16c8d72fcd65ea9521` 向 206/207/208/209 扇出。建议在后续 Wave 2A 交接中把 R2-P2-01/02（远端待创建认领与拦截副作用）与 R2-P2-03（Idle 迟到快照）列入已知边界；若 S 在重新冻结前顺手处理，成本最低的是 R2-P2-02（拦截前移 + 切走清稿）与 R2-P2-04（恢复释放按创建时刻过滤）。

**本报告仅针对 `5c30c39fe75c1bafd0829f16c8d72fcd65ea9521`（增量 `b7908a7..5c30c39`）；未运行 Cargo/rustc，未修改任何源码与 Git 状态。**
