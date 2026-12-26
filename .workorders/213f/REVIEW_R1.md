REVIEW 213f 99aaf8ebd0d96a1023acf632d3f21a0cfae99da0 request_changes

# R-213f · Round 1 独立代码审查报告（`213f` / F-Wave2B R2 共享父层分页终态总线 + 审批/导入桥接阻断项闭环）

- **被审工作树**：`D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__213f-wave2b-r2-parent-bridge-closure`
- **被审分支**：`wo/213f-wave2b-r2-parent-bridge-closure`
- **基线 SHA**：`46937f94d75636d5c2281b8c9954383f3b280129`
- **被审精确 HEAD SHA**：`99aaf8ebd0d96a1023acf632d3f21a0cfae99da0`（2 笔提交：`c48e459` + `99aaf8e`）
- **审查方式**：静态对抗审查（只读 `git` / `rg` / `rustfmt --edition 2024 --check`）；**未运行任何 `cargo` / `rustc`**，未修改任何业务源码；唯一写入为本报告。
- **裁决**：**`request_changes`** — 1 项 P1（新增代码引入的远端分页永久悬挂 + 去重投毒），其余 `B01`~`B05` / `N01` / `N09` 主链路均已高质量闭环，另有 6 项 P2 观察项。

---

## 一、硬门禁与红线核对（全部通过）

| 检查 | 结果 | 证据 |
| --- | --- | --- |
| 白名单 100% | **通过** | `git diff --name-only 46937f94..99aaf8eb` 共 11 个文件，全部落在 `DISPATCH.md` 7 项白名单内：`contracts/ports.rs`、`store/mod.rs`、`bridge/{dispatch,reducer,pump}.rs`、`features/cards/{approval,mod,tests}.rs`、`features/commands/{import_modal,mod,tests}.rs` |
| 工作树干净度 | **通过** | `git status --porcelain` 为空；`git diff --check 46937f94 99aaf8eb` 退出 `0`、无输出 |
| `rustfmt --edition 2024 --check` | **通过** | 11 份改动 `.rs` 逐份退出 `0` |
| 既有公开结构体/枚举零增删字段 | **通过** | `ActivePageRequest` / `BackpressuredCommand` / `ReadTrackMeta` / `PageConsumer` / `UiIntent` / `PreflightRequestContext` / `PreflightRevalidateNotice` / `PreflightReviewRequest` 定义行零命中；新增状态全部落在 `PageCoordinatorState`、`TransientPayloads`、`UiStore` 新字段与新公开类型 `PageOutcomeKind` / `PageOutcomeNotice` / `PageOutcomeBus` / `PreflightCancelBus` 上；`EffectRequest`（定义在 `bridge/reducer.rs`，白名单内）新增 `EmitPageOutcome`，`pump.rs` 以 `other =>` 兜底、白名单外无结构体字面量与穷尽 `match`（S 的 `cargo check --bins --tests` 退出 0 佐证） |
| 生产代码零禁用调用 | **通过** | 对全部 11 文件增量行扫描 `.unwrap()` / `.expect(` / `panic!` / `todo!` / `unimplemented!` / `unreachable!()`，仅 3 处命中且全部位于 `#[cfg(test)]`：`bridge/pump.rs` `wave2b_r2_tests` 内 2 处（`expect("meta B"/"meta C")`）、`features/commands/tests.rs` 1 处（`expect("origin recorded")`）。生产增量 = **0** |
| 字号红线 | **通过** | 新增 UI 文本全部走 `ui_font_px`（`UI_MIN_FONT_PX = 15.0`，`features/commands/mod.rs:35,42-44`）与 `card_ui_font_px`（`CARD_MIN_UI_FONT_PX = 15.0`，`features/cards/mod.rs:84,89-91`）；`import_modal.rs:1234-1358` 提示条/两个按钮、`cards/approval.rs:571-614` `撤回排队` 按钮均为 `>= 15px` |
| `RefCell` 重入安全 | **通过** | `PageOutcomeBus::notify` / `PreflightCancelBus::notify` 先 `clone` 监听器 `Vec` 再回调（`contracts/ports.rs:678-683,721-726`）；`store/mod.rs:2472-2479`（`remove_preflight_context`）、`2487-2490`（`register_preflight_context`）均在释放 `transient` 借用后通知；`dispatch.rs` 全部 `notify_failed_pages` / `page_outcomes.notify` 调用点均在 `page_coordinator` 借用块结束之后 |
| 新增测试净增 | **通过** | 10 个 `#[test]`：`bridge/pump.rs::wave2b_r2_tests` 5（`b01_*` ×3、`b02_*`、`n01_*`），`features/cards/tests.rs` 2，`features/commands/tests.rs` 3 |

---

## 二、P1 阻塞项（1 项，须修复）

### P1-1 · `retry_backpressured_with` 在 `is_read_isolated()` 期间丢弃 `LoadRemoteTranscriptPage` 重试项，却不清 `remote_pending_dispatch_pages`：远端分页请求永久悬挂 + 同游标去重被投毒

**位置**：`crates/app-nsh/src/bridge/dispatch.rs:1613-1618`（本次新增）

```rust
// B01/B02: drop fenced remote page retries while read-isolated.
if matches!(entry.command, UiCommand::LoadRemoteTranscriptPage { .. })
    && ui.page_coordinator.borrow().is_read_isolated()
{
    continue;
}
```

**触发链（同一次 pump 回合内确定性发生）**：

1. 远端分页 `UiCommand::LoadRemoteTranscriptPage` 走 `enqueue_or_dispatch_remote_page`（`dispatch.rs:4888-4980`）：先 `remote_pending_dispatch_pages.push_back((req, sw))`（`4935`），再 `dispatch_core_command_with_tracking`。若 Core 命令通道满 → `Err(Backpressure)` → `dispatch.rs:1425-1447` 把该命令（`read_track = None`）压入 `pending_backpressure`。
2. `SubscriberFrame::Lagged` 到达 → `reset_in_flight_reads_on_lagged`（`pump.rs:1410-1540`）：只 `drain(..)` 了 `remote_in_flight_pages`（`pump.rs:1467-1472`），**未触碰 `remote_pending_dispatch_pages`**；`cancelled_reads` 仅收集带 `ReadTrackMeta::Page` 的本地 `older/newer_pending_dispatch`，远端 pending 在 `pending_backpressure` 中无 `read_track`，因此**该条目继续留在 `pending_backpressure`**。
3. 同一回合 pump 主循环第 6 步（`pump.rs:2459-2464`）：`!transport_disconnected && !pending_backpressure.is_empty()` → 立即调用 `retry_backpressured_commands`。此时 `lagged_fence_until_initial_snapshot = true` → `is_read_isolated() == true`（`store/mod.rs:375-377`）→ 命中 `dispatch.rs:1614-1617` 的 `continue`，**`pending_backpressure` 条目被丢弃且未 `remaining.push`**。
4. 但 `PageCoordinatorState::remote_pending_dispatch_pages` 中的 `(ActivePageRequest, sw)` 依然存在。全仓只有以下出口会移除它：`promote_remote_pending_to_in_flight`、`take_remote_pending`（仅耗尽/断连）、`drain_all_tracked_requests`（仅断连/恢复中止）、`reducer.rs:3697-3705`（`LoadRemoteTranscriptPage` 错误，但 `reducer.rs:3275-3281` 的 `is_read_isolated()` 早退守卫会先 `return`）。**正常 `Lagged → InitialStateLoaded → Idle` 恢复路径没有任何清理**。

**后果（两条都直接违背 B01/B02 放行条件）**：

- **终态缺失（悬挂）**：该请求既不会被重发，也不会收到 `PageOutcomeNotice::Failed`。`210` 对该远端游标的等待永不结束——正是 B02 明确要求「每一笔离开协调器的分页请求都触发恰好一次 `PageOutcomeNotice`」的反例，也是 B01 放行条件「每个请求须有且只有一个终态……无悬挂」的反例。
- **同游标去重被永久投毒**：`is_exact_page_active`（`store/mod.rs:650-700`）会一直对该 `(Transcript, Some(host), thread, direction, cursor, None)` 返回 `true`，`enqueue_or_dispatch_remote_page`（`dispatch.rs:4896-4907`）随后对任何同游标重试直接 `already_active = true; return`，**共页从「只发一次」退化为「永远零次」**；`has_pending_work()`（`store/mod.rs:383-397`）也因孤儿条目恒为 `true`。
- 直到一次真实断连或恢复中止才会被 `drain_*` 顺带清掉并补发 `Failed`，而「背压 + Lagged 后正常恢复」是本单主场景，不保证发生断连。

**修复建议（最小改动，二选一）**：

- 方案 A（推荐，语义最一致）：把 `dispatch.rs:1614-1617` 的 `continue` 改为「保留待恢复」——`remaining.push(entry); continue;`（与同文件 `manual_head_blocked` / `blocked` 的处理一致），恢复栅栏解除后由后续重试正常投递或耗尽发 `Failed`；
- 方案 B：若坚持在栅栏期取消，则必须原子撤销——`take_remote_pending(host_id, thread_id, dir, cursor)` 取出后 `notify_failed_pages(ui, vec![pair], "事件流恢复中，远端分页请求已取消")`，并同步在 `reset_in_flight_reads_on_lagged` 里对 `remote_pending_dispatch_pages` 做同样处理（避免 `reducer.rs:3275-3281` 早退时再次漏清）。

**补测建议**：在 `bridge/pump.rs::wave2b_r2_tests` 增加一例：`command_sink` 先返回 `Backpressure` 的 `LoadRemoteTranscriptPage` → `process_frames(Lagged)` → 断言 (a) 恰好收到 1 条 `Failed`（方案 B）或恢复快照后成功派发 1 次并 `Landed`（方案 A）；(b) 同游标再次请求不会被静默吞掉；(c) `has_pending_work()` 在收尾后为 `false`。

---

## 三、P2 观察项（不阻塞，但建议同轮或紧随修补）

### P2-1 · `reconcile_transcript_pagination_on_window_replace` 直接置空队首，新增的 `extra_queued_*` 后继被搁浅且无终态通知
`reducer.rs:4044`（older）与 `reducer.rs:4123`（newer）在「非 mismatch 且 `until_seq` 已被新窗口满足」分支执行 `coord.queued_older_transcript = None`。本次新增 `extra_queued_older_transcript` / `extra_queued_newer_transcript` 后，该赋值不再递补队首；而 `take_next_queued`（`store/mod.rs:876-885`）在队首为 `None` 时直接 `break`，`extra` 队列中的第三笔请求（线程 C）会一直搁浅到下一次有人入队（新请求占队首、被取走时才 `pop_front` 递补）或断连 drain。同函数 `mismatch` 分支与 `pump.rs:1666,1677,1815,1833` 已正确使用 `= extra.pop_front()`，此处属遗漏。同时被置空的队首请求也未发 `Failed`。建议改为递补 + `notify_failed_pages`。

### P2-2 · 两处「请求已满足/被窗口替换丢弃」出口仍未发终态通知
- `reducer.rs:4015-4023` / `4095-4102`：`old_req`（从 `older/newer_pending_dispatch` 取出）在 `!has_older` 或游标条件不满足时既不重排也不发 `Failed`（`cancelled_bp` 已移除其 `pending_backpressure` 条目）。
- `pump.rs:1658-1680`：`refresh_queued_transcript_cursors_from_model` 判定 `until_seq` 已满足时丢弃队首请求，无 `Failed`。
两处均属「需求已被权威窗口满足」而非悬挂，但按 B02 的严格口径仍少一条终态；若 `213g` 按「只认总线终态」实现等待回收，需一并补齐或由下游按页落地兜底。

### P2-3 · `reset_in_flight_reads_on_lagged` 对 `pending_dispatch` 恒走失败分支
`pump.rs:1483-1499`：`older_in_flight` 被 `take` 后已把 `min_valid_gen` 抬到 `next_gen`，紧随其后的 `older_pending_dispatch` 用 `is_generation_valid(pending.generation)` 判定必然为 `false` → 走 `else` 分支直接发 `Failed`。语义上安全（有终态、不悬挂），但把「从未送达、本可重排」的请求也一并在 `Lagged` 取消。若希望保留，需在 `is_generation_valid` 判定前先把 `pending.generation` 归一到当前代。

### P2-4 · 审批被背压重试真正受理后，卡片 UI 可能短暂残留「排队等待发送中…」与「撤回排队」按钮
`retry_backpressured_with` 的 `Ok(_)` 分支（`dispatch.rs:1691-1700`）只更新 `accepted_interaction_attempts`，未 `commit_dirty` 也未 bump 卡片域。`render_approval_body`（`approval.rs:276,579-614`）依赖重绘才把 `is_queued_unaccepted` 刷新为 `false`。点击残留按钮会被 `withdraw_queued_approval` 的 `is_approval_queued_unaccepted` 守卫拒绝（安全 no-op，不会误撤已受理决定），仅观感与可点性不一致。

### P2-5 · `is_import_batch_queued_unaccepted` 只判「存在任一 `ImportLocalSessions`」而非按批次序号对齐
`store/mod.rs:2970-2983`：`pending_import_batches.contains(&batch_seq)` 与 `pending_backpressure.iter().any(ImportLocalSessions)` 是两个独立条件，未按 `withdraw_queued_import_batch` 那样的 ordinal 对齐。当前导入弹窗单飞锁保证至多一批，实际等价；若后续放开并发批次需改为 ordinal 精确判定。

### P2-6 · `import_uncertain_outcome` 消费后未清空
`commands/mod.rs:224-268` 的 `consume_import_uncertain_outcome` 只推进 `last_consumed_uncertain_outcome_seq`，`transient.import_uncertain_outcome` 仍为 `Some(..)`，直到下一次 `LocalSessionsImported` / `ImportLocalSessions` 错误才在 `reducer.rs:3161-3166,3417-3422` 清除。现有 `seq > last_consumed` + `origin.batch_seq` 双守卫可防止误用，但残留状态建议在消费时即 `take()` 掉。

---

## 四、逐项对抗核查结论

### B01 & B02 父层（`contracts/ports.rs` + `store/mod.rs` + `bridge/{dispatch,reducer,pump}.rs`）— **主体通过，远端 pending 出口见 P1-1**

- **多目标 FIFO 不覆盖**：`PageCoordinatorState` 新增 `extra_queued_{older,newer}_{transcript,inspector}: VecDeque`（`store/mod.rs:342-347`），`push_queued_request`（`store/mod.rs:779-826`）队首为**其他线程**时推入 `extra` 队尾、同线程不同游标才原地替换并回传被替换项（发 `Failed`）；`take_next_queued`（`store/mod.rs:876-950`）递补 `extra.pop_front()` 且支持跳过 `is_transcript_deferred` 线程。`b01_concurrent_multi_thread_pages_land_in_fifo_order_without_generation_clobber` 实测 A 在途 / B 队首 / C 队尾 / 重复 A 去重（`sent == 1`）。
- **代次误杀根因修复**：`is_generation_valid`（`store/mod.rs:441-452`）为区间判定 `[min_valid_gen, current_gen]`；`enqueue_or_dispatch_page`（`dispatch.rs:4809-4813`）只 `bump_generation` **不推进** `min_valid_gen`；仅 `drain_and_invalidate_consumer`、`reset_in_flight_reads_on_lagged`、`drain_all_with_error`、`drain_work_on_unconfirmed_abort`、`reconcile_transcript_pagination_on_window_replace` 显式抬升下界。`reducer.rs:742-746,928-932` 与 `dispatch.rs:531-536`（`is_read_track_valid`）统一改用该判定。A（gen 1）在 B（gen 2）/C（gen 3）入队后仍合法落地。
- **同游标去重**：`is_exact_page_active`（`store/mod.rs:650-700`）覆盖 `in_flight` / `pending_dispatch` / `queued_*` / `extra_queued_*` / `remote_*`，`enqueue_or_dispatch_page:4769-4778` 命中即零派发返回。
- **远端 `LoadRemoteTranscriptPage` 追踪**：`dispatch.rs:3853-3870` 已从裸 `_ => dispatch_core_command` 分流至 `enqueue_or_dispatch_remote_page`（`4888-4980`）：同游标去重 → `remote_pending_dispatch_pages` 登记 → `Ok` 晋升 `remote_in_flight_pages` → `Backpressure` 留队 → `Disconnected` 取残留补发 `Failed`（且 `fail_all_reads_on_disconnect` 已 drain 时不会重复发）。结果事件为 `CoreEvent::RemoteThreadResynced` 携带 `RemoteResyncReason::{Older,Newer}HistoryPage`（core `driver.rs:695-712` 无独立 `RemoteTranscriptPageLoaded` 事件变体），`reducer.rs:2719-2815` 按 `(host, thread, direction)` 弹出并区分 `applied` → `Landed` / `Failed`。
- **终态出口逐条清点**：
  - 落地（`Landed`）：`reducer.rs:772,797,958,983`（本地 Transcript/Inspector）与 `2793`（远端）；`applied_count` 分别取 `items_count` / `prepended` / `appended` / `after_len - before_len`。
  - 代次失效 / 非单调丢弃（`Failed`）：`reducer.rs:814,823,1000,1009`。
  - `CoreEvent::Error`：本地按 `older_in_flight`/`older_pending_dispatch`（`3566-3613`）、`newer_*`（`3627-3673`）取**真实 `ActivePageRequest`** 发 `Failed`，`consumer` 取 `req.consumer`（`LibraryInspector` 不再被串扰）；远端按 `take_remote_in_flight_any_dir` + pending（`3688-3712`）。
  - 同步无通道 / 立即 `Disconnected`：`dispatch.rs:1263-1266`（`dispatch_core_command_with_attempt`）、`1521-1531`（`dispatch_tracked_read_command`）、`4927-4937`（远端 immediate fail）→ `fail_all_reads_on_disconnect` 或直接 `notify`。
  - 异步断连 / 恢复中止 / 事件通道关闭：`fail_all_reads_on_disconnect`（`350-390`）、`fail_reads_on_unconfirmed_recovery_abort`（`398-437`）、`handle_event_channel_closed`（`pump.rs:295-300`）统一 `drain_all_*` 后 `notify_failed_pages`。
  - 背压重试耗尽：`dispatch.rs:1658-1676,1753-1770,1858-1864`（远端 pending 取出 + `Failed`）；本地走 `exhausted_reads` → `on_read_track_released`（`594-740`）取槽发 `Failed`。
  - `Lagged` 丢弃在途：`pump.rs:1416-1536`，`lost_pages` 经 `EffectRequest::EmitPageOutcome` 发 `Failed`，`queued_*` 后继保留并重编号为 `next_gen`（`b02` 测试 (e) 断言 B 仍在队首）。
  - 取消：`invalidate_page_consumer_and_pump`（`dispatch.rs:798-876`）收集 `drain_and_invalidate_consumer` + `pending_dispatch` 后统一发 `Failed`。
  - **例外**：`retry_backpressured_with` 的 `is_read_isolated()` 分支（`1613-1618`）→ **P1-1**。
- **`RefCell` 重入**：全部 `notify` 点均在借用块外（见第一节表）。

### B03 审批错误唯一归因与出队前 token 校验 — **通过**

- **已受理与未送出严格分离**：新增 `accepted_interaction_attempts`（`store/mod.rs:1643-1646`）只在 `try_send` 返回 `Ok(Queued|Coalesced)` 时登记——`handle_intent::ResolveApproval`（`dispatch.rs:3520-3523`）与 `retry_backpressured_with`（`1693-1697`）；`Backpressure` 仅写入 `queued_approval_attempts`（`dispatch.rs:1270-1273`）。`is_approval_queued_unaccepted`（`store/mod.rs:2553-2563`）要求 `InFlight && !accepted && queued`。
- **唯一归因入口**：`fail_or_mark_ambiguous_interaction_submissions_on_core_error`（`store/mod.rs:2911-2975`）候选集**只从 `accepted_interaction_attempts` 取**；`reducer.rs:3430-3482` 是**全仓唯一调用点**（`grep` 确认 `features/cards/mod.rs` 已删除对 `fail_interaction_submissions_on_core_error` 的调用，`cards/mod.rs:1147-1151`）。`cards/mod.rs::handle_core_error`（`726-812`）对 `SubmissionKind::Approval` 改为纯镜像父层 `interaction_submission_state` 的 `Failed(msg)`，对 `Question` 保留单候选解锁且不触碰审批锁。
- **歧义对账**：`candidates.len() > 1` → 全部记入 `uncertain_accepted_interactions` 并返回 `(0, true)`；`reducer.rs:3442-3481` 触发只读刷新（本地 `LoadInitialState`，远端 `OpenRemoteThread` 重同步），随后 `reconcile_accepted_interactions_from_model`（`store/mod.rs:2680-2787`）在 `InitialStateLoaded` / `ThreadSelected` / 远端打开与重同步时按权威 `pending_interactions` 对账（已解决 → 清锁；仍 pending 且 uncertain → `Failed("状态重同步后确认该审批仍待处理，请手动重新提交")`），零自动重放。
- **出队前 token 校验**：`dispatch.rs:1575-1592` 在 `try_send` 之前 `peek_queued_approval_attempt` + `is_interaction_attempt_active`，失效即丢弃并 `take_queued_approval_attempt` 清理，绝不调用 `try_send`；`Ok(_)` 时再 `take` + `mark_interaction_attempt_accepted`。`clear_interaction_submission` / `clear_interaction_submissions_matching` / `fail_interaction_submission*` 均同步清理两张表（`store/mod.rs:2593-2657,2898-2905`）。
- **测试**：`cards/tests.rs::b03_accepted_approval_error_never_unlocks_queued_approval_and_verifies_token_before_send` 覆盖双向入口顺序、背压排队 B 保持 `InFlight`、失效 token 出队 `sent == 0`、新决定恰投 1 次、双详情歧义 → `LoadInitialState` → 快照对账；原有 `p1_1_*` 用例已从 `event_observers.notify` 改为 `deliver_core_event`（走真实 `reduce`）。

### B04 前序写命令阻塞时导入/审批的持久撤回入口 — **通过**

- **原子撤回**：`withdraw_queued_import_batch`（`dispatch.rs:1084-1136`）按 `pending_import_batches` 序号定位并移除 `pending_backpressure` 中对应 ordinal 的 `ImportLocalSessions`（其余写命令相对顺序不变，`exhausted_backpressure` 不动），清回执、写 `record_import_terminal_failure`、提交 `dirty.overlay/transient`；`withdraw_queued_approval`（`dispatch.rs:1138-1165`）按 `shared_interaction_key_for_command` 精确移除 + `take_queued_approval_attempt` + `fail_interaction_submission_if_attempt`。两者均接入 `UiIntent::Custom`（`dispatch.rs:2777-2809`）与 `commands` intent handler（`commands/mod.rs:586-589`）。
- **不重放**：撤回后条目同时从 `pending_backpressure` 与 `pending_import_batches` 消失，前序写命令重试排空时不会再触达该导入。
- **常驻 UI**：`import_modal.rs:1237-1358` `queued_barrier_host` 在 `importing && is_import_batch_queued_unaccepted` 时渲染常驻提示条 + `btn-import-withdraw-queued`（撤回本次导入）+ 条件化 `btn-import-retry-blocked-queue`（`has_manual_blocked_write_head` 时派发 `UiIntent::RetryExhaustedCommands`）；`cards/approval.rs:574-614` 在 `is_submitting && is_approval_queued_unaccepted` 时渲染 `btn-card-withdraw-queued-approval` 并 `reconcile_failed_from_shared`。全部不依赖 5s Toast。
- **测试**：`commands/tests.rs::b04_queued_import_behind_manual_blocked_write_head_can_withdraw_after_toast_expires`（`toast.dismiss()` 后仍可撤回、`Esc` 前后行为、前序 `SaveDraft` 仍在 `exhausted`、重试后 `ImportLocalSessions` 投递计数 0 → 手动重提恰 1）与 `cards/tests.rs::b04_and_b05_*`（审批侧同构）。

### B05 & N09 已受理导入/审批的结果未知收敛 + 远端新稿来源区分 — **通过**

- **导入路径 A（`Lagged → InitialStateLoaded`）**：`pump.rs:484-487,545-548` 置 `import_lagged_while_in_flight`；`reducer.rs:258-289` 在 `InitialStateLoaded` 取出批次、`record_import_uncertain_outcome` 写入原因并置 `dirty.overlay/transient`；`commands/mod.rs:224-268` 消费后 `importing = false`、清空 `import_origin_target`、`error_message` 写因、`sync_already_imported_from_model`、弹 Warning Toast、通道存活时发只读 `ScanLocalSessions { roots: None }`；**零 `ImportLocalSessions` 重放**。调用点覆盖 `sync_overlay_transitions`（`commands/mod.rs:438-444`）、`InitialStateLoaded` 观察器（`479-481`）。
- **导入路径 B（`handle_event_channel_closed`）**：`pump.rs:295-331` 先 `fail_all_reads_on_disconnect` → `fail_only_queued_import_and_approvals_on_channel_closed`（仅清未送出队列项）→ 已受理导入写 `import_uncertain_outcome` → 已受理审批 `fail_all_accepted_interactions_on_channel_closed` 统一转 `Failed("事件订阅通道已关闭，已受理审批结果未知…")`。
- **审批跨 `Lagged` 对账**：`pump.rs:486-487` `mark_accepted_interactions_uncertain`；`reducer.rs:287-290,501,514,2560,2770` 在权威快照落地后 `reconcile_accepted_interactions_from_model`（仍 pending → `Failed`，已解决 → 清锁）；渲染侧 `approval.rs:263-273` 以 `interaction_submission_state` 为准，通道关闭后卡片即显示 `Failed` 且可重试。
- **受理/终态标记维护**：`dispatch.rs:3906`（首次 `Ok` 受理）与 `1691-1697`（背压重试 `Ok` 受理）写 `accepted_in_flight_import_seq`；`reducer.rs:3161-3166,3417-3422` 在 `LocalSessionsImported` 与 `ImportLocalSessions*` 错误时清除。
- **N09**：`ImportOriginTarget` 新增 `is_remote_new_draft`（`import_modal.rs:44`），`capture`（`50-82`）优先识别 `active_remote_thread`，其次 `remote_new_thread_draft`（带 `host_id` / `shared_workspace_id`，`local_thread_id = None`），最后本地（空白新稿 `local_thread_id = None`）。`matches_current`（`86-88`）按全字段重捕获比较，远端新稿 ↔ 本地空白 / 换主机 / 换共享工作区 / 打开为具体会话均严格返回 `false`。
- **测试**：`commands/tests.rs::b05_accepted_import_uncertain_outcome_across_lagged_and_channel_closed`（两种路径均断言 `importing == false`、`Esc` 可退出、`ImportLocalSessions` 计数不增、存活通道 `ScanLocalSessions +1`）、`n09_import_origin_strictly_distinguishes_local_blank_from_remote_new_draft`（含反向与跨主机/工作区）、`cards/tests.rs::b04_and_b05_*`（审批 `Lagged → InitialStateLoaded` 仍 pending → `Failed`、通道关闭 → `Failed` 且 0 重放）。

### `N01` 父层预检取消回收 — **通过（父层范围）**

`contracts/ports.rs:695-730` 新增 `PreflightCancelBus`；`UiStore` 新增 `page_outcomes` / `preflight_cancelled`（`store/mod.rs:1967-1971,2216-2219`）；`register_preflight_context` 容量 `128 → 512` 且仅在新增键且满员时淘汰最小 ID 并广播（`store/mod.rs:2440-2462`）；`remove_preflight_context` 仅在实际移除 `Some` 时广播（`store/mod.rs:2470-2481`）。`n01_preflight_cancel_bus_notifies_on_remove_and_capacity_512_eviction` 覆盖 512 不淘汰 / 513 淘汰 1 / 显式移除 / 移除不存在 ID 的幂等。`210`/`211` 的订阅侧按任务边界归 `213g`/`213h`，不计入本单缺项。

---

## 五、复审所需的最小补证

1. 修复 **P1-1** 后，补一条 `bridge/pump.rs` 单测：`LoadRemoteTranscriptPage` 先 `Backpressure` 再 `SubscriberFrame::Lagged`，断言该请求最终恰好收到 1 条终态（`Failed` 或恢复后 `Landed`）、`remote_pending_dispatch_pages` 为空、同游标再次请求不会被 `is_exact_page_active` 静默吞掉。
2. 顺手处理 P2-1/P2-2 后，补一条 3 并发（A 在途 / B 队首 `until_seq` / C `extra`）叠加 B 线程窗口替换的用例，断言 C 被递补且收到唯一终态。
3. 修复后由 S 串行复跑：11 文件 `rustfmt --edition 2024 --check`、`cargo check -p workbench-app-nsh --bins --tests --locked`、多线程 3 轮 `cargo test -p workbench-app-nsh --locked`。
