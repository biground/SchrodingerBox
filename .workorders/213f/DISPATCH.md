# 派工任务书：`213f` — `F-Wave2B` R2 共享父层分页终态总线 + 审批/导入桥接阻断项闭环（`B01`/`B02` 父层 + `B03`/`B04`/`B05`/`N01`/`N09`）

- **基线与工作树**：切自 `feat/nsh-migration @ 46937f94d75636d5c2281b8c9954383f3b280129`（业务代码等价于 `d71d78c0ab3566e0193cf7551d98be8b7d07c678`）；工作树 `D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__213f-wave2b-r2-parent-bridge-closure`（分支 `wo/213f-wave2b-r2-parent-bridge-closure`）。
- **参考审计报告**：务必先精读 `.workorders/F-Wave2B/AUDIT_REPORT_R2.md` §2（`B01`~`B05`）与 §5（`N01`、`N09`）。
- **严格可写白名单（其他任何目录严禁修改）**：
  1. `crates/app-nsh/src/contracts/ports.rs`
  2. `crates/app-nsh/src/store/mod.rs`
  3. `crates/app-nsh/src/bridge/dispatch.rs`
  4. `crates/app-nsh/src/bridge/reducer.rs`
  5. `crates/app-nsh/src/bridge/pump.rs`
  6. `crates/app-nsh/src/features/cards/**`
  7. `crates/app-nsh/src/features/commands/**`
- **绝对红线**：
  - **严禁运行任何 `cargo` / `rustc` 命令**（编译与单测由主监督 S 统一串行执行）；允许 `rustfmt --edition 2024 --check`、`rg` 与 `git`；严禁调用任何交互式提问工具。
  - **100% 结构体字面量与 API 向下兼容铁律**：
    - **严禁向 `ActivePageRequest`、`BackpressuredCommand`、`ReadTrackMeta`、`PageConsumer`、`UiIntent`、`PreflightReviewRequest`、`PreflightRevalidateNotice` 等既有公开结构体/枚举直接增删字段或变体**（因为白名单外的 `bridge/mod.rs`、`features/message_extras/tests.rs`、`features/transcript/tests.rs` 与待合入的 Wave 2C `214`/`215`/`216` 存在结构体字面量构造与穷尽 `match`！）；
    - 所有新增追踪状态一律作为 `PageCoordinatorState`、`TransientState`、`UiStore`、`FeaturePorts` 上的新字段（带默认初始化）与新公开结构体/方法暴露！
  - **生产代码零新增禁用调用**：严禁在非 `#[cfg(test)]` 生产代码中新增 `.unwrap()` / `.expect(...)` / `panic!` / `todo!` / `unimplemented!` / `unreachable!()`。
  - **字号红线**：所有新增普通 UI 文本字号严格 `>= 15px`（代码/路径/命令 `>= 13px`）。

---

## 一、为下游 `213g` / `213h` 固化共享分页终态与预检取消总线，并在父层闭环 `B01` & `B02` & `N01`

### 1.1 `contracts/ports.rs` + `store/mod.rs`：新增 `PageOutcomeNotice` 总线与 `PreflightCancelBus`
1. 在 `contracts/ports.rs`（并在 `contracts/mod.rs` 或 `contracts::ports` 公开导出，若 `contracts/mod.rs` 不在白名单则通过 `crate::contracts::ports::*` 暴露 — 注意 `contracts/mod.rs` 已 `pub use ports::*;`！）定义：
   ```rust
   #[derive(Debug, Clone, PartialEq, Eq)]
   pub enum PageOutcomeKind {
       Landed {
           items_count: usize,
           applied_count: usize,
           has_more: bool,
           earliest_seq: Option<i64>,
           latest_seq: Option<i64>,
       },
       Failed {
           reason: String,
       },
   }

   #[derive(Debug, Clone, PartialEq, Eq)]
   pub struct PageOutcomeNotice {
       pub consumer: PageConsumer,
       pub host_id: Option<String>,
       pub shared_workspace_id: Option<String>,
       pub thread_id: String,
       pub direction: PageDirection,
       pub cursor_seq: i64,
       pub generation: u64,
       pub outcome: PageOutcomeKind,
   }
   ```
   - 新增 `PageOutcomeBus`（仿照既有 `PreflightRevalidateBus` 的无持借回调广播设计）：
     - `pub fn subscribe(&self, listener: impl Fn(&UiStore, &PageOutcomeNotice) + 'static)`
     - `pub fn notify(&self, ui: &UiStore, notice: &PageOutcomeNotice)`（先克隆回调列表释放 `RefCell` 借用，再逐个调用 listener）
   - 新增 `PreflightCancelBus`（服务 `N01` 跨模块预检取消回收）：
     - `pub fn subscribe(&self, listener: impl Fn(&UiStore, u64) + 'static)`
     - `pub fn notify(&self, ui: &UiStore, request_id: u64)`
2. 在 `UiStore`（`store/mod.rs`）新增公开字段：
   - `pub page_outcomes: PageOutcomeBus`
   - `pub preflight_cancelled: PreflightCancelBus`
   - 在 `UiStore::remove_preflight_context(&self, request_id: u64)` 中：若确实移除了 `Some(ctx)`，在释放 `transient` 借用后自动调用 `self.preflight_cancelled.notify(self, request_id)`！
   - 同时优化 `UiStore::register_preflight_context`（`N01`）：容量上限从 `128` 提升至 `512`，若仍满则淘汰最旧项时同步触发 `preflight_cancelled.notify(self, evicted_id)`。

### 1.2 `store/mod.rs` + `bridge/{dispatch,reducer,pump}.rs`：彻底修复 `B01`（并发多线程补页代次误杀、队列覆盖与远端同游标追踪）与 `B02`（未送达/断连/耗尽/取消必发终态通知）
1. **`PageCoordinatorState` 多目标 FIFO 排队与最小有效代次（`B01` 核心根因修复）**：
   - 保持 `ActivePageRequest` 字段与既有 `queued_older_transcript` / `queued_older_inspector` / `queued_newer_transcript` / `queued_newer_inspector` 字段签名 100% 不变（作为队首槽兼容全部既有 `bridge/mod.rs` 测试！）；
   - 在 `PageCoordinatorState` 新增：
     - `pub transcript_older_min_valid_gen: u64`、`pub transcript_newer_min_valid_gen: u64`、`pub inspector_older_min_valid_gen: u64`、`pub inspector_newer_min_valid_gen: u64`；
     - `pub extra_queued_older_transcript: VecDeque<ActivePageRequest>`、`pub extra_queued_older_inspector: VecDeque<ActivePageRequest>`、`pub extra_queued_newer_transcript: VecDeque<ActivePageRequest>`、`pub extra_queued_newer_inspector: VecDeque<ActivePageRequest>`；
     - `pub remote_in_flight_pages: VecDeque<(ActivePageRequest, Option<String>)>`（第二个元素记录 `shared_workspace_id`）与 `pub remote_pending_dispatch_pages: VecDeque<(ActivePageRequest, Option<String>)>`；
   - **关键代次判定修复**：
     - 新增 `coord.is_generation_valid(consumer, direction, generation) -> bool`：判断 `generation >= min_valid_gen && generation <= current_generation(consumer, direction)`！
     - 当新请求 `B`（例如本地线程 `thr-b`）进入 `enqueue_or_dispatch_page` 时，分配单调递增的 `generation = coord.bump_generation(consumer, direction)`，但**绝不推进 `min_valid_gen`**！因此已在途的线程 `A`（`older_in_flight`，`generation = 1`）返回有效页面时，`reducer.rs` 用 `coord.is_generation_valid(req.consumer, PageDirection::Older, req.generation)` 判定为 **`true`**，正常落地 `A` 的历史页并发出 `PageOutcomeNotice { outcome: Landed { .. } }`，随后自动从队列推进 `B`！
     - 仅当发生显式失效（`coord.invalidate_consumer(consumer)`、`Lagged` 丢弃 `lost = in_flight.take()`、`clear_all_with_error`、`clear_work_on_unconfirmed_abort`）时，才将对应 `(consumer, direction)` 的 `min_valid_gen` 推进至最新 `bump_generation` 值，确保关闭右栏（`P2-07`）或 `Lagged` 前的陈旧回包依然 100% 被丢弃！
   - **同游标去重与多目标 FIFO 不覆盖（`A`、`B`、`C` 三线程并发）**：
     - 提供公开查询方法 `coord.is_page_active_for(consumer: PageConsumer, host_id: Option<&str>, thread_id: &str, direction: PageDirection, cursor_seq: i64) -> bool`（同时检查 `in_flight`、`pending_dispatch`、`queued_*`、`extra_queued_*` 以及 `remote_in_flight_pages` / `remote_pending_dispatch_pages`！）；
     - 在 `enqueue_or_dispatch_page` 中：
       - 若同一 `(consumer, host_id, thread_id, direction, cursor_seq)` 且相同 `until_seq` 已在 `in_flight` / `pending_dispatch` / `queued_*` / `extra_queued_*` 中处于活跃等待态：**直接合并复用（不重复派发第二条命令，共页只发一次）**！
       - 若当前单飞槽忙碌或处于 `deferred`/`isolated`：若队首 `queued_*` 为 `None` 则放入 `queued_*`；若 `queued_*` 已有同一 `(host_id, thread_id)` 的未派发请求则原地更新并向被替换旧游标（若游标不同）发 `Failed` 或保持该线程等待；若 `queued_*` 是**其他线程**（如 `B`），则将第三笔 `C` 推入 `extra_queued_*` 队尾（**绝不覆盖 `B`**！）；
       - `take_next_queued(direction)` 取出队首 `queued_*` 后，立即从对应 `extra_queued_*` `pop_front()` 递补回 `queued_*`（若队首 `Transcript` 线程当前处于 `is_transcript_deferred`，允许跳过被推迟线程先取 `extra_queued_older_transcript` 中未被推迟的其他线程！）。
   - **远端分页追踪（`UiCommand::LoadRemoteTranscriptPage`）**：
     - 在 `bridge/dispatch.rs` 处理 `UiCommand::LoadRemoteTranscriptPage { host_id, thread_id, shared_workspace_id, before_seq, after_seq, limit }` 时，不再走裸 `_ => dispatch_core_command`！
     - 解析方向与游标（`before_seq` 为 `Older`，否则 `after_seq` 为 `Newer`）：若 `coord.is_page_active_for(PageConsumer::Transcript, Some(host_id), thread_id, dir, cursor)` 已为真则合并去重；否则登记到 `remote_pending_dispatch_pages` / `remote_in_flight_pages` 并走带 `ReadTrackMeta`（或远端分页追踪）派发：
       - `Ok(_)` -> 移入 `remote_in_flight_pages`；
       - `Err(Backpressure)` -> 保留在 `remote_pending_dispatch_pages`（重试成功时晋升 `remote_in_flight_pages`，重试耗尽/断连时移除并发出 `PageOutcomeNotice::Failed`）；
       - `Err(Disconnected)` -> 立即移除并同步发出 `PageOutcomeNotice::Failed`！
     - 在 `bridge/reducer.rs` 处理 `CoreEvent::RemoteTranscriptPageLoaded { host_id, thread_id, page, .. }`（检查 reducer 中实际远端分页事件变体名！）以及 `CoreEvent::RemoteThreadResynced`（若含历史页）和 `CoreEvent::Error { operation: "LoadRemoteTranscriptPage...", .. }` 时：匹配并弹出 `remote_in_flight_pages` 对应项，通过 `EffectRequest`（新增 `EffectRequest::EmitPageOutcome(PageOutcomeNotice)` 并在 `apply_ui_effect_*` / `pump.rs` 执行 `ui.page_outcomes.notify(ui, &notice)`！）发出精确的 `Landed` 或 `Failed`！
2. **全路径唯一终态投递（`B01` 错误归属 + `B02` 无回执释放回收）**：
   - 检查所有分页终态出口，确保**每一笔离开协调器的分页请求都触发恰好一次 `PageOutcomeNotice`**：
     1. **`OlderTranscriptPageLoaded` / `NewerTranscriptPageLoaded`（`reducer.rs`）**：
        - 若 `matched_req` 存在且 `is_valid_gen` 为真且落地校验通过（`LibraryInspector` 写入 `library_inspector_page`，或 `Transcript` 通过 `is_older_page_monotonic_for_thread` / newer 校验并应用）：推送 `EffectRequest::EmitPageOutcome(PageOutcomeNotice { outcome: PageOutcomeKind::Landed { items_count, applied_count, has_more, earliest_seq, latest_seq }, .. })`；
        - 若 `matched_req` 因代次已失效或非单调被 reducer 丢弃：推送 `EffectRequest::EmitPageOutcome(PageOutcomeNotice { outcome: PageOutcomeKind::Failed { reason: "分页回执已过期或与当前会话窗口不连续".into() }, .. })`；
     2. **`CoreEvent::Error`（`LoadOlderTranscriptPage` / `LoadTranscriptUntilSeq` / `LoadNewerTranscriptPage` / `LoadRemoteTranscriptPage`）（`reducer.rs`）**：
        - 从 `coord.older_in_flight.take()`（或未入背压的 `older_pending_dispatch.take()` / `newer_*` / `remote_in_flight_pages`）拿到**精确失败的那笔 `ActivePageRequest`**（包含真实的 `consumer`、`host_id`、`thread_id`、`direction`、`cursor_seq`、`generation`！），推送 `EffectRequest::EmitPageOutcome(PageOutcomeNotice { outcome: PageOutcomeKind::Failed { reason: message.clone() }, .. })`！彻底终结无目标本地错误张冠李戴到后排线程 `B` 或串扰 `LibraryInspector` 的根因！
     3. **同步无通道 / 立即 `Disconnected` / 退出拒绝（`dispatch.rs`）**：
        - `enqueue_or_dispatch_page`、`dispatch_tracked_read_command`、`LoadRemoteTranscriptPage` 遇到无 live transport 或 `Err(CommandSendError::Disconnected)` 时，在释放协调器槽位后**立即同步调用 `ui.page_outcomes.notify(ui, &failed_notice)`**！
     4. **异步断连、事件通道关闭、背压重试耗尽、`Lagged` 丢弃在途请求、恢复失败中止、`invalidate_page_consumer_and_pump` 取消未完成请求（`dispatch.rs` + `pump.rs`）**：
        - `fail_all_reads_on_disconnect`、`fail_reads_on_unconfirmed_recovery_abort`、`on_read_track_released`（`exhausted_reads` / `disconnected_reads` / `stale_reads_dropped`）、`invalidate_page_consumer_and_pump`、`reset_in_flight_reads_on_lagged`（仅针对被 `take()` 丢弃且不再重排的 `lost` `in_flight` 请求；保留排队等快照的 `queued_*` 后继不要误杀，除非后续 `fail_fenced_reads_on_recovery_abort` / `disconnect` 真正放弃它们！）、`handle_event_channel_closed`：
        - 全部收集被释放的 `ActivePageRequest` 列表，在释放 `page_coordinator` 借用后逐条调用 `ui.page_outcomes.notify(ui, &PageOutcomeNotice { outcome: Failed { reason }, .. })`（或在 reducer/pump effects 中统一投递）！

---

## 二、彻底闭环 `B03`：审批错误唯一归因、区分已受理与背压未送出、出队前强制核对 attempt token

1. **在 `UiStore` / `TransientState`（`store/mod.rs`）严格区分「已送达 Core 在途」与「背压排队未送出」**：
   - 新增 `pub accepted_interaction_attempts: HashMap<SharedInteractionKey, u64>`（仅当 `try_send` 真正返回 `Ok(Queued | Coalesced)` 时才登记 `(key, attempt_seq)`！仍在 `pending_backpressure` 排队的命令只留在 `queued_approval_attempts`，**绝不放入 `accepted_interaction_attempts`**！）；
   - 新增辅助方法：
     - `mark_interaction_attempt_accepted(&self, key: SharedInteractionKey, attempt_seq: u64)`
     - `is_interaction_attempt_active(&self, key: &SharedInteractionKey, attempt_seq: u64) -> bool`（核对 `shared_interaction_submissions.get(key) == Some(InFlight)` 且 `shared_interaction_attempt_tokens.get(key) == Some(&attempt_seq)`）
     - `is_approval_queued_unaccepted(&self, key: &SharedInteractionKey) -> bool`（当前 `InFlight` 且存在于 `queued_approval_attempts`、尚未进入 `accepted_interaction_attempts`）
   - 在 `clear_interaction_submission`、`clear_interaction_submissions_matching`、`fail_interaction_submission*` 中同步清理 `accepted_interaction_attempts` 与 `queued_approval_attempts` 中对应项。
2. **唯一错误归因入口（`reducer.rs` 唯一归因，`features/cards/mod.rs` 仅镜像共享锁）**：
   - 修改 `store/mod.rs::fail_interaction_submissions_on_core_error`：
     - **只从 `accepted_interaction_attempts`（真正已送入 Core 的在途审批）中筛选候选**！背压队列中尚未送出的审批 `B` 绝不参与 Core 错误候选匹配，因此当已受理的 `A` 报错时，候选集只有 `{A}`（`len == 1`），100% 精确只解锁 `A`，`B` 的 `InFlight` 锁与排队命令纹丝不动！
     - 若同一范围（如本地同时有两笔**均已送达 Core** 的审批 `A1`、`A2`，或同一远端 `(host, thread)` 同时有两笔**均已送达 Core** 的交互）出现无法唯一归因的歧义错误（`accepted_candidates.len() > 1`）：
       - 标记这些歧义候选进入 `uncertain_accepted_interactions: HashSet<SharedInteractionKey>`，并在 `reducer.rs` 触发一次只读权威状态刷新（本地发 `EffectRequest::DispatchTrackedRead` 或普通读 `UiCommand::LoadInitialState`；远端对 `(err_host, err_tid)` 发 `UiCommand::OpenRemoteThread` 重同步），待快照落地时按权威 `pending_interactions` 精确对账解锁（仍 pending 的置 `Failed("状态核对后该审批仍未生效，请重试")`，已解决的清除锁）！
   - 修改 `features/cards/mod.rs`：
     - 在 `wo-209-cards` 的 `CoreEvent::Error` 观察器（`cards/mod.rs:1126-1131`）中：**彻底删除对 `ui.fail_interaction_submissions_on_core_error` 的重复调用**，并修改 `CardDomainStore::handle_core_error`：
       - 对于 `SubmissionKind::Approval`（`ResolveApproval*` 及审批类 `ResolveRemoteInteraction`）：**不再自行独立猜测候选并调用 `ui.fail_interaction_submission`**！改为直接扫描 `self.submissions` 中处于 `Submitting` 的审批项，读取父层 `ui.interaction_submission_state(&key.to_shared_key())`：若父层已被 `reducer.rs` 置为 `Some(SharedSubmissionState::Failed(msg))` 则镜像同步 `rec.status = SubmissionStatus::Failed(msg)` 并弹错误 Toast；若父层仍为 `InFlight` 则保持不动！
       - 对于 `SubmissionKind::Question`（`ResolveQuestion` / `ResolveMultiQuestion` / `CancelQuestion`，以及非审批类的 `Question` 远端交互）：保持单候选安全解锁，且绝不触碰 `ui.shared_interaction_submissions` 中的审批锁！
3. **背压队列出队发送前强制核对原 `attempt_seq`（`bridge/dispatch.rs::retry_backpressured_with`）**：
   - 在 `retry_backpressured_with` 中，遇到审批命令（`shared_interaction_key_for_command(&entry.command)` 为 `Some(key)`）时：
     - **在调用 `try_send` 之前**，先查看队首对应的 `queued_approval_attempts` token（新增 `peek_queued_approval_attempt(&key)` / `take_queued_approval_attempt(&key)`）：若该 `(key, token)` 已不再是当前活跃 `InFlight` 锁（例如已被撤回、断连解锁或已被新尝试替换），**立即丢弃该条旧 `entry`，绝不调用 `try_send`**！
     - 仅当 `(key, token)` 仍有效且 `try_send` 返回 `Ok(_)` 时，才消费 `queued_approval_attempts` 并调用 `ui.mark_interaction_attempt_accepted(key, token)`！

---

## 三、彻底闭环 `B04`：前序写命令等待人工处理时，后排未送达导入与审批提供持久撤回/恢复入口

1. **父层原子按批次/按 attempt 撤回 API（`store/mod.rs` + `bridge/dispatch.rs`）**：
   - 在 `UiStore` / `bridge::dispatch` 提供：
     - `ui.is_import_batch_queued_unaccepted(batch_seq: u64) -> bool`（检查 `batch_seq` 仍在 `pending_import_batches` 且对应 `ImportLocalSessions` 仍在 `pending_backpressure` 中尚未送出）；
     - `ui.has_manual_blocked_write_head() -> bool`（`!ui.exhausted_backpressure.borrow().is_empty()`）；
     - `bridge::dispatch::withdraw_queued_import_batch(ui: &UiStore, batch_seq: u64) -> bool`（并通过 `UiIntent::Custom { domain: "commands", action: "withdraw_queued_import", payload: Some(batch_seq.to_string()) }` 或 `commands` intent handler + `dispatch.rs` 辅助函数接入）：
       - 仅当该批次仍在 `pending_backpressure` 未送出时：从 `pending_backpressure` 中精确移除该条 `ImportLocalSessions`（**保持前序 `exhausted_backpressure` 与其他排队写命令的原顺序完全不变**！），移除 `pending_import_batches` 中该 `batch_seq`，清除 `last_import_dispatch_receipt`（若匹配），写入 `record_import_terminal_failure(batch_seq, "已撤回排队等待中的导入请求")` 并提交 `dirty.overlay = true; dirty.transient = true`；确保后续即便重试前序写命令，**已撤回的导入也绝不会被重放**！
     - `bridge::dispatch::withdraw_queued_approval(ui: &UiStore, key: &SharedInteractionKey) -> bool`（并通过 `UiIntent::Custom { domain: "cards", action: "withdraw_queued_approval", payload }` 或共享辅助函数暴露，供 `209` 卡片及下游 `213h` 的 `211` 详情共用！可在 `contracts/ports.rs` 或 `bridge::dispatch` 公开 `pub fn withdraw_queued_approval(ui: &UiStore, key: &SharedInteractionKey) -> bool`）：
       - 仅当 `ui.is_approval_queued_unaccepted(key)` 为真时：从 `pending_backpressure` 中精确移除该 `key` 对应的未送出审批命令（保持其余写命令顺序不变），取出 `take_queued_approval_attempt(key)` 并调用 `fail_interaction_submission_if_attempt(key, token, "已撤回排队等待中的审批决定，可重新选择".into())`，提交 `dirty.workspace = true; dirty.transient = true`！
2. **导入弹窗持久可达 UI 与 Esc 安全撤回（`features/commands/{import_modal.rs, mod.rs}`）**：
   - 当 `imp.importing == true` 且当前批次处于 `ui.is_import_batch_queued_unaccepted(batch_seq)`（尤其是 `ui.has_manual_blocked_write_head()` 前序写命令阻塞时，哪怕 5 秒 Toast 早已过期消失！）：
     - 在导入弹窗内渲染**常驻可见的队列阻塞提示条与操作按钮**（字号 `>= 15px`）：
       1. `撤回本次导入`（test_id `"btn-import-withdraw-queued"`）：调用 `withdraw_queued_import_batch` 立即原子撤回未送达导入、解除 `importing = false`，使用户可立即关闭弹窗或修改勾选后重新提交（重试后仅投递恰好 1 次）；
       2. 当 `ui.has_manual_blocked_write_head()` 为真时，同时提供 `重试阻塞队列`（test_id `"btn-import-retry-blocked-queue"`）：触发重发 `exhausted_backpressure` 与后续排队命令（恢复通道后按序先发前序写命令、再将本批导入恰好送出 1 次）！
3. **209 审批卡片持久撤回入口（`features/cards/approval.rs`）**：
   - 当某张审批卡片处于提交中且 `ui.is_approval_queued_unaccepted(&shared_key)` 为真时，在卡片状态区旁渲染常驻可见的 `撤回排队` 按钮（test_id `"btn-card-withdraw-queued-approval"`，字号 `>= 15px`），点击即调用 `withdraw_queued_approval(&cx.store, &shared_key)` 并同步 `domain.reconcile_failed_from_shared`，让用户在 Toast 过期后依然能安全撤回并重新决策！

---

## 四、彻底闭环 `B05` & `N09`：已受理导入/审批跨 `Lagged` 或事件通道关闭的结果未知解锁 + 远端新稿来源区分

1. **已受理导入的结果未知（`OutcomeUncertain`）状态与安全退出（`B05`）**：
   - 在 `TransientState`（`store/mod.rs`）追踪 `pub accepted_in_flight_import_seq: Option<u64>` 与 `pub import_lagged_while_in_flight: bool` 及 `pub import_uncertain_outcome: Option<(u64, String)>`：
     - 当 `ImportLocalSessions` 首次 `try_send` 返回 `Ok(_)`，或在 `retry_backpressured_with` 中从背压队列成功送出 `Ok(_)` 时，记录 `accepted_in_flight_import_seq = Some(batch_seq)`；
     - 当收到 `CoreEvent::LocalSessionsImported` 或 `CoreEvent::Error { operation: "ImportLocalSessions*", .. }` 时，清除 `accepted_in_flight_import_seq = None; import_lagged_while_in_flight = false;`；
     - **路径 A（`SubscriberFrame::Lagged` → `CoreEvent::InitialStateLoaded`）**：
       - `pump.rs` 收到 `SubscriberFrame::Lagged` 时，若 `accepted_in_flight_import_seq.is_some()`，置 `import_lagged_while_in_flight = true`；
       - `reducer.rs` 处理 `CoreEvent::InitialStateLoaded` 时，若 `import_lagged_while_in_flight` 为真（说明完成或失败回执可能在 `Lagged` 区间丢失），取出 `batch_seq = accepted_in_flight_import_seq.take()`、复位 `import_lagged_while_in_flight = false`，写入 `import_uncertain_outcome = Some((batch_seq, "事件流重同步期间导入回执已跳过，已按最新会话快照刷新状态；请核对列表后再决定是否操作".to_owned()))`，置 `dirty.overlay = true; dirty.transient = true`！
     - **路径 B（事件订阅通道关闭 `pump.rs::handle_event_channel_closed`）**：
       - 先调用 `fail_queued_import_and_approvals_on_disconnect(ui, "后台事件通道已关闭，未送达请求已取消")` 清理所有**未送出**队列项；
       - 若仍有**已受理**的 `accepted_in_flight_import_seq.take()`，写入 `import_uncertain_outcome = Some((batch_seq, "事件订阅通道已关闭，已受理导入的执行结果未知；弹窗已解锁可安全退出，请勿盲目重复导入".to_owned()))` 并置 `dirty.overlay = true; dirty.transient = true`！
       - 对所有仍在 `accepted_interaction_attempts` 中的已受理审批，统一转为 `SharedSubmissionState::Failed("事件订阅通道已关闭，已受理审批结果未知，请重连刷新状态核对后再操作")` 并置 `dirty.workspace = true; dirty.transient = true`！
   - 在 `features/commands/{mod.rs, import_modal.rs}` 中新增 `consume_import_uncertain_outcome(ui, state)`（在 `sync_overlay_transitions`、`InitialStateLoaded` 观察器及 `mount` 时调用）：
     - 立即将 `imp.importing = false` 解锁（恢复 `Esc`、遮罩、关闭按钮可安全退出！），清空 `import_origin_target`（**绝不盲目自动跳转，也绝不自动重放 `ImportLocalSessions`**！），将提示写入 `imp.error_message`（或状态横幅）并弹 Warning Toast；
     - 同时根据当前权威 `ui.model.borrow().threads` 更新候选列表的已导入标记，并在通道仍存活（`!*ui.transport_disconnected.borrow() && ui.core.is_some()`）时自动发起一次只读 `UiCommand::ScanLocalSessions { roots: None }` 刷新磁盘/库对照结果！
2. **已受理审批跨 `Lagged -> InitialStateLoaded` / 快照重同步对账（`B05` 审批侧）**：
   - `pump.rs` 收到 `Lagged` 时，将当前 `accepted_interaction_attempts` 中的所有 key 记入 `uncertain_accepted_interactions`；
   - `reducer.rs` 在 `InitialStateLoaded`、`ThreadSelected`、`RemoteThreadOpened`、`RemoteThreadResynced` 落地权威模型后：对账 `accepted_interaction_attempts` / `uncertain_accepted_interactions`：
     - 若对应线程已加载且该 `interaction_id` 已不在 `pending_interactions` 中（说明后台已执行成功）-> `clear_interaction_submission(&key)`；
     - 若该 key 处于 `uncertain_accepted_interactions` 且权威快照中该 `interaction_id` **仍然在 `pending_interactions` 中** -> 转为 `SharedSubmissionState::Failed("状态重同步后确认该审批仍待处理，请手动重新提交")`（绝不自动重放写入！）。
3. **`N09`：导入来源完整区分「本地空白新稿」与「远端新建草稿」（`features/commands/{import_modal.rs, mod.rs}`）**：
   - 在 `ImportOriginTarget` 中补充 `is_remote_new_draft: bool`（以及远端新稿的 `(host_id, shared_workspace_id)`，从 `model.remote_new_thread_draft` 读取）！
   - 当发起导入时处于 `remote_new_thread_draft.is_some()`，记录 `is_remote_new_draft = true`，与本地空白新稿（`active_thread_id == None && active_remote_thread == None && remote_new_thread_draft == None`）严格区分；若等待期间在本地空白、远端新建草稿、远端会话或本地会话之间发生了任何切换，`matches_current(&model)` 严格返回 `false`，绝不误跳抢焦点！

---

## 五、必须新增的高强度回归单元测试

1. **`B01` & `B02` 父层测试**（写入 `store/mod.rs` 或 `features/commands/tests.rs` / `contracts/ports.rs` 的 `#[cfg(test)]`，注意**不要修改不在白名单内的 `bridge/mod.rs`**，可在 `bridge/dispatch.rs` 或 `bridge/reducer.rs` 或 `bridge/pump.rs` 内新增小型 `#[cfg(test)] mod wave2b_r2_tests`！）：
   - 线程 `A`、`B`、`C` 连续派发 `LoadOlderTranscriptPage`：`A` 在途（gen 1）、`B` 队首、`C` 队尾不覆盖 `B`；当 `A` 返回有效页时，**不被 `B`/`C` 的代次误杀**，`A` 页面成功落地到 `ui.model` 并收到 `PageOutcomeNotice::Landed(A)`，同时自动推进派发 `B`，`B` 落地后再推进 `C`；
   - `A` 在途、`B` 排队时 `A` 返回无目标 `CoreEvent::Error { operation: "LoadOlderTranscriptPage" }`：`PageOutcomeNotice::Failed` 精确指向 `A`（绝不指向 `B`），并正常推进 `B`；`LibraryInspector` 报错精确标记 `consumer: LibraryInspector`；
   - 远端同游标 `LoadRemoteTranscriptPage` 并发去重、`RemoteTranscriptPageLoaded` 触发 `Landed`、错误触发 `Failed`；
   - 同步无通道断连、背压 5 次重试耗尽、异步断连、`handle_event_channel_closed`、`Lagged` 丢弃在途读请求：均精确收到一次 `PageOutcomeNotice::Failed`。
2. **`B03` 测试**（`features/cards/tests.rs` + `bridge` 内测试）：
   - 209 卡片提交本地审批 `A`（已受理工单）、211/另一入口提交本地审批 `B`（进入背压队列未送出）：注入无目标 `CoreEvent::Error { operation: "ResolveApproval" }`，断言**仅 `A` 解锁置 `Failed`，`B` 仍保持 `InFlight` 且锁定**；
   - 反向顺序（详情提交 `A` 已受理、卡片提交 `B` 背压排队）及双详情并发受理歧义错误触发快照对账；
   - 若 `B` 在排队期间被撤回或解锁，随后恢复通道排空背压队列，断言**已失效旧决定投递次数为 `0`**，用户重新提交相反决定仅投递 `1` 次新决定。
3. **`B04` 测试**（`features/commands/tests.rs` + `features/cards/tests.rs`）：
   - 前序 `SaveDraft` 耗尽进入 `exhausted_backpressure`（模拟 5s Toast 已过期清空），随后提交 `ImportLocalSessions`（及后排审批）：断言 `importing == true` 且 `is_import_batch_queued_unaccepted == true`；点击持久入口 `withdraw_queued_import_batch` 后立即解锁 `importing == false`、Esc 可关闭、前序 `SaveDraft` 仍保留在 `exhausted_backpressure`；随后恢复通道重试前序 `SaveDraft`，断言已撤回导入**0 次重放**，用户手动再点导入**恰好投递 1 次**；后排审批 `withdraw_queued_approval` 同测。
4. **`B05` & `N09` 测试**（`features/commands/tests.rs` + `features/cards/tests.rs`）：
   - 导入已受理（`Accepted`）后不送 `LocalSessionsImported`，分别走：(a) `SubscriberFrame::Lagged` → `CoreEvent::InitialStateLoaded`；(b) `PumpDriver::handle_event_channel_closed`：断言两种场景下导入弹窗均解除 `importing == false`、Esc 可安全退出、**0 次自动重放 `ImportLocalSessions`**，存活通道下触发只读 `ScanLocalSessions` 核对；已受理审批在 `Lagged -> InitialStateLoaded`（快照仍 pending vs 已解决）与通道关闭下均正确收敛不重放；
   - `N09`：从 `remote_new_thread_draft` 打开导入弹窗后切到本地空白新稿（或反向），导入完成不误跳本地线程。

## 六、交付检查清单
1. 对本单修改的全部 `.rs` 文件运行 `rustfmt --edition 2024 --check`，确认退出码 `0`；
2. 运行 `git diff --name-only 46937f94..HEAD` 确认 100% 严格落在白名单内，`git diff --check` 无输出，`git status --short` 为空；
3. **严禁运行任何 `cargo` / `rustc` 命令**；
4. `git commit` 提交到 `wo/213f-wave2b-r2-parent-bridge-closure`，在回复中汇报精确 `HEAD SHA`、改动文件列表与 `B01`~`B05` + `N01`/`N09` 逐项实现证据。
