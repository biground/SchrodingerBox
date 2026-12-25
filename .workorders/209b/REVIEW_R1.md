# WO-209b 独立代码审查：`F-Wave2A` Round 1 阻断闭环（1 P0 + 5 P1 + P2-05）

Verdict: approve_with_notes

P0: 0 / P1: 0 / P2: 2（新增非阻断观察，均不构成放行阻断）

**审查人**　R-209b（独立审查）　　**日期**　2026-12-25

**审查对象**

- Worktree：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__209b-wave2a-f-r1-closure`
- 分支：`wo/209b-wave2a-f-r1-closure`
- 基线 SHA：`2f8c99258f61aafaed5d3193b1d591379b57ab2a`
- 精确待审 HEAD SHA：`3c26e630c8aea4c57edbb15c3451a2ed0b94e3ef`
- 提交链：`e593e86`（主闭环）→ `0962ef2`（归档线程字段修正）→ `ab63bf9`（NewThread 就地分支限定 `harness=Some`）→ `3c26e63`（就地分支要求 `latest_selection` 同目标）
- 改动文件（13 个）：`crates/app-nsh/src/store/mod.rs`、`crates/app-nsh/src/bridge/dispatch.rs`、`crates/app-nsh/src/features/composer/{dock,mod,popovers,preflight,queue,slash,state,tests}.rs`、`crates/app-nsh/src/features/transcript/{stream,tests,watchdog}.rs`

**本轮证据边界**

- 遵守红线：未运行任何 `cargo` / `rustc`，未修改任何业务源码；仅只读检查 git diff/源码、`git diff --check`、`rustfmt --edition 2024 --check`。
- 独立复核：`git status --short` 干净；`git diff --name-only 2f8c992...HEAD` 严格仅含上述 13 个白名单文件；`git diff --check` 退出码 0；对全部 13 个文件运行 `rustfmt --edition 2024 --check` 退出码 0。
- 编译/单测依赖主监督 S 提供的串行实证：`cargo check -p workbench-app-nsh --bins --tests --locked` 0 告警；连续 3 轮多线程 `cargo test -p workbench-app-nsh --locked` 均 `192 passed; 0 failed`。本审查不重复执行这些命令。
- 兼容性边界：`git diff` 未触碰 `contracts/**`、`crates/core/**`、`Cargo.toml`、`Cargo.lock`；`SendDraftPayload` 字段列表、`features::transcript::coords`、`features::composer::estimate_quota` 公共导出均保持原样；全仓仅有 `store/mod.rs` 一处 `TransientPayloads` 定义，无显式结构体字面量被新增字段破坏。

---

## 1. 阻断项逐条复审

### P0-01　远端新稿权限隔离 + 本地 Codex Full Access 同目标同代一次消费 —— **已闭环**

**前端隔离（`features/composer/{dock,popovers,mod}.rs`）**

- `popovers.rs::toggle_composer_popover`（77–100 行）：`Permission` 浮层在 `active_remote_thread.is_some() || remote_new_thread_draft.is_some()` 时直接拒绝打开并清理残留本域态。
- `popovers.rs::render_permission_popover_body`（1077–1105 行）：远端目标只渲染“不支持切换本地权限模式”说明，不提供任何模式选项。
- `dock.rs`（2073–2110 行）：`is_remote_target = target.is_remote || target.remote_host_id.is_some()` 时**不挂载**本地权限胶囊；本地 Codex 新稿胶囊只显示与当前 `(workspace_id, draft_key, generation)` 精确匹配的暂存模式（`active_staged_local_codex_permission_mode`）。
- `popovers.rs::request_permission_mode_change`（1183–1275 行）：远端直接 `return false`；本地 Codex 新稿的普通模式写入 `transient.staged_local_codex_permission`（不发送任何 Core 命令），危险模式（Full Access / dangerously-skip）只创建带 `(thread_id, workspace_id, draft_key, draft_generation, harness, mode_id)` 的 `PendingDangerousPermission`；**确认前后均无提前 `StageNewCodexThreadPermission`**（测试步骤 3 断言 `take_commands().is_empty()`）。
- 延迟确认失效：`is_pending_dangerous_permission_valid`（257–290 行）核对 `local_new_draft_generation`、非远端、harness、`draft_key`、线程/工作区；`render_dangerous_permission_confirm` 渲染期即丢弃失效确认，`confirm_pending_dangerous_permission` 确认时再核对一次并拒绝。
- 切换清理：`dispatch.rs` 在 `SelectThread`、`NewThread`（含远端就地切引擎分支）、`OpenRemoteThread`、`CloseRemoteThread`、会话标签切换、工作区切换（均经 `NewThread`/`SelectThread`）调用 `invalidate_local_new_draft_permission()`（generation+1 并清槽）；`composer/mod.rs` 对 `ThreadSelected/ThreadCreated/RemoteThreadOpened/RemoteThreadClosed` 同步清理 `pending_dangerous_permission`、`open_popover(Permission)` 与暂存槽。

**父层原子消费（`store/mod.rs` + `bridge/dispatch.rs`）**

- `store/mod.rs` 新增 `ScopedNewCodexPermission { workspace_id, draft_key, draft_generation, mode_id }`、`local_new_draft_generation`、`invalidate_local_new_draft_permission` / `clear_staged_local_codex_permission` / `active...`（`TransientPayloads` 仍 `#[derive(Default)]`）。
- `handle_submit_draft`（3186–3540 行）：`is_local_codex_create = is_first_create && remote_host_id.is_none() && harness == Codex`（3350–3352 行）。通过预检、单槽、`build_submit_command` 与 `has_live_command_transport` 后（3405–3455 行）：
  - 原子 `take()` 暂存槽，仅当 `workspace_id == payload.workspace_id && draft_key == payload.draft_key && draft_generation == current_gen` 时取 `Some(mode_id)`，否则 `None`；
  - 紧贴 `Submit*` 之前以 `dispatch_core_command_with_tracking` 发送 `StageNewCodexThreadPermission { mode_id: effective_mode }`——未授权/错目标/换工作区必然先发 `None` 清 Core 槽；
  - `Stage` 返回 `Disconnected` 立即中止，不发 `Submit*`，经 `clear_pending_create_if_matches` 回滚 `pending_thread_create` 与 `latest_selection`（`clear_pending_create_if_matches` 783–811 行含回滚逻辑）；
  - 拒收（单槽冲突 / `build_submit_command` Err / 无 live transport）分支均 `clear_staged_local_codex_permission()`；`send_res` 断连分支授权已被 `take()` 消费。
- 远端 `CreateRemoteThread` 分支（`build_submit_command` 远端新建路径）绝不读取、绝不发送 `StageNewCodexThreadPermission`；全仓生产代码仅有 `handle_submit_draft` 一处构造/发送该命令。
- 回归测试 `p0_01_codex_permission_isolation_remote_switch_delayed_confirm_failure_and_single_use`（`composer/tests.rs:2866–3158`）覆盖：远端放弃→本地 ws-b 得到 `Stage{None}+Submit`；远端提交仅 `CreateRemoteThread`；本地 A 授权后切 B → B 得 `None`；延迟确认失效拒绝；A 在 `Stage` 断连后回滚且槽清空、再建 B 得 `None`；同目标 A 恰好消费一次（`Stage{Some(FullAccess)}+Submit`），紧随第二次新建回到 `Stage{None}`。断言均基于实际捕获的命令序列。

### P1-01　Peer 新稿切引擎保留 `(H, W)` 与能力校验 —— **已闭环**

- `popovers.rs::select_composer_harness`（528–650 行）：已有线程锁定；远端新稿重选当前引擎 `Noop`（零 `NewThread`）；切其他引擎按 `remote_capabilities_for(host, Some(sw))` 校验，能力缺失或不支持 → Warning Toast 明确拒绝（零 `NewThread`、零本地回退）；支持则发 `NewThread { workspace_id: None, harness: Some(target), host_id: Some, shared_workspace_id: Some }`。
- `dispatch.rs` `UiIntent::NewThread`（2264–2395 行）：
  - 仅当 `harness = Some(h)`、`latest_selection` 为**同 `(H, W)`** 的 `NewThread`、且模型已有同 `(H, W)` 远端新稿时才进入就地分支（`Noop` / 能力不支持拒绝 / `SwitchInPlace` 更新 `draft.harness` 与对齐 `model_id`，保留 `(H, W)` 与草稿文本，并推进权限代次 + 清二次预检）；
  - `harness = None` 或目标/selection 不匹配时走完整 `NewThread` 路径：推进 generation、重设 `latest_selection`、重置分页并通知 recovery 目标，保证在途 `OpenRemoteThread` 取消语义不被破坏；
  - 完整路径新建远端草稿时也按能力表对齐 `model_id`。
- 回归测试 `p1_01_remote_new_draft_harness_selection_preserves_target_and_validates_capabilities`（`composer/tests.rs:3165–3287`）：已输入正文后重选当前引擎、切支持引擎（`Pi` + `claude-sonnet-4`）、选不支持引擎、能力失效后直接派发 `NewThread` 均被显式拒绝且 `(H, W)`/正文不变；最终仅发出 1 条 `CreateRemoteThread(host-h, sw-w, Pi, claude-sonnet-4, "远端正文保留测试")`，本地 `Submit*` 计数严格为 0。

### P1-02　失败/断连/同批恢复运行/后台未知远端绝不自动出队 —— **已闭环**

- `queue.rs` `evaluate_transition`（235–249 行）已收紧为 `prev_running && next_state == ThreadRunState::Completed && !was_user_stop`。
- `process_pending_thread_transitions`（731–800 行）按 `owner_key` 聚合整批次全部迁移记录：任一 `was_user_stop` 会暂停 owner 并置 `settled_completed=false`；`Running / NeedsAttention / Idle` 撤销早先 `Completed`；结束仅保留最终 `Completed` 且无停止的 owner。
- 发送前以 `can_auto_dequeue_owner`（803–893 行）重读权威 `store.model`、暂停标志和 `transport_disconnected`：
  - 本地：必须存在、未归档、`Completed`、`pending_interactions` 为空、不在 `stopped_thread_ids`、`disconnect_banner_for` 为空；暂停即拒。
  - 远端：Peer 未撤销/不在权威配对中移除；`Offline/Revoked/Reconnecting` 拒绝；`remote_host_states.pending_interactions` 按 `thread_id` 过滤；`active_remote_thread` 与 `remote_host_states.threads` 两处均须为 `Completed` 且无待处理交互（`pending_interaction_count == 0`）；未知/未加载后台状态（两者皆无）保守保留队列；后台线程要求 host 状态严格 `Online`。
- 测试：原错误断言已改为 `Completed`/失败 `Idle` 不入队（`composer/tests.rs:813–915`）；新增 `p1_02_queue_auto_dequeue_covers_all_eight_eligibility_and_rejection_scenarios`（3290–3524 行）覆盖失败 Idle、断连待核验（即便迁移为 Completed）、NeedsAttention、用户停止、同批 Completed→Running、后台 Peer 待审批、未知/未加载后台 Peer、干净本地与 Online 后台远端成功，并逐项断言被拒 owner 队列长度/暂停态不变、仅 2 条命令发出。

### P1-03　编辑排队项无损冲突保护 + 核验成功后再移除 —— **已闭环**

- `queue.rs::edit_queued_item_in_composer*`（507–718 行）：
  - 先查 `find_item`（不再先删），核对活动 `draft_key` 与 `owner_key` 匹配（切线程/切 owner 立即拒绝并保全）；
  - 冲突检查覆盖：非空正文、`composing`、`composing_text`（`dock.rs` mount 已同步 IME 预编辑文本到 `ComposerState.composing_text`）、已确认 Slash 命令、模型/思考档位覆盖、引用/批注/图片/文件；有冲突只提示并保全双方；
  - 无冲突时以 `expected_version: Some(cur_version)` 逐步执行 `SetText` + 所有引用/批注/图片/文件恢复，每步核验 `last_draft_mutation`（`draft_key` 一致、`applied==true`、`version>=cur_version`）；任一步失败或末尾 owner/版本漂移即回滚已写入内容并保留队列项；
  - 全部成功后才 `remove_queued_item_for_composer` 移除 X，并恢复原队列项的 Slash 命令、模型/思考覆盖与 `raw_body_text`（`QueuedDraftItem` 新增元数据，入队时由 `enqueue_draft_for_composer` 捕获仅在入队成功后清理本域态）。
- 测试 `p1_03_edit_queued_item_lossless_conflict_protection_and_verified_restore`（3527–3705 行）覆盖：X 携带正文/引用/文件/Slash 命令/模型与思考覆盖；Y 有不同引用与正文冲突时双方逐字段保留；仅 IME 组合态冲突保留；切换线程拒绝；版本冲突失败保留 X 且草稿仍空；干净空稿完整恢复并移除 X。

### P1-04　关闭无关浮层绝不取消行内编辑 —— **已闭环**

- `transcript/stream.rs`（1221–1230 行）已彻底移除 `UiIntent::DismissOverlay(_) => cancel_inline_edit` 通配分支；行内编辑仅响应显式 `transcript/cancel_inline_edit`（1243 行）、真实会话切换（`ThreadSelected` 不同线程 886–901 行、`RemoteThreadOpened` 904–915 行、`ThreadArchived` 命中编辑线程 1063–1070 行、`last_active_origin_thread` 切换 1316 行），不依赖处理器注册顺序。
- `transcript/tests.rs`（912–1022 行）旧断言已更新：逐个对 `NarrowSidebarDrawer / ComposerMenu / SlashMenu / MentionMenu` 经真实 `intent_handlers` 与 `handle_intent` 广播后断言编辑会话、未提交正文 `未提交修改`、`edit_rev` 与焦点区域均完好；显式取消一次且幂等；`ThreadSelected` 切到其他线程仅收尾一次。

### P1-05　`SubmitDispatchReceipt` 区分接管与拒收，拒收完整保留原件 —— **已闭环**

- `store/mod.rs` 新增 `SubmitDispatchOutcome { Accepted, QueuedBackpressure, PendingPreflight, Rejected(String) }`（含 `is_handed_off()`）、`SubmitDispatchReceipt`、`submit_dispatch_seq` 与 `record_submit_dispatch_receipt()`。
- `handle_submit_draft` 全部出口均有回执：二次预检未就绪 → `PendingPreflight`；单槽冲突 / `build_submit_command` Err / 无 live transport / `Stage` 断连 / `Submit` 断连 → `Rejected(reason)`；`Ok` → `Accepted`；`Backpressure`（预检头阻塞与发送返回两种）→ `QueuedBackpressure`；`handle_intent` 退出封口早退也会写入 `Rejected`。不存在未写回执的早退路径。
- `preflight.rs::dispatch_send_draft_checked`（483–640 行）：派发前记录 `prev_seq`，派发后仅接受 `dispatch_seq > prev_seq` 的新回执；仅 `Accepted | QueuedBackpressure` 才清理 Slash 命令、配置覆盖或队列项（队列项按 owner+queue_id 移除，且 `pending_preflight_submit` 清空）；`Rejected` 返回 `Blocked`、`PendingPreflight` 按具体 outcome 返回 `AwaitingPage/AwaitingLoading/StaleLocked/Blocked`，均保留原位置、完整载荷、Slash 命令与配置覆盖。`submit_with_preflight` 两个 Ready 分支（无批注直接发送、有批注复核 Ready）均改为走该函数，不再提前清理。
- 队列路径：`dispatch_queued_item_now` 改为 `find_item` + clone，不再先弹出；`dispatch_all_queued_for_owner` 改为 `peek_front`，非 `Dispatched` 立即停止并保留该项及后续项顺序；自动出队同样基于 `peek_front`，仅接管后移除；`dock.rs::trigger_composer_submit_with_mode` 排队路径不再在派发后手动清芯片/覆盖（由 `enqueue_draft_for_composer` 成功后处理）。
- 测试 `p1_05_parent_rejection_preserves_slash_overrides_and_queued_items_end_to_end`（3712–4000 行）覆盖：远端新稿带引用 + 已确认 Slash + 配置覆盖被拒收后三者与正文完整保留、零命令；并发新建被拒收保留；队列“立即发”遇断连保持精确顺序 `[q1,q2,q3]`；“发送全部”首条成功后中途断连仅移除 q1、`[q2,q3]` 保持且不再重试；排队后新输入遇迟到 `PromptSubmitted(__queued__)` 不清新稿；二次预检 `Ready→Loading` 返回 `AwaitingLoading` 且 Slash/覆盖保留。

### P2-05　普通 UI 标签字号 ≥ 15px —— **已清零**

- `composer/slash.rs`：移除 `code_font`，`config_summary()` 配置摘要改用 `ui_font = px(theme.typo.ui_sm_size.max(15.))`（612–614、749–753 行）。
- `transcript/watchdog.rs`：时间线字段 `静默时长` 的 `mono` 参数由 `true` 改为 `false`，走 `ui_font`（`>=15px`），`code_font` 仍保留 `>=13px` 供代码/行号使用（595–598 行；`已静默 {}s` 已使用 `ui_font`）。

---

## 2. 兼容性与回归检查

| 检查项 | 结论 |
|---|---|
| 白名单/冻结边界 | `git diff --name-only` 仅 13 个白名单文件；未触碰 `contracts/**`、`crates/core/**`、`Cargo.toml`、`Cargo.lock`、其他功能域 |
| `210..216` 公共签名 | `SendDraftPayload` 未改；`features::transcript::coords` 与 `features::composer::estimate_quota` 导出未改；`TransientPayloads` 仅追加字段且保持 `Default` |
| 旧测试错误断言 | `per_event_thread_transitions...` 已将非停止 Idle 改为保留队列、成功完成改为 `ThreadRunState::Completed`；无删除测试（composer 27→32，transcript 29→29） |
| 格式/工作区 | `rustfmt --edition 2024 --check` 13 文件 exit=0；`git diff --check` exit=0；`git status --short` 干净 |
| 新引入 P0/P1 | 未发现 | 

---

## 3. 新增非阻断观察（P2，不阻断放行）

1. **自动出队遇拒收/断连的端到端用例缺位（测试覆盖）**：`WO-209b` P1-05 派工书要求覆盖“队列‘立即发’/‘发送全部’/自动出队遇断连或中途失败”。当前 `p1_05` 测试覆盖了“立即发”“发送全部”，而自动出队路径（`process_pending_thread_transitions` → `peek_front` → `submit_with_preflight`）在 `p1_02` 测试中仅验证成功出队。静态复核该路径与“立即发”共用 `dispatch_send_draft_checked` 且不再预弹队列项，拒收时原件必然保留，逻辑正确；建议后续补一条自动出队遇 `Disconnected/Rejected` 时队首原位保留、零重发的定向测试。
2. **普通工作区切换时 `pending_dangerous_permission` 非急切清理（防御纵深）**：`NewThread` 路径会急切清空 `staged_local_codex_permission`，但 `pending_dangerous_permission` 在切工作区/切远端新稿时依赖 `is_pending_dangerous_permission_valid`（generation/目标/远端核对）在渲染与确认时失效拒绝，而非在切换瞬间清空。功能与安全边界已由验证兜底（延迟确认被拒绝、零命令），但如需与派工书字面“切换...时清除待确认弹窗”完全对齐，可在 `NewThread` 派发或 composer 监听中同步置空该字段。

---

## 4. 结论

`AUDIT_REPORT_R1.md` §2 的 1 项 P0（P0-01）、5 项 P1（P1-01..P1-05）与 §4 P2-05 均已按复审条件闭环，未见新引入 P0/P1，且对下游 `210..216` 保持公共签名兼容。主监督 S 的格式、0 告警编译与连续 3 轮 192 通过单测实证与静态审查结论一致。建议 S 解除 `F-Wave2A` Round 1 阻断并放行。
