# 独立代码审查报告 `R-205d` R2（R1 问题清零增量复核）

```text
verdict: approve_with_notes
checked_commit_sha: 30ce699c7bc56e36d1a7a297a7bab913c40d4936
branch: wo/205d-stage1-r3-closure
baseline: feat/nsh-migration @ 06be8d5cd53e945226d34c8cfa1c41d14c0ae7c2
increment: cb6b538f50b142818da7e8e6391cd26f92aa8832..30ce699c7bc56e36d1a7a297a7bab913c40d4936（6 文件，+870 / -62）
P0: 0
P1: 0（R1 的 P1-01 已闭合）
P2: 0 需修改项（R1 的 P2-01..P2-06 全部闭合；另附 4 条低风险观察 N-01..N-04）
```

审查方式：**纯静态只读**。全程未运行任何 `cargo` / `rustc` / 测试 / 格式化器，未修改任何业务源码、Git 状态或 worktree 文件；仅新建本报告文件。所有结论均来自源码、`crates/core` 协议行为与现有断言的推演，不声称已实际运行复现。

---

## 1. 基线、白名单与材料核验

| 项目 | 核验结果 |
|---|---|
| HEAD / 分支 | worktree `gpui-harness-workbench.worktrees/wo__205d-stage1-r3-closure` 的 `HEAD` = `30ce699c7bc56e36d1a7a297a7bab913c40d4936`，分支 `wo/205d-stage1-r3-closure`，`git status --porcelain` 为空。 |
| 增量范围 | `cb6b538..30ce699` 恰为 6 个既有共享父文件：`bridge/{dispatch,mod,pump,recovery,reducer}.rs`、`contracts/viewport.rs`（+870 / -62）。`store/mod.rs` 在本增量中**零改动**。 |
| 全量白名单 | `06be8d5..30ce699` 仍为 7 个既有共享父文件（含 `store/mod.rs`），无 `Cargo.toml` / `Cargo.lock` / `build.rs` / `third_party/**` / `features/**` / `crates/{app,core,cli,relay}/**` 变更；`bridge/mod.rs` 改动全部位于 `mod tests`。 |
| 补丁材料 | `.workorders/205d/REVIEW_DIFF_R2.patch`（1129 行）含全部 6 个文件，与 `git diff cb6b538..HEAD` 一致。 |
| 验证数据 | 由主监督 S 提供（87 passed / 0 failed、`cargo check` 0 告警、`rustfmt --check` 0），本审查未独立复跑。 |

---

## 2. R1 问题逐项闭合核验

| R1 编号 | 复核结论 | 代码证据与推演 |
|---|---|---|
| **P1-01**（R2-04：Lagged 误丢同消费域排队后继） | **已闭合** | `pump.rs:1035-1050`（搜索）、`pump.rs:1083-1117`（分页 Older/Newer）：`reset_in_flight_reads_on_lagged` 在 `bump_generation` 前先读 `prev_gen = current_generation(consumer[, dir])`，bump 得到 `next_gen`，随后把**同一消费域**（页面还同方向）排队条目的 `generation` 从 `prev_gen` 改写为 `next_gen`（`queued_sidebar/queued_palette`、`queued_older_transcript/queued_older_inspector`、`queued_newer_transcript/queued_newer_inspector`），再走 `if !is_busy() { take_next_queued() }`。核对不变量：`enqueue_or_dispatch_*`（`dispatch.rs:2933-3105`）每次入队都先 `bump_generation` 并以“当前代”写入排队槽，因此排队条目 `generation == prev_gen` 恒成立 → 改写后 `== next_gen` → `take_next_queued` 校验通过并提升；旧代在途回包仍因 `valid = req.generation == current_generation`（`reducer.rs:520-522, 601-602`）及查询/线程/序号匹配被丢弃；跨消费域场景（排队条目属另一消费域，其代未被 bump）保持原行为。搜索/页面两条路径与 `Newer` 方向均已覆盖。 |
| **P2-01**（无通道时把读请求记为已受理） | **已闭合** | `dispatch.rs:150-153`：`!has_live_command_transport` 时改为 `on_read_track_released(ui, &read_track, Some("后台核心命令通道不可用"), false)` 后返回 `Disconnected`。搜索侧清除匹配的 `pending_dispatch`/`in_flight`、写入 `last_error`、按 `!is_busy()` 清 `active_search`（`dispatch.rs:272-330`）；页面侧清除对应方向的 pending/in_flight 并重算 `active_page_request`（`dispatch.rs:336-398`）。不再出现未发送却占用单飞槽的永久楔死。 |
| **P2-02**（拒绝路径提前改写 `latest_selection`） | **已闭合** | `dispatch.rs:2718-2740` 改为在局部计算 `(selection_gen, new_sel_candidate)`，**不**写 `latest_selection`；仅在单槽检查通过（`dispatch.rs:2806-2817`）且 `build_submit_command` 返回 `Ok`（`dispatch.rs:2827-2834`）后才提交 `LatestSelectionTarget::NewThread`。被拒/校验失败路径零副作用（`next_request_generation()` 仅消耗一个序号，无状态污染）。 |
| **P2-03**（连续溢出补取预算不足） | **已闭合** | `recovery.rs:31-34`：`MAX_STALE_DRAIN_PER_STAGE = 16`，`MAX_CONFIRM_REFETCHES_PER_STAGE = MAX_STALE_DRAIN_PER_STAGE`；`recovery.rs:438-450` 把 `stale_initial_to_drain` / `stale_hydrate_to_drain` 的累加封顶在 16。推演：`stale = S (≤16)` 时，最坏“旧包全丢、只剩本代一份”需要 `S + 1` 份回包才能 Accept，而补取上限 16 恰好提供 `1 + 16 = 17` 份（`S=16` 时第 16 份回包递减到 0 并发出第 16 次补取，第 17 份回包命中 `stale == 0` → `Accept`）；`stale=3`（4 次连续 Lagged）只需 3 次补取。`HydratePinnedThreads` 阶段同口径（`recovery.rs:603`）。不再出现 6 s 假超时。 |
| **P2-04**（Prep-E 失效不幂等 / 多丢一帧） | **已闭合** | `viewport.rs:143-148`：`frame_floor = frame_floor.max(last_confirmed_frame_id)`（去掉 `+1`）；`viewport.rs:162-188`：`set_window_active(false)` / `set_window_occluded(true)` 引入 `was_active` / `was_occluded` 幂等判断——仅在状态**首次**翻转时递增 `invalidation_generation` 并同步 `frame_floor`，重复调用只清两张表不漂移下界。`confirm_presented` 仍要求 `frame_id > last_confirmed_frame_id && frame_id > frame_floor`（`viewport.rs:228-234`），失焦/遮挡前的旧回执在重新聚焦后仍被“pending 键已清空 + 下界”双重拒绝；`min_valid_frame_id() = frame_floor + 1` 在失效后等于 `last_confirmed + 1`，不再固定多丢一帧。 |
| **P2-05**（收敛后继只认已驻留线程/已加载主机） | **已闭合** | `reducer.rs:2704-2711` 新增 `archived_local_ids: &BTreeSet<&str>` 与 `removed_remote_hosts: &[String]` 两个入参；三处调用点分别传入归档集合（`reducer.rs:2334-2341`）、撤销主机列表（`reducer.rs:1630-1637`）、被移除主机（`reducer.rs:1714-1722`）。本地候选放宽为“非空、不在 `archived_local_ids`、不在 `model.archived_threads`”（`reducer.rs:2731-2741`）；远端候选在 `paired_peers` 尚未加载（为空）时按“不在 `removed_remote_hosts`”放行，已加载时仍要求存在未撤销记录（`reducer.rs:2749-2763`）。`needs_load` 改为 `is_none_or(|t| !t.transcript_loaded)`，并在 `select_thread` 返回 `false`（未 hydrate/未驻留）时兜底设置 `active_thread_id` 并清远端视图，随后仍只派发 **1** 次 `SelectThread`（`reducer.rs:2787-2800`）。 |
| **P2-06**（`UiIntent::Custom` 绕过退出封口） | **已闭合** | `dispatch.rs:1760-1770`：封口判断改为 `shutdown_closing && (matches!(intent, Custom) || is_blocked_during_shutdown(&intent))` 并提前 `return`；非封口状态下 `Custom` 分发顺序与语义不变。 |

---

## 3. 新增回归断言核验（`bridge/mod.rs:8038-8740` `r3_r1_review_p1_01_and_p2_01_through_p2_06_closure`）

| 段落 | 断言内容与核对结果 |
|---|---|
| 1 · P1-01 | 同一 store 内构造 `Sidebar "A" in_flight + "AB" queued`、`Transcript Older 50 in_flight + 20 queued`、`Transcript Newer 10 in_flight + 25 queued`，`Lagged` 后断言 `lag_out.commands` 各含 1 条 `SearchThreads("AB")` / `LoadOlderTranscriptPage(before_seq 20)` / `LoadNewerTranscriptPage(after_seq 25)`；随后按 `command_read_metas` 逐条走 `dispatch_tracked_read_command` 受理。旧代回包（`SearchResults("A")`、`Older latest_seq 45`、`Newer earliest_seq 12`）均不满足匹配条件（查询不同 / `45 < 20` 不成立 / `12 > 25` 不成立）被丢弃（`search_total_matches` 保持 0）；新代回包（`"AB"`、`latest_seq 15`、`earliest_seq 30`）全部正确归域并写入模型，旧条目不在 transcript 中。断言与实现一致。 |
| 2 · P2-01 | 无 `command_sink`/`core` 时 `SearchThreads` → 断言 `in_flight.is_none()`、`pending_dispatch.is_none()`、`last_error.is_some()`；随后挂上 `command_sink` 再搜一次 → 断言实际发送 1 条且 `in_flight.is_some()`。 |
| 3 · P2-02 | `latest_selection = Thread{thr-b, gen 7}` 下提交缺 `remote_shared_workspace_id` 的远端新建 → 断言 `latest_selection` 原样、`pending_thread_create` 为 `None`。 |
| 4 · P2-03 | 真实容量 1 `EventSubscriptionRegistry`：gen1 受理 → 三次“填充事件占位 + 快照被跳过触发 Lagged”使 `stale = 3`、gen4 受理；随后 4 份 `InitialStateLoaded` 依次到达，前三份各返回 1 条 `LoadInitialState` 补取并 `record_command_accepted`，第四份使 `stage == Idle` 且模型含 `thr-g4-confirmed`。与第 2 节推演一致。 |
| 5 · P2-04 | `confirm(10)` → `min_valid_frame_id() == 11`；首次 `set_window_active(false)` 后 `min_valid_frame_id()` 仍为 11、`invalidation_generation()` 记录值；再调用 `invalidate_on_window_blur()` 与 `set_window_active(false)` 后两者均不变；重新聚焦 + 重新登记新键后 `frame_id == 11`（`last_confirmed + 1`）被接受且 `is_presented` 为真。 |
| 6 · P2-05 | (a) 单标签 `[A]` 归档 → `session_tab_active == None`（内存+偏好+重启后）、`active_thread_id == None`、`latest_selection == NewThread`、随后 `Lagged`+`InitialStateLoaded` 恢复回到 `Idle` 且无恢复命令；(b) `PairedPeerRemoved` 后 `active_remote_thread` 清空、活动标签/模型/`latest_selection` 收敛到 `thr-keep`；(c) 未 hydrate 的 off-page 后继标签 `local:thr-offpage`：归档 `thr-a` 后 `active_tab`/`active_thread_id`/`latest_selection` 均指向 `thr-offpage`，且恰发 1 条 `SelectThread{thr-offpage}`。 |
| 7 · P2-06 | `shutdown_closing == true` 时 `UiIntent::Custom{domain:"composer", action:"edit"}` 不触发已注册的自定义处理器（`hits == 0`）。 |

既有测试仅一处必要适配：`bridge/mod.rs:1777`（`f4_search_palette_isolation_and_non_active_tail_page_never_steal_focus`）补挂 `command_sink`。核对结论：该测试目的是验证 Palette 搜索结果不污染侧栏，P2-01 修复后无通道时请求会被正确释放（不再“假装在途”），因此必须提供通道才能让 `SearchResults("beta")` 有合法在途归属——属正确适配，未削弱断言。

---

## 4. 新引入回归排查（静态）

1. **不变量 `in_flight` 与 `pending_dispatch` 互斥**：新增/既有所有写入点（`enqueue_or_dispatch_*`、`invalidate_*_and_pump`、`on_read_track_released`、`reset_in_flight_reads_on_lagged`、`retry_backpressured_with`、reducer 各提升分支）均以 `!is_busy()` / 对应槽位为 `None` 为前提，P1-01 的改写只改排队条目的 `generation`，不改变该互斥关系。
2. **Lagged 提升后的 `ReadTrackMeta` 一致性**：提升时 `ReadTrackMeta` 由 `next` 现算（`pump.rs:1055-1064, 1128-1136`），与改写后的 `generation` 同源，`is_read_track_valid` 校验通过。
3. **`dispatch_tracked_read_command` 无通道分支**：只对匹配 `(consumer, generation)` 的条目释放，不误清其它消费域/方向的在途或排队项；`allow_promote_queued = false` 避免在无通道时递归派发后继。
4. **`handle_submit_draft`**：`pending_new_selection` 仅在 `Ok(cmd)` 分支提交，与 `pending_thread_create` 的 `selection_gen` 同源（`next_gen`），两者仍严格对应；`Err` 分支无副作用。
5. **`converge_active_target_after_removal`**：三处调用点传入的排除集合与各自事件语义一致（归档集合 / 撤销主机 / 被移除主机）；`select_thread` 成功路径行为与 R1 一致（仅 `is_none_or` 扩大 `unloaded` 判定）；兜底路径设置 `active_thread_id` 并清 `active_remote_thread` / `remote_new_thread_draft`，`active_thread()` 在找不到线程时安全返回 `None`（`core/model/mod.rs:3475-3482`），后续 `ThreadSelected` 的 `apply_thread_tail_page` 会同步 `viewing_archived_thread`、`active_workspace_id` 与 composer harness（`core/model/mod.rs:6510-6530`）。
6. **`GhostPresentTracker`**：`record_frame_skipped_or_failed`（`viewport.rs:197-205`）仍把 `frame_floor` 提到被跳过的帧号且 `confirm_presented` 用严格大于，跳过帧本身与其之前帧不可被签收；`is_presented` / `is_presented_for` 仍受 `frame_floor` 约束（`viewport.rs:252-275`）。既有断言（`viewport.rs:769-864`、`bridge/mod.rs:5158-5210`、`bridge/mod.rs:7864-7928`）按新语义逐条推演均成立。
7. **R2-01 / R2-02 / R2-07 / Prep-A·C·D**：本增量未触碰 `begin_graceful_quit` / `flush_all_dirty_drafts` / `retry_backpressured_with` / pump 预算与接收时刻 / `record_thread_transition` / `shell/**` / `platform_open.rs`；`handle_intent` 的改动仅把 `Custom` 纳入既有封口分支，非封口路径行为逐字等价。
8. **R2-03 / R2-05 / R2-06 既有语义**：本增量未改动 `PromptSubmitted` / `ThreadCreated` / `ThreadSelected` / `RemoteThreadOpened` / `Error` 分支、`PendingCreateLifecycle` 时序、`classify_incoming_event_with_context` 主体（仅常量与 stale 封顶）、`is_blocked_during_shutdown` 名单、`VisibleContentScope::matches`、`mark_render_latency_presented_for_window`。

---

## 5. 低风险观察（不构成修改要求，建议写入交接说明或后续加固）

- **N-01（P2-low，R2-05 超时上限）**：`MAX_CONFIRM_REFETCHES_PER_STAGE` 由 2 提升到 16，而每次歧义回包都会 `stage_deadline = now + 6s`（`recovery.rs:569, 597`）。最坏情况下（每份回包都恰在 6 s 前到达）单阶段隔离窗口可从约 18 s 拉长到约 102 s。建议后续增加“整轮恢复总截止时间”或限制 deadline 重置次数；当前实现仍是有界收敛，不影响本轮签收。
- **N-02（P2-low，R2-05 计数封顶近似）**：`stale_*_to_drain` 封顶 16 后，若同时存在 ≥17 份“已受理未回包”的旧快照，第 17 份仍属旧代的回包会命中 `stale == 0` 被当作新鲜快照接受。需要连续 ≥17 代、且旧回包全部未丢失才可能发生（受命令通道与事件订阅容量约束，实际不可达），且被接受的仍是同源持久化快照，仅“新鲜度”未严格证明。建议在 208/216 交接中注明该上界。
- **N-03（P2-low，Prep-E 一帧宽限）**：`frame_floor = last_confirmed` 且判定 `frame_id > frame_floor`，因此“失焦前发出、帧号恰为 `last_confirmed + 1`”的回执在数值上可通，只靠 `pending_by_owner` 已清空被拒；若重新聚焦后重新登记了**完全相同**的 `GhostPresentKey` 且该延迟回执随后到达，会被接受。该回执对应的帧确实绘制过同一候选键，不会造成“未呈现却签收”，但严格证明“失焦前回执 100% 被拒”需要回执携带 `invalidation_generation`（208/202/216 生产端接线时补字段即可）。建议写入 Wave 2A 交接注意事项。
- **N-04（P2-low，R2-06 删除线程标签）**：`converge` 现在把“不在归档集合”的任何本地标签视为合法后继；若标签指向一个在运行期被删除、但尚未被 `reconcile_with_store`（`shell/session_tabs.rs:56-86`）剪掉的线程，收敛会把它设为活动目标并派发 `SelectThread`，由 Core 错误回包暴露，而不是像旧实现那样跳到其它标签或空白新稿。属可接受的取舍（与 R1 P2-05 修复目标一致），建议在 Core 删除线程事件或下次快照时同步剪标签。

---

## 6. 结论

- R1 指出的 **P1-01** 与 **P2-01 ~ P2-06** 全部真实闭合，代码改动最小且与任务书/审计要求对齐；
- 新增 `r3_r1_review_p1_01_and_p2_01_through_p2_06_closure` 覆盖 7 组场景，断言与实现一致，未发现“断言弱于实现”或掩盖问题的适配；
- 未发现新的 P0/P1/P2 需修改项，未破坏已解除的 R2-01 / R2-02 / R2-07 与 Prep-A / C / D，R2-03 / R2-05 / R2-06 既有语义未回退；
- 白名单与增量范围核验通过（增量 6 文件，全量 7 文件）。

**裁决：`approve_with_notes`**（针对 `30ce699c7bc56e36d1a7a297a7bab913c40d4936`）。附带的 N-01 ~ N-04 为低风险加固建议，可作为 Wave 2A 交接注意事项，不阻断本 SHA 签收。
