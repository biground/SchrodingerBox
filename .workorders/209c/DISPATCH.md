# 派工任务书：`209c` — `F-Wave2A` Round 2 最终 3 项 P1 闭环（R2-P1-01 / R2-P1-02 / R2-P1-03 + R2-P2-01/02）

- **基线与分支**：切自 `feat/nsh-migration @ 06a958771e2d1bf6a61597623326154d29b9a8e4`（独立 worktree `wo__209c-wave2a-f-r2-closure`，分支 `wo/209c-wave2a-f-r2-closure`）。
- **严格可写白名单（零破坏下游 `210..216`）**：
  1. `crates/app-nsh/src/bridge/reducer.rs`（仅在权威工作区切换生效时调用 `ui.invalidate_local_new_draft_permission()`）
  2. `crates/app-nsh/src/features/composer/**`
  3. `crates/app-nsh/src/features/transcript/**`
  - **严禁**触碰 `crates/core/**`、`contracts/**`、`store/mod.rs`、`bridge/dispatch.rs`、`features/{sidebar,cards,message_extras,workspace,auxiliary,commands,settings_shell,settings_extra,platform}/**`、`third_party/**`、`Cargo.toml`、`Cargo.lock`！
- **绝对红线**：
  - **严禁运行任何 `cargo` / `rustc` 命令**（编译与单测由主监督 S 统一串行执行）；允许 `rustfmt --edition 2024 --check` 与 `git`；严禁调用交互提问工具。

## 必须逐项闭环的 3 项 P1（完整原文见 `.workorders/F-Wave2A/AUDIT_REPORT_R2.md` §3）

### 1. R2-P1-01（+ R2-P2-02）：权威工作区切换立即失效旧 Full Access 授权并推进代次
- **根因**：侧栏「选择本地文件夹…」「未分类」直接派发 `DispatchCore(OpenWorkspace)` / `DispatchCore(OpenUncategorizedWorkspace)`，或移除当前工作区导致回退，不经 `UiIntent::NewThread`，`bridge/reducer.rs` 修改 `active_workspace_id` 后未推进授权代次与清槽，导致本地新稿 A 授权 → `WorkspaceOpened(B)` → `WorkspaceOpened(A)` 返回时旧 Full Access 授权重新匹配生效！
- **修复**：
  1. 在 `crates/app-nsh/src/bridge/reducer.rs` 中，对 `CoreEvent::WorkspaceOpened`、`CoreEvent::WorkspaceRemoved`（以及 `InitialStateLoaded` 当活动工作区变化时）：在应用事件前后比较 `active_workspace_id`（或只要 `WorkspaceOpened` / `WorkspaceRemoved` 导致当前活动工作区变化、或 `WorkspaceOpened` 重新激活了目录），一律调用 `ui.invalidate_local_new_draft_permission()` 并置 `dirty.transient = true`、`dirty.composer = true`！
  2. 在 `crates/app-nsh/src/features/composer/mod.rs` 观察者中监听 `CoreEvent::WorkspaceOpened` / `CoreEvent::WorkspaceRemoved`（及 `NewThread` 引起的代次变化），同步清理 `pending_dangerous_permission`、`open_popover(Permission)` 与对应 `store.overlays.dangerous_confirm_open`（顺带闭环 `R2-P2-02`）。
- **回归测试（真实 `dispatch` + `reducer` 回放，中间绝不调用 `NewThread`！）**：
  - 在本地工作区 A 的 Codex 新稿确认 Full Access → 经真实 `OpenWorkspace` / `WorkspaceOpened(B)` 切到 B（含同时验证「未分类」与「移除当前工作区回退」）→ 断言离开瞬间 `staged_local_codex_permission.is_none()` 且旧待确认弹窗被拒绝 → 再经 `WorkspaceOpened(A)` 返回 A 不重新确认直接提交 → 断言紧贴 `Submit*` 之前的权限命令为 `UiCommand::StageNewCodexThreadPermission { mode_id: None }`；随后显式重新授权 A 才允许恰好一次 `Some(FullAccess)`。

### 2. R2-P1-02（+ R2-P2-01）：点击停止按钮瞬间同步暂停自动出队，彻底堵死“完成推送先于停止回执”窗口
- **根因**：点击停止按钮仅发送 `StopTurn` / `StopRemoteThread`，未在点击瞬间把目标写入 `stop_pending_threads` 与暂停自动出队；若远端/本地 `Running → Completed` 推送先于 `RemoteThreadStopped` 回执到达，第一批就自动把队首 X 发出了！
- **修复**：
  1. 在 `features/composer/dock.rs`（覆盖两个停止按钮共用的停止处理函数）点击停止时，**在派发 `StopTurn` / `StopRemoteThread` 之前同步**：
     - 计算精确 owner key（本地为 `thread_id`，远端为 `remote_draft_key(host_id, thread_id)`）；
     - 将该 owner key 标记为 `stop_pending` 并**立即调用 `pause_owner` 暂停该目标的自动出队**（更新队列状态并 `bump_queue`）；
  2. 在 `features/composer/queue.rs::can_auto_dequeue_owner` **与** `features/composer/preflight.rs` 异步预检续验恢复自动发送路径中，均严格复核 `!is_owner_paused && !is_stop_pending`；
  3. 停止成功回执（`TurnStopped` / `RemoteThreadStopped`）或停止失败/错误均**保持该目标处于暂停状态**（仅清除 `stop_pending` 旋转态，绝不解除队列暂停！仅由用户显式点击恢复队列 / 立即发 / 发送全部 / 开启新回合时才解除暂停）。
- **回归测试**：
  - 将「点击停止按钮」→「第 1 批：远端/本地 `Running → Completed`（`was_user_stop=false`）且同批另有一无关线程正常 `Completed`」→「第 2 批：`RemoteThreadStopped` 或 `CoreEvent::Error`」拆成独立批次：断言停止目标 X **零发送**且队列顺序逐字段不变，无关正常完成目标恰好发出 1 条；
  - 验证异步预检续验恢复自动发送时若目标已暂停同样拒绝发送并保留队首；
  - 顺带补齐 `R2-P2-01`：真实 `Completed` 触发自动出队但父层通道返回 `Disconnected`/`Rejected` 时，队首 ID、完整载荷与队列顺序 100% 保留、零重复派发。

### 3. R2-P1-03：仅在权威活动会话真正切离编辑线程时才取消 207 行内编辑（拒绝被后台迟到回执误杀）
- **根因**：后台迟到的 `RemoteThreadOpened`（已切走创建的 `released_switched_create`，reducer 以 `accept_active=false` 保持本地 Agy 会话 A 为活动会话）或迟到的旧本地 `ThreadSelected(B)` 仍会通知各域观察者，`transcript/stream.rs:886-915` 直接取消了 A 的行内编辑（丢失未提交正文 Y）；`composer/mod.rs:159-181` 也对未生效的后台事件做了清理！
- **修复**：
  1. 在 `features/transcript/stream.rs`：不再盲目因事件中的 `RemoteThreadOpened` 或 `ThreadSelected { thread_id }` 取消行内编辑！改用**提交后的权威活动目标**（`ui.signals.active_thread.get_untracked()`：检查 `active.is_remote` 与 `active.local_thread_id.as_deref()`）判断当前活动会话是否真的不再是 `editing.thread_id`（仅当 `active.is_remote || active.local_thread_id.as_deref() != Some(editing.thread_id.as_str())` 时才取消编辑，以及 `ThreadArchived` 命中 `editing.thread_id` 时取消；并与 `stream.rs:1287-1319` 的活动目标追踪一致，确保实际切换与显式取消各只收尾一次）；
  2. 同步核查 `features/composer/mod.rs:159-181`：对 `ThreadSelected` / `ThreadCreated` / `RemoteThreadOpened` / `RemoteThreadClosed`，仅当提交后的权威活动 `draft_key` / 活动目标真正发生变化（与上一次记录的权威活动目标不同）时，才清理 IME 组合态、斜杠/提及浮层与 `pending_dangerous_permission`（避免后台 `released_switched_create` 误伤当前活动草稿状态）。
- **回归测试（必须通过真实 `bridge::reducer` + `event_observers` 回放！）**：
  - 构造本地 Agy 会话 A 正在行内编辑并输入未提交正文 `Y`：
    1) 投递被 reducer 判定 `accept_active=false` 的后台迟到 `RemoteThreadOpened`（已切走的远端新建 R 回包）→ 断言活动会话仍为 A，行内编辑会话、正文 `Y`、`is_editing` 标志、焦点与 `edit_rev` 均 100% 完好；
    2) 投递被 reducer 判定过时的迟到本地 `ThreadSelected(B)` → 断言 A 与 `Y` 均完好；
    3) 同会话刷新 → 断言 A 与 `Y` 均完好；
    4) 真实切换至另一会话与显式取消 → 各自精确收尾一次。

## 交付要求
1. 运行 `rustfmt --edition 2024 --check` 覆盖全部修改文件确认 `exit=0`；
2. 确认 `git status --short` 干净，`git diff --name-only 06a958771e2d1bf6a61597623326154d29b9a8e4..HEAD` 严格仅含白名单文件（`bridge/reducer.rs`、`features/composer/**`、`features/transcript/**`）；
3. 严禁运行 `cargo` / `rustc`；干净提交至 `wo/209c-wave2a-f-r2-closure` 并回报精确 HEAD SHA。
