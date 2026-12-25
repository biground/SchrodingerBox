# 派工任务书：`209b` — `F-Wave2A` Round 1 全量阻断项闭环（1 P0 + 5 P1 + P2-05 字号）

- **基线与分支**：切自 `feat/nsh-migration @ 2f8c99258f61aafaed5d3193b1d591379b57ab2a`（独立 worktree `wo__209b-wave2a-f-r1-closure`，分支 `wo/209b-wave2a-f-r1-closure`）。
- **严格可写白名单（最小共享父文件 + Wave 2A 受影响域，零破坏下游 `210..216`）**：
  1. `crates/app-nsh/src/store/mod.rs`（**仅允许新增 `#[derive(Default)]` 的 `TransientState` 字段与辅助方法，严禁修改任何现有公开结构体字面量签名如 `SendDraftPayload`！**）
  2. `crates/app-nsh/src/bridge/dispatch.rs`
  3. `crates/app-nsh/src/features/composer/**`
  4. `crates/app-nsh/src/features/transcript/**`
  - **严禁**触碰 `crates/core/**`、`contracts/**`、`features/{sidebar,cards,message_extras,workspace,auxiliary,commands,settings_shell,settings_extra,platform}/**`、`third_party/**`、`Cargo.toml`、`Cargo.lock`！
- **绝对红线**：
  - **严禁运行任何 `cargo` / `rustc` 命令**（编译与单测由主监督 S 统一串行执行）；允许 `rustfmt --edition 2024 --check` 与 `git`；严禁调用交互提问工具。
  - **100% 向下兼容 `210..216`**：不要修改 `SendDraftPayload` 字段列表，不要破坏 `features::transcript::coords` 或 `features::composer::estimate_quota` 公共导出。

## 必须逐项闭环的 6 项阻断（完整原文见 `.workorders/F-Wave2A/AUDIT_REPORT_R1.md` §2）

### 1. P0-01（206 → 208 → bridge → Core）：远端新稿权限彻底隔离 + 本地 Codex Full Access 严格同目标同代一次消费
- **前端隔离（`features/composer/{dock,popovers,mod}.rs`）**：
  - 远端新稿（`model.remote_new_thread_draft.is_some()`）或活动远端线程下，**严禁**挂载/允许触发本地 Codex 权限切换与 `StageNewCodexThreadPermission`；
  - 对**本地新稿**（`active_thread_id.is_none() && active_remote_thread.is_none() && remote_new_thread_draft.is_none() && harness == Codex`）：确认权限模式时**绝不提前发送 `UiCommand::StageNewCodexThreadPermission`**，而是把授权写入 `ui.transient.borrow_mut().staged_local_codex_permission = Some(ScopedNewCodexPermission { workspace_id, draft_key, draft_generation, mode_id })`；
  - 确认弹窗本身也必须携带并核对 `(workspace_id, draft_key, draft_generation)`，若用户切走了工作区、切去远端新稿、切到既有线程、切换引擎或打开新弹窗，延迟确认立即失效拒绝；
  - 切换会话/工作区/远端草稿/切离 Codex 引擎时清除 `staged_local_codex_permission` 与待确认弹窗。
- **父层原子提交与兜底清槽（`store/mod.rs` + `bridge/dispatch.rs`）**：
  - 在 `TransientState` 新增 `pub staged_local_codex_permission: Option<ScopedNewCodexPermission>`（含 `workspace_id: String, draft_key: String, draft_generation: u64, mode_id: String`）以及 `pub local_new_draft_generation: u64`（每次 `NewThread` / `SelectThread` / `OpenRemoteThread` / `CloseRemoteThread` / 工作区切换时递增并清除 `staged_local_codex_permission`）；
  - 在 `bridge/dispatch.rs::handle_submit_draft`：
    - 若是**本地新建 Codex 会话**（`is_first_create && remote_host_id.is_none() && payload.harness == HarnessKind::Codex`），在全部预检、单槽并发校验、`build_submit_command` 与 `has_live_command_transport` 均通过后：
      - 原子 `take()` `ui.transient.borrow_mut().staged_local_codex_permission`，**仅当**其 `workspace_id == payload.workspace_id && draft_key == payload.draft_key && draft_generation == current_gen` 时才取 `effective_mode = Some(perm.mode_id)`，否则 `effective_mode = None`；
      - 在发出 `SubmitPrompt`/`SubmitAnnotatedPrompt`/`SubmitMediaPrompt` **之前紧贴着**先通过 `dispatch_core_command_with_tracking` 发出 `UiCommand::StageNewCodexThreadPermission { mode_id: effective_mode }`（这样即使历史任何异常遗留过 Core 槽，未授权的工作区 B 新建也必然先把 Core 槽清为 `None` 再提交！）；若 `StageNewCodexThreadPermission` 返回 `CommandSendError::Disconnected`，立即中止不发 `Submit*` 并回滚 `pending_thread_create` 与 `latest_selection`；
      - 一旦该次本地新建提交成功发出（或被拒收/失败/切走），授权已一次消费或清空，绝不再被后续无关工作区 B 消费！
    - 若是**远端新建**（`CreateRemoteThread`），绝不读取、绝不发送 `StageNewCodexThreadPermission`！
- **回归测试（用捕获写入核心命令序列的测试替身验证）**：覆盖远端放弃、远端已发、本地 A 授权后切 B、延迟确认弹窗失效、本地 A 提交失败后再新建 B、以及同目标 A 恰好生效一次；断言无关目标发送序列必为 `StageNewCodexThreadPermission { mode_id: None }` + `Submit*`（首回合策略绝不升级为 Full Access），授权目标恰好生效一次。

### 2. P1-01（206 → 208 → `bridge/dispatch.rs`）：Peer 远端新稿选择引擎保留 `(H, W)` 与能力校验
- **`features/composer/popovers.rs`**：当 `model.remote_new_thread_draft` 存在 `(host_id, shared_workspace_id)` 时：
  - 重选当前相同引擎 → 直接关闭浮层，**零 `NewThread` 意图**；
  - 切换其他引擎 → 校验 `model.remote_capabilities_for(&host_id, Some(&shared_workspace_id))`；若能力缺失或不支持该引擎，显式阻止并提示 Warning Toast（零 `NewThread`、零本地回退）；若支持，发出 `UiIntent::NewThread { workspace_id: None, harness: Some(target), host_id: Some(host_id), shared_workspace_id: Some(shared_workspace_id) }`；
- **`bridge/dispatch.rs`（`UiIntent::NewThread`）**：当 `clean_host` 与 `clean_sw` 存在且当前已是同 `(hid, sw_id)` 远端新稿时：
  - 校验远端能力表；不支持则显式拒绝并 Warning Toast，原目标与文本不变；
  - 相同引擎则无副作用；
  - 支持的新引擎则就地更新 `draft.harness = h` 并按 `caps.models_by_harness.get(&h)` 对齐 `draft.model_id`（不丢失 `(hid, sw_id)` 与已有草稿文本！）。
- **回归测试**：覆盖已输入正文、重选当前引擎、换支持的远端引擎、选不支持/能力失效引擎，断言只可能生成原 `(H, W)` 的 `CreateRemoteThread` 或显式拒绝，本地发送次数严格为 0。

### 3. P1-02（`features/composer/{queue,mod,tests}.rs`）：失败/断连/同批恢复运行/后台未知远端绝不自动出队
- 在 `process_pending_thread_transitions` 中**按目标聚合整批次所有迁移记录**（不得仅因批次前面出现过一次完成就把目标留在候选集合里，若同批次后续又转 `Running` / `NeedsAttention` / `Failed` / 暂停 / 停止必须撤销候选）；
- 仅当批次最终结算为 `TurnOutcome::Completed`（严格排除 `TurnOutcome::Failed`、`was_user_stop`、断连/待核验、`NeedsAttention`），**且发送前重读当前权威 `store.model` 与暂停标志**确认目标仍满足全部条件时，才出队**一条**：
  - 本地线程：存在、未归档、非 `is_running()`、非 `NeedsAttention`、`pending_interactions.is_empty()`、未暂停、未断连；
  - 远端线程：在 `store.model` 中有明确已加载状态（未知/未加载的后台 Peer 状态保守保留队列！）、Peer 未撤销/未移除/未断连、非 `is_running()`、非 `NeedsAttention`、在 `remote_host_states` 与 `active_remote_thread` 中均无针对该 `(host_id, thread_id)` 的待处理交互、未暂停。
- 更新 `features/composer/tests.rs` 中此前错误把非停止 Idle 当成可出队的 2 处旧断言，并补全全部 8 个回归场景（失败 Idle、断连待核验、NeedsAttention、用户停止、完成后同批再 Running、同批不同线程、后台 Peer 待审批/未知状态、成功 Completed）。

### 4. P1-03（`features/composer/{queue,dock,tests}.rs`）：编辑排队项无损冲突保护 + 核验成功后再移除队列项
- 编辑队列项 `X` 回填草稿前，检查当前活动草稿是否已有**任一非空内容**：非空正文、IME 组合态文本、已确认 Slash 命令、配置覆盖或任意附件/引用/批注；若存在冲突 → **完整保全双方（`X` 留在原队列位置，`Y` 的文本/IME/命令/引用/附件逐字段不变）**并弹明确冲突提示；
- 无冲突时核对目标 owner，并携带真实 `expected_version: Some(current_version)` 写入正文与完整恢复原队列项的命令、配置覆盖、引用、批注、图片与文件；
- 核对写入回执（`last_draft_mutation` 确认 `applied == true` 且版本匹配）成功后，才从队列移除 `X`；若线程已切换或版本冲突失败，则保留 `X` 与 `Y` 均逐字段不变！
- 补全回归测试：X 带附件、Y 带不同引用、仅 IME 组合态、切换线程、版本冲突失败。

### 5. P1-04（`features/transcript/{stream,tests}.rs`）：关闭无关浮层绝不取消 207 正文行内编辑
- 移除 `features/transcript/stream.rs` 中通配匹配所有浮层的 `UiIntent::DismissOverlay(_) => ctrl_int.cancel_inline_edit(ui)`！
- 207 仅响应明确的编辑取消（`UiIntent::Custom { domain: "transcript", action: "cancel_inline_edit", .. }`）及真实会话切换/失效事件（切线程/开远端线程等）；不得依赖处理器注册顺序规避广播；
- 更新 `features/transcript/tests.rs` 旧断言，逐个验证经真实 `intent_handlers` 广播 `DismissOverlay(NarrowSidebarDrawer | ComposerMenu | SlashMenu | MentionMenu)` 时，原编辑会话、未提交正文与焦点恢复目标完好无损，而显式取消与真实切会话仍仅收尾一次。

### 6. P1-05（`store/mod.rs` + `bridge/dispatch.rs` + `features/composer/{preflight,queue,dock,tests}.rs`）：明确区分父层接管与拒收，拒收后原件 100% 完整保留
- 在 `TransientState` 新增 `pub submit_dispatch_seq: u64` 与 `pub last_submit_dispatch_receipt: Option<SubmitDispatchReceipt>`（`dispatch_seq: u64`, `outcome: SubmitDispatchOutcome::{Accepted, QueuedBackpressure, PendingPreflight, Rejected(String)}`）；
- 在 `bridge/dispatch.rs::handle_submit_draft` 的**每一个**出口（二次预检非 Ready -> `PendingPreflight`；单槽并发拒绝 / `build_submit_command` 报错 / 无 live transport / `CommandSendError::Disconnected` -> `Rejected(reason)`；`Ok(())` -> `Accepted`；`CommandSendError::Backpressure` -> `QueuedBackpressure`）均递增 `submit_dispatch_seq` 并写入 `last_submit_dispatch_receipt`；
- 在 `features/composer/preflight.rs` 与 `queue.rs`：
  - 发送前**严禁**提前清空已确认 Slash 命令、配置覆盖或先弹出队列项！
  - 记录 `prev_seq = ui.transient.borrow().submit_dispatch_seq`，派发 `UiIntent::SendDraft(payload)` 后检查 `last_submit_dispatch_receipt`：
    - 仅当 `receipt.dispatch_seq > prev_seq` 且为 `Accepted | QueuedBackpressure` 时，才释放已确认命令/配置覆盖或从队列移除该项；
    - 若为 `Rejected(_)` 或 `PendingPreflight`（如远端新稿携带引用被父层拒绝、并发新建拒绝、通道断开、二次预检未就绪），**原位置、完整载荷、已确认命令、配置覆盖与队列原件 100% 保留**（对 `SendAll` 立即中止循环保留剩余项）；
    - 对已接管（`Accepted | QueuedBackpressure`）但回执尚未返回的命令，严禁自动重发；迟到旧回执严禁清空后续新输入的草稿；
  - 单元测试同步使用真实 `bridge::dispatch::handle_intent`（或在 mock 分发器里显式写入 `SubmitDispatchReceipt` 区分接管/拒收），覆盖：远端新稿带引用+已确认 Slash 命令被拒收、并发新建被拒收、队列“立即发”/“发送全部”/自动出队遇断连或中途失败、排队后又输入新稿遇迟到回执、以及二次预检未就绪。

### 7. 顺手清零 P2-05（3 行小修）
- `features/composer/slash.rs` 中 `config_summary()` 展示（非代码）与 `features/transcript/watchdog.rs` 中停滞秒数展示均改为 `>= 15px` UI 字号（代码与行号仍保留 `>= 13px`）。

## 交付要求
1. 运行 `rustfmt --edition 2024 --check` 覆盖全部修改的 `.rs` 文件确认 `exit=0`；
2. 确认 `git status --short` 干净，`git diff --name-only 2f8c99258f61aafaed5d3193b1d591379b57ab2a..HEAD` 严格仅含白名单文件（`store/mod.rs`、`bridge/dispatch.rs`、`features/composer/**`、`features/transcript/**`）；
3. 严禁运行 `cargo` / `rustc`；干净提交至 `wo/209b-wave2a-f-r1-closure` 并回报精确 HEAD SHA 与 6 项阻断逐条闭环说明。
