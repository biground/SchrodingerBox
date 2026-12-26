# 派工任务书：`213i` — `F-Wave2B` R3 桥接/事件泵/卡片/导入全量阻塞项闭环（`C01`~`C07` + `D12`）

- **基线与工作树**：切自 `feat/nsh-migration @ dc8e53eb37b788434373450c5e32d5bf0c40a038`；专属隔离工作树 `D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__213i-wave2b-r3-bridge-cards-commands`（分支 `wo/213i-wave2b-r3-bridge-cards-commands`）。
- **参考审计报告**：务必先完整精读 `.workorders/F-Wave2B/AUDIT_REPORT_R3.md` §二（`C01`~`C07`）与 §五（`D12`）。
- **严格可写白名单（与并行工单 `213j` 100% 零文件重叠）**：
  1. `crates/app-nsh/src/store/mod.rs`
  2. `crates/app-nsh/src/bridge/dispatch.rs`
  3. `crates/app-nsh/src/bridge/reducer.rs`
  4. `crates/app-nsh/src/bridge/pump.rs`
  5. `crates/app-nsh/src/bridge/recovery.rs`
  6. `crates/app-nsh/src/features/cards/**`
  7. `crates/app-nsh/src/features/commands/**`
  - **严禁**修改其他任何文件（尤其严禁改 `crates/core/**`、`bridge/mod.rs`、`contracts/**`、`features/{workspace,message_extras,transcript,composer,auxiliary,sidebar}/**`）！
- **绝对红线**：
  - **严禁运行任何 `cargo` / `rustc` 命令**（编译和单测由主监督 S 统一串行执行）；允许 `rustfmt --edition 2024 --check`、`rg`、`git`；严禁调用交互式提问工具；
  - **100% 结构体字面量与枚举兼容**：严禁向 `ActivePageRequest`、`BackpressuredCommand`、`ReadTrackMeta`、`PageConsumer`、`UiIntent`、`PageOutcomeNotice` 增删既有字段或变体；
  - **生产代码零新增禁用调用**：严禁在非 `#[cfg(test)]` 代码中新增 `.unwrap()` / `.expect(...)` / `panic!` / `todo!` / `unimplemented!` / `unreachable!()`；UI 字号 `>= 15px`。

---

## 必须 100% 根治闭环的 7 项 P1 + 1 项 P2

### 1. `C03`（`bridge/reducer.rs:486–506`）：消除迟到 `ThreadSelected` 与已受理交互对账叠加的 `RefCell` 双重借用 panic
- **根因**：`CoreEvent::ThreadSelected` 的 `if stale_selection` 分支在 `493` 行持有 `let mut model = ui.model.borrow_mut();` 未释放，就在 `501` 行调用 `ui.reconcile_accepted_interactions_from_model()`（内部非空时调用 `self.model.borrow()`），当存在任何未结算已受理交互时必触发运行时 `RefCell` panic！
- **修复**：
  - 将 `let mut model = ui.model.borrow_mut(); ...` 严格包裹在独立 `{ ... }` 块中提前释放 `RefMut`；
  - 且按下方 `C06` 规范：**迟到的 `stale_selection` 回执绝不调用交互对账解锁任何 `uncertain` 交互**（防止预存于管道中的陈旧摘要误判最新写入状态）！

### 2. `C01`（`store/mod.rs` + `bridge/{dispatch,reducer,pump}.rs`）：远端分页切视图无回执清理、严格串行化与迟到回包/错误消歧
- **根因**：
  1. `crates/core` 的 `RemoteViewManager` 只保留唯一活动远端视图：当远端 `H/A` 的 `LoadRemoteTranscriptPage` 在网络读取中，用户关闭远端视图或切到 `B`/本地线程，`A` 网络成功时 `apply_history_page` 返回 `None`、Core **不发任何事件**；而 UI `PageCoordinatorState` 未在切换/关闭远端视图时清理 `remote_in_flight_pages` / `remote_pending_dispatch_pages`，导致旧请求无终态且重回 `H/A` 时同游标重试被 `is_exact_page_active` 永久去重吞掉！
  2. `reducer.rs:3688-3711` 在 `CoreEvent::Error("LoadRemoteTranscriptPage(h/t)")` 未命中 `remote_in_flight_pages` 时，错误回退去 `take_remote_pending`（把从未送达 Core、仍在背压队列的新请求误杀，且未剪 `pending_backpressure`）；同时 `Lagged` 或切视图遗留的旧 Core 网络任务迟到返回成功/错误时可能误领新请求。
- **精确修复**：
  1. **远端视图切换/关闭原子排空与终态通知**：
     - 在 `PageCoordinatorState` 新增辅助方法 `drain_remote_pages_except(&mut self, keep: Option<(&str, &str)>) -> (Vec<(ActivePageRequest, Option<String>)>, usize)`（或 `drain_all_remote_pages`）：移除所有不等于 `keep` `(host_id, thread_id)` 的 `remote_in_flight_pages`、`remote_pending_dispatch_pages` 与新增的 `remote_queued_pages`，并同步剪除 `ui.pending_backpressure` 中对应目标的 `UiCommand::LoadRemoteTranscriptPage`，在释放借用后统一发出 `PageOutcomeNotice::Failed("远端会话视图已切换或关闭，历史分页已取消")`！
     - 触发点全覆盖：
       - `dispatch.rs`：`UiCommand::CloseRemoteThread`、`SelectThread`、`SelectThreadAtSeq`、切换到本地新建会话（`StartNewThread` / 本地发送建新会话）、`OpenRemoteThread { host_id, thread_id, .. }`（当目标与当前在途远端页 `(h, t)` 不同时，或重新打开同一 `(h, t)` 刷新整个视图窗口时一并排空旧页！）；
       - `reducer.rs`：`CoreEvent::RemoteThreadClosed`、`CoreEvent::RemoteThreadOpened`（新视图快照落地即排空此前该/其他远端目标的旧分页等待！）、非 `stale_selection` 的 `CoreEvent::ThreadSelected`、以及配对主机移除/吊销（`reconcile_authoritative_paired_peers` / `PeerRemoved` / `PeerGrantUpdated` 吊销）。
     - **记录在途遗留网络任务预算**：凡是在通道仍存活（非 transport disconnect）情况下被 `Lagged` 或切视图/重开从 **`remote_in_flight_pages`（已真正送入 Core！）** 排空的远端分页请求，给 `coord.abandoned_remote_in_flight_counts: HashMap<(String, String), usize>` 对应 `(host_id, thread_id)` 计数 `+1`（上限如 16；真实 transport disconnect 时清零）。
  2. **按 `(host_id, thread_id)` 严格单飞串行化远端分页**：
     - 在 `PageCoordinatorState` 新增 `pub remote_queued_pages: VecDeque<(ActivePageRequest, Option<String>)>`（并在 `has_pending_work`、`is_page_active_for`、`is_exact_page_active`、`drain_*` 中全部纳入！）；
     - 同一 `(host_id, thread_id)` 最多只允许 **1 笔**请求处于 `remote_in_flight_pages` 或 `remote_pending_dispatch_pages`；同目标不同游标/方向的后续请求排入 `remote_queued_pages`，当前在途项收到终态后再自动递补派发下一笔（同游标仍合并去重）。
  3. **迟到成功与迟到错误精准隔离（彻底删除 `take_remote_pending` 错误回退 + 1 次幂等重读消歧）**：
     - 在 `reducer.rs` 处理 `CoreEvent::Error("LoadRemoteTranscriptPage(h/t)")` 时：**彻底删除 `or_else(|| coord.take_remote_pending(h, t))` 回退**（未送出项绝不可能由 Core 报错）！
     - 若此时 `coord.abandoned_remote_in_flight_counts.get(&(h, t)) > 0`：
       - 若当前 `remote_in_flight_pages` 中**没有** `(h, t)` 的新在途请求：仅将 `abandoned_remote_in_flight_counts[(h, t)]` 减 1，不误伤 `remote_pending_dispatch_pages` 或 `remote_queued_pages`！
       - 若当前 `remote_in_flight_pages` 中**已有** `(h, t)` 的新在途请求 `P_new`：将 `abandoned_remote_in_flight_counts[(h, t)]` 减 1；若 `P_new` 尚未做过消歧确认（`coord.remote_disambiguation_retried: HashSet<u64>` 未含 `P_new.generation`），登记 `P_new.generation` 并自动补发 **1 次同参数的幂等 `UiCommand::LoadRemoteTranscriptPage` 确认读**（保持 `P_new` 在 `remote_in_flight_pages` 等待，不提前误判 `P_new` 失败；若该错误其实属于 `P_new`，确认读会再次返回错误并在 `abandoned == 0` 下干净将 `P_new` 判 `Failed`；若该错误属于旧任务而 `P_new` 随后成功，`P_new` 正常 `Landed` 且后续重复幂等回包因无在途等待而安全静默无通知！）。
     - 在 `reducer.rs` 处理 `CoreEvent::RemoteThreadResynced`（`OlderHistoryPage` / `NewerHistoryPage`）时：
       - 先核对方向（`OlderHistoryPage` 只匹配 `PageDirection::Older`，`NewerHistoryPage` 只匹配 `PageDirection::Newer`！若与当前 `P_new.direction` 相反且 `abandoned_remote_in_flight_counts[(h, t)] > 0`，仅递减 `abandoned` 计数，绝不弹出方向不同的 `P_new`！）；
       - 同方向时核对游标覆盖：对于 `Older`，仅当合并后最小 `item_seq < P_new.cursor_seq` 或 `!has_more` 时才视为满足 `P_new` 并弹出 `Landed`（否则若 `abandoned > 0`，说明是更高游标的旧回包，仅递减 `abandoned` 计数，保留 `P_new` 继续等真正 `< P_new.cursor_seq` 的回包！`Newer` 对称检查最大 `item_seq > P_new.cursor_seq` 或 `!has_more`）。

### 3. `C02`（父层侧：`store/mod.rs` + `bridge/{dispatch,pump,reducer}.rs`）：保持分页请求原始 `generation` 终身不变 + 工作区根变更不跨根合并去重
- **根因 1（`Lagged` 改写 `queued.generation` 导致 211 丢页永久卡 loading）**：
  - `pump.rs:1427–1458` 在 `Lagged` 丢弃 `lost = coord.older_in_flight.take()`（例如 `gen = 1`）时，调用了 `bump_generation` 并把 `queued_older_inspector`（原 `gen = 2`）和 `extra_queued`（原 `gen = 3`）的 `generation` **全部原地覆写成了新代次 `3`**！导致恢复后 `B` 以 `generation = 3` 发出 `Landed`，而 211 派发时记录的是 `2`，`2 != 3` 直接丢弃有效页面并永久卡死 `library_history_loading`！
  - **精确修复**：在 `pump.rs::reset_in_flight_reads_on_lagged` 中：
    - 当 `lost = coord.older_in_flight.take()`（或 `newer_in_flight.take()`）存在时，只需将 `min_valid_gen` 推进至 `coord.min_valid_generation(lost.consumer, dir).max(lost.generation.saturating_add(1))`！**严禁覆写 `queued_*` 和 `extra_queued_*` 已分配的原始 `generation`**（因为后入队的请求天然满足 `queued.generation >= lost.generation + 1 >= floor`，且各自唯一！）；
    - 同理，当 `pending = coord.older_pending_dispatch.take()`（从未送入 Core，与 `in_flight` 互斥）有效时，**保留其原始 `pending.generation` 不变**直接 `push_queued_request(pending)`（只用其原 `generation` 从 `pending_backpressure` 剪除旧未受理项，待栅栏解除后以原 `generation` 重新派发）！保证每一笔请求从 `enqueue_or_dispatch_page` 诞生到 `PageOutcomeNotice` 终态的 `generation` **终身恒定不变**！
- **根因 2（迁根同游标重试被父层去重合并到旧根请求）**：
  - 在 `PageCoordinatorState` 新增 `pub request_workspace_scopes: HashMap<(PageConsumer, PageDirection, u64), Option<String>>`（在 `enqueue_or_dispatch_page` 构造 `req` 时，从 `ui.model.borrow()` 读取该本地 `thread_id` 当前的权威工作区/worktree 路径并存入 `request_workspace_scopes`，请求终态移除时清理）；
  - 在 `enqueue_or_dispatch_page` 检查 `is_exact_page_active` 合并去重前：先对比当前线程权威工作区路径与已有同游标请求的 `request_workspace_scopes`！**若工作区根已变化（例如从 `R1` 迁到 `R2`）**：
    - **严禁合并复用旧根 `R1` 的在途/排队请求**！
    - 将旧根同 `(consumer, thread_id, direction)` 的未派发排队项移除并发 `Failed("会话工作区根已变更，旧分页请求已失效")`；若旧根请求已在 `older_in_flight` / `newer_in_flight`，将其 `(consumer, direction, old_gen)` 记入 `coord.invalidated_generations: HashSet<(PageConsumer, PageDirection, u64)>`（`is_generation_valid` 检查不在该集合内！当 `R1` 旧页返回时 `reducer.rs` 自动判无效丢弃并发 `Failed { generation: old_gen }`），同时允许新根 `R2` 的新请求分配全新 `new_gen` 正常入队并在旧槽释放后派发落地！

### 4. `C04` + `C05` + `C06`（`store/mod.rs` + `bridge/{recovery,pump,reducer,dispatch}.rs` + `features/cards/{mod,approval,question,tests}.rs`）：统一审批/问答受理追踪 + 事件泵受保护对账许可 + 目标与票据严格隔离对账
1. **`C05`：将问答（`Question`）统一纳入 `UiStore` 共享交互锁与已受理尝试表**：
   - 在 `store/mod.rs` 新增 `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub enum SharedInteractionKind { Approval, Question }`，在 `TransientPayloads` 记录 `shared_interaction_kinds: HashMap<SharedInteractionKey, SharedInteractionKind>`，提供 `begin_interaction_submission_typed(&self, key: SharedInteractionKey, kind: SharedInteractionKind) -> Option<u64>`（原 `begin_interaction_submission_with_token` 默认调 `Approval` 保持 100% 兼容）；
   - 修改 `bridge/dispatch.rs`：
     - `shared_interaction_key_for_command(&cmd)` 扩展支持 `UiCommand::ResolveQuestion`、`ResolveMultiQuestion`、`CancelQuestion`（本地 `host_id: None`）以及 `ResolveRemoteInteraction`（提取完整 `(Some(host_id), shared_workspace_id, thread_id, interaction_id)`）；
     - `UiIntent::SubmitQuestion(submission)` 改为与 `ResolveApproval` 完全对称的受控路径：用 `begin_interaction_submission_typed(key, SharedInteractionKind::Question)` 拿唯一 `attempt_seq`（已在途则拒绝重提），经 `dispatch_core_command_with_attempt(ui, cmd, Some(attempt_seq), None)` 派发——成功送入 Core 才 `mark_interaction_attempt_accepted(key, attempt_seq)`，背压入队只记入 `queued_approval_attempts`（出队 `try_send` 前同样强制核对 `is_interaction_attempt_active`，已失效旧问答绝不投递！），同步断连/背压耗尽立即置 `Failed`！
   - 修改 `store/mod.rs::fail_or_mark_ambiguous_interaction_submissions_on_core_error`：
     - `"ResolveApproval" | "ResolveApprovalForSession"`：仅筛选 `accepted_interaction_attempts` 中 `host_id.is_none() && kind == Approval`；
     - `"ResolveQuestion" | "ResolveMultiQuestion" | "CancelQuestion"`：仅筛选 `accepted_interaction_attempts` 中 `host_id.is_none() && kind == Question`；
     - `"ResolveRemoteInteraction"`（`target_arg = "host/tid"`）：筛选 `accepted_interaction_attempts` 中 `host_id == Some(host) && thread_id == tid` 的**全部已受理项（同时包含 `Approval` 与 `Question`！）**：
       - 若只有 1 笔已受理（例如 `Q` 已受理而 `A` 仍在排队，或 `A` 已受理而 `Q` 仍在排队）：**100% 精确只将该唯一已受理项置 `Failed`**，排队未送出的另一项保持 `InFlight` 纹丝不动！
       - 若同一远端线程同时有 `>= 2` 笔已受理（例如 `A` 与 `Q` 均已送入 Core）：绝不盲解任何一笔！全部标入带票据的 `uncertain_accepted_interactions` 并请求针对该 `(host, shared_ws, tid)` 的权威重开核对！
   - 修改 `features/cards/{question.rs, mod.rs}`：
     - `question.rs::try_submit_question` 与 `approval.rs` 对齐：入口先通过 `ui.interaction_submission_state(&shared_key)` 同步 `reconcile_failed_from_shared`，派发 `UiIntent::SubmitQuestion` 后由 `UiStore` 统一持锁（保留无 `bridge::dispatch` 的纯 mock `cx.emit` 兜底兼容既有卡片单测），并在排队未送达（`ui.is_approval_queued_unaccepted(&shared_key)`）时同样支持撤回或镜像父层状态；
     - `cards/mod.rs::handle_core_error`：**彻底移除对 `SubmissionKind::Question` 的独立候选猜测**，对 `Approval` 和 `Question` 统一只镜像父层 `ui.interaction_submission_state(&key.to_shared_key())` 的 `Failed(reason)`！
2. **`C04` + `C06`：票据化、目标隔离、经 `RecoveryCoordinator` 精确放行的权威对账**：
   - **为不确定交互绑定单调对账票据（`reconcile_ticket`）**：
     - 将 `uncertain_accepted_interactions` 改为 `HashMap<SharedInteractionKey, u64>`（值 `ticket` 由 `tr.reconcile_ticket_seq += 1` 分配）；
     - 无论是 `Lagged`（分配 `lag_ticket` 标记当时所有 `accepted_interaction_attempts`）还是歧义 `CoreEvent::Error`（分配 `err_ticket` 标记歧义候选集），每笔不确定交互都记录其 `marked_ticket`。
   - **修复 `C04`（本地歧义错误发起受事件泵保护的 `HydratePinnedThreads` 定向核对读）**：
     - 当本地歧义错误产生 `err_ticket` 与待核对本地 `thread_ids` 时，`reducer.rs` **不再发裸 `LoadInitialState`**（会被 `Idle` 态 `block_unsolicited_idle_initial` 丢弃，且无法覆盖第 0 页以外线程！），改为发出专用 `EffectRequest::SolicitInteractionReconcile { ticket: u64, local_thread_ids: Vec<String>, remote_targets: Vec<(String, Option<String>, String)> }`！
     - 在 `RecoveryCoordinator`（`bridge/recovery.rs`）新增受保护的 `Idle` 单次定向水合许可队列 `solicited_idle_hydrate_tickets: VecDeque<u64>`（以及在途背压未受理前不激活、仅当 `UiCommand::HydratePinnedThreads` **真正被 Core 受理 `Ok(_)`** 时才调用 `recovery.arm_accepted_idle_hydrate_ticket(ticket)`；若遇 `Lagged` 或断连则清空）：
       - 在 `classify_incoming_event_with_context` 的 `!self.is_recovering()` -> `CoreEvent::PinnedThreadsHydrated` 分支：若 `solicited_idle_hydrate_tickets.pop_front()` 为 `Some(ticket)`，将其记入 `last_accepted_hydrate_reconcile_ticket = Some(ticket)` 并返回 `RecoveryEventDisposition::Accept`（`block_unsolicited_idle_hydrate` 仍保持 `true`，任何未经请求或命令尚在背压未送出时到达的陈旧 `PinnedThreadsHydrated` / `InitialStateLoaded` 依然 100% `DropStale`！）！
       - 在 `pump.rs`（及非 `PumpDriver` 的 `apply_ui_effect_immediate` 测试路径）处理 `EffectRequest::SolicitInteractionReconcile`：派发 `UiCommand::HydratePinnedThreads { thread_ids }`（受理时登记 `ticket` 到 `ui` 与 `recovery`），对 `remote_targets` 派发 `UiCommand::OpenRemoteThread`（受理时登记远端目标的期待 `ticket`，若派发前该 `(host, tid)` 已有在途 `accepted_remote_opens` 则记录需先跳过前序旧 open 回包再激活该 `ticket`！）。
   - **修复 `C06`（严禁全表无差别对账，严格按「事件覆盖目标 + 票据新鲜度 + 完整 pending 快照」对账）**：
     - 废弃无参全表扫描的旧调用点，改为精确目标对账：
       1. **`CoreEvent::PinnedThreadsHydrated { threads }`**：仅对本次返回 `threads` 中实际包含的**本地线程**（`host_id == None && hydrated_ids.contains(&k.thread_id)`）对账：若交互已不在 `t.pending_interactions` 中 -> `clear_interaction_submission`（结算成功）；若仍在 `t.pending_interactions` 中 -> **仅当本次水合携带的 `confirmed_ticket >= marked_ticket` 时**才将 `uncertain` 项解锁为 `Failed("状态核对后确认该交互仍待处理，请手动重新提交")`！
       2. **`CoreEvent::InitialStateLoaded`**：**仅在本次为 `Lagged` 恢复确认快照（携有 `lag_ticket`）时**，仅对快照 `model.threads` 中实际包含的**本地线程（`host_id == None`）**以 `confirmed_ticket = lag_ticket` 对账（若本地某 `uncertain` 线程不在第 0 页 `model.threads` 中，将其 `thread_id` 自动并入恢复期的 `HydratePinnedThreads` 或发起一次受保护的 `SolicitInteractionReconcile`！）；**`InitialStateLoaded` 绝对不得解锁任何远端（`host_id.is_some()`）不确定交互**！
       3. **`CoreEvent::ThreadSelected`**：`stale_selection == true` 时**完全不对账**；`stale_selection == false` 时仅对该本地 `tid` 检查「若已不在 `pending_interactions` 则清锁」，且仅在有针对该 `tid` 受理于 `marked_ticket` 之后的刷新凭据时才允许将仍 pending 的 `uncertain` 项转 `Failed`！
       4. **`CoreEvent::RemoteThreadOpened` 与 `CoreEvent::RemoteThreadResynced`**：
          - **`RemoteThreadResynced` 当 `!applied` 或 `matches!(reason, RemoteResyncReason::OlderHistoryPage { .. } | RemoteResyncReason::NewerHistoryPage { .. })` 时：绝对禁止调用交互对账**（因为历史分页复用旧缓存 `pending_interactions`，并非远端最新权威交互状态！）！
          - 仅在 `RemoteThreadOpened` 或 `applied == true` 的非分页完整 `RemoteThreadResynced`（如 `Reconnected`）时，**仅针对该 `(host_id, shared_workspace_id, thread_id)`** 对账：交互已消失则清锁；交互仍 pending 时，**仅当本次远端快照是由 `marked_ticket` 之后受理的 `OpenRemoteThread` / `Lag` 恢复重开所确认**（不吃错误发生前早已在途的旧打开回包！）时，才解锁为 `Failed`！
       5. 同时在 209 卡片（`cards/approval.rs`、`cards/question.rs`）上：若某交互处于 `uncertain` 等待核对态且当前不是活动会话（如非活动远端会话在 `Lagged` 后尚未打开），提供一个安全的「刷新核对状态」按钮（本地发受保护 `HydratePinnedThreads`，远端打开/刷新对应会话，字号 ≥15px，绝不重发写命令），满足 `C06`「未覆盖的键保持结果未知并提供安全核对路径」！

### 5. `C07` & `D12`（`store/mod.rs` + `bridge/pump.rs` + `features/commands/{mod,import_modal,tests}.rs`）：已受理导入在恢复中止/超时/耗尽时可靠解锁 + 事件通道关闭后禁止发起死扫描
- **`C07` 修复**：
  - 在 `bridge/pump.rs` 的恢复中止出口（`fail_reads_on_unconfirmed_recovery_abort` / `fail_fenced_reads_on_recovery_abort`，覆盖恢复期 `LoadInitialState` 报错、恢复阶段超时、恢复命令背压耗尽所有回退 `Idle` 的路径，此时事件订阅通道仍存活！）：
    - 检查 `ui.transient.borrow().import_lagged_while_in_flight`：若为 `true`，立即原子取出 `accepted_in_flight_import_seq.take()`、置 `import_lagged_while_in_flight = false`，调用 `ui.record_import_uncertain_outcome(batch_seq, format!("事件流重同步恢复中止（{reason}），已受理导入的执行结果未知；弹窗已解锁可安全退出，请核对会话列表或重新扫描后再操作"))`，并置 `dirty.overlay = true; dirty.transient = true`！
    - 同时对因该次 `Lagged` 进入 `uncertain_accepted_interactions` 且因恢复中止失去自动重开快照的交互，保持安全可控（或转为明确未知失败提示 `"状态重同步恢复中止，执行结果未知，请先刷新会话状态核对后再操作"`，**0 次写命令自动重放**）！
  - 核对迟到事件幂等性（`commands/mod.rs`）：当 `consume_import_uncertain_outcome` 已解锁弹窗后，若存活通道上迟到送达 `CoreEvent::LocalSessionsImported` 或 `CoreEvent::Error("ImportLocalSessions*")`，确保幂等更新摘要/提示、不自动跳转（因 `import_origin_target` 已清空）、不 panic、不重新锁死弹窗！
- **`D12` 修复**：
  - 在 `UiStore` 新增 `pub event_channel_closed: RefCell<bool>`（默认 `false`），在 `PumpDriver::handle_event_channel_closed` 中置 `*ui.event_channel_closed.borrow_mut() = true;`；
  - 在 `commands/mod.rs::consume_import_uncertain_outcome` 中：仅当 `!*ui.transport_disconnected.borrow() && !*ui.event_channel_closed.borrow() && ui.core.is_some()` 时才派发只读 `UiCommand::ScanLocalSessions`，避免事件订阅关闭后留下永远等不到回执的 `scanning = true` 状态！

---

## 必须新增的端到端高强度单测

1. **`C01` 测试**（`bridge/pump.rs`）：
   - 远端 `H/A` 派发 `LoadRemoteTranscriptPage(before_seq=50)` 受理入途 → 切到远端 `H/B`（或关闭远端视图 / 切本地线程），模拟 Core 对 `A` 静默无事件 → 断言 `A` 旧请求立即收到 **恰好 1 次 `PageOutcomeNotice::Failed`** 且 `remote_in_flight_pages` 清空 → 重新打开 `H/A` 再次请求同游标 `before_seq=50`，断言**真正派发新命令（计数 +1）**并成功 `Landed`；
   - 交换迟到旧错误、迟到旧方向/高游标成功与新回执（含新请求尚在背压 `remote_pending_dispatch_pages` 时收到旧 `Error`，以及新请求已在途时收到旧 `Error` 触发 1 次幂等确认读最终 `Landed` / 真实双错最终 `Failed`），断言无误领、无队列残留。
2. **`C02` 父层测试**（`bridge/pump.rs`）：
   - `LibraryInspector` 的 `A` 在途（gen 1）、`B` 排队（gen 2）→ `Lagged` → 断言 `B` 的 `generation` **保持 `2` 不被改写为 `3`**，恢复后 `B` 派发并落地发出的 `Landed.generation == 2`；
   - 同一线程 `T` 在根 `R1` 发起 `LibraryInspector` `before_seq=50` 在途 → `T` 工作区根迁至 `R2` 并再次发起 `before_seq=50` → 断言**绝不与 `R1` 旧请求去重合并**，`R1` 旧页返回被判无效 `Failed`，`R2` 新请求独立派发并以新代次 `Landed`。
3. **`C03` + `C04` + `C05` + `C06` 测试**（`features/cards/tests.rs` + `bridge/pump.rs`，**必须使用同一个真实 `PumpDriver` 先完成冷启动 `InitialStateLoaded` 使 `block_unsolicited_idle_initial == true`！**）：
   - `C03`：存在未结算已受理远端审批时，本地连续选 `A`、`B`，送入迟到 `ThreadSelected(A)`：断言 **0 panic**，`A` 摘要更新、`B` 焦点不变、远端审批锁不受影响；
   - `C04`：同一 `PumpDriver` 冷启动完成后，本地双审批 `A`、`B` 均受理 → 送无目标 `Error("ResolveApproval")` → 断言发出受保护 `HydratePinnedThreads`（且未经请求的陈旧 `InitialStateLoaded` 仍被 `PumpDriver` `DropStale` 拦截！）→ 送 `InteractionResolved(B)` 与核对 `PinnedThreadsHydrated`（`A` 仍 pending）→ 断言 `B` 已结算、`A` 解锁为 `Failed` 可重试；
   - `C05`：同一远端 `H/T` 上审批 `A` 与问答 `Q` 组合：(1) `Q` 已受理、`A` 背压排队，送 `Error("ResolveRemoteInteraction(H/T)")` → 仅 `Q` 失败、`A` 保持 `InFlight`；(2) `A` 已受理、`Q` 背压排队 → 仅 `A` 失败、`Q` 保持 `InFlight`，且若 `Q` 失效出队投递次数为 `0`；(3) `A` 与 `Q` 双双受理后收到 `Error` → 双双保持 `uncertain` 并发起远端重开核对，绝不同时盲解两把锁；
   - `C06`：远端双受理歧义（或 `Lagged` 后远端不确定）在真正远端重开快照到达前，依次插入：其他本地线程 `ThreadSelected`、远端 `OlderHistoryPage` 缓存分页、`applied == false` 的重同步、仅本地 `InitialStateLoaded` → 断言远端不确定锁**全程保持锁定（不允许重发相反决定）**，直到真实远端权威重开快照或明确回执到达才精确结算一次！
4. **`C07` & `D12` 测试**（`features/commands/tests.rs`）：
   - 导入已受理 → `SubscriberFrame::Lagged`（丢失导入回执，事件通道保持开启）→ 分别注入：(a) 恢复期 `Error("LoadInitialState")`；(b) 恢复超时；(c) 恢复命令背压耗尽 → 断言三种恢复中止路径下弹窗均立即解除 `importing == false`、Esc 可退出、结果未知提示可见、`ImportLocalSessions` 重放次数为 **0**，再送入迟到 `LocalSessionsImported` 幂等无错；
   - `D12`：`handle_event_channel_closed` 后消费 `import_uncertain_outcome`，断言不发起 `ScanLocalSessions` 且 `imp.scanning == false`。

## 交付检查清单
1. 对本单修改的全部 `.rs` 文件运行 `rustfmt --edition 2024 --check`，确认退出码 `0`；
2. 检查 `git diff --name-only dc8e53eb..HEAD` 严格仅含 7 项白名单路径，`git diff --check` 无输出，`git status --short` 干净；
3. **严禁运行任何 `cargo` / `rustc` 命令**；
4. 提交至 `wo/213i-wave2b-r3-bridge-cards-commands` 并回报精确 `HEAD SHA`、改动文件清单与 `C01`~`C07` + `D12` 逐项证据。
