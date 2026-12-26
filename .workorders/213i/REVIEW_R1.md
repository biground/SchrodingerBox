REVIEW 213i 32a108feb251e5d4d64e78ec3208367e1df18033 approve_with_notes

# R-213i 独立单功能对抗审查（Round 1）

- **被审分支**：`wo/213i-wave2b-r3-bridge-cards-commands`
- **工作树**：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__213i-wave2b-r3-bridge-cards-commands`
- **基线 SHA**：`dc8e53eb37b788434373450c5e32d5bf0c40a038`
- **被审 HEAD SHA**：`32a108feb251e5d4d64e78ec3208367e1df18033`（核验一致）
- **判定**：`approve_with_notes`（P0 = 0 / P1 = 0 / 非阻塞 P2 观察项 = 6）
- **红线遵守**：未运行任何 `cargo` / `rustc`；未修改任何业务或测试源码；未调用交互式提问或子代理委派工具；唯一写入为本报告。编译与 3×342 单测结果直接引用主监督 S 的串行实证。

---

## 一、白名单与结构兼容核查

`git diff --name-only dc8e53eb..32a108fe` 共 **11** 个文件，全部落在 `DISPATCH.md` 7 项可写白名单内，无越界：

| 文件 | 白名单条目 |
| --- | --- |
| `crates/app-nsh/src/store/mod.rs` | 1 |
| `crates/app-nsh/src/bridge/dispatch.rs` | 2 |
| `crates/app-nsh/src/bridge/reducer.rs` | 3 |
| `crates/app-nsh/src/bridge/pump.rs` | 4 |
| `crates/app-nsh/src/bridge/recovery.rs` | 5 |
| `crates/app-nsh/src/features/cards/{approval.rs,mod.rs,question.rs,tests.rs}` | 6 (`features/cards/**`) |
| `crates/app-nsh/src/features/commands/{mod.rs,tests.rs}` | 7 (`features/commands/**`) |

- `git diff --name-only -- crates/app-nsh/src/contracts crates/core` 为 **0** 文件，`contracts/**` 与 `crates/core/**` 零改动。
- 在 diff 中检索 `ActivePageRequest` / `BackpressuredCommand` / `ReadTrackMeta` / `PageConsumer` / `UiIntent` / `PageOutcomeNotice` 的定义行：**无任何 `-`/`+` 改动**（六者既有字段与枚举变体 100% 保持；`UiIntent` 位于 `contracts/intent.rs` 未被触及）。仅新增独立类型 `SharedInteractionKind`、`InteractionErrorAttribution` 及内部 `PageCoordinatorState` / `TransientPayloads` / `UiStore` 的新增字段（`#[derive(Default)]` 或显式构造已同步）。
- `git diff --check` 无输出；`git status --short` 为空。
- `rustfmt --edition 2024 --check` 对上述 11 个文件逐一执行，退出码 **11/11 = 0**。

---

## 二、逐项对抗审查结论

### C03（`bridge/reducer.rs` 迟到 `ThreadSelected` 借用冲突）— 闭环
- `stale_selection` 分支的 `let mut model = ui.model.borrow_mut();` 已被独立 `{ ... }` 块严格包裹（`reducer.rs:530-543`），`RefMut` 在块尾析构后再无任何二次借用。
- 该分支**不再调用任何交互对账**（既消除了 `store::reconcile_accepted_interactions_from_model` 内的 `self.model.borrow()` 重入 panic，也满足 C06「迟到陈旧摘要绝不解除 uncertain」）。仅 `dirty.sidebar = true`。
- 非 `stale_selection` 分支只对 `tid` 做目标隔离对账，并附带 C01 远端分页排空。

### C01（远端分页无回执清理 / 单飞 / 迟到消歧）— 闭环
1. **排空与终态**：`PageCoordinatorState` 新增 `remote_queued_pages`，并实现 `drain_remote_pages_except` / `drain_remote_pages_for_hosts` / `drain_remote_pages_for_target`（三处均对 `in_flight` / `pending_dispatch` / `queued` 三类一次性排空，清理 `remote_disambiguation_retried`，并在 `record_abandoned == true` 时对**已真正送入 Core 的 `remote_in_flight_pages`** 递增 `abandoned_remote_in_flight_counts`，上限 16）。`dispatch.rs` 的 `drain_remote_pages_*_and_prune_backpressure` 同步剪除 `pending_backpressure` 中对应目标的 `UiCommand::LoadRemoteTranscriptPage`。
2. **触发点全覆盖**（已逐一核对）：`dispatch.rs::handle_intent` 的 `SelectThread`（3236）、`StartNewThread`（3431）、`DispatchCore(SelectThread|SelectThreadAtSeq)`（4288）、`OpenRemoteThread`（4315）、`CloseRemoteThread`（4330）；`reducer.rs` 的 `ThreadSelected`（非 stale，557）、`RemoteThreadOpened` 活动视图落地（2650）、`RemoteThreadClosed`（3005）、`PeerGrantUpdated` 吊销（2085）、`PeerRemoved`（2196）、`reconcile_authoritative_paired_peers`（4584）。`Lagged`（`pump.rs::reset_in_flight_reads_on_lagged`）亦对 `remote_in_flight_pages` 记 abandoned 并排空三类队列。
3. **单飞串行化**：`enqueue_or_dispatch_remote_page` 在 `is_exact_page_active`（已纳入 `remote_queued_pages`）去重后，若 `has_active_remote_slot_for(h,t)` 则入 `remote_queued_pages`，否则入 `remote_pending_dispatch_pages` 并派发；`RemoteThreadResynced`（Older/Newer 两条）与 `Error("LoadRemoteTranscriptPage")` 在弹出在途项后通过 `take_next_remote_queued_for` 自动递补下一笔并派发；背压耗尽路径同样递补。
4. **`take_remote_pending` 错误回退已彻底删除**：`Error("LoadRemoteTranscriptPage(h/t)")` 分支只做 `peek_remote_in_flight`，无在途项时仅消费 abandoned 计数，不触碰 `pending_dispatch` / `queued`（`reducer.rs:3867-3932`）。
5. **1 次幂等确认读 + 方向/游标校验**：在途 `P_new` 且 `abandoned > 0` 且未重试过时，登记 `remote_disambiguation_retried`、消费 1 个 abandoned、补发同参数 `LoadRemoteTranscriptPage`（`P_new` 保留在 `remote_in_flight_pages`）；`P_new` 自身真错时确认读再报错，此时 `abandoned == 0` 干净判 `Failed`。`RemoteThreadResynced` 侧先按 `p_req.direction != dir` 拒绝异向回包（仅消费 abandoned），再按 `Older: !has_more || earliest/merged_min < cursor`、`Newer: !has_more || latest/merged_max > cursor` 做游标覆盖校验，未满足且 `abandoned > 0` 时只递减计数、保留 `P_new`。
6. **单测**：`pump.rs` 新增 `c01_remote_page_view_switch_and_reopen_drains_and_retries_cleanly`（切换→静默无事件→恰好 1 次 `Failed`→重开同游标真正再派发→`Landed`）与 `c01_remote_page_single_flight_and_late_error_reply_disambiguation`（单飞排队、迟到旧错+新在途触发 1 次确认读、新在背压时不误伤、双错终态、无队列残留），均经真实 `PumpDriver::process_frames`。

### C02（父层 `generation` 终身恒定 + 迁根不跨根去重）— 闭环
1. `pump.rs::reset_in_flight_reads_on_lagged` 已删除全部 `bump_generation` 与 `queued.generation = next_gen` 覆写，只做 `set_min_valid_generation(consumer, dir, max(current_floor, lost.generation + 1))` 与 `remove_request_tracking(lost)`；`queued_*` / `extra_queued_*` 的原始 `generation` 原样保留。
2. `older_pending_dispatch` / `newer_pending_dispatch`（从未送入 Core）**保留原 `generation` 不变**直接 `push_queued_request(pending)`；仅当 `!is_generation_valid` 才发 `Failed`。请求从 `enqueue_or_dispatch_page` 到终态的 `generation` 全程恒定。
3. 迁根：`PageCoordinatorState` 新增 `request_workspace_scopes` 与 `invalidated_generations`；`is_generation_valid` 叠加 `!invalidated_generations.contains(...)`；`enqueue_or_dispatch_page` 先取 `local_thread_workspace_scope(model, thread_id)`（与 211 `files_library.rs` 同源归一化），调用 `invalidate_mismatched_workspace_root_requests`：已在途的旧根请求仅记入 `invalidated_generations`，未派发/排队的旧根请求移除并发 `Failed("会话工作区根已变更，旧分页请求已失效")`，同时剪 `pending_backpressure`；随后以 `is_exact_page_active_in_scope` 去重，新根请求分配全新 `new_gen` 正常入队，旧槽释放（成功/失败）后自动递补。
4. 生命周期清理：落地/失败/替换/`Lagged`/`drain_all_tracked_requests` 均调用 `remove_request_tracking` 或整体 `clear()`。
5. **单测**：`c02_lagged_preserves_queued_inspector_generation_and_lands_exact_id`（A gen1 在途、B gen2 排队→Lagged→断言 B 仍为 2 且 `Landed.generation == 2`）与 `c02_workspace_root_migration_blocks_cross_root_dedup_and_invalidates_old_root`（R1 gen1 在途→迁 R2 同游标→断言不去重、R1 回包 `Failed(gen=1)` 且不污染 `library_inspector_page`、R2 gen2 独立 `Landed`）。

### C04 + C05 + C06（交互锁统一 + 受保护对账许可 + 目标/票据隔离）— 闭环
**C05 统一追踪**
- 新增 `SharedInteractionKind { Approval, Question }` 与 `shared_interaction_kinds` 表；`begin_interaction_submission_typed` 落地，`begin_interaction_submission_with_token` 默认 `Approval` 保持兼容。
- `shared_interaction_key_for_command` 扩展覆盖 `ResolveQuestion` / `ResolveMultiQuestion` / `CancelQuestion`（本地）与任意动作的 `ResolveRemoteInteraction`。
- `UiIntent::SubmitQuestion` 与 `ResolveApproval` 完全对称：`begin_interaction_submission_typed(key, Question)` 取唯一 `attempt_seq`（已在途拒绝）→ `dispatch_core_command_with_attempt` → `Ok` 才 `mark_interaction_attempt_accepted`，背压只记 `queued_approval_attempts`，断连 `fail_interaction_submission_if_attempt`；`retry_backpressured_commands` 的 `shared_interaction_key_for_command` + `is_interaction_attempt_active` 前置守卫覆盖问答，失效旧问答出队即丢弃、0 次投递；背压耗尽路径对含 key 的命令（含问答）统一置 `Failed`。
- `fail_or_mark_ambiguous_interaction_submissions_on_core_error_detailed`：本地审批按 `host_id == None && kind == Approval`，本地问答按 `kind == Question`，`ResolveRemoteInteraction(host/tid)` 取该 `(host, tid)` **全部已受理项（Approval + Question）**；仅 1 笔 → 精确 `Failed`，`>= 2` 笔 → 全部盖 `ticket` 入 `uncertain_accepted_interactions` 并返回 `local_thread_ids` / `remote_targets`，排队未送出项永不在候选集内。
- `cards/mod.rs::handle_core_error` 已彻底删除 `SubmissionKind::Question` 的独立候选猜测，`Approval`/`Question`/`ResolveRemoteInteraction` 一律只镜像父层 `interaction_submission_state`。
- `cards/question.rs::try_submit_question` 入口同步父层状态（`InFlight` 直接拒绝，`Failed` 回填），渲染态与审批卡对齐，并在排队未受理时提供「撤回排队」、在 uncertain 时提供「刷新核对状态」。

**C04 受保护对账许可**
- `reducer.rs` 不再发裸 `LoadInitialState`，改发 `EffectRequest::SolicitInteractionReconcile { ticket, local_thread_ids, remote_targets }`。
- `RecoveryCoordinator` 新增 `solicited_idle_hydrate_tickets: VecDeque<u64>` / `arm_accepted_idle_hydrate_ticket` / `clear_solicited_idle_hydrate_tickets`；`!is_recovering()` 的 `PinnedThreadsHydrated` 分支：队首有票 → 记 `last_accepted_hydrate_reconcile_ticket` 并 `Accept`；否则沿用 `block_unsolicited_idle_hydrate` → `DropStale`。
- 许可**仅在 Core 受理 `HydratePinnedThreads` 后**武装：`dispatch_solicited_interaction_reconcile` 在 `Ok(Queued|Coalesced)` 才调 `record_accepted_solicited_hydrate_ticket`（触发 `solicited_hydrate_accepted_hook` → `recovery.arm_accepted_idle_hydrate_ticket`）；背压时只入 `queued_solicited_hydrate_tickets`，待 `retry_backpressured_commands` 受理时才武装；`Lagged` / 断连 / 通道关闭 / 恢复开始与 `CoreDisconnected` 中止均清空。`InitialStateLoaded` 在 `Idle` 的 `block_unsolicited_idle_initial` 隔离保持有效（单测已断言陈旧快照仍被 `DropStale` 拦截）。

**C06 目标 + 票据新鲜度对账（废弃全表无差别对账）**
- `uncertain_accepted_interactions` 改为 `HashMap<SharedInteractionKey, u64>`（`marked_ticket`）；`Lagged` 分配 `lag_ticket` 并写入 `pending_lag_reconcile_ticket` / `pending_lag_hydrate_reconcile_ticket` / `pending_lag_active_reload_ticket`；歧义 `Error` 分配 `err_ticket`。
- 逐事件核对：
  - `PinnedThreadsHydrated`：仅对本次 `threads` 中实际包含的本地线程 `tid` 对账，`confirmed_ticket = take_accepted_solicited_hydrate_ticket().or(pending_lag_hydrate)`；已消失 → 清锁；仍 pending 且 `confirmed >= marked` → `Failed`。
  - `InitialStateLoaded`：`confirmed_ticket = pending_lag_reconcile_ticket.take()`，仅对 `threads_page.threads` 中实际包含的本地线程对账；**绝不触碰远端键**；第 0 页缺失的本地 uncertain 线程由 `unconfirmed_local_uncertain_thread_ids_missing_from_model` 并入恢复期 `HydratePinnedThreads` 或补发受保护 `SolicitInteractionReconcile`。
  - `ThreadSelected`：`stale_selection == true` **零对账**；`false` 时仅对该 `tid`，且 `confirmed_ticket = take_local_select_reconcile_ticket(tid)`（仅当该 `SelectThread` 在 `marked_ticket` 之后被 Core 受理时才武装）。
  - `RemoteThreadOpened`：`authoritative_pending` 与 `confirmed_open_ticket` 在**焦点/非焦点分支之前统一采集**，`consume_remote_reconcile_open_ticket` 通过 `skip_prior_opens` 机制保证错误发生前已在途的旧打开回包不激活新票据（`on_remote_open_error` 在 `Error("OpenRemoteThread(h/t)")` 时回收孤儿票据）；对账在分支之后统一执行，覆盖后台/非焦点核对；权威 `pending_interactions` 写入 64 条上限的 `last_authoritative_remote_pending` 缓存供 `reconcile_remote_thread_interactions` 回退使用。
  - `RemoteThreadResynced`：`!applied` 或 `OlderHistoryPage` / `NewerHistoryPage`（缓存历史页复用旧 `pending_interactions`）**绝对禁止交互对账**；仅 `applied && remote_page_meta.is_none()` 走目标隔离对账且 `confirmed_ticket = None`（只清已消失项，绝不解锁 uncertain）。
- 背压保护：`is_ordinary_navigation_command_valid` 对 `has_queued_remote_reconcile_open(h, t)` 提前放行，后台核对 `OpenRemoteThread` 不被误剪；`prune_invalid_navigation_backpressure` 与导航失效分支同步 `clear_remote_reconcile_opens_for_target`。
- 安全只读核对入口：`request_manual_interaction_reconcile(ui, key)` 仅派发只读 `HydratePinnedThreads` / `OpenRemoteThread`（0 次写命令重放，且断连/通道关闭时直接拒绝）；`cards/approval.rs:617-648` 与 `cards/question.rs:686-717` 在 `is_interaction_uncertain` 时渲染「刷新核对状态」按钮，字号走 `ui_px = card_ui_font_px(theme) = theme.typo.ui_size.max(15.0)`，**>= 15px**。
- **单测**：`cards/tests.rs` 新增 `c03_...never_panics`（存在未结算远端审批时连续选中 A/B 再送迟到 `ThreadSelected(A)`，0 panic、A 摘要更新、B 焦点不变、审批锁不变）、`c04_ambiguous_local_approvals_reconcile_via_protected_hydrate_through_real_pump`（同一真实 `PumpDriver` + `install_driver_recovery_hooks` 先跑冷启动 `InitialStateLoaded` + `PinnedThreadsHydrated`，再双受理 + 无目标 Error → 断言发出 `HydratePinnedThreads` 且无裸 `LoadInitialState`；随后陈旧 `InitialStateLoaded` 仍 `DropStale`；最后 `InteractionResolved(B)` + 受保护 `PinnedThreadsHydrated` → B 结算、A 解锁可重试）、`c05_...strictly_attributed_without_cross_unlock`（Q 受理/A 排队、A 受理/Q 排队且撤回后 0 投递、双受理 → 双 uncertain + 远端重开核对）、`c06_remote_uncertain_stays_locked_against_unrelated_updates_until_authoritative_reopen`（预先在途旧 OpenRemoteThread，歧义错误后依次插入缓存 `OlderHistoryPage`、`!applied` 的 `Reconnected`、无关本地 `ThreadSelected`、仅本地 `InitialStateLoaded`、陈旧 `RemoteThreadOpened`，断言两把远端锁全程保持，直到真正权威重开才结算）。

### C07 + D12（已受理导入恢复中止解锁 + 通道关闭禁死扫描）— 闭环
- `fail_fenced_reads_on_recovery_abort`（被 `RecoveryTimeout`、`InBandRecoveryAdvance::Failure`、`recovery_abort_hook` 三处出口调用，且 fenced 时内部转调 `fail_reads_on_unconfirmed_recovery_abort`，均在事件订阅存活前提）新增收尾：清 `pending_lag_*` 三票；若 `import_lagged_while_in_flight` 为真则原子取出 `accepted_in_flight_import_seq`、清标志、调 `record_import_uncertain_outcome(batch_seq, "事件流重同步恢复中止（reason）…")`，并 `abort_dirty.overlay = true; abort_dirty.transient = true` + `ui.commit_dirty`。不确定交互仅标记 workspace/transient 脏以暴露只读核对入口，**0 次写命令自动重放**。
- 迟到事件幂等：`commands/mod.rs::LocalSessionsImported` 增加 `was_importing` 守卫，`!was_importing`（已由 `OutcomeUncertain` 解锁）时 `user_stayed_on_origin = false`，只幂等更新摘要与 Toast，不自动关闭弹窗、不自动跳转；`Error("ImportLocalSessions*")` 走 `fail_import_batch`（仅置 `importing = false` + 文案，不重新锁死、不 panic）。
- D12：`UiStore::event_channel_closed: RefCell<bool>`（默认 `false`）落地；`PumpDriver::handle_event_channel_closed` 首行置 `true` 并清 solicited 票据；`consume_import_uncertain_outcome` 的 `can_rescan` 增加 `!*ui.event_channel_closed.borrow()`，通道关闭后不再设 `scanning = true`、不再发永无回执的 `ScanLocalSessions`。
- **单测**：`commands/tests.rs` 新增 `c07_accepted_import_unlocks_on_recovery_abort_error_timeout_and_exhaustion_with_late_idempotency`（真实 `PumpDriver` + `install_driver_recovery_hooks`，(a) `Error("LoadInitialState")` / (b) 阶段超时 / (c) 背压耗尽三路均断言 `importing == false`、`error_message` 可见、`ImportLocalSessions` 发送计数不增（0 重放）、Esc 可退出，并追加迟到 `LocalSessionsImported` 幂等）与 `d12_event_channel_closed_blocks_dead_rescan_on_import_uncertain_unlock`（断言不发起 `ScanLocalSessions` 且 `scanning == false`）。

---

## 三、生产红线与回归测试

| 维度 | 结论与依据 |
| --- | --- |
| 非测试生产新增禁用调用 | 在 9 个非 `tests.rs` 文件的 diff 新增行中检索 `.unwrap()` / `.expect(` / `panic!` / `todo!` / `unimplemented!` / `unreachable!`：命中 7 处 `expect`，**全部位于 `bridge/pump.rs:4087-4935` 的 `#[cfg(test)] mod wave2b_r2_tests`（自 2904 行起）**；其余 8 个文件生产新增 **0** 处。 |
| UI 字号 ≥ 15px | 新增按钮文案 `text("刷新核对状态")` / `text("撤回排队")` 均使用 `ui_px = card_ui_font_px(theme) = theme.typo.ui_size.max(CARD_MIN_UI_FONT_PX)`，`CARD_MIN_UI_FONT_PX = 15.0`；未新增代码/行号样式。 |
| 新增 `RefCell` 借用重入 | 逐点核对：`record_accepted_solicited_hydrate_ticket` 的 `transient.borrow_mut()` 为语句级临时量，hook 仅在 `solicited_hydrate_accepted_hook` 不可变借用下执行且回调体不触碰该 `RefCell`；`reconcile_remote_thread_interactions{,_with_pending}` / `reconcile_local_threads_interactions` / `unconfirmed_local_uncertain_thread_ids_missing_from_model` 的 `transient` 与 `model` 借用均为块级/语句级先释放再切换；`dispatch_solicited_interaction_reconcile`、`drain_remote_pages_*`、`request_manual_interaction_reconcile` 无跨调用持借用；`C03` 的双借用点已用内层块彻底消除。 |
| 新增单测覆盖真实 `PumpDriver` | `C01`×2、`C02`×2 在 `pump.rs` 走 `PumpDriver::process_frames`；`C03`/`C05` 走真实 `PumpDriver`；`C04`/`C06`/`C07` 走 `PumpDriver` + `install_driver_recovery_hooks`（真实分类器与恢复协调器）；`D12` 走 `handle_event_channel_closed`。无「仅直接调用 reducer」的伪覆盖。 |
| 结构体/枚举字面量兼容 | 六个受保护类型零改动；`contracts/**`、`crates/core/**` 零改动；`SharedInteractionKind` 等新增类型不进入受保护契约。 |

---

## 四、非阻塞观察项（P2，不影响放行）

1. **`remote_disambiguation_retried: HashSet<u64>` 仅以 `generation` 为键（跨方向编号可能碰撞）**。`generation` 来自 per-`(consumer, direction)` 计数器（`store/mod.rs:1319-1352`），因此远端 `Older` 与远端 `Newer` 请求可同时持有相同数值（例如各自第一笔均为 `1`）。此时为 `(H1,T1)` 插入的标记会让 `(H2,T2)` 的 `insert()` 返回 `false`，跳过本应执行的 1 次幂等确认读而直接把 `P_new` 判 `Failed`；对称地，`drain_remote_pages_*` / 失败路径的 `remove(&req.generation)` 也可能清掉另一目标同号标记。该结构按 `DISPATCH.md` 字面实现，故不判阻塞；建议后续改为 `HashSet<(String, String, u64)>`（`host_id, thread_id, generation`）。
2. **确认读未纳入远端分页槽跟踪**。歧义错误触发的 1 次确认读经 `EffectRequest::DispatchCommand` → `dispatch_core_command` 直发，不进入 `remote_pending_dispatch_pages`；若它被背压耗尽丢弃，`P_new` 将留在 `remote_in_flight_pages` 且不会收到终态通知（直到被 `Lagged`/切换排空）。路径很深，建议后续为其挂 `ReadTrackMeta` 或直接走远端分页槽。
3. **问答背压耗尽提示文案**：`dispatch.rs:2270` 附近耗尽 Toast 仍为「命令队列背压已耗尽，审批未送达，请重试」，对 `ResolveQuestion` 语义略偏（仅文案，无行为影响）。
4. **`PinnedThreadsHydrated` 票据消费顺序**：reducer 以 `take_accepted_solicited_hydrate_ticket().or(pending_lag_hydrate)` 取票；若恢复周期的水合回包先于 solicited 回包到达，会先消费掉 solicited 票。两者都是票据之后产生的权威快照，新鲜度仍成立，仅票据归属略宽。
5. **`RemoteThreadResynced`（`applied && 非分页`）以 `confirmed_ticket = None` 对账**：仅清已消失项，`uncertain` 且仍 pending 的远端交互在 `Reconnected` 完整重同步后不会自动解锁，需等待 `OpenRemoteThread`/恢复重开或用户点「刷新核对状态」。属保守方向，安全但略偏严。
6. **`reconcile_remote_thread_interactions_with_pending` 的 workspace 过滤为宽松匹配**：`(Some(sw), Some(ksw)) => sw == ksw, _ => true`，任一侧缺 `shared_workspace_id` 即放行。与既有语义一致，仅提示同主机跨共享空间复用 ID 的边界（关联 `AUDIT_REPORT_R3` D09 一脉）。

---

## 五、结论

`C01`~`C07` 与 `D12` 的全部根因均已在被审提交内闭环，白名单、结构兼容、生产红线、字号与真实 `PumpDriver` 端到端单测均核验通过，`rustfmt --edition 2024 --check` 11/11 退出 0。未发现真实 P0 或 P1 缺陷；上述 6 项为非阻塞 P2 观察。

**放行建议**：`approve_with_notes`。
