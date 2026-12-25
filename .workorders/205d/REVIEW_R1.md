# 独立代码审查报告 `R-205d` R1（F-Stage1 Round 3 共享层收口复查）

```text
verdict: request_changes
checked_commit_sha: cb6b538f50b142818da7e8e6391cd26f92aa8832
branch: wo/205d-stage1-r3-closure
baseline: feat/nsh-migration @ 06be8d5cd53e945226d34c8cfa1c41d14c0ae7c2
increment: 7 既有共享父文件，+4281 / -387（205a 全量路径零改动）
P0: 0
P1: 1（R2-04 残留：Lagged 释放同消费域在途请求时误丢已排队的最新后继）
P2: 6（另 1 条协议固有局限备注）
```

审查方式：**纯静态只读**。全程未运行任何 `cargo` / `rustc` / 测试 / 格式化器，未修改任何业务源码、Git 状态或 worktree 文件；仅新建本报告文件。所有时序结论均来自源码、`crates/core` 协议实现与现有断言的推演，不声称已实际运行复现。

---

## 1. 基线、白名单与材料核验

| 项目 | 核验结果 |
|---|---|
| HEAD / 分支 | worktree `gpui-harness-workbench.worktrees/wo__205d-stage1-r3-closure` 的 `HEAD` = `cb6b538f50b142818da7e8e6391cd26f92aa8832`，分支 `wo/205d-stage1-r3-closure`，`git status --porcelain` 为空（工作区干净）。 |
| 基准祖先 | `06be8d5cd53e945226d34c8cfa1c41d14c0ae7c2` 为 HEAD 祖先；增量仅 3 个提交（`1a9531d` / `4d15c34` / `cb6b538`）。 |
| 改动白名单 | `git diff --name-only 06be8d5..HEAD` 恰为 7 个既有共享父文件：`bridge/{dispatch,mod,pump,recovery,reducer}.rs`、`contracts/viewport.rs`、`store/mod.rs`。无 `Cargo.toml` / `Cargo.lock` / `build.rs` / `third_party/**` / `features/**` / `crates/{app,core,cli,relay}/**` 变更；`bridge/mod.rs` 的改动全部落在 `mod tests` 内。 |
| 补丁材料 | `.workorders/205d/REVIEW_DIFF.patch` 首行带 UTF-8 BOM，按 BOM 归一后包含全部 7 个文件（首行即 `dispatch.rs`）。 |
| 上游阻断依据 | 已完整阅读 `.workorders/205d/DISPATCH.md`、`.workorders/F-Stage1/AUDIT_REPORT_R3.md` 全文，并对照阅读 `crates/core/src/model/{mod.rs,composer.rs}`、`command/{dispatch,peer_rpc,session,agy}.rs`、`model/mod.rs:7027-7135 / 4526-4566 / 4613-4648 / 7575-7619`。 |
| 验证数据来源 | 编译/测试结果由主监督 S 提供（`86 passed / 0 failed`、`cargo check` 0 告警、`rustfmt --check` 0），本审查未独立复跑，仅做静态一致性核对。 |

---

## 2. 逐项裁决总表

| 审查项 | 结论 | 关键证据与说明 |
|---|---|---|
| **R2-03** Delegation 隔离 / 切走零驱逐 / 3 态创建与写队列同步 | **基本清零（无 P1）** | `reducer.rs:838-960`：`!origin.is_user()` 独立分支，不消费 `pending_thread_create`、不改 `latest_selection`/恢复目标/活动标签；`crates/core/src/model/composer.rs:305-307` `is_user()` 仅 `User`。User 分支消费 pending 需同时满足 `origin == Local && is_accepted() && origin_draft_key/draft_version` 匹配。切走分支不再调用激活/驱逐路径，改用 `SubmitOrigin::Delegation` 走核心非用户后台插入（`model/mod.rs:7027-7044`：不切 `active_thread_id`、不驱逐缓存、不动草稿/过滤/焦点），仅按版本清理 A 的原稿。`PendingCreateLifecycle::{QueuedUnaccepted, AcceptedAwaitingReply}`（`store/mod.rs:372-449`）：`is_timed_out` 对未受理恒为 `false`；`on_pending_create_accepted`（`dispatch.rs:526-532`）只在 `Ok(Queued|Coalesced)` 时起算 15 s；`clear_pending_create_if_matches` 在取消（`dispatch.rs:1091-1104`）、`Disconnected`（`dispatch.rs:718-720`）、退出封口（`dispatch.rs:585-587`）同步清理；`handle_submit_draft`（`dispatch.rs:2798-2817`）单槽拒绝本地/远端、同 host/跨 host 的任何并发创建。详见 P2-02。 |
| **R2-04** 受控单飞 / 耗尽·断连·Lagged 释放推进 / `DispatchCore(SearchThreads)` | **P1 未完全清零** | 已核实：`pending_dispatch`（等容量）与 `in_flight`（已受理）严格分离（`store/mod.rs:150-206, 230-331`）；`is_read_track_valid`/`on_read_track_accepted`/`on_read_track_released`（`dispatch.rs:202-398`）按请求标识释放；5 次拒收耗尽与 `Disconnected` 精准释放并推进后继（`dispatch.rs:806-975`），后继推入 `pending_backpressure` 后由重试钩子真实发送；reducer 后继改走 `EffectRequest::DispatchTrackedRead` → `pump.rs:1477-1484` / `reducer.rs:2994-3000` 同一受控入口；`DispatchCore(SearchThreads / LoadOlder / LoadNewer / LoadTranscriptUntilSeq)` 全部纳入协调器（`dispatch.rs:2553-2615`），无旁路（已 grep 全仓 `UiCommand::SearchThreads` 等仅出现在受控入口）。**残留见 P1-01**：Lagged 释放同消费域在途请求时，把该消费域已排队的最新后继一并作废丢弃。另有 P2-01 / P2-07。 |
| **R2-05** 连续溢出疑义包有界补取 / 背压未受理与 Idle 晚包拦截 | **清零（无 P1）** | `recovery.rs:517-660` + `pump.rs:667-701` 在 `reduce()` 与流绑定之前分类：① Idle 下 `block_unsolicited_idle_initial/hydrate`（`finish_recovery` / `begin_resync` 置真）拦截恢复超时/失败后迟到的旧快照与补页（`recovery.rs:509-531, 829-846`）；② 当前代命令仍在背压未受理（`BackpressuredUnaccepted` 或 `PendingDispatch && current_stage_queued_in_backpressure`，`pump.rs:678-684`）时，同型回包 100% 判旧、直接 `DropStale` 并扣减疑义计数、不发额外命令；③ `stale_*_to_drain > 0` 且本代已受理时返回 `DropAmbiguousAndRefetch`（每代上限 `MAX_CONFIRM_REFETCHES_PER_STAGE = 2`，`recovery.rs:30`），真实循环经 `outcome.recovery_commands` → `dispatch_recovery_command` 携带 `RecoveryCommandMeta` 发出；④ `HydratePinnedThreads` 阶段同口径；⑤ 先刷 Lag 前缀再 `ack_resync()`、背压代校验、真实远端错误串匹配、`RecoveryTimeout` 与业务副作用保留（`pump.rs:189-236, 1325-1350, 1388-1440`）。残留退化见 P2-03。 |
| **R2-06** 归档/撤权单一目标收敛 / 64 满容空高亮 / 远端受阻先守卫后落盘 | **清零（无 P1）** | `reducer.rs:2682-2860` `converge_active_target_after_removal` 以**同一个** `ConvergedTarget` 一次性同步 `UiPreferences`+`SessionTabs`（`set_session_tab_active_authoritative`）、`model`（`select_thread` / `start_new_thread`）、`latest_selection`、`notify_recovery_target`，未驻留时仅发一次 `SelectThread` / `OpenRemoteThread`，无合法目标时统一落回空白新稿。`ThreadArchived`（`reducer.rs:2267-2325`）先判定受影响（模型活动 / 活动标签 / `latest_selection`），`remove_session_tabs_authoritative` 后收敛；`PairedPeerRevocationUpdated` / `PairedPeerRemoved`（`reducer.rs:1537-1712`）清 `active_remote_thread` / `remote_new_thread_draft` / `in_flight_remote_opens` / 远端标签后同规则收敛，`Lagged` 经 `active_reload_targets`（`pump.rs:1005-1034`）优先读 `latest_selection`，零重取被撤主机。满 64 容量在 `ThreadCreated` / `PromptSubmitted` / `ThreadSelected` / `RemoteThreadOpened` 四处均 `if !open_and_activate_session_tab { set_session_tab_active_authoritative(None) }`（`reducer.rs:366-369, 416-419, 933-936, 1901-1904`），内存与偏好一致。`switch_to_session_tab_key`（`dispatch.rs:3257-3284`）先 `check_pending_thread_create_timeout` + `is_remote_open_blocked_by_pending_create`，被拦时不落盘、不改高亮。残留细节见 P2-05。 |
| **Prep-B** 真实 `SendDraft` 绑定 `request_id` | **通过** | `dispatch.rs:2660-2711` 非 Ready 时把 `{request_id: req.request_id, draft_key, draft_version, host_id, thread_id, annotations, outcome}` 写入 `store.transient.pending_preflight_review`（`store/mod.rs:452-486, 1172-1182`）；`apply_draft_mutation_target` 在版本变化时清除（`dispatch.rs:1678-1690`）；`SelectThread`/`NewThread`/`switch_to_session_tab_key`/收敛路径清除（`dispatch.rs:1799-1801, 1868-1870, 3276, reducer.rs:2749`）；Ready 实际发送前清除（`dispatch.rs:2706`）。`matches_revalidate_notice` 同时校验 `request_id`/`draft_key`/`draft_version` 与当前草稿版本；`Loading` 不视为 `Ready`（`!preflight.is_ready()`）。端到端断言见 `bridge/mod.rs:7621-7860`。 |
| **Prep-E** `GhostPresentTracker` 失焦/遮挡/切窗作废 + 帧下界 | **通过（含 P2-04 观察）** | `contracts/viewport.rs:143-151` `invalidate_pending_and_presented` 同时清 `pending_by_owner` 与 `presented_by_owner`，递增 `invalidation_generation`，把 `frame_floor` 提到 `max(frame_floor, last_confirmed_frame_id)+1`；`set_window_active(false)` / `set_window_occluded(true)` / `set_expected_window_id(变更)` 均调用它（165-184）；`confirm_presented` 要求 `frame_id > last_confirmed && frame_id > frame_floor`（214-236）；`is_presented`/`is_presented_for` 也受 `frame_floor` 约束。失焦前旧回执在重新聚焦后必被拒（`bridge/mod.rs:7870-7930`、`viewport.rs:795-860`）。 |
| **退出封口拦截迟到业务编辑** | **通过（含 P2-06 观察）** | `apply_draft_mutation_target`（`dispatch.rs:1602-1618`）在 `shutdown_closing` 时返回 `applied=false` + 错误，不写 `model`、不 `mark_draft_dirty`、不发 `SaveDraft`；`dispatch_core_command_with_tracking` 白名单放行 `SaveDraft`/`Shutdown`（`dispatch.rs:582-593`），`begin_graceful_quit` / `flush_all_dirty_drafts_with` 仍可内部刷稿并登记 `DraftSaved` 等待集合，`R2-01` 的 250 ms 等待与回执接收未被破坏。断言见 `bridge/mod.rs:7940-8000`。 |
| **零可见行守卫** | **通过** | `contracts/viewport.rs:410-421` `VisibleContentScope::matches` 在 `visible_item_ids.is_empty()` 时返回 `false`；`mark_render_latency_presented_for_window` 收紧为仅签收 `host_id=None && thread_id="" && item_id=None` 的显式无作用域样本（`viewport.rs:679-693`）；既有 `r2_07` 断言已同步为“空集合返回 0 且样本保持 `Unshown`”（`bridge/mod.rs:4715-4730, 8014-8031`）。 |
| **防回归 R2-01 / R2-02 / R2-07 / Prep-A·C·D** | **未发现破坏** | R2-01：退出序列、托盘撤除、`shutdown_core` 单次、`emit_single_quit` 单出口未改，仅新增封口拦截（见上）。R2-02：`retry_backpressured_with` 的写命令 FIFO、`waiting_manual` 队头阻断、`SaveDraft` 尾部合并、`Disconnected` 保留未变（`dispatch.rs:764-1040`）；新增的读请求释放只作用于 `idempotent && read_track` 条目。R2-07：`pump.rs` 的 128 帧 / 2 ms 预算、接收时刻 FIFO、让出条件未改；`PumpStepOutcome` 新增并行字段但所有写入都经 `push_command` / `push_tracked_read`（全仓仅 `pump.rs:393,399,1060,1110` 四处），索引不错位。Prep-A：`record_thread_transition` / `drain_thread_transitions` 未改。Prep-C：`shell/**` 未改。Prep-D：`platform_open.rs` 未改。 |

---

## 3. 发现的问题清单

### P1

#### P1-01（R2-04 残留）`Lagged` 释放同消费域在途请求时，会把该消费域已排队的最新后继请求一并作废并静默丢弃

- **位置**
  - `crates/app-nsh/src/bridge/pump.rs:1035-1046`（搜索）、`pump.rs:1073-1092`（历史页）`reset_in_flight_reads_on_lagged`
  - `crates/app-nsh/src/store/mod.rs:193-206`（`SearchCoordinatorState::take_next_queued`）、`store/mod.rs:311-331`（`PageCoordinatorState::take_next_queued`）
  - 生成 bump 源头：`crates/app-nsh/src/bridge/dispatch.rs:2933-2992`（`enqueue_or_dispatch_search`）、`dispatch.rs:3005-3105`（`enqueue_or_dispatch_page`）
- **机理**
  1. 同消费域已有 `in_flight` 请求时，新请求进入排队：`enqueue_or_dispatch_search` 先 `bump_generation(consumer)`（`gen: 1 → 2`），再把 `ActiveSearchRequest{generation: 2}` 放进 `queued_sidebar`（`dispatch.rs:2960-2985`）。页面同理：`queued_older_transcript`/`queued_newer_transcript` 记的是 `gen = in_flight.gen + 1`。
  2. 随后 `Lagged` 到达：`reset_in_flight_reads_on_lagged` 先 `coord.in_flight.take()` 并 `bump_generation(lost.consumer)`（`gen: 2 → 3`），紧接着 `if !coord.is_busy() { coord.take_next_queued() }`。
  3. `take_next_queued` 的实现是 `let Some(req) = self.queued_sidebar.take()` 后校验 `req.generation == self.sidebar_generation`；此时 `2 != 3`，条目被 `take()` 取出后**直接丢弃**并返回 `None`。
- **可复现反例（搜索，单消费域）**
  1. `handle_intent(SearchThreads{consumer: Sidebar, query: "A", page_size: 50})` → 命令被受理，`in_flight = Sidebar@gen1`。
  2. 用户继续输入触发 `handle_intent(SearchThreads{consumer: Sidebar, query: "AB", page_size: 50})` → `is_busy()` 为真，`queued_sidebar = Sidebar@gen2`，未发送。
  3. 事件通道溢出，`SubscriberFrame::Lagged{missed_from_seq}` 到达 → `reset_in_flight_reads_on_lagged`：`in_flight` 清空、`sidebar_generation = 3`；`take_next_queued()` 取出 `gen2` 后因 `2 != 3` 丢弃 → `outcome.commands` 为空，`active_search = None`。
  4. 结果：**`query = "AB"` 的 `SearchThreads` 从未被发出**，协调器虽恢复空闲但用户最新查询结果永远不会出现（搜索框显示 “AB”，列表停留在旧结果或空结果），仅 `last_error` 记录一条与本次查询无关的 “Lagged 溢出” 文案。
- **可复现反例（历史页）**
  1. `LoadOlderTranscript{consumer: Transcript, thread_id: T, before_seq: 50}` → 受理，`older_in_flight = Transcript@gen1`。
  2. 用户再次点击加载更早 → `queued_older_transcript = Transcript@gen2`。
  3. `Lagged` → `transcript_older_generation: 2 → 3`，`take_next_queued(Older)` 取出 `gen2` 后丢弃 → 第二次翻页请求永久丢失（`Newer` 方向同理）。
- **与任务书/验收的冲突**：`DISPATCH.md §1.2.4` 明确要求“并在恢复后**重新派发仍有效的最新待发请求**”；`AUDIT_REPORT_R3.md §3 R2-04` 要求“在恢复边界处理失效、排清和最新目标补取”。当前实现只覆盖“后继属于**另一个**消费域/方向”的情形。
- **为何现有测试未捕获**：`bridge/mod.rs:6739-6800` 的 Lagged 断言刻意构造成 `in_flight = Palette` + `queued = Sidebar`（搜索）、`in_flight = LibraryInspector(Older)` + `queued = Transcript(Older)`（分页）；被 bump 的消费域与排队条目的消费域不同，`gen` 恰好仍然相等，所以通过。
- **建议修复（最小改动）**：在 `reset_in_flight_reads_on_lagged` 里 `bump_generation(lost.consumer[, dir])` 之后，把同一消费域（页面还要同方向）仍有效的排队条目重新打上**新** `generation`（`queued_sidebar/queued_palette`；`queued_older_*/queued_newer_*` 按 `(consumer, direction)` 匹配重打），再调用 `take_next_queued()`。bump 仍然保留，以便随后到达的旧代晚包被 `valid = req.generation == current_generation` 拒绝。
- **建议新增断言**：`in_flight = Sidebar("A")` + `queued = Sidebar("AB")` → `Lagged` → 断言 `outcome.commands` 恰含 1 条 `SearchThreads{query: "AB"}`，且旧代 `SearchResults("A")` 到达时被丢弃、不写入模型；分页同理构造 `Transcript(Older) in_flight + Transcript(Older) queued`。

### P2

#### P2-01（R2-04）无可用命令通道时 `dispatch_tracked_read_command` 把未发送的读请求标记为“已受理”，槽位永不释放

- **位置**：`crates/app-nsh/src/bridge/dispatch.rs:145-154`
  ```rust
  if !has_live_command_transport(ui) {
      on_read_track_accepted(ui, &read_track); // pending_dispatch -> in_flight
      return Err(CommandSendError::Disconnected);
  }
  ```
- **问题**：对比 `dispatch_core_command`（`dispatch.rs:120-127`）与 `dispatch_recovery_command`（`dispatch.rs:132-139`）都只是直接返回 `Disconnected`；此处却调用 `on_read_track_accepted` 把 `pending_dispatch` 搬进 `in_flight`（或把页面 `older/newer_pending_dispatch` 搬进 `*_in_flight`），随后没有任何释放路径，也不写 `last_error`。
- **反例**：离线/演示模式（`shell/mod.rs:247-267`，`ingress` 为 `None` 时 `core_handle = None`，`has_live_command_transport` 为 `false`）中打开侧栏搜索 → `enqueue_or_dispatch_search` → `dispatch_tracked_read_command` → `in_flight = Some(Sidebar@gen1)`；此后 `is_busy()` 恒为真，所有后续搜索只进 `queued_sidebar` 永不派发；页面方向同理（`older_in_flight` 永久占用）。虽离线模式本就没有 Core 回包，但“把未发送请求记为已受理并永久占槽”与 R2-04“断连必须精准释放槽并记录可观测错误”直接冲突。
- **建议**：改为 `let _ = on_read_track_released(ui, &read_track, Some("后台核心命令通道不可用"), false); return Err(CommandSendError::Disconnected);`（或直接返回不改状态）。

#### P2-02（R2-03）`handle_submit_draft` 在单槽拒绝与命令构建失败之前就改写 `latest_selection`

- **位置**：`crates/app-nsh/src/bridge/dispatch.rs:2722-2739`（`selection_gen` 计算块）对比 `dispatch.rs:2798-2817`（单槽拒绝）与 `dispatch.rs:2820-2846`（`build_submit_command` 失败分支）
- **问题**：`pending_create` 计算阶段在 `latest_selection` 不是 `NewThread` 时会**立即写入** `LatestSelectionTarget::NewThread{ generation: next_gen, host_id, shared_workspace_id }`，而单槽拒绝与 `build_submit_command` 的 `Err` 分支都在其后。
- **反例 A（校验失败仍改状态）**：全新 store（`latest_selection == None`，`model.active_thread_id == Some("thr-b")`）提交一条缺少 `shared_workspace_id` 的远端新建 `SendDraft` → 先写入 `latest_selection = NewThread{host: peer-x, sw: None}`，随后 `build_submit_command` 返回 `Err("远端新建会话缺少 shared_workspace_id…")`，无 pending 落库。此后若发生 `Lagged`，`active_reload_targets`（`pump.rs:1005-1013`）优先读 `latest_selection`，恢复目标变成 `(None, None)` 而不是活动线程 `thr-b`，活动线程正文不会重载。
- **反例 B（重复提交被拒仍改状态）**：`latest_selection = Thread{B}` 且已有 pending 创建时再提交首次创建 → 单槽检查拒绝，但 `latest_selection` 已被改成 `NewThread{next_gen}`；若此前 pending 的 `selection_gen` 与 `next_gen` 关系被扰动，`PromptSubmitted` 的 `switched_away_on_create`（`reducer.rs:883-899`）与 `Error` 的 `on_local_create` 匹配（`reducer.rs:2500-2515`）都可能误判。
- **建议**：把 `latest_selection` 写入移到“单槽检查通过 + `build_submit_command` 返回 `Ok`”之后（先在局部变量算出 `selection_gen`，拒绝路径不得产生任何副作用）。

#### P2-03（R2-05）连续 ≥4 次溢出时，有界确认补取预算（每代 2 次）不足以消化无界的疑义计数，仍会出现 6 s 假超时

- **位置**：`crates/app-nsh/src/bridge/recovery.rs:30`（`MAX_CONFIRM_REFETCHES_PER_STAGE = 2`）、`recovery.rs:424-460`（`note_superseded_in_flight` 无上限累加 `stale_initial_to_drain` / `stale_hydrate_to_drain`）、`recovery.rs:563-580`、`590-605`（`stale_* > 0` 分支）
- **推演**：`gen1` 受理 → `Lagged#2`（`stale=1`，`gen2` 受理）→ `Lagged#3`（`stale=2`，`gen3` 受理）→ `Lagged#4`（`stale=3`，`gen4` 受理）。若前 3 份快照均被第二次/第三次/第四次溢出真实跳过（`K/control/subscription.rs:196-218`），仅 `gen4` 的一份到达：
  1. `gen4` 回包：`stale 3→2`，`confirm_refetch_count 0→1` → 发出确认补取 #1；
  2. 补取 #1 回包：`stale 2→1`，`confirm_refetch_count 1→2` → 发出确认补取 #2；
  3. 补取 #2 回包：`stale 1→0`，但 `confirm_refetch_count == 2` 不再补取 → 返回 `DropStale`；
  4. 此时已无任何在途快照 → 6 s 后 `RecoveryTimeout`，**尽管手里已经收到过一份 100% 新鲜的快照**（补取 #2 的回包）。
  即：可消化上限是 `stale <= 2`，而 `stale` 无上限。这是有界退化（不会死循环），但在持续洪泛下会让本可成功的代次失败并弹出恢复失败提示。
- **建议**：确认补取命令是在所有旧快照都已产出/丢弃之后才发出的（Core 命令 FIFO + 事件 FIFO），因此可在返回 `DropAmbiguousAndRefetch` 时把 `stale_*_to_drain` 直接清零（下一次同型回包只可能是本次补取的新鲜结果），或让预算按 `stale_*_to_drain` 动态派生（`min(stale, K)` / 无固定 2 次上限但保证 `stale` 每轮递减）。

#### P2-04（Prep-E）`GhostPresentTracker` 的失效操作不幂等，`frame_floor` 每次调用 +1，可能把合法新回执长期拒之门外

- **位置**：`crates/app-nsh/src/contracts/viewport.rs:143-151`（`frame_floor = max(frame_floor, last_confirmed) + 1`）、`viewport.rs:165-179`（`set_window_active(false)` / `set_window_occluded(true)` 无幂等判断）、`viewport.rs:214-236`（`confirm_presented` 要求 `frame_id > frame_floor`）
- **问题**
  1. **重复事件放大**：`set_window_active(false)`、`invalidate_on_window_blur()`、`set_window_occluded(true)` 在状态已经是 `inactive`/`occluded` 时仍会再次执行 `frame_floor = frame_floor + 1`。失焦 + 遮挡同时发生、或平台重复上报 blur，都会让 `frame_floor` 相对真实合成器帧号不断抬升；`confirm_presented` 是 `frame_id > frame_floor`（严格大于），一旦 `frame_floor` 超过下一批真实帧号，即使重新登记 pending 并收到新帧回执也会被持续拒绝（fail-closed，但表现为 Tab 预测长期无法启用，且无任何诊断）。
  2. **每次失效固定多跳一帧**：`last_confirmed = N` 时 `frame_floor = N + 1`，而判定是 `frame_id > frame_floor`，因此 `N + 1` 这一帧的新回执会被拒，需要等到 `N + 2`。
- **建议**：① 幂等化——`if !self.window_active { return; }`（遮挡、切窗同理），`invalidate_on_window_blur` 走同一守卫；② 把下界语义统一为 `frame_floor = max(frame_floor, last_confirmed)` 且判定 `frame_id > frame_floor`（或在保留 `+1` 语义时把判定改成 `frame_id >= frame_floor`），避免无故多丢一帧；③ 为重复 blur / blur+occlude 连发补一条断言：`min_valid_frame_id()` 不因重复失效继续增长。

#### P2-05（R2-06）收敛后继候选只承认“已驻留 `model.threads` 的本地线程 / 已加载 `paired_peers` 的远端主机”，可能跳过后继标签或误落回空白新稿

- **位置**：`crates/app-nsh/src/bridge/reducer.rs:2702-2740`
- **问题**：`converge_active_target_after_removal` 对 `local:` 候选要求 `model.threads.iter().any(|t| t.id == local_id && !model.is_thread_archived(...))`，对 `remote:` 候选要求 `model.paired_peers` 中存在未撤销主机。归档分支里被归档标签已由 `remove_session_tabs_authoritative` 移除，剩余标签天然合法，但**未驻留**（不在 page 0、尚未 `PinnedThreadsHydrated`）的本地标签会被判为非法；若此时 `paired_peers` 尚未加载（`PairedPeersLoaded` 晚于 `ThreadArchived`），远端标签也会被判为非法。
- **后果**：在仍有合法持久化标签的情况下，收敛可能跳到更靠后的已驻留标签，或直接落到 `BlankNewThread` 并把 `session_tab_active` 置 `None`（六处仍自洽，但用户打开的标签被丢弃）。冷启动路径通常已被 `HydratePinnedThreads`（`ingress.rs:46-57` 把 `session_tabs` 纳入 hydrate 列表）覆盖，故风险主要在“远端主机列表未到”与“运行期新开未 hydrate 标签”的窄窗。
- **建议**：本地候选改为“标签存在且不在 `archived_set` 内”（或对未驻留候选仍派发一次 `SelectThread`，与“未驻留仅派发一次加载”的规则一致）；远端候选在 `paired_peers` 为空（未加载）时按“不在本次撤销主机集合内”放行。

#### P2-06（退出封口）`UiIntent::Custom` 在封口检查之前直接分发

- **位置**：`crates/app-nsh/src/bridge/dispatch.rs:1761-1766`
- **问题**：`handle_intent` 先处理 `UiIntent::Custom { .. }` 并 `return`，再执行 `if shutdown_closing && is_blocked_during_shutdown(&intent) { return; }`。封口后 206/208 等特性注册的自定义意图仍会执行；其内部的 Core 写命令会被 `dispatch_core_command_with_tracking` 的封口守卫拦截（`dispatch.rs:582-593`），但仍可直接改 `UiStore`/`model`（例如草稿模型、队列状态），与“封口后停止接受新业务编辑”的意图不完全一致。
- **建议**：把 `Custom` 也纳入封口判断（`if *ui.shutdown_closing.borrow() { return; }` 置于 `Custom` 分发之前，或对 `Custom` 复用 `is_blocked_during_shutdown` 并保留白名单 domain）。

#### P2-07（R2-04 备注：协议固有局限）跨消费域分页晚包在序号区间重叠时仍可能串包

- **位置**：`crates/app-nsh/src/bridge/reducer.rs:578-582`（`matches_older`）、`reducer.rs:672-676`（`matches_newer`）、`reducer.rs:600-602`（`valid` 只比对**被取用请求自身**的消费域代）
- **反例**：`LoadOlderTranscript{LibraryInspector, T, before_seq: 50}` 已受理（`older_in_flight = Inspector@gen1`）；`LoadOlderTranscript{Transcript, T, before_seq: 20}` 排队（`Transcript@gen1`）；`Lagged` → 释放 Inspector、`inspector_older_generation: 1→2`，提升并受理 Transcript 请求（`in_flight = Transcript@gen1`，`cursor_seq = 20`）。若 Inspector 的迟到回包 `latest_seq = 15`（`15 < 20` 满足 `matches_older`），它会被当作 Transcript 请求的回包取出，`valid` 校验的是 Transcript 自身的代（相等）→ 通过 → 把 Inspector 的旧页写进主 transcript 消费域。
- **说明**：`OlderTranscriptPageLoaded` / `NewerTranscriptPageLoaded` / `SearchResults` 均无通用请求号，这是协议层固有歧义；本轮新增的 `thread_id + seq` 匹配与代校验已经比 205c 更严格（现有测试 `bridge/mod.rs:6778-6820` 用的是 `latest_seq = 45` 与 `cursor = 20` 不重叠的场景）。如要彻底消除，需要 Core 侧回包携带请求标识或消费域；在不动 `crates/core` 的约束下，可考虑“释放后把该 (consumer, direction) 的旧代请求登记为待排清，并在收到无法排除归属的回包时优先按 seq 连续性（`latest_seq == cursor - 1`）判定”，或至少把这一残余限制写入交接说明。

---

## 4. 逐项对抗推演补充（已核对为正确、不构成问题）

1. **R2-03 Delegation / WatchWake 隔离**：`!origin.is_user()` 分支对 `created_new_thread=false` 也保持非激活更新（仅 `mark_thread_list_rebuild` + `sidebar`）；核心非用户路径（`model/mod.rs:7027-7100`）确认不切 `active_thread_id`、不 `evict_inactive_thread_caches`、不 `clear_draft_if_version_matches`、不改 `filter`/`focused_interaction_id`；`begin_submitted_task` 在 `WatchWake` 或非用户 prompt 文本时直接返回。
2. **切走分支零驱逐**：`reducer.rs:901-926` 使用 `SubmitOrigin::Delegation{request_id:"", parent_thread_id:""}` 走核心非用户分支，`thread_meta.transcript.clear()` 只作用于新线程 A；`active_thread_item_seqs`、B 的 `transcript`、`filter.inbox_only`、`focused_interaction_id`、B 草稿均无写入点；A 的原稿仅在 `clear_draft_if_version_matches(owner, ver)` 成功时清理，版本已升到 v2 的草稿不会被误清（`bridge/mod.rs:6240-6300` 已断言）。
3. **创建受理时序**：`on_pending_create_accepted` 只在 `Ok(Queued|Coalesced)` 触发（`dispatch.rs:673-683`、`dispatch.rs:858-871`）；`has_pending_mutating` 分支只对 `!idempotent` 的写命令生效（`dispatch.rs:617-619`），因此 `SubmitPrompt`/`CreateRemoteThread` 被写队头挡住时进入 `pending_backpressure` 且保持 `QueuedUnaccepted`，20 s 后 `check_pending_thread_create_timeout` 仍返回 `false`（`store/mod.rs:440-448`）。取消（`cancel_exhausted_command_with`）、`Disconnected`（`dispatch.rs:718-720`）、退出封口均原子清 pending。
4. **R2-04 耗尽/断连释放**：`retry_backpressured_with` 对 `idempotent && read_track` 条目在 `attempts >= 5` 或 `Disconnected` 时收集 `exhausted_reads` / `disconnected_reads`，循环后统一 `on_read_track_released` 并把提升的后继以 `attempts = 0` 重新入队，随后 `has_auto_retryable` 触发重试钩子（`dispatch.rs:806-1005`）。不依赖伪造前驱回包。
5. **R2-04 排队取消**：换词（`dispatch.rs:2960-2985`）、关面板（`invalidate_search_consumer_and_pump`）、切线程/关抽屉（`invalidate_page_consumer_and_pump`）都会从 `pending_backpressure` 精确按 `(consumer, generation)` 移除未受理条目并立即可派发新请求（`dispatch.rs:400-524`）。
6. **R2-05 背压未受理判定**：`current_stage_queued_in_backpressure` 由 `pending_backpressure` 中 `recovery` 元数据满足 `is_meta_valid` 的条目判定（`pump.rs:678-684`），配合 `recovery_backpressured_hook`（`pump.rs:1303-1311`）设置 `BackpressuredUnaccepted`；两种信号任一命中即把同型回包判旧。
7. **R2-05 阶段推进与补取互斥**：`DropAmbiguousAndRefetch` 只在 `reduce()` 之前返回并 `mark_applied`，不推进代、不解除隔离、不清 `recovery_error`；真实循环经 `outcome.recovery_commands` 在 `ack_resync()` 之后、`sync_recovery_timeout_timer` 之前派发（`pump.rs:1470-1484`），代次/阶段校验失败时会被 `is_command_valid` 剪掉（`pump.rs:334-339`）。
8. **R2-06 六处收敛**：`converge` 用同一个 `ConvergedTarget` 写入 `set_session_tab_active_authoritative`（同时同步 `preferences` 信号、`session_tabs` 内存与 `model` 保留集，`store/mod.rs:1185-1193`）、`model.select_thread/start_new_thread`、`latest_selection`、`notify_recovery_target`；`Lagged` 时 `active_reload_targets` 优先取 `latest_selection`，因此恢复目标与被撤主机解耦。`[A,B,C]`（相邻 B、最近更新 C）→ 收敛到 B，`SelectThread` 只发 1 次（`bridge/mod.rs:7168-7180`）。
9. **64 满容**：`open_and_activate_session_tab` 返回 `false` 只可能来自非法键或 `open_session_tab` 满容（`store/mod.rs:1120-1166` + `theme/preferences.rs:1174-1190`），随后 `set_session_tab_active_authoritative(None)` 使内存/偏好一致为 `None`，不会在旧标签高亮下展示第 65 个正文。
10. **Prep-B 双通知只触发一次**：第一次通知后 `handle_intent(SendDraft)` 若 `Ready` 则 `clear_pending_preflight_review()`，第二次相同通知在监听端 `store.pending_preflight_review()` 为 `None` 直接返回（`bridge/mod.rs:7760-7860` 已断言）。
11. **Prep-E 旧回执**：`invalidate_pending_and_presented` 清空 `pending_by_owner`，即使旧回执帧号更大，重新聚焦后 `confirm_presented` 既无 pending 匹配又被 `frame_floor` 拦截；遮挡解除同口径（`viewport.rs:795-860` 已断言）。
12. **零可见行**：`VisibleContentScope::matches` 空集合返回 `false`；`mark_render_latency_frame_outcome_for_scope` 与 `mark_render_latency_presented_for_scope` 均经 `matches`，空集合签收数为 0 且样本保持 `Unshown`。

---

## 5. 建议补充的最小断言（不改变结论，供修复轮一并落地）

1. **P1-01 必补**：`Sidebar` 在途 + `Sidebar` 排队 + `Lagged` → 断言后继 `SearchThreads` 实际发出 1 次、旧代 `SearchResults` 被丢弃；`Transcript(Older)` 在途 + `Transcript(Older)` 排队 + `Lagged` 同款；`Newer` 方向同款。
2. **P2-01**：无 `command_sink`/`core` 时调用 `handle_intent(SearchThreads)` → 断言 `in_flight.is_none()` 且 `last_error.is_some()`，随后（若通道恢复）新搜索仍能派发。
3. **P2-02**：`latest_selection = Thread{B}` 下提交缺 `shared_workspace_id` 的远端新建 `SendDraft` → 断言 `latest_selection` 未被改写、无 pending 落库。
4. **P2-03**：构造 4 次连续 `Lagged`（前 3 份快照全部真实丢失，仅第 4 份到达）→ 断言代 4 在 2 次确认补取内成功恢复而非 6 s 超时。
5. **P2-04**：重复 `set_window_active(false)` / `invalidate_on_window_blur()` 两次 → 断言 `min_valid_frame_id()` 不再增长；失焦后重新登记 pending，`frame_id == last_confirmed + 1` 的回执可被接受。
6. **R2-06 覆盖补齐**：`[A]` 单标签归档后无剩余合法标签 → 断言 `session_tab_active == None`、`model.active_thread_id == None`、`latest_selection == NewThread`、恢复目标为空；`PairedPeerRemoved` 路径（当前测试只覆盖 `PairedPeerRevocationUpdated`）；`converge` 遇到未驻留后继标签时的行为断言。
7. **P2-06**：封口后 `UiIntent::Custom` 被拦截（或明确记录白名单 domain）。

---

## 6. 结论

- **R2-05 / R2-06 / Prep-B / Prep-E / 退出封口 / 零可见行守卫**：核心语义已按要求落地，未发现 P1 级反例；有 P2 级边界退化（P2-03、P2-04、P2-05）。
- **R2-03**：Delegation 隔离、切走零驱逐、单槽串行与 3 态生命周期语义成立；有 P2 级副作用问题（P2-02）。
- **R2-04**：耗尽/断连/取消/DispatchCore 旁路均已堵住，但 `Lagged` 边界对“同消费域已排队的最新后继”存在可复现的静默丢失（P1-01），**R2-04 尚未彻底清零**。
- **防回归**：R2-01 / R2-02 / R2-07 与 Prep-A / C / D 未发现破坏。

**裁决：`request_changes`**（针对 `cb6b538f50b142818da7e8e6391cd26f92aa8832`）。修复 P1-01 并补齐对应断言后，建议连同 P2-01 ~ P2-04 的最小改动一起复核；其余 P2 可在同一轮或交接说明中处理。
