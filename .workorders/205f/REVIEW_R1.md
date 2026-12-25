# R-205f Round 1 独立代码审查报告

```text
REVIEW 205f 3416adf68181f930a304e4bf2a81df97edc08239 approve_with_notes
Checked HEAD: 3416adf68181f930a304e4bf2a81df97edc08239
Branch: wo/205f-stage1-r5-closure
Base: 36ddfc3f299a2bd87fec7e8d72d65efb0542a812 (F-Stage1 Round 5 审计目标)
Verdict: approve_with_notes
P0: 0
P1: 0
P2: 5
```

**结论：F-Stage1 Round 5 四组残余 P1（R2-03 / R2-04 / R2-05 / R2-06）在本提交中均已闭合，未发现新的 P0/P1。** 存在 5 项 P2 观察项（均为窄边界下的活性/一致性问题，不阻塞放行），建议随 216/217 或下一轮增量处理。

---

## 1. 审查身份、范围与证据

| 核验项 | 结果 |
|---|---|
| Worktree / 分支 | `D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__205f-stage1-r5-closure`，分支 `wo/205f-stage1-r5-closure` |
| HEAD | `3416adf68181f930a304e4bf2a81df97edc08239`（唯一提交 `fix(app-nsh): close F-Stage1 R5 four residual P1s (R2-03/04/05/06)`），工作区干净（`git status --porcelain` 为空） |
| 基线关系 | `36ddfc3f299a2bd87fec7e8d72d65efb0542a812` 为 HEAD 祖先 |
| 增量补丁一致性 | `git diff 36ddfc3..3416adf` 的 SHA-256 = `6583d7015929fa382022c596edb95899efc5b12333b8b00d7890a2647b68ffbc`，与 `205f/REVIEW_DIFF_R1.patch` **逐字节一致** |
| 白名单范围 | 仅 6 个文件：`bridge/{dispatch,mod,pump,recovery,reducer}.rs`、`store/mod.rs`（+2797 / −460）。`bridge/mod.rs` 全部 hunk 均位于 `#[cfg(test)] mod tests`（该模块起于第 51–52 行，首个 hunk 在 6887 行）；测试函数数 42，净增 0（仅 `#[test]` 被整体缩进搬移） |
| 审查方式 | 严格只读静态推演：未运行 cargo/rustc/rustfmt/测试/应用，未改动业务源码与 Git 状态。唯一写入为本报告 |

**S 串行验证事实（取自任务书，审查者未复跑）**：6 文件 `rustfmt --check` EXIT=0；`cargo check -p workbench-app-nsh --bins --tests --locked` EXIT=0 且 0 warnings；`cargo test -p workbench-app-nsh --locked` 连续 5 次均 `92 passed; 0 failed; 0 ignored`。

---

## 2. 逐项闭合核查（对照 `AUDIT_REPORT_R5.md §2`）

### 2.1 R2-03（翻页/列表快照禁止自动清除 + `Custom` 确认入口）— **已闭合**

| 复审条件 | 实现证据（HEAD 行号） | 结论 |
|---|---|---|
| 两处自动清理一起移除 | `reducer.rs:3068–3125` `maybe_reconcile_expired_remote_create_from_model` 改为纯只读检查：不再 `slot.take()`、不再 `queue.pop_front()`、不再调用 `record_reconciled_expired_remote_id`，仅写入非破坏性 `last_submit_rejection` 提示并返回 `true`；两处调用点（`reducer.rs:233` `InitialStateLoaded`、`reducer.rs:1875` `RemoteHostThreadsLoaded`）仅置 `dirty.composer/transient` | ✓ |
| 列表中新 ID 只提示核验 | 同上；提示文案明确「已保留待核验保护/防误认保护，请核对侧栏后手动确认」 | ✓ |
| 明确确认入口（`Custom`） | `dispatch.rs:2060–2072`：`UiIntent::Custom{domain:"composer", action:"acknowledge_unresolved_remote_creates"}` 解析 payload（`parse_remote_workspace_payload`，`dispatch.rs:3419`，支持 JSON 与 `host/sw`、`host:sw`），无 payload 时回退 `current_remote_draft_workspace_target`（`dispatch.rs:3450`），调用既有 `acknowledge_unresolved_remote_creates`（`dispatch.rs:3395`）仅清指定 `(H,W)` 的未决队列 | ✓ |
| 归属证据与防误认状态保持 | `reducer.rs:1893–2090` 的 `RemoteThreadOpened` 守恒逻辑（`ExpiredAwaitingVerification` 迟包只补侧栏摘要；`tainted_at_creation` / `observed_tainted_remote_ids` 抑制认领）未改动，仍生效 | ✓ |
| 双场景回归断言 | `mod.rs` `r4_r2_03_...`（8996 起）新增 (3b)（测试体 9593–9964 区间）：`for finish_before_paging in [false, true]` 双场景，页 0 仅 `rem-page1-old` → 提交 X(v1) → 经 Lagged 恢复成 `ExpiredAwaitingVerification` → 追加页 2 含旧 `U` + 搜索过滤页含旧 `U2` → 断言槽仍在/队列长度仍为 1、未污染 `reconciled`；再提交 Y(v2 带脏标记) 断言 `pg_creates==2` 且 `tainted_at_creation`；迟到 X 后断言发送数仍 2、Y 槽身份/版本/脏标记完好、v2 正文完好、`confirmed_draft_versions` 无记录（无虚假 `DraftSaved`）、`latest_selection` 未变、`active_remote_thread` 仍 `None`；Y 失败后槽清空而 v2/脏标记/选择完好；无 payload 的 `Custom` 确认清队列后 Z 干净认领且 `active_remote_thread` 指向 Z | ✓ |
| 9a/9b 保留 | 同测试前序 (1)(2)(3)(4a) 段未删改；`mod.rs` 中 9a/9b 相关断言保留 | ✓ |

**说明**：`dirty.composer = true` 在提醒分支补齐，提示文案可在 composer 上即时可见；`last_submit_rejection` 在 `finish`/确认/成功对账时会被既有逻辑清空，不产生残留状态。

---

### 2.2 R2-04（分离旧包排清与正文重载边界 + 未确认超时边界 + 全路径断连排空）— **已闭合**

**(a) 栅栏语义拆分与延迟提升**

- `store/mod.rs:168–179 / 326–346`：新增 `unconfirmed_live_channel_lag`、`deferred_until_active_reload_thread`、`is_read_isolated()`、`is_transcript_deferred()`。所有原 `lagged_fence_until_initial_snapshot` 判定点（`dispatch.rs:351/529/603/644/706/720/3529`、`reducer.rs:512/609/709/2787/2793`、`pump.rs:1423/1463`）统一替换为 `is_read_isolated()`，静态检索无遗漏。
- `pump.rs:1416–1489` `release_lagged_read_fence_and_promote`：确认快照后 Search 立即解栅栏并提升；Page 立即解除旧包隔离，但把 `deferred_until_active_reload_thread` 设为 `recovery.pending_local_reload_thread()`（`recovery.rs:357–382`：`AwaitingPinnedHydration` 且无远端目标，或 `AwaitingActiveThreadReload` 且 `target_remote.is_none()` 时返回本地 `T`）。此时若 `deferred` 非空则不提升 Transcript 分页。
- `pump.rs:1554–1586` `sync_deferred_page_reload_and_promote`（挂在 `PinnedHydrated` / `ActiveThread` 分支及 `consume_pending_recovery_target_in_batch` 尾部）与 `pump.rs:1588–1616` `sync_deferred_page_reload_outside_batch`（挂在 `recovery_target_hook`，用于批外目标切换）：仅当 `deferred` 从 `Some(T)` 变为 `None`（即 `ThreadSelected(T)` 已归约入模型、阶段回到 `Idle`）时，调用 `refresh_queued_transcript_cursors_from_model`（`pump.rs:1491–1531`）按模型最新 `earliest_loaded_seq` / `latest_loaded_seq` 刷新游标、丢弃已满足的 `UntilSeq`（`earliest <= target_seq`）与 `Newer`（`!has_newer_history && latest >= cursor`），再由 `promote_available_pages_locked` 提升。`take_next_queued`（`store/mod.rs:468–502`）对处于 defer 的 Transcript 队列跳过而不弹出，Inspector 不受影响。
- `dispatch.rs:3626–3650` `enqueue_or_dispatch_page` 对 `deferred` 命中者走排队分支；`is_read_track_fenced`（`dispatch.rs:349–377`）对 `pending_dispatch` 中属于 defer 线程的 Transcript 请求额外设防。
- 时序核对：`on_initial_state_loaded`（`recovery.rs:1033`）先于 `release_...` 执行，因此 `pending_local_reload_thread()` 读到的已是 `AwaitingPinnedHydration`/`AwaitingActiveThreadReload` 目标 `T`；`reduce()` 先于 `ActiveThread` 分支执行，因此刷新游标时尾页已在模型中。**结论：`ThreadSelected(T)` 不再可能覆盖已消费的有效页。**

**(b) 未确认超时边界**

- `store/mod.rs:236–262 / 388–412` `clear_work_on_unconfirmed_abort`：清空 in-flight/pending/queued、清旧栅栏与旧提示，但 `was_fenced == true` 时置 `unconfirmed_live_channel_lag = true`；`dispatch.rs:323–347` `fail_reads_on_unconfirmed_recovery_abort` 同时清 `active_search`/`active_page_request` 与带 `read_track` 的背压条目。
- `pump.rs:1620–1641` `fail_fenced_reads_on_recovery_abort` 区分 `operation` 基础名：`CoreDisconnected` 走 `fail_all_reads_on_disconnect`；否则仅当存在栅栏时走未确认 abort（保留 `unconfirmed_live_channel_lag`），无栅栏时仅清 `deferred`。
- 旧包拦截：`reducer.rs:512/609/709/2787/2793` 在 `is_read_isolated()`（含 `unconfirmed`）时直接丢弃旧 `SearchResults` / `OlderTranscriptPageLoaded` / `NewerTranscriptPageLoaded` / 读错误，`10..=19` 无法命中新 `before=50` 槽。
- 新读重同步：`dispatch.rs:3535/3630` 计算 `needs_resync = unconfirmed && !fence` → 排队并调用 `read_resync_hook`（`pump.rs:2001–2023` 注册）→ `request_unconfirmed_read_resync`（`pump.rs:275–301`）重新上双栅栏、`begin_resync` 生成受控 `LoadInitialState` 并同步超时定时器；确认快照到达后经 `release_...` 同时清 `unconfirmed` 并按 (a) 规则提升。

**(c) 全路径断连排空**

- `dispatch.rs:120–139`（`dispatch_core_command` / `dispatch_recovery_command` 无通道时）、`dispatch.rs:177–190`（`dispatch_navigation_command`）、`dispatch.rs:969–973`（`dispatch_core_command_with_tracking` 命中 `CommandSendError::Disconnected` 时**无条件**调用，不再限定 `read_track.is_some()`）、`dispatch.rs:1235–1238`（`retry_backpressured_with` 断连）、`pump.rs:258–272` `handle_event_channel_closed`（Idle 与恢复期均无条件 `fail_all_reads_on_disconnect`，随后再做恢复失败处理；`spawn_event_pump` 已改为委托该方法，`pump.rs:2122–2126`）。`fail_all_reads_on_disconnect` 同时复位 `unconfirmed_live_channel_lag=false` 与 `deferred=None`。

**回归断言**（`mod.rs` `r4_r2_04_...` 起）：
- 第 4 组（12342+）：`for page_kind in 0..3`（Older / UntilSeq / Newer），含真实本地标签 `local:thr-fifo` 的 `HydratePinnedThreads → PinnedThreadsHydrated → SelectThread → ThreadSelected(50..=89)` 真实 FIFO 顺序；断言 `InitialStateLoaded` 与 `PinnedThreadsHydrated` 两步 `commands` 均空、`deferred == Some("thr-fifo")`，`ThreadSelected` 落地后 `stage == Idle`、仅 1 条命令、`sent.len() == 1`（只交付一次），最终模型区间 40–89 / 35–89 / 50–89 连续且 `older/newer_in_flight` 为空。
- 第 5 组：Lagged → 超时 abort（无 InitialStateLoaded）→ 断言 `unconfirmed_live_channel_lag == true`、栅栏已落；立即重发 `Older(before=50)` 断言**未**直接发送且触发 `LoadInitialState`、请求在 `queued_older_transcript`；旧页 10..=19 到达被丢弃且未入模型；确认快照 + `ThreadSelected(50..=89)` 后提升 1 条并合入 40..=49（最终 50 条连续）。
- 第 6 组：`for via_event_close in [false, true]`，Idle 下普通非读命令 `ToggleBackgroundMode` 先报断连 / 事件通道关闭，均断言 Search（Palette+Sidebar）与 Page（Inspector+Transcript）全部排空、`unconfirmed == false`、`last_error.is_some()`。
- 无本地标签路径：既有用例（11569 / 11830 区间）已同步更新为「先 defer、`ThreadSelected` 落地后提升」，并保留 UntilSeq / 重叠旧页 / 同参搜索 / 双溢出断言。

---

### 2.3 R2-05（恢复期间普通切换接入统一受理与背压跟踪）— **已闭合**

| 复审条件 | 实现证据 | 结论 |
|---|---|---|
| 统一受理/背压/失效跟踪 | `recovery.rs:384–410` `active_reload_meta()`：仅 `AwaitingActiveThreadReload` 返回当前 generation+phase+target 的 `RecoveryCommandMeta`（远端优先，其次本地）。`dispatch.rs:147–175` `query_active_reload_recovery_meta` 通过只读钩子（`store/mod.rs:1165–1169`、`pump.rs:1944–1953`）取 meta，仅当命令目标与阶段目标严格一致（`SelectThread/SelectThreadAtSeq` 对本地 tid；`OpenRemoteThread` 对 host+tid）才附着。`dispatch.rs:177–190` `dispatch_navigation_command` 走 `dispatch_core_command_with_tracking`，因此自动共享 `is_recovery_meta_valid` 前置校验、`recovery_accepted_hook`（受理）、`recovery_backpressured_hook`（背压）、`recovery_failure_hook`（断连）与背压重试前的 `is_recovery_meta_valid` 复核（`dispatch.rs:1069–1082`）。 | ✓ |
| 覆盖的入口 | `UiIntent::SelectThread`（远端/本地/target_seq，`dispatch.rs:2133/2151/2160`）、标签切换 `dispatch_select_for_tab_key`（`dispatch.rs:3875/3908`）、`UiIntent::DispatchCore(OpenRemoteThread)`（`dispatch.rs:2949`）。调用顺序均为「先更新 `latest_selection` → 先 `notify_recovery_target` 更新阶段目标 → 再派发」，保证 meta 与阶段目标一致。 | ✓（见 P2-4） |
| 真实 A→B→A 回归 | `mod.rs` `r4_r2_05_...` 新增第 4 组：(a) 远端 H/A → H/B → H/A，(b) 本地 A → B → A。均通过 `install_driver_recovery_hooks` 安装生产钩子，用真实 `UiIntent::SelectThread` 驱动；断言阶段目标收敛为最终 A、只交付最终 A 的 `RemoteThreadOpened`/`ThreadSelected` 时触发恰好 1 条有界确认补取（`DropAmbiguousAndRefetch`）、补取后 `recovery_commands` 为空且 `stage == Idle`；远端断言实际发送 `OpenRemoteThread(peer-aba)` 共 4 条（初始恢复 Open(A) + 用户 Open(B) + 用户 Open(A) + 确认补取 Open(A)），最终 `active_remote_thread` 正文为 `aba-confirmed-a`；本地断言最终正文 `loc-aba-confirmed`。无 6s 假超时。 | ✓ |
| 保留既有用例 | 双溢出（cap-1 真实订阅）本地/远端确认补取、Idle 对放弃目标迟到 `RemoteThreadOpened`/`ThreadSelected` 的拦截（`r4_r2_05_...` 第 1–3 组）原样保留。 | ✓ |

**机制核对**：`update_user_target`（`recovery.rs:551–585`）在 `AwaitingActiveThreadReload` 且目标变化时调用 `note_superseded_in_flight()`（把已受理数计入 `stale_*_to_drain` 并回到 `PendingDispatch`），随后普通命令附着 meta 被受理 → `Accepted{1}`；最终 A 的首个回包命中 `stale_remote_to_drain[(H,A)] == 1`（或 `stale_local_to_drain[T] == 1`）→ `classify_incoming_event_with_context`（`recovery.rs:790–845`）判定 `Accepted` 且有界补取，第二次回包 stale 计数为 0 → `Accept` → `Idle`。与 R5 §2.3 的复审要求一致。

---

### 2.4 R2-06（同步剪枝 + 重试前拦截失效普通导航命令）— **已闭合**

| 复审条件 | 实现证据 | 结论 |
|---|---|---|
| 同步剪枝 | `dispatch.rs:196–239` `is_ordinary_navigation_command_valid`：`OpenRemoteThread` 校验 peer 存在且未 revoked，并校验 `latest_selection`（或 `active_remote_thread` 回退）命中；`SelectThread/SelectThreadAtSeq` 校验未归档并校验 `latest_selection`（或本地 `active_thread_id` 且无活动远端）命中；其余命令（写命令/配置/非导航读）恒 `true`。`dispatch.rs:241–278` `prune_invalid_navigation_backpressure` 只处理 `recovery.is_none() && read_track.is_none()` 的条目，同步清理 `in_flight_remote_opens`，不触碰写队列与无关命令。调用点：`reducer.rs:1720`（`PairedPeerRevocationUpdated`）、`1806`（`PairedPeerRemoved`）、`2646`（`ThreadArchived`）、`store/mod.rs:1675`（`notify_recovery_target`，覆盖切目标与收敛）。 | ✓ |
| 重试前拦截 | `dispatch.rs:1089–1107`：`retry_backpressured_with` 在发送前对同类条目再次校验并 `continue`（同时清 `in_flight_remote_opens`），批尾重试与定时重试均覆盖；`dispatch.rs:1069–1082` 保留恢复命令的 meta 复核。 | ✓ |
| 回归断言 | `mod.rs` `r4_r2_06_...`（13731 起）新增 4 组 × 2（B 驻留/未驻留）= 8 组：case 0/1/2/3 = 撤权/移除 `OpenRemoteThread`、归档 `SelectThread`、归档 `SelectThreadAtSeq`。用 `command_sink` 真实返回 `Backpressure` 预置普通导航 + 无关 `SetBackgroundHostMode` 两条队列项；同批投递 `[PinnedThreadsHydrated, 撤权/移除/归档]`；恢复容量后执行批尾 `dispatch_recovery_command`/`dispatch_core_command` 与**两次** `retry_backpressured_commands`（批尾 + 定时）。断言：旧目标在 `out.recovery_commands`、`out.commands`、`pending_backpressure`、`sent` 中均为 0；`in_flight_remote_opens` 为空；无关 `SetBackgroundHostMode` 恰好发送 1 次；B 驻留时 `SelectThread(B)` 发送 0 次且 `Idle`，B 未驻留时恰好 1 次并在 `ThreadSelected(B)` 后 `Idle`。 | ✓ |
| 保留既有矩阵 | 原 18 组（3 变更 × 3 B 状态 × 2 顺序）与同目标重复通知用例未删改。 | ✓ |

---

## 3. P2 观察项（不阻塞放行）

### P2-1 `is_ordinary_navigation_command_valid` 在 `paired_peers` 为空时 fail-closed，可能误丢有效远端打开
- 位置：`dispatch.rs:196–216`。
- 现象：`paired_peers.iter().any(|p| p.host_id == *host_id && !p.revoked)` 在 `paired_peers` **尚未加载**（空）时返回 `false`，于是已排队（背压）的普通 `OpenRemoteThread(H,T)` 在 `prune_invalid_navigation_backpressure` 或 `retry_backpressured_with` 中被丢弃。而同一仓库的 `converge_active_target_after_removal`（`reducer.rs:3193–3200`）明确写了「当 `paired_peers` 尚未加载（空）时允许远端标签」，两处判定不一致。
- 触发条件较窄：启动阶段（`PairedPeersLoaded`/`InitialStateLoaded` 之前）用户点击恢复的远端标签，且 Core 命令队列已满导致背压。
- 建议：改为 `paired_peers.is_empty() || paired_peers.iter().any(|p| p.host_id == *host_id && !p.revoked)`，或在 peers 未加载时保留命令不剪枝。

### P2-2 活动重载超时 abort 后，被 defer 的 Transcript 分页既不提升也不报错（静默滞留）
- 位置：`pump.rs:1620–1641`（`fail_fenced_reads_on_recovery_abort` 的 `else` 分支仅置 `deferred_until_active_reload_thread = None`）、`store/mod.rs:388–412`。
- 现象：`InitialStateLoaded` 已确认（栅栏已落、`deferred = Some(T)`）之后，若 `AwaitingPinnedHydration` / `AwaitingActiveThreadReload` 超时或收到匹配的 `Error`，`any_fenced == false`，仅清 `deferred`，`queued_older_transcript` / `queued_newer_transcript` 中的 T 请求既不 `promote` 也不写入 `last_error`，直到用户再次发起同向分页（会取消旧队列项）或切换会话（`invalidate_consumer` 清除）才消失。
- 影响：窄边界下的活性/提示缺口（无错误覆盖、无重复交付风险）。建议在清 `deferred` 后调用 `refresh_queued_transcript_cursors_from_model` + `promote_available_pages_locked`（或显式 `on_read_track_released` 报错），与 `release_...` 路径保持一致。

### P2-3 `UiIntent::NewThread` 先 `notify_recovery_target` 后 `invalidate_page_consumer_and_pump`，可能多派发一条旧 Transcript 分页
- 位置：`dispatch.rs:2189–2198`。
- 现象：`notify_recovery_target(None, None)` 触发 `recovery_target_hook` → `update_user_target` 结束恢复 → 新增的 `sync_deferred_page_reload_outside_batch`（`pump.rs:1588–1616`）在 `invalidate_page_consumer_and_pump(Transcript)` 之前把被 defer 的 `LoadOlderTranscriptPage(T)` 提升并发送到 Core；随后 `invalidate_consumer` 提升 generation，回包因 generation 不匹配被 `reducer.rs:632–690` 丢弃（槽位会正常释放），但白白多一次往返，且短暂占用 `older_in_flight`。
- 建议：把 `invalidate_page_consumer_and_pump(ui, PageConsumer::Transcript)` 提到 `notify_recovery_target(None, None)` 之前（与 `SelectThread` / `dispatch_select_for_tab_key` / `converge_active_target_after_removal` 的顺序一致）。

### P2-4 `UiIntent::DispatchCore(SelectThread / SelectThreadAtSeq)` 未走 `dispatch_navigation_command`
- 位置：`dispatch.rs:2859–2961`（仅 `OpenRemoteThread` 分支走 `dispatch_navigation_command`，其余落入 `_ => dispatch_core_command`）。
- 现象：若存在通过 `DispatchCore` 注入本地选择命令的调用方，在 `AwaitingActiveThreadReload` 期间不会附着 `RecoveryCommandMeta`。全仓静态检索未发现生产代码构造 `DispatchCore(SelectThread*)`（仅测试使用），因此当前无实际影响，建议后续统一路由以消除接口不对称。

### P2-5 `Custom(acknowledge_unresolved_remote_creates)` 的两处 UX 细节
- 位置：`dispatch.rs:2060–2072`、`dispatch.rs:3419–3488`。
- 现象：(1) 当未决队列为空（例如仅存在仍在活动的 `ExpiredAwaitingVerification` 槽）时，`acknowledge_unresolved_remote_creates` 返回 0，不清除 `last_submit_rejection` 的非破坏性提示，用户会看到「确认后提示仍在」；(2) payload 非空但既非 JSON 又不含 `/` 或 `:` 时，`parse_remote_workspace_payload` 返回 `None` 并静默回退到 `current_remote_draft_workspace_target`，可能清掉与调用方意图不同的 `(H,W)` 队列。
- 建议：(1) `cleared == 0` 且当前 `last_submit_rejection` 为本模块提示文案时一并清空并置 `dirty.composer/transient`；(2) payload 非空但解析失败时直接 `return`（不落回退），或把回退限定为 `payload.is_none()`。

---

## 4. 测试隔离与工程纪律复核

- `bridge/mod.rs` 改动全部在 `#[cfg(test)] mod tests` 内；`#[test]` 数量净增 0（42），仅 `r4_r2_05_...` 被整体缩进搬移。
- 新增测试块均位于带 `PrefsTestGuard::with_prefs` 的既有测试函数内（如 `r4_r2_03_...`、`r4_r2_04_...`、`r4_r2_05_...`、`r4_r2_06_...` 顶部均取偏好守卫），未引入锁序倒置。
- 新增生产代码只在 `spawn_event_pump` 路径安装钩子（`install_core_pump → spawn_event_pump → install_driver_recovery_hooks`，`pump.rs:1882/2050`），测试与生产共用同一安装函数，避免钩子分叉。
- 新增 `read_resync_hook` / `recovery_active_reload_meta_hook` 在 `UiStore::new` 中初始化为 `None`（`store/mod.rs:1397–1398`），未安装钩子的既有测试行为保持兼容。
- 未发现 RefCell 重入风险：`prune_invalid_navigation_backpressure` 与 `notify_recovery_target` 的所有生产调用点（`dispatch.rs:2122/2127/2197/3874/3904`、`reducer.rs:387/1033/2192/3251/3295/3329`、`reducer.rs:1720/1806/2646`）在调用前均已释放 `ui.model` / `ui.session_tabs` / `ui.pending_backpressure` 的可变借用；`query_active_reload_recovery_meta` 先 `clone()` 钩子再调用，只读 `try_borrow`。

---

## 5. 放行决定

- **R-205f R1 裁决：`approve_with_notes`（P0=0，P1=0，P2=5）。**
- R5 §2 四组 P1 的复审条件逐条满足，四组反例断言已落到 `bridge/mod.rs` 且断言目标（发送数、槽位、正文、脏标记、回执、选择、恢复阶段、队列、实发命令）与审计要求一一对应。
- 5 项 P2 均为窄边界活性/一致性问题，不影响 R5 四组阻断的闭合，也不改变安全边界（不会向失效目标发送命令、不会提前清保护、不会用旧包占新槽）。
- 建议：`F-Stage1` Round 6 终审以本 SHA 为增量目标，并复核 S 的串行验证记录与 42 份三口径散列；P2-1 / P2-2 / P2-3 建议纳入 216/217 观察项或下一轮顺手修复。
