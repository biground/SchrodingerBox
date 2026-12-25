# WO-209c · F-Wave2A Round 2 最终闭环独立代码审查（R-209c）

Verdict: approve

P0: 0 / P1: 0 / P2: 5

**审查人**　R-209c　　**日期**　2026-12-25
**Worktree**　`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__209c-wave2a-f-r2-closure`
**分支**　`wo/209c-wave2a-f-r2-closure`
**基线**　`06a958771e2d1bf6a61597623326154d29b9a8e4`
**待审 HEAD**　`c13c2e4f01be6d5fe79aaadc739e66ed39421cb8`（`c13c2e4` + 父提交 `a298fc4`）

**结论：三条 R2-P1 阻断链（R2-P1-01 / R2-P1-02 / R2-P1-03）的反例路径均已在源码层闭合；R2-P2-01/02 已补齐回归与非阻断清理；未发现新引入的 P0/P1；白名单严格 9 文件、工作区干净、`git diff --check` 退出码 0。建议 S 放行。**

---

## 1. 取证范围与纪律边界

| 检查 | 结果 |
|---|---|
| HEAD 核对 | `git rev-parse HEAD` = `c13c2e4f01be6d5fe79aaadc739e66ed39421cb8`，与任务书一致 |
| 工作区 | `git status --short` 为空（完全干净） |
| 变更文件 | `git diff --name-only 06a9587..HEAD` 严格为 9 个白名单文件：`bridge/reducer.rs`、`features/composer/{dock,mod,preflight,queue,state,tests}.rs`、`features/transcript/{stream,tests}.rs` |
| 越界核查 | 未触碰 `crates/core/**`、`contracts/**`、`store/mod.rs`、`bridge/dispatch.rs`、其他 feature 域、`Cargo.*`、`third_party/**` |
| 补丁卫生 | `git diff --check 06a9587..HEAD` 退出码 0；新增行无 `dbg!`/`println!`/`todo!`/`FIXME` |
| 提交结构 | `a298fc4`（实现 + 回归）与 `c13c2e4`（测试偏好锁隔离 + `workspace_id` 限定到新稿）两提交，均在白名单内 |
| 主监督 S 串行复验（外部证据，本审查未重跑） | `rustfmt --edition 2024 --check` exit 0；`cargo check -p workbench-app-nsh --bins --tests --locked` 0 告警；多线程 `cargo test -p workbench-app-nsh --locked` 连续 3 轮 **196 passed / 0 failed** |
| 本审查行为 | **仅只读**：`git log/diff/show` 与源码阅读；**未运行任何 `cargo`/`rustc`，未修改任何业务源码** |

行号均以待审 HEAD 为准；`N` = `crates/app-nsh/src`。

---

## 2. 逐项闭环核验

### 2.1 R2-P1-01 + R2-P2-02：权威工作区切换立即失效旧 Full Access 授权并清理待确认 —— 通过

**实现证据**

1. `N/bridge/reducer.rs:298-307`（`WorkspaceOpened`）：先 `apply_workspace_opened`，随后**无条件** `ui.invalidate_local_new_draft_permission()`，并置 `dirty.composer = true`、`dirty.transient = true`。`invalidate_local_new_draft_permission()`（`N/store/mod.rs:1741-1746`）同时推进 `local_new_draft_generation` 并 `staged_local_codex_permission = None`，直接击穿 A→B→A 复用旧 `(A, 空键, g, FullAccess)` 的匹配链（`N/features/composer/popovers.rs:219-255` 以 `(workspace_id, draft_key, generation)` 三元一致为门槛）。
2. `N/bridge/reducer.rs:316-325`（`WorkspaceRemoved`）：应用事件前后比较 `active_workspace_id`，并额外以 `prev_workspace_id == project_id` 覆盖“移除活动工作区且回退 ID 恰好不变”的边界；命中即推进代次并清槽，同时置 `dirty.composer/transient`。移除无关工作区不误推进代次。
3. `N/bridge/reducer.rs:182-203`（`InitialStateLoaded`）：仅当应用快照前后 `active_workspace_id` 真正变化时推进代次，符合“活动工作区变更时”的最小口径；该事件本身已有 `dirty.composer` 与 `active_thread_changed`。
4. `N/features/composer/mod.rs:315-327`（观察者 `WorkspaceOpened`）：同步 `pending_dangerous_permission.take()`、关闭 `ComposerPopoverKind::Permission`，置 `needs_overlay_bump`，收尾经 `bump_overlay_local` → `sync_store_overlay_flags`（`state.rs:627-629`）把 `store.overlays.dangerous_confirm_open` 同步归零（若 slash 模板删除确认另开则如实保留，不误伤其他域）。
5. `N/features/composer/mod.rs:117-215`（`install` 注册 reactive effect + `reconcile_composer_on_authoritative_target_change`）：监听 `composer_rev`/`active_thread`/`transient_rev`，以 `AuthoritativeComposerTarget`（`state.rs:108-147`）与 `last_observed_draft_generation` 双判据；`NewThread` 等**不产生 CoreEvent** 的显式切换由 `dispatch.rs:2402` 的 `invalidate_local_new_draft_permission` 推进代次并置 `dirty.active_thread_changed/composer`，effect 同步触发 `gen_changed` 清理待确认与 Permission 浮层（R2-P2-02）。`WorkspaceRemoved`/`InitialStateLoaded` 经 `check_authoritative_target`（`mod.rs:300-314,433-435`）按代次变化触发同样清理。`Reconcile` 在 `target_changed` 时才清 IME/斜杠/提及/ghost 与 `clear_staged_local_codex_permission`，`gen_changed` 时清权限确认与 Permission 浮层，不误伤后台迟到事件（与 R2-P1-03 一致）。

**回归证据（`N/features/composer/tests.rs:4085-4345`）**

- 全程**未调用 `UiIntent::NewThread`**（直到第 7 步专门测 R2-P2-02）：本地工作区 A Codex 新稿确认 Full Access（`staged` 非空）并再挂起一次待确认弹窗；
- 真实 `cx.dispatch(DispatchCore(OpenWorkspace))/OpenUncategorizedWorkspace` + 真实 `reduce_core_event → commit_dirty → apply_ui_effect_immediate`（含观察者）回放 `WorkspaceOpened(B)` / `WorkspaceOpened(未分类)`：断言活动工作区切换、代次推进、`staged_local_codex_permission.is_none()`、`pending_dangerous_permission.is_none()`、`dangerous_confirm_open == false`、旧 `confirm_pending_dangerous_permission` 返回 false；
- `WorkspaceOpened(A)` 返回 A 不经重授权直接 `submit_with_preflight`（内部 `dispatch_send_draft_checked → handle_intent(SendDraft)` 走真实 dispatch）：紧邻 `SubmitPrompt` 之前的命令恰为 `StageNewCodexThreadPermission { mode_id: None }`；
- 显式重新授权后同路径为恰好一次 `Some(CODEX_MODE_FULL_ACCESS)` 且消费后槽为空；
- `WorkspaceRemoved(ws-a)` 回退 `ws-uncategorized`：同步清槽、清待确认与 `dangerous_confirm_open`；
- 第 7 步显式 `UiIntent::NewThread` 后 `dangerous_confirm_open` 立即为 false，`decide_main_window_esc_from_state` 不再落入 `CancelDangerousConfirm`（首击 Esc 不被吞）。

**结论**：R2-P1-01 与 R2-P2-02 验收条件逐条满足。

---

### 2.2 R2-P1-02 + R2-P2-01：停止点击瞬间同步暂停自动出队 + 自动出队断连保全队首 —— 通过

**实现证据**

1. `N/features/composer/dock.rs:2368-2406` `dispatch_stop_active_turn(cx, runtime, remote_host_id, thread_id)`：进入即规范化 `tid/host`，按精确 owner key（本地 `thread_id`，远端 `queue_owner_key(Some(host), tid)` = `remote::host::tid`）在**派发命令之前**同步执行 `stop_pending_threads.insert(key)` 与 `queue.pause_owner(key)`，随后 `bump_queue + bump_local`，最后才 `cx.dispatch(StopRemoteThread/StopTurn)`。两个停止按钮均改为传入 runtime 调用同一函数：`dock.rs:1808-1813`（`btn-dock-cap-stop`）与 `dock.rs:2177-2182`（`btn-composer-primary-stop`）。
2. `N/features/composer/queue.rs:829-844` `can_auto_dequeue_owner` 严格复核 `is_paused(owner) || stop_pending_threads.contains(owner) || len_for == 0` 以及随后的运行态/断连/主机摘要检查；`process_pending_thread_transitions`（`queue.rs:748-824`）改为经 `submit_with_preflight_auto_dequeue` 进入自动路径并保留整批聚合。
3. `N/features/composer/preflight.rs:60-90` 引入 `submit_with_preflight_auto_dequeue` 并在 `PendingSubmitSnapshot`（`state.rs:32-46`）打 `from_auto_dequeue` 标记；`handle_preflight_revalidate_notice` 对排队项在初次校验（`preflight.rs:362-401`）与 `Ready` 紧前二次校验（`preflight.rs:441-470`）**均**复核 `is_paused || stop_pending`，且自动出队来源额外要求完整 `can_auto_dequeue_owner(ui, runtime, &owner)` 仍成立；命中则丢弃快照、保留队首并返回 `Blocked`（不改队列顺序）。
4. 停止结果对暂停态的处理：
   - `N/features/composer/mod.rs:374-383` `TurnStopped`：以 owner key 移除 `stop_pending` 旋转态并**显式 `pause_owner`**（保持暂停）；
   - `N/features/composer/mod.rs:385-392` 新增 `RemoteThreadStopped` 分支：同样仅清 `stop_pending`、保持远端 owner 暂停并 bump local/queue；
   - `N/features/composer/mod.rs:393-401` 新增 `CoreEvent::Error` 分支 + `clear_stop_pending_on_stop_error`（`mod.rs:218-265`）：按 `StopRemoteThread(host/tid)`（与核心实际错误串 `K/command/driver.rs:653`、`K/command/remote_views.rs:248` 格式一致）与裸 `StopTurn`（`K/command/dispatch.rs:768`）清除对应 `stop_pending` 并**继续 `pause_owner`**，绝不在错误时解除暂停；
   - 解除暂停仅发生在显式路径：`resume_queue_for_owner`（`queue.rs:413-427`，由新增 `btn-dock-queue-resume` 按钮 `dock.rs:1773-1794` 触发）、`dispatch_queued_item_now`（`queue.rs:437-446`）、`dispatch_all_queued_for_owner`（`queue.rs:500-505`）、以及非队列来源的显式新回合发送被接受后（`preflight.rs:607-620`）。`stop_pending` 在 `ThreadArchived`/`PairedPeerRemoved`/撤销/停止回执/停止错误等生命周期点均有一致清理（`mod.rs:347,356-371`）。
5. R2-P2-01：自动出队走 `submit_with_preflight_auto_dequeue → dispatch_send_draft_checked`，仅在 `Accepted | QueuedBackpressure` 才移除队首，`Rejected` 保持原项（`preflight.rs:593-631`），与既有手动/全部路径同一保险。

**回归证据（`N/features/composer/tests.rs:4351-4633,4635-4705`）**

- 拆批测试（远端 `r-target` + 无关 `thr-other-ok` + 本地 `thr-local-stop` + 异步 `thr-async-stop`）：点击停止后立即断言 `stop_pending` 与 `is_paused` 为真、命令恰为 `StopRemoteThread`/`StopTurn`；
- **第 1 批**：远端 `Running→Completed`（`was_user_stop=false`）与无关 `thr-other-ok` 正常 `Completed` 同批到达 → 仅 `thr-other-ok` 发出 1 条 `SubmitPrompt(other-ok)`，`r-target` 零发送且 `items_for(r_target_key)` 逐字段等于原队列；
- **第 2 批**：`RemoteThreadStopped` 到达 → `stop_pending` 清除但队列仍暂停、零命令、队列逐字段不变；
- 本地点击停止 → 先到 `Completed` 零发送 → 后到 `CoreEvent::Error { operation: "StopTurn" }`：`stop_pending` 清、队列**仍暂停**、零发送，`resume_queue_for_owner` 才解锁；
- 异步预检：队列项经 `Loading` 进入 `pending_preflight_submit` 后用户点击停止 → `PreflightRevalidateNotice` 到达后零命令、队首完整保留、快照清空；
- R2-P2-01：真实 `Completed` 触发自动出队，`command_sink` 返回 `Disconnected` → 恰好 1 次尝试、无重复派发，队首 ID/完整载荷/顺序与操作前逐字段相等。

**结论**：R2-P1-02 与 R2-P2-01 验收条件逐条满足；测试确实将“点击停止 / Completed / 停止回执或 Error”拆成独立批次。

---

### 2.3 R2-P1-03：仅在权威活动目标真正离开编辑线程时取消行内编辑 —— 通过

**实现证据**

1. `N/features/transcript/stream.rs:274-292` 新增 `cancel_inline_edit_if_active_target_left`：读取**提交后的**权威 `ui.signals.active_thread.get_untracked()`（由 `store/mod.rs:2568-2606` 仅在 `dirty.active_thread_changed` 时于 `commit_dirty` 统一写入），仅当 `remote_host_id.is_none() && remote_thread_id.is_none() && local_thread_id == Some(editing.thread_id)` 时保留编辑，否则才 `cancel_inline_edit`。
2. `stream.rs:912-944`：`ThreadSelected`、`ThreadCreated`（新增分支，原落 `_ => {}`）、`RemoteThreadOpened` 一律改为调用该权威判定，不再按事件自带线程 ID 或事件种类盲取消；`ThreadArchived` 命中 `editing.thread_id` 的原始显式取消保留（`stream.rs:1086-1101`）。实际切换时 reducer 确实置 `active_thread_changed`（`ThreadSelected` 接纳分支 `reducer.rs:493`、`ThreadCreated` 接纳分支 `435`、`RemoteThreadOpened` 接纳分支 `2428`、`RemoteThreadClosed` 活动关闭 `2577`），且 `commit_dirty` 先于 `NotifyObservers` 执行（`pump.rs:611-643`），因此观察者读到的是已提交信号。迟到后台分支不置该标志：`released_switched_create / !accept_active`（`reducer.rs:2309-2345`）与过时 `ThreadSelected`（`reducer.rs:421-446`）只设 `dirty.sidebar`，信号仍停在 A。
3. 双重收尾幂等：真实切换时观察者与已挂载的 Effect 1（`stream.rs:1330-1365` 监听 `active_thread`）各调用一次 `cancel_inline_edit`，第二次因 `edit_session` 与 `editing_user_message` 均空不再 bump `edit_rev`。
4. `N/features/composer/mod.rs:159-215` `reconcile_composer_on_authoritative_target_change` 以 `snapshot_authoritative_composer_target`（`state.rs:121-147`：对既有线程以 `(active_thread, draft_key)` 定身份、`workspace_id` 仅限定到 `active_thread.is_empty_state()` 的新稿，避免同会话刷新时工作区元数据同步导致的误判）与草稿代次双判据；`ThreadSelected/ThreadCreated/RemoteThreadOpened/RemoteThreadClosed/WorkspaceRemoved/InitialStateLoaded` 仅当二者真正变化才清 IME、斜杠/提及浮层、`pending_dangerous_permission` 与 `Permission` 浮层（`mod.rs:300-314,159-215`），后台迟到回执与同会话刷新均为严格 no-op。

**回归证据（`N/features/transcript/tests.rs:3250-3618` 及更新后的 `user_message_edit_guard_inline_edit_lifecycle_and_no_user_fork`）**

- 测试安装 `install_transcript_hooks` + `composer::install` + `mount_transcript_stream`（Effect 1 同时生效），全程通过真实 `bridge::reducer::reduce → ui.commit_dirty → apply_ui_effect_immediate`（即真实 reducer + 效果发布 + `event_observers`）回放；
- 构造本地 Agy 会话 A 行内编辑且未提交正文 `Y`、焦点 `Transcript`、composer `composing/composing_text/slash_overlay.open`，同时在途远端新建 R（`selection_gen=1`）而 `latest_selection` 指向 A（`generation=2`）：
  1. 迟到后台 `RemoteThreadOpened(r-created)`（reducer 判 `accept_active=false`）→ `active_thread` 仍为 A，行内编辑会话、`Y`、`editing_user_message`、焦点、`edit_rev` 不变，composer IME/斜杠原样保留；
  2. 过时 `ThreadSelected(thr-b)`（`latest_selection` 仍 A）→ A 与 `Y`、`edit_rev`、IME/斜杠完好；
  3. 同会话刷新 `ThreadSelected(thr-agy)` → A 与 `Y`、`edit_rev`、IME/斜杠完好；
  4. 真实切换到 `thr-b` → `edit_rev` 恰好 +1（Effect 1 + observer 合共只收尾一次）、`edit_session` 清空、composer IME/斜杠清空、重复 `cancel_inline_edit` 不再 bump；
  5. 切回 A 重新开启编辑后经 `transcript/cancel_inline_edit` 显式取消 → `edit_rev` 恰好 +1 且幂等。
- 既有 `user_message_edit_guard_...` 测试同步升级为真实 reducer 回放（不再是直接 `event_observers.notify`），断言语义保持。

**结论**：R2-P1-03 验收条件逐条满足。

---

## 3. 新问题与下游公共签名影响

- **新引入 P0/P1**：未发现。已复核新增路径的借用/所有权（`try_borrow_mut` 失败即无副作用返回、observer 内清理与 `reconcile` 不重叠借 `state`）、事件匹配无重复/不可达分支、reactive effect 依赖（`composer_rev/active_thread/transient_rev`）不会因 `bump_overlay_local/bump_local/bump_ghost` 形成自激循环。
- **公共签名/契约**：未修改 `crates/core/**`、`contracts/**`、`store/mod.rs`、`bridge/dispatch.rs`；`submit_with_preflight` 签名不变；`PendingSubmitSnapshot` 新增 `from_auto_dequeue` 仅在 `features/composer/preflight.rs` 四处构造点同步补全（全仓无其他构造点）；`dispatch_stop_active_turn` 由私有变为 `pub` 并新增 `runtime: &ComposerRuntime` 参数，调用点仅 `dock.rs` 两处与 `composer/tests.rs`，均为本域内；`can_auto_dequeue_owner` 仅由私有放宽为 `pub(crate)`。对 `210..216` 无破坏性公共签名变更。
- **白名单**：严格命中 9 文件，无越界。

---

## 4. 非阻断观察（P2，不计入阻断）

1. **第三个停止入口未统一**：`N/features/transcript/watchdog.rs:646-662` 的看门狗“终止”按钮仍直接 `dispatch(UiCommand::StopTurn)`，未经 `stop_pending_threads`/`pause_owner`。它不在本轮审计点名的两个停止按钮（`btn-dock-cap-stop` / `btn-composer-primary-stop`）范围内，但在“看门狗停滞告警 + 该线程队列有待发 + 点击终止后自然 Completed 先于 TurnStopped 到达”的理论顺序下仍存在同类窗口。建议后续把该入口改走共享暂停 helper（或 `dispatch_stop_active_turn`）。
2. **异步预检暂停拒绝无用户提示**：`preflight.rs:382-401,459-470` 因暂停/停止拒绝时仅清快照并返回 `Blocked`，未写 `local_notice`/Toast；队首与顺序完整保留，恢复队列按钮可见，但用户可能不知道这次自动补发被取消了。属 UX 细化。
3. **同工作区重开也推进代次**：`reducer.rs:303` 对所有 `WorkspaceOpened` 无条件失效，包括用户在侧栏重复点击当前同一工作区。属保守 fail-closed 且派工书显式允许（“或 `WorkspaceOpened` 重新激活了目录”），仅提示潜在的重授权摩擦。
4. **测试偏好锁覆盖面**：新增 `ScopedPrefsTestLock`/`ScopedTranscriptPrefsTestLock` 通过全局 `test_preferences_lock()` 串行化并恢复 `UiPreferences`，但仅对本轮新增/触及的 5 个用例加锁；同 crate 其他仍直接改全局偏好的旧用例若与它们并行，理论上仍有窗口。S 连续 3 轮多线程 196/196 全绿，实际风险低；长期可统一所有偏好相关用例走该锁。
5. **`install` 二次调用会重置基线快照**：`mod.rs:128-143` 中 `last_authoritative_target`/`last_observed_draft_generation` 的赋值不受 `authoritative_target_effect_installed` 保护；同一 store 若在未 reconcile 的状态推进后重复 `install`，会把基线与当前对齐从而吞掉一次待清理变化。当前生产/测试路径均每 store 安装一次，仅作健壮性备注。

---

## 5. 验证边界

本审查为独立静态审查：逐行核对 `06a9587..c13c2e4` 全部源码与测试差异、相关 reducer/dispatch/store/popovers/core 命令错误串与模型写路径，并复核 S 提供的串行 `rustfmt` / `cargo check` / 3 轮 196 通过结果。未自行编译、跑测试或操作 GUI；上述 P2-1（watchdog）与 P2-3 为静态推导的边界观察，未构造实际运行反例。

**放行意见：三项 R2-P1 阻断全部关闭，R2-P2-01/02 已闭环，建议 `approve`。**
