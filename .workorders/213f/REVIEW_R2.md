REVIEW 213f 4357faf608c77134662b8e50710d7f9f3fdbc240 approve_with_notes

# R-213f · Round 2 增量复审报告（`213f` / F-Wave2B R2 共享父层分页终态总线 + 审批/导入桥接阻断项闭环）

- **被审工作树**：`D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__213f-wave2b-r2-parent-bridge-closure`
- **被审分支**：`wo/213f-wave2b-r2-parent-bridge-closure`
- **基线 SHA**：`46937f94d75636d5c2281b8c9954383f3b280129`
- **R1 审阅点**：`99aaf8ebd0d96a1023acf632d3f21a0cfae99da0`
- **本轮被审精确 HEAD SHA**：`4357faf608c77134662b8e50710d7f9f3fdbc240`（增量 1 笔提交：`4357faf`）
- **审查方式**：静态对抗审查（只读 `git` / `rg` / `rustfmt --edition 2024 --check`）；**未运行任何 `cargo` / `rustc`**，未修改任何业务源码；唯一写入为本报告。
- **裁决**：**`approve_with_notes`** — R1 的 **1 项 P1（`P1-1`）与全部 6 项 P2（`P2-1`~`P2-6`）均已无副作用闭环**，新增 2 条回归单测覆盖到位；无 P0/P1 残留，另有 2 条可忽略的实现整洁度观察项。

---

## 一、硬门禁核对（全部通过）

| 检查 | 结果 | 证据 |
| --- | --- | --- |
| 白名单 100%（全区间） | **通过** | `git diff --name-only 46937f94..4357faf6` 仍为同一 11 个文件，100% 落在 `DISPATCH.md` 7 项白名单内；本轮增量仅触及 `bridge/{dispatch,pump,reducer}.rs`、`store/mod.rs`、`features/commands/mod.rs`（5 个文件） |
| 工作树干净度 | **通过** | `git status --porcelain` 为空；`git diff --check 99aaf8eb 4357faf6` 退出 `0`、无输出 |
| `rustfmt --edition 2024 --check` | **通过** | 11 份白名单文件逐份退出 `0` |
| 既有公开结构体/枚举零增删字段 | **通过** | 本轮未触碰 `ActivePageRequest` / `BackpressuredCommand` / `ReadTrackMeta` / `PageConsumer` / `UiIntent` / `PreflightRequestContext` / `PreflightRevalidateNotice` / `PreflightReviewRequest`；`refresh_queued_transcript_cursors_from_model` 为 `pub(crate)` 私有辅助，签名变更全部 3 处调用点（`pump.rs:1648,1777,1816`）已同步 |
| 生产代码零禁用调用 | **通过** | 增量行仅 1 处命中 `.expect("meta C")`，位于 `bridge/pump.rs` 新增的 `#[cfg(test)] mod wave2b_r2_tests` 内；生产增量 = **0** |
| 字号红线 | **通过** | 本轮无新增 UI 文本/字号改动 |
| 新增回归测试 | **通过** | +2 条：`bridge/pump.rs::wave2b_r2_tests::{p1_1_remote_page_backpressure_then_lagged_fails_cleanly_and_allows_retry_same_cursor, p2_1_p2_2_window_replace_satisfies_queued_b_emits_outcome_and_promotes_extra_queued_c}`（与 S 的 315 → 317 passed 一致） |

---

## 二、R1 问题逐项复核

### P1-1（原阻塞项）· 远端分页在 `Lagged`/读隔离期被丢弃却遗留 `remote_pending_dispatch_pages` — **已闭环（双保险）**

**修复点 1（主路径）**：`pump.rs:1475-1486` `reset_in_flight_reads_on_lagged` 现在同时排空 `remote_in_flight_pages` **与** `remote_pending_dispatch_pages` 并推入 `lost_pages`（经 `EffectRequest::EmitPageOutcome` 发 `Failed`）；`pump.rs:1543-1549` 同步把 `pending_backpressure` 中所有 `LoadRemoteTranscriptPage` 条目一并剪除，二者原子对齐，不会出现「协调器已清、重试队列仍在」或反向的错配。

**修复点 2（防御路径）**：`dispatch.rs:1615-1634` 原先的裸 `continue` 改为先用 `take_remote_pending(host_id, thread_id, dir, cursor)` 取回对应条目并暂存 `isolated_remote_pages`，循环后 `dispatch.rs:1877-1883` 统一 `notify_failed_pages(..., "事件流恢复隔离中，远端分页请求已取消")`；`take_remote_pending` 返回 `None`（说明协调器侧已无对应项、终态已由其它出口发出）时不会重复通知。

**修复点 3（同批次命令逃逸）**：`pump.rs:1556-1578` 在 `Lagged` 同批剪除 `EffectRequest::DispatchCommand(LoadRemoteTranscriptPage)` 与 `outcome.commands` 中的同类命令，并保持 `command_read_metas` 1:1 对齐，杜绝「刚发出就撞栅栏」的窗口。经查全仓 `reducer`/`pump` 无任何 `EffectRequest::DispatchCommand(LoadRemoteTranscriptPage)` 生产发出点（远端分页只经 `handle_intent` → `enqueue_or_dispatch_remote_page`），该剪除为纯防御且无副作用。

**终态唯一性复核**：`Lagged` 路径下 `lost_pages` 各含一条 `Failed`，对应 `pending_backpressure` 条目已同步删除 → 重试循环不会再触达 → 恰好 1 条。`enqueue_or_dispatch_remote_page` 在隔离期的立即拒绝（`dispatch.rs:4958-4963`）未登记协调器、直接 `notify`，同样恰 1 条且措辞已改为「已拒绝，请稍后重试」。

**去重投毒复核**：`remote_pending_dispatch_pages` 清空后 `is_exact_page_active` 不再对同游标误报 `true`，`has_pending_work()` 回落 `false`。

**补测**：`p1_1_remote_page_backpressure_then_lagged_fails_cleanly_and_allows_retry_same_cursor` 覆盖 (1) `Backpressure` 入队 → (2) `Lagged` 恰 1 条 `Failed` + 双队列清空 + `has_pending_work()==false` → (3) 隔离期直接 `retry_backpressured_commands` 的防御分支恰 1 条 `Failed` → (4) 恢复快照后同游标（`before_seq = 50`）重发计数 `== 1` 且 `RemoteThreadResynced(OlderHistoryPage)` 收到 `Landed { items_count: 10, has_more: true }`。断言与 R1 报告要求的 (a)(b)(c) 一一对应。

**`RefCell` 安全性**：`dispatch.rs:1615` 的 `if let ... && ui.page_coordinator.borrow().is_read_isolated()` 依赖 Rust 2024 的 let-chain 条件临时量规则（`Cargo.toml:13 edition = "2024"`），条件内 `Ref` 在进入块前释放，块内 `borrow_mut()` 不会 panic；该路径已被上述单测第 (3) 步实际执行并通过（S 的 317 passed 佐证）。

---

### P2-1 · 窗口替换直接置空队首导致 `extra_queued_*` 搁浅且无终态 — **已闭环**

`reducer.rs:4004-4020`（older）与 `4097-4113`（newer）引入 `drop_older_head` / `drop_newer_head` 标志：先把队首 `take()` 进 `dropped_pages`，再 `= extra_queued_*.pop_front()` 递补；`reducer.rs:4172-4178` 在借用块外逐条 `EmitPageOutcome(Failed, "会话窗口已刷新，待派发分页请求已结束")`。非 mismatch 的 `else if` 分支（`reducer.rs:4052-4060` / `4144-4152`）同样改为「入 `dropped_pages` + 递补 extra」，不再出现队首为 `None` 而 `extra` 滞留导致 `take_next_queued` 提前 `break` 的搁浅。

**补测**：`p2_1_p2_2_window_replace_satisfies_queued_b_emits_outcome_and_promotes_extra_queued_c` 构造 A 在途 / B 队首（`until_seq = 35`）/ C 在 `extra`，B 收到满足目标的 `ThreadTailPageLoaded(30..=59)`，断言 B 恰发 1 条 `Failed`、C 立即顶到 `queued_older_transcript` 队首且 `extra` 清空，随后 A 落地自动推进 C、C 落地后协调器 `has_pending_work()==false`，总终态数 3（B Failed / A Landed / C Landed）。

### P2-2 · 「请求已满足/被替换」出口缺终态通知 — **已闭环**

- `reducer.rs:4021-4034` / `4114-4127`：`old_req`（取自 `older/newer_pending_dispatch`）在无法重排时，只要 `old_from_pending` 为真即推入 `dropped_pages` 发 `Failed`（R1 前是静默丢弃）；取自 `in_flight` 的克隆不推入（其本体仍在槽内，由 `min_valid_gen` 失效后在回包时发 `Failed`，不重复通知）。
- `pump.rs:1676-1725`：`refresh_queued_transcript_cursors_from_model` 改为返回 `Vec<ActivePageRequest>`，满足即入 dropped 并递补 extra；3 处调用点（`pump.rs:1645-1660` `release_lagged_read_fence_and_promote`、`1774-1790` `sync_deferred_page_reload_and_promote`、`1813-1829` `sync_deferred_page_reload_outside_batch`）均在释放 `page_coordinator` 借用后 `notify_failed_pages(..., "会话最新窗口已覆盖该分页目标，待派发请求已结束")`。

**无重复通知复核**：被丢弃的队首/`old_req` 均已从协调器移除，且 `old_from_pending` 的 `pending_backpressure` 条目已被 `cancelled_bp` 剪除，不会再被重试循环二次通知；重排成功的 `old_req` 不入 `dropped_pages`。

### P2-3 · `Lagged` 对 `pending_dispatch` 恒走失败分支 — **已闭环**

`pump.rs:1417-1424` 在任何 bump 之前快照四个 `*_min_valid_gen` 下界；`pump.rs:1492-1506`（older）/`1515-1529`（newer）改用 `pending.generation > 0 && >= prev_min && <= current_gen(AfterBump)` 判定：Lagged 前合法的未受理请求被归一为 `current_gen` 并经 `push_queued_request` 重排（若同线程队首被原地替换，被替换项入 `lost_pages` 发 `Failed`），不再被无条件判死；`cancelled_reads` 仍按旧 generation 剪除其 `pending_backpressure` 条目（push 在改代之前，顺序正确），不会出现「队列里一份、重试队列又一份」的双份投递。`push_queued_request` 的语义（同线程替换、异线程入 `extra` 队尾）比 R1 的 `head.replace + extra.push_front` 更符合 FIFO 公平性。

### P2-4 · 背压重试真正受理审批/导入后卡片与弹窗 UI 未即时刷新 — **已闭环**

`dispatch.rs:1574` 新增 `accepted_approval_or_import`，在 `Ok(_)` 分支的 `mark_interaction_attempt_accepted`（`1710-1713`）与 `mark_import_batch_accepted`（`1714-1719`）处置位，循环结束后 `dispatch.rs:1891-1897` 一次性 `commit_dirty(workspace/overlay/transient)`，`render_approval_body` 的「排队等待发送中…」与 `撤回排队` 按钮、以及导入弹窗的队列阻塞条都会随之重绘。撤回守卫（`is_approval_queued_unaccepted` / `is_import_batch_queued_unaccepted`）仍保持原语义，不存在误撤已受理决定的窗口。

### P2-5 · `is_import_batch_queued_unaccepted` 未按批次序号对齐 — **已闭环**

`store/mod.rs:2993-3010` 改为：先在 `pending_import_batches` 取 `batch_seq` 的 ordinal，再统计 `pending_backpressure` 中 `ImportLocalSessions` 的条数，返回 `ordinal < count`。与 `push_pending_import_batch` / `pop_pending_import_batch` / `withdraw_queued_import_batch` 的 ordinal 对齐约定一致（`pending_import_batches[i]` ↔ `pending_backpressure` 中第 i 个 `ImportLocalSessions`），并发多批也不会误判。

### P2-6 · `import_uncertain_outcome` 消费后未清空 — **已闭环**

`commands/mod.rs:246` 在 `should_apply` 通过后立即 `ui.transient.borrow_mut().import_uncertain_outcome = None;`（`reason` 已在前面从 clone 取出，后续 `imp.error_message = Some(reason.clone())` 与 `show_local_toast` 不受影响），消费即清，不再残留到下一次导入终态。

---

## 三、增量副作用与新引入风险排查

| 风险面 | 结论 |
| --- | --- |
| 终态「不重不漏」 | **通过**。新增/改动的 5 类出口（`Lagged` drain、重试隔离期 take、窗口替换 dropped、refresh 满足 dropped、`old_req` 丢弃）均为「先从协调器/队列移除，再恰发 1 条 `Failed`」；`in_flight` 克隆不重复入 dropped；`take_remote_pending` 返回 `None` 时不发；`refresh` 与 `promote_available_pages_locked` 看到的是互斥集合 |
| 借用安全（`RefCell`） | **通过**。`notify_failed_pages` 全部在 `page_coordinator` 借用块之外；`dispatch.rs:1615` 的 let-chain 条件临时量在 edition 2024 下于进入块前释放（并被新单测第 (3) 步实跑覆盖） |
| 状态机不变量 | **通过**。`min_valid_gen` 只在 `drain_*` / `drain_and_invalidate_consumer` / `reset_in_flight_reads_on_lagged` / `reconcile_*` 抬升；`push_queued_request` 保证同线程替换、异线程入 `extra`；`extra` 递补点已全覆盖（`take_next_queued`、`reducer` mismatch 与非 mismatch 分支、`refresh`、`fail_fenced_reads_on_recovery_abort`） |
| 写队列顺序（B04） | **未受影响**。本轮未改 `withdraw_queued_*` / `pending_backpressure` 排序逻辑 |
| B03 归因与 token 校验 | **未受影响**。`accepted_interaction_attempts` / `queued_approval_attempts` 语义与唯一归因入口未改动；仅在受理后补一次 `commit_dirty` |
| B05 / N09 | **未受影响**。仅多清一个已消费的 `import_uncertain_outcome` 字段 |
| 性能/增量重建红线 | **可接受**。`accepted_approval_or_import` 触发的 `commit_dirty(workspace/overlay/transient)` 仅在背压重试真正受理审批/导入时发生（低频路径），未进入流式增量热路径 |

---

## 四、P2 观察项（不阻塞，可留待后续顺手整理）

1. **`dispatch.rs:1891-1897` 脏域略宽**：重试受理审批时同时置了 `dirty.workspace = true` 与 `dirty.overlay = true`，审批实际只需卡片域与 `transient`（导入才需 `overlay`）。因仅在背压重试受理这一低频路径触发，实际开销可忽略，不影响裁决。
2. **`reducer.rs:3702-3709` 防御性回退分支未同步剪 `pending_backpressure`**：`CoreEvent::Error("LoadRemoteTranscriptPage(h/t)")` 的 `remote_pending_dispatch_pages` 回退取值路径只移除协调器条目并发 `Failed`，未剪除对应的 `pending_backpressure` 条目。生产上不可达（Core 不可能对一条 `Backpressure` 从未受理的命令回报错误；已受理的在 `remote_in_flight_pages`，走 `take_remote_in_flight_any_dir`），仅为与 P1-1 对称的整洁度问题，建议下次顺手补 `retain`。

---

## 五、结论

- R1 阻塞项 **P1-1** 已通过「`reset_in_flight_reads_on_lagged` 同时 drain 远端 pending + 重试循环原子 `take_remote_pending` 并补发 `Failed` + 同批命令剪除」三重修复彻底闭环，同游标去重不再被投毒，并有 `p1_1_remote_page_backpressure_then_lagged_fails_cleanly_and_allows_retry_same_cursor` 端到端断言。
- R1 的 **P2-1 ~ P2-6** 逐项闭环，无副作用、无新引入 P0/P1；新增 `p2_1_p2_2_*` 单测证明 `extra_queued` 递补与终态唯一。
- 全区间（`46937f94..4357faf6`）仍严格 11 文件白名单、工作树干净、`rustfmt` 全绿、生产增量零禁用调用；S 的 `cargo check` 0 告警与 3/3 轮 317 passed / 0 failed 与本轮静态结论一致。

**最终裁决：`approve_with_notes`**（建议放行合入；第四节 2 条 P2 可在后续 Wave 2C 顺手整理，不构成本单门槛）。
