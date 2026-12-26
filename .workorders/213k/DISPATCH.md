# 派工任务书：`213k` — `F-Wave2B` R4 父层桥接/事件泵/卡片/导入全量 P1 阻塞项闭环（`E01`/`E02`/`E04`~`E07` + `F09`/`F11`~`F15`）

- **基线与工作树**：切自 `feat/nsh-migration @ 6451bb2058326dff85d5b44e34b67bdcc37eec6c`；专属隔离工作树 `D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__213k-wave2b-r4-bridge-cards-commands`（分支 `wo/213k-wave2b-r4-bridge-cards-commands`）。
- **参考审计报告**：务必先完整精读 `D:/WorkSpace/Everything/gpui-harness-workbench/.workorders/F-Wave2B/AUDIT_REPORT_R4.md` §二（`E01`~`E07`）与 §五（`F09`、`F11`~`F15`）。
- **严格可写白名单（与并行工单 `213l` 100% 零文件重叠）**：
  1. `crates/app-nsh/src/store/mod.rs`
  2. `crates/app-nsh/src/bridge/dispatch.rs`
  3. `crates/app-nsh/src/bridge/pump.rs`
  4. `crates/app-nsh/src/bridge/recovery.rs`
  5. `crates/app-nsh/src/bridge/reducer.rs`
  6. `crates/app-nsh/src/features/cards/**`
  7. `crates/app-nsh/src/features/commands/**`
  - **严禁**修改其他任何文件（尤其严禁改 `crates/core/**`、`bridge/mod.rs`、`contracts/**`、`features/{workspace,message_extras,transcript,composer,auxiliary,sidebar}/**`）！
  - **跨工单签名兼容铁律**：`213l` 基于 `6451bb20` 并行开发，严禁删除或改变 `PageCoordinatorState` 既有公开字段/方法的签名（`older_in_flight`、`older_pending_dispatch`、`newer_in_flight`、`newer_pending_dispatch`、`remote_in_flight_pages`、`remote_pending_dispatch_pages`、`remote_queued_pages`、`is_generation_valid`、`is_page_active_for`、`is_exact_page_active` 等必须 100% 保持原签名；若需键升级请新增字段或辅助方法），且严禁增删 `ActivePageRequest`、`BackpressuredCommand`、`ReadTrackMeta`、`PageConsumer`、`UiIntent`、`PageOutcomeNotice` 的字段或变体！
- **绝对红线**：
  - **严禁运行任何 `cargo` / `rustc` 命令**（编译和单测由主监督 S 统一串行执行）；允许 `rustfmt --edition 2024 --check`、`rg`、`git`；严禁调用交互式提问或子代理委派工具；
  - **生产代码零新增禁用调用**：严禁在非 `#[cfg(test)]` 代码中新增 `.unwrap()` / `.expect(...)` / `panic!` / `todo!` / `unimplemented!` / `unreachable!()`；UI 字号 `>= 15px`。

---

## 必须 100% 根治闭环的全部条目

### 1. `E01`（`bridge/pump.rs:1154–1184`）：彻底消除 `Lagged` 恢复成功路径的 `transient` `RefCell` 双重借用 panic
- **根因**：`InBandRecoveryAdvance::ActiveThread` 分支写了 `if let Some(lag_ticket) = ui.transient.borrow_mut().pending_lag_active_reload_ticket.take() { ... }`——Rust 临时值延长规则使 `RefMut<TransientPayloads>` 存活到整个 `if let` 分支末尾，而块内 `ui.reconcile_local_threads_interactions` / `ui.reconcile_remote_thread_interactions` 首行即执行 `self.transient.borrow()`（即便前序 `InitialStateLoaded` 已清空受理表仍会必崩！）。
- **精确修复**：
  - 将 `take()` 提取到独立语句提前释放 `RefMut`：
    ```rust
    let lag_ticket = ui
        .transient
        .borrow_mut()
        .pending_lag_active_reload_ticket
        .take();
    if let Some(lag_ticket) = lag_ticket { ... }
    ```
  - 全局排查本单修改的 7 个路径内所有 `if let ... = ...borrow_mut()` / `match ...borrow_mut()` / `while let ... = ...borrow_mut()`，确保零跨块持 `RefMut` 重入！

### 2. `E02` + `R-213i #1` + `F14` + `F15`（`store/mod.rs` + `bridge/{dispatch,reducer,pump}.rs`）：远端消歧确认读完整纳入分页槽生命周期、防双回包误吃后继、逐代次 `Lagged` 失效与辅助表清理
- **`E02` 修复 1（确认读纳入 `remote_pending_dispatch_pages -> remote_in_flight_pages` 跟踪，背压耗尽必释放槽位并发 `Failed`）**：
  - 新增 `remote_disambiguation_keys: HashSet<(String, String, PageDirection, u64)>`（以 `(host_id, thread_id, direction, generation)` 为键，替代仅以 `u64` 为键的跨方向碰撞风险，关闭 `R-213i #1`；保留原 `remote_disambiguation_retried` 字段同步或兼容清理）。
  - 当 `CoreEvent::Error("LoadRemoteTranscriptPage(h/t)")` 命中在途 `p_req` 且 `abandoned_or_twin > 0`、尚未对该 `(h, t, p_req.direction, p_req.generation)` 做过消歧确认读时：
    - 登记 `remote_disambiguation_keys.insert((h, t, p_req.direction, p_req.generation))`，消费 1 个 `abandoned`（或 `twin`）计数；
    - **将 `(p_req, p_sw)` 从 `remote_in_flight_pages` 移回 `remote_pending_dispatch_pages` 队尾**（同时在 `coord.remote_disambiguating_pending_gens: HashSet<(String, String, PageDirection, u64)>` 标记该请求正在等待确认读派发），再通过 `EffectRequest::DispatchCommand(Box::new(build_remote_page_command(&p_req, p_sw)))` 派发确认读！
    - 这样：
      1) **若确认读正常被 Core 受理**：`dispatch_core_command_with_tracking` 自动调用 `promote_remote_pending_to_in_flight(h, t, dir, cursor)` 将 `(p_req, p_sw)` 升回 `remote_in_flight_pages`！此时若 `remote_disambiguating_pending_gens.remove(...)` 为 `true`，给 `coord.remote_duplicate_twin_counts[(h, t)] += 1`（上限 16；因为若刚才报错的是旧任务，`p_req` 原任务与确认读都在途，最多可能收到 2 份同游标回包！）；
      2) **若确认读在背压队列中耗尽 / 遇 `Lagged` 隔离 / 切视图排空**：`retry_backpressured_with` 的耗尽出口 `coord.take_remote_pending(h, t, dir, cursor)` **100% 命中并移除 `(p_req, p_sw)`**，向消费者发出唯一 `PageOutcomeNotice::Failed`、递补 `remote_queued_pages` 下一笔，并彻底释放同游标去重锁（若原 `p_req` 其实未死，耗尽移除 `disambiguating_pending` 时顺带 `note_abandoned_remote_in_flight(h, t)` +1 防迟到孤儿回包）！
      3) **若确认读尚卡在背压队列未送出，而原 `p_req` 的成功 `RemoteThreadResynced` 或错误先一步到达**：`RemoteThreadResynced` / `Error` 同时检查 `peek_remote_in_flight` 与处于 `remote_disambiguating_pending_gens` 的 `remote_pending_dispatch_pages` 项；命中时弹出 `(p_req, p_sw)`、**同步从 `ui.pending_backpressure` 剪除那条尚未送出的重复确认读 `LoadRemoteTranscriptPage`**，干净发出 `Landed` / `Failed` 并递补下一笔！
- **`E02` 修复 2（防双回包在 `abandoned == 0` 时提前拿走同方向后继页 `P_next`）**：
  - 在 `reducer.rs` 处理 `CoreEvent::RemoteThreadResynced`（`OlderHistoryPage` / `NewerHistoryPage`）时：
    - 方向不等（`p_req.direction != dir`）：**无条件不弹出 `p_req`**（无论 `abandoned`/`twin` 是否 `> 0`，异向分页绝不可能是 `p_req` 的回包；若 `abandoned` 或 `twin > 0` 则递减 1）；
    - 同方向时，计算**本次到达页自身**是否推进越过了 `p_req.cursor_seq`：
      - `Older`：`!has_more || earliest_seq.is_some_and(|s| s < p_req.cursor_seq)`（注意：不能单靠上一页早已合并进模型的 `merged_min_seq < p_req.cursor_seq` 放行，否则 `P1(before=50 -> 40..49, has_more=true)` 落地并推进 `P2(before=40)` 后，确认读重复返回 `40..49, has_more=true` 时 `earliest_seq = 40` 不满足 `< 40`！）；
      - `Newer`：`!has_more || latest_seq_in_page.is_some_and(|s| s > p_req.cursor_seq)`；
    - 若 `!this_page_satisfies_cursor` 且（`coord.abandoned_remote_count > 0` 或 `coord.duplicate_twin_count > 0` 或 `after_len == before_len && has_more`）：消费 1 个 `twin`/`abandoned` 预算，**绝不弹出当前在途后继 `P2`**，并标记本次远端分页事件已被父层隔离（不触发误导通知）！
    - 当 `P1` 正常 `Landed` 弹出时，不清空 `remote_duplicate_twin_counts[(h, t)]`（保留给随后可能到达的那 1 份确认读重复回包消费；仅当 `Error` 在无重发下结算终态或切换/关闭远端视图时清零 `remote_duplicate_twin_counts`）。
- **`E03` 父层配合**：
  - 在 `PageCoordinatorState` 新增 `pub last_page_event_isolated: bool`（在 `reduce()` 入口重置为 `false`；凡是 `RemoteThreadResynced(OlderHistoryPage|NewerHistoryPage)`、`OlderTranscriptPageLoaded`、`NewerTranscriptPageLoaded` 或分页 `CoreEvent::Error` 被父层判定为迟到旧回包/消歧中而**抑制未发终态**时置 `true`，且对被抑制的迟到分页 `CoreEvent::Error` 不弹误导全局错误 Toast）。
- **`F15` 修复（`Lagged` 逐笔标记 `invalidated_generations`，不越级推高 `min_valid_gen` 误杀重排队列项）**：
  - 在 `pump.rs::reset_in_flight_reads_on_lagged` 中：当 `lost = coord.older_in_flight.take()` / `newer_in_flight.take()` 存在时，**不再调用 `set_min_valid_generation(..., lost.generation + 1)`**（避免 `B4` 原位替换 `B2` 先于 `C3` 入途后遇 `Lagged` 把 `C3` 静默判无效跳过！），改为直接 `coord.invalidated_generations.insert((lost.consumer, dir, lost.generation))` 并 `coord.remove_request_tracking(...)`！这样 `B4` 精确失效，后排 `C3`（`gen = 3`）保持 `is_generation_valid == true`，恢复后正常派发并获得终态！
- **`F14` 修复（分页辅助表按生命周期对称释放与总键数有界）**：
  - 在 `PageCoordinatorState::invalidate_consumer`、`cancel_pending`、`take_next_queued` 跳过失效项等所有移除路径同步调用 `remove_request_tracking` 清理 `request_workspace_scopes`，并在 `abandoned_remote_in_flight_counts` / `remote_duplicate_twin_counts` 总目标键数超过 32 时淘汰非当前活动目标的旧键。

### 3. `E04`（`store/mod.rs` + `bridge/{recovery,pump,reducer,dispatch}.rs`）：本地水合核对许可绑定目标 `thread_ids` 集合，彻底免疫无关委派子线程 `PinnedThreadsHydrated` 偷票
- **根因**：`crates/core/src/command/session.rs` 在委派子线程状态变化时会主动发出未经请求的 `CoreEvent::PinnedThreadsHydrated { threads: vec![child_x] }`；原 `solicited_idle_hydrate_tickets` 仅按事件类型无条件 `pop_front()`，导致无关子线程 `X` 偷走 `{A, B}` 的单次放行许可与对账票据，随后真正到达的 `[A, B]` 水合回包被 `DropStale` 丢弃！
- **精确修复**：
  1. 将 `RecoveryCoordinator` 与 `UiStore` 中的水合许可升级为携带目标集合的 `SolicitedHydratePermit { pub ticket: u64, pub remaining_thread_ids: BTreeSet<String> }`（在 `dispatch_solicited_interaction_reconcile` 与背压重试受理 `HydratePinnedThreads { thread_ids }` 时传入完整 `(ticket, thread_ids)`）。
  2. 在 `RecoveryCoordinator::classify_incoming_event_with_context`：
     - **`!self.is_recovering()`（`Idle`）收到 `CoreEvent::PinnedThreadsHydrated { threads }`**：
       - 提取 `hydrated_ids: BTreeSet<&str> = threads.iter().map(|t| t.id.as_str()).collect()`；
       - 若 `threads.is_empty()` 且 `solicited_idle_hydrate_permits` 非空：说明队首 `HydratePinnedThreads` 查询的所有线程在 DB 中均已归档/不存在，弹出队首 `permit`，记录 `self.last_matched_hydrate_permit = Some((permit.ticket, permit.remaining_thread_ids))` 并返回 `Accept`；
       - 若 `!threads.is_empty()`：在 `solicited_idle_hydrate_permits` 中查找**首个与 `hydrated_ids` 有交集**的 `permit`：
         - **若无任何交集**（如无关委派子线程 `[X]`）：**绝不弹出、绝不消耗任何 `permit`**！置 `self.last_matched_hydrate_permit = None`，按原 `block_unsolicited_idle_hydrate` 规则返回（不破坏任何待核对许可）；
         - **若有交集**：计算本次实际覆盖集 `covered = hydrated_ids ∩ permit.remaining_thread_ids`，从 `permit.remaining_thread_ids` 中减去 `covered`（仅当 `permit.remaining_thread_ids` 减空时才移除该 `permit`，支持 `[A]` 先到、`[A, B]` 后到的分批/交叠覆盖！），记录 `self.last_matched_hydrate_permit = Some((permit.ticket, covered))` 并返回 `Accept`！
     - **`RecoveryStage::AwaitingPinnedHydration` 收到 `CoreEvent::PinnedThreadsHydrated { threads }`**：
       - 在 `RecoveryCoordinator` 记录本轮恢复实际请求的 `expected_recovery_hydrate_ids: BTreeSet<String>`（含 `pump.rs:1099` 并入的 `missing_uncertain_locals`）；
       - 若 `!threads.is_empty()` 且 `!expected_recovery_hydrate_ids.is_empty()` 且 `threads` 与 `expected_recovery_hydrate_ids` **完全无交集**（恢复期间穿插了无关委派子线程 `X` 的摘要）：直接忽略该恢复推进（返回 `DropStale` 或不结束 `AwaitingPinnedHydration`、不消耗 `pending_lag_hydrate_reconcile_ticket`），继续等待真正覆盖恢复水合集合的回包！
  3. **统一分类器与 `reducer.rs` 的票据传递**：
     - 在 `PumpDriver::apply_sequenced_event` 调用 `reduce()` 前，把 `self.recovery.take_last_matched_hydrate_permit()` 写入 `ui.transient.borrow_mut().current_frame_matched_hydrate_permit`；
     - `reducer.rs` 处理 `CoreEvent::PinnedThreadsHydrated { threads }` 时优先消费 `current_frame_matched_hydrate_permit`（直调 `reduce` 的单测回退按同样的 `hydrated_ids` 交集规则匹配 `ui` 内的 `accepted_solicited_hydrate_permits`）：仅对 `covered_ids` 以 `Some(ticket)` 结算（若 `threads.is_empty()` 说明被查线程已非活跃，同步清理 `covered_ids` 的残留交互锁）；若 `Error("HydratePinnedThreads")` 到达则回收队首孤儿 `permit`。

### 4. `E05` + `E06` + `F09` + `F12` + `F13`（`store/mod.rs` + `bridge/{dispatch,reducer}.rs`）：禁止后台核对切走用户当前远端会话 + 同远端会话交互写单飞串行与未决写保护
- **`E05` 修复（后台远端核对绝不抢占/关闭用户正在查看的其他会话）**：
  - `crates/core` 的 `OpenRemoteThread(H, A)` 会在连接 `A` 之前无条件调用 `close_active_remote_thread_view()` 关闭用户正在查看的远端会话 `B`！
  - 因此：
    1) 新增判定 `ui.is_currently_viewing_remote_thread(host_id, thread_id) -> bool`：当 `latest_selection` 为 `Some(sel)` 时严格要求 `sel.matches_remote(host_id, thread_id)`；当 `latest_selection` 为 `None` 时要求 `model.active_thread_id.is_none()` 且 `model.active_remote_thread` 匹配 `(host_id, thread_id)`。
    2) 在 `dispatch_solicited_interaction_reconcile`（自动歧义错误核对）中：对每个远端目标 `(H, sw, T)`，**仅当 `ui.is_currently_viewing_remote_thread(&H, &T)` 为 `true` 时**才自动派发 `UiCommand::OpenRemoteThread`！若用户已切到远端 `B`、本地会话或新建会话（非 `(H, T)` 活动视图），**绝不派发 `OpenRemoteThread(H, T)`**，而是将 `ticket` 记入 `tr.deferred_remote_reconcile_tickets.insert((H, T), ticket)`，保持 `A` 的不确定锁安全锁定，待用户后续主动切回 `(H, T)` 触发 `OpenRemoteThread(H, T)` 时自动激活该 `ticket` 完成核对！
    3) 在 `bridge/dispatch.rs::is_ordinary_navigation_command_valid` 中：**撤销对后台 `has_queued_remote_reconcile_open` 的跨会话放行**！若用户在核对 `OpenRemoteThread(H, A)` 尚处背压队列时切到了 `B`，`prune_invalid_navigation_backpressure` / `retry_backpressured_with` 必须立即剪除背压中的 `OpenRemoteThread(H, A)` 并将其票据转入 `deferred_remote_reconcile_tickets[(H, A)]`，保证背压重试也**绝不关闭 `B`**！
    4) 手动点击卡片「刷新核对状态」（`request_manual_interaction_reconcile`）：若目标为远端 `(H, T)` 且当前并非正在查看 `(H, T)`，则仅当用户就在 `(H, T)` 视图内（或同步更新 `latest_selection` 显式导航切回 `(H, T)`）时才发 `OpenRemoteThread`，且手动刷新将 `skip_prior_opens` 置 `0`（关闭 `F13` 手动刷新边界）。
- **`E06` 修复（按 `(host_id, thread_id)` 串行化远端交互写命令 + 在途未决写计数双重保护）**：
  1. **源头消除同 `(H, T)` 并发无 ID 错误歧义**：
     - 在 `TransientPayloads` 新增 `serialized_remote_interactions: HashMap<(String, String), VecDeque<(SharedInteractionKey, u64, UiCommand)>>`；
     - 在 `bridge/dispatch.rs` 处理 `UiIntent::ResolveApproval` / `UiIntent::SubmitQuestion`（当目标为远端 `host_id: Some(H), thread_id: T`）时：先拿共享锁 `attempt_seq`；检查当前 `(H, T)` 是否已有已受理在途的远端交互写（`ui.has_accepted_remote_interaction_in_flight(&H, &T)`）或已在背压/串行队列中的前序远端交互写：
       - 若无：正常派发至 Core；
       - 若有：**暂不送入 Core**，而是排入 `serialized_remote_interactions[(H, T)]` 并登记 `record_queued_approval_attempt(key, attempt_seq)`（使 `is_approval_queued_unaccepted(&key) == true`，卡片可随时点「撤回排队」`withdraw_queued_approval` 安全撤回且 0 次网络发送！）；
     - 当前序已受理远端交互收到 `CoreEvent::RemoteInteractionResolved { host_id: H, thread_id: T, .. }` 或 `CoreEvent::Error("ResolveRemoteInteraction(H/T)")` 结算后（以及前序项被撤回时），自动从 `serialized_remote_interactions[(H, T)]` 弹出队首仍 `is_interaction_attempt_active` 的下一笔远端交互送入 Core！（断连/主机移除/吊销时同步将队列内未送出项置 `Failed` 清空）。
  2. **兜底防提前解锁（即便测试直接向 `UiStore` 注入 `>= 2` 笔已受理远端交互，核对快照早于另一笔网络写完成也绝不提前解锁未决写！）**：
     - 维护每个 `(host_id, thread_id)` 的已受理未结算网络写计数 `remote_unsettled_write_counts: HashMap<(String, String), usize>`：
       - `mark_interaction_attempt_accepted`（远端键）：`+1`；
       - `CoreEvent::RemoteInteractionResolved(H, T, id)`（若命中已受理键）：`-1` 并清锁；
       - `CoreEvent::Error("ResolveRemoteInteraction(H/T)")`：`-1`！
     - **抽屉原理精确结算与未决写保护**：
       - 设当前 `(H, T)` 剩余已受理键集合为 `C`（大小 `|C|`），剩余仍在网络路上的未决写数为 `in_flight_writes = remote_unsettled_write_counts[(H, T)]`（恒有 `in_flight_writes <= |C|`，`errors_unattributed = |C| - in_flight_writes`）：
       - 当 `in_flight_writes == 0` 且 `|C| > 0`（例如 `A` 先报错使 `in_flight_writes: 2 -> 1`，随后 `Q` 成功返回 `RemoteInteractionResolved(Q)` 使 `Q` 移出 `C` 且 `in_flight_writes: 1 -> 0`，此时 `C = {A}` 仅剩已报错项；或两笔都报错使 `in_flight_writes: 2 -> 1 -> 0`）：无需任何猜测，`C` 中剩余项 **100% 必为已失败项**，立即精确解锁为 `Failed`！
       - **反之，只要 `in_flight_writes > 0`（说明至少还有 1 笔远端写请求仍在网络飞行中尚未抵达或尚未返回！）**：即便此时先收到了一份 `RemoteThreadOpened` / `RemoteThreadResynced` 权威快照，对于快照中已消失的交互可正常清锁（并相应扣减 `in_flight_writes`），但**对于快照中仍处于 `pending_interactions` 的不确定项，在 `in_flight_writes > 0` 期间绝对禁止解锁为 `Failed`**（保留 `uncertain` 锁并保留核对票据，直到在途未决写返回或 `in_flight_writes == 0` 时再精确解锁失败项）！
- **`F09` 父层配合 + `F12` 文案对齐**：
  - `F09`：在 `reducer.rs` 处理 `CoreEvent::RemoteInteractionResolved` 调用 `model.apply_remote_interaction_resolved` **之前**，先从 `accepted_interaction_attempts` / `active_remote_thread` / `host_state.pending_interactions`（仅当该 `(host, tid, iid)` 唯一对应一个 workspace 时）提取 `resolved_sw: Option<String>` 存入 `ui.record_resolved_remote_interaction_workspace(host_id, thread_id, interaction_id, resolved_sw)`（有界 32 条）；并在 `reconcile_remote_thread_interactions_with_pending` 中，若同一 `(host, tid)` 存在多个不同 `ksw` 的已受理项且传入 `sw == None`，不跨工作区盲目解锁。
  - `F12`：`bridge/dispatch.rs` 中撤回排队与背压耗尽的失败原因/Toast 按 `SharedInteractionKind::Question` vs `Approval`（或命令变体）区分「问答提交」与「审批」。

### 5. `E07` + `F11`（`store/mod.rs` + `bridge/{dispatch,reducer,pump}.rs` + `features/commands/{mod,import_modal,tests}.rs`）：跨批次迟到导入回执隔离（绝不误结算新批次 B 或错误导航）+ 事件通道关闭全入口禁死扫描
- **`E07` 根因**：批次 `A` 已受理念因 `Lagged` + 恢复中止被解锁为 `OutcomeUncertain`，但 Core 后台解析线程仍在跑 `A`；用户重扫后提交新批次 `B` 并获受理（`imp.importing = true`，绑定 `OriginB`）；随后 `A` 先完成并发出无 `batch_id` 的 `CoreEvent::LocalSessionsImported(outcome_A)`（或 `Error("ImportLocalSessions")`），UI 误将其当作 `B` 的终态，提前解除 `B` 的 `importing`、关闭弹窗并错误跳转到 `A` 的首条会话！
- **精确修复**：
  1. 在 `UiStore`（`TransientPayloads`）维护已受理未终结的导入批次队列 `accepted_import_batches: VecDeque<AcceptedImportBatch>`：
     ```rust
     pub struct AcceptedImportBatch {
         pub seq: u64,
         pub item_count: usize,
         pub session_keys: BTreeSet<(HarnessKind, String)>, // (item.harness, item.external_session_id.trim())
         pub external_ids: BTreeSet<String>,
         pub marked_uncertain: bool,
     }
     ```
     - 当 `UiCommand::ImportLocalSessions { items, .. }` 被 Core 受理（直接受理或背压重试受理）时，登记该批次的 `(seq, items)` 到 `accepted_import_batches`；
     - 当 `Lagged` -> `InitialStateLoaded` 或 `Lagged` -> 恢复中止将当前在途批次推进为 `OutcomeUncertain` 时：**不从 `accepted_import_batches` 删除该批次 `A`，而是将其置 `marked_uncertain = true`**（表示 Core 中仍可能有一笔 `A` 的迟到回执尚未到达！）。
  2. 当 `CoreEvent::LocalSessionsImported(outcome)` 到达时，在 `UiStore` 先执行批次归属判定 `classify_imported_outcome(&outcome) -> ImportOutcomeAttribution`（记录到 `tr.last_import_outcome_attribution` 供 `commands/mod.rs` 读取）：
     - 提取 `outcome_keys: BTreeSet<(HarnessKind, String)>`（来自 `outcome.imported_threads` 的 `(t.harness, t.native_session_id.trim())`）及 `outcome_total = outcome.imported_count + outcome.skipped_duplicate_count + outcome.failed_count`（以及 `outcome.errors` 中匹配的 `({external_id})`）；
     - 若 `accepted_import_batches` 中同时存在旧的 `marked_uncertain == true` 批次 `A` 与当前活跃 `marked_uncertain == false` 批次 `B`：
       - **精确匹配旧批次 `A`**（例如 `outcome_keys` 非空且完全落在 `A.session_keys` 而非 `B.session_keys`，或错误 ID 落在 `A` 而非 `B`，或 `outcome_total == A.item_count != B.item_count`）：仅移除 `A`，返回 `ImportOutcomeAttribution::LateUncertainBatch { seq: A.seq }` —— **`reducer.rs` 与 `commands/mod.rs` 仅更新 `model` 会话列表、标记已导入会话与后台提示，绝对不清除 `B` 的 `accepted_in_flight_import_seq`、绝对不把 `B` 的 `imp.importing` 置 `false`、绝对不取走 `B` 的 `import_origin_target`、绝对不关闭弹窗或跳转焦点**！待后续 `B` 的真正 `LocalSessionsImported` 到达时再精确结算 `B` 一次！
       - **精确匹配当前批次 `B`**（例如 `B` 比 `A` 更快完成，`outcome_keys` 非空且完全落在 `B.session_keys` 而非 `A.session_keys`）：仅移除 `B`（保留 `A` 继续拦截后续迟到回包），返回 `ImportOutcomeAttribution::ActiveBatch { seq: B.seq }`，正常结算 `B`！
       - **完全无法区分归属**（例如 `outcome_keys` 为空、`errors` 无区分且 `outcome_total == A.item_count == B.item_count`）：弹出队首旧 `A`，按审计要求「归属不可判定时只更新列表和摘要，不取走新批次的来源、锁或焦点，保持可退出」—— 将 `B` 安全降级为可退出的未知核对提示（不自动跳转、不重放写命令）！
     - 同理，当 `CoreEvent::Error("ImportLocalSessions*")` 到达且既有旧 `marked_uncertain` 批次 `A` 又有活跃新批次 `B` 时（无批次 ID，归属不可判定）：弹出队首旧 `A`，不宣称 `B` 确定失败也不锁死弹窗，将 `B` 标记为 `marked_uncertain = true` 并解锁弹窗 `importing = false`（清除 `import_origin_target` 防后续迟到自动乱跳，提示「前序或当前导入返回错误，当前批次结果待核对，弹窗已解锁可安全退出或重扫核对」，**保持可退出、0 写重放**）！
- **`F11` 修复（事件通道关闭后重开弹窗与手动重扫均禁止置 `scanning = true`）**：
  - 在 `features/commands/mod.rs` 打开导入弹窗入口（约 `421–434` 行）与 `features/commands/import_modal.rs::rescan_local_sessions`（约 `432–446` 行）统一检查 `let can_scan = !*ui.event_channel_closed.borrow() && !*ui.transport_disconnected.borrow() && ui.has_live_transport();`：
  - 当 `!can_scan` 时，`start_scanning = false` / 不置 `imp.scanning = true`、**不派发 `UiCommand::ScanLocalSessions`**，并设置 `imp.error_message = Some("事件通道已关闭或核心已断开，无法扫描本地会话".to_owned())`（弹窗仍可正常查看与关闭）。

---

## 必须新增的高强度回归单测（均须经真实 `PumpDriver` 驱动）

1. **`E01` 测试**（`bridge/pump.rs` 或 `features/cards/tests.rs`）：
   - 同一真实 `PumpDriver` + `install_driver_recovery_hooks`：分别对**本地活动线程**和**远端活动线程**，先受理一笔交互 → `SubscriberFrame::Lagged` → `InitialStateLoaded`（覆盖「快照已使本地交互消失清锁」与「交互仍待核对」两种子场景）→ 可选 `PinnedThreadsHydrated` → 最终 `ThreadSelected` / `RemoteThreadOpened` 完成恢复 → 断言 **0 `RefCell` panic**、恢复回到 `Idle`、交互锁精确结算！
2. **`E02` + `F14` + `F15` 测试**（`bridge/pump.rs`）：
   - `E02-a`：远端 `H/T` 旧页切视图静默无事件（留下 `abandoned = 1`）→ 重回 `H/T` 请求页 `P(before=50)` 受理 → 送入 `P` 自身真实 `Error("LoadRemoteTranscriptPage(H/T)")` 触发确认读，同时令通道背压满使确认读重试耗尽 → 断言 `P` 收到 **恰好 1 次 `PageOutcomeNotice::Failed`**、槽位清空 → 恢复通道后再次请求同游标 `before=50`，断言**真正派发新命令（发送计数 +1）**并成功 `Landed`！
   - `E02-b`：旧任务报错触发确认读且确认读已被受理，`P1(before=50)` 先成功返回 `40..49 (has_more=true)` 并推进排队的后继 `P2(before=40)` 入途，紧接着确认读的重复回包 `40..49 (has_more=true)` 到达（此时 `abandoned == 0`）→ 断言重复回包**绝不提前弹出 `P2`**，`P2` 等真正的 `30..39` 到达才 `Landed`！
   - `F15`：本地 `A(gen1)` 在途、`B(gen2)` 队首、`C(gen3)` 后排 → 同线程新游标 `B'(gen4)` 原位替换 `B` → `A` 完成、`B'(gen4)` 入途后遇 `Lagged` → 断言恢复后 **`C(gen3)` 不被跳过**，正常派发并 `Landed(generation == 3)`！
3. **`E04` 测试**（`features/cards/tests.rs`）：
   - 同一真实 `PumpDriver` 冷启动完成后，本地双审批 `A`、`B` 受理 → 无目标 `Error("ResolveApproval")` 武装 `{A, B}` 核对许可 → 先送入无关委派子线程 `PinnedThreadsHydrated([X])` → 断言 **`X` 未消耗 `{A, B}` 许可** → 再送入真正的 `PinnedThreadsHydrated([A, B])`（`B` 已消失、`A` 仍 pending）→ 断言被 `PumpDriver` 放行，`B` 结算清锁、`A` 解锁为 `Failed` 可重试；并测恢复期 `AwaitingPinnedHydration` 穿插无关 `[X]` 不提前截断恢复水合！
4. **`E05` + `E06` 测试**（`features/cards/tests.rs`）：
   - `E05`：用户在远端 `H/A` 提交两笔交互（或直接构造 `H/A` 双受理歧义），随后切到远端 `H/B` 并完成打开 `H/B` → 送入 `Error("ResolveRemoteInteraction(H/A)")`（覆盖直接处理与背压排队后切 `H/B` 重试两种路径）→ 断言 **`OpenRemoteThread(H/A)` 发送次数为 0**、`H/B` 的 `active_remote_thread` 全程不被关闭、`H/A` 保持安全 `uncertain` 锁，直到用户主动选回 `H/A` 打开后才精确结算！
   - `E06`：(1) 通过 `handle_intent` 连续提交同一 `H/T` 的审批 `A` 与问答 `Q`（双向顺序均测），断言严格单飞串行：`A` 报错只解锁 `A` 并自动递补派发 `Q`（`Q` 保持锁定）；(2) 直接在 `UiStore` 构造 `A`、`Q` 双已受理在途 → 送 1 次 `Error("ResolveRemoteInteraction(H/T)")`（此时 `Q` 仍在网络飞行中）→ 先送一份早到的核对 `RemoteThreadOpened`（仍含 `A` 和 `Q`）→ 断言因尚有 1 笔未决写在途，**`Q` 与 `A` 均不被提前解锁重提** → 随后 `RemoteInteractionResolved(Q)` 到达 → `Q` 清锁且 `A` 立即精确解锁为 `Failed`！
5. **`E07` + `F11` 测试**（`features/commands/tests.rs`）：
   - `E07`：批次 `A`（`ext-a`）已受理 → `Lagged` + 恢复中止使弹窗解锁为 `OutcomeUncertain` → 完成只读扫描后用户勾选新批次 `B`（`ext-b`）提交并获 Core 受理（`imp.importing == true`）→ 先注入上一批 `A` 的迟到 `LocalSessionsImported(ext-a)` → 断言 **`B` 的 `imp.importing` 仍为 `true`、弹窗未关闭、焦点未跳到 `ext-a`、`B` 的来源快照完好** → 再注入 `B` 的真实 `LocalSessionsImported(ext-b)` → 断言 `B` 恰好结算一次、弹窗关闭并精确跳到 `ext-b`！
   - `F11`：`handle_event_channel_closed` 后，测试重新打开导入弹窗及调用 `rescan_local_sessions`，断言 `imp.scanning == false` 且 `ScanLocalSessions` 发送次数为 `0`！

## 交付检查清单
1. 对本单修改的全部 `.rs` 文件运行 `rustfmt --edition 2024 --check`，确认退出码 `0`；
2. 检查 `git diff --name-only 6451bb2058326dff85d5b44e34b67bdcc37eec6c..HEAD` 严格仅含 7 项白名单路径，`git diff --check` 无输出，`git status --short` 干净；
3. **严禁运行任何 `cargo` / `rustc` 命令**；
4. 提交至 `wo/213k-wave2b-r4-bridge-cards-commands` 并回报精确 `HEAD SHA`、改动文件清单与逐项闭环证据。
