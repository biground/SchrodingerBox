# 独立代码审查报告：`R-205e` R1（对抗性审查 `a96ff88..404d82e`）

```text
verdict: request_changes
checked_commit_sha: 404d82efa23faa873c62f2e86651ec8937d5939d
base_sha: a96ff8887b911b8b4d9ca744979c87f78a140f1a
branch: wo/205e-stage1-r4-closure
worktree: C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench.worktrees\wo__205e-stage1-r4-closure
P0: 0
P1: 1（R2-03 人工核验放行后的远端待消歧计数泄漏，可永久污染同 (H,W) 的后续合法远端创建确认）
P2: 13（分列于 §2/§3/§4/§5；优先关注项为 §4 P2-1 远端恢复确认在新包先到、旧包后到时接受旧回包，建议连同反序断言一起处理）
```

审查方式：严格只读静态审查。未运行 `cargo` / `rustc` / `rustfmt` / 测试 / 应用，未修改任何源码或 Git 状态，仅写入本报告。编译、测试与格式化结论引用主监督 S 在任务书中提供的串行实证，本人未独立复跑。

## 1. 身份、范围与补丁核验

| 核验项 | 结果 |
|---|---|
| HEAD | `404d82efa23faa873c62f2e86651ec8937d5939d`（`git rev-parse HEAD`） |
| 分支 / 工作区 | `wo/205e-stage1-r4-closure`，`git status --porcelain` 为空（无未提交改动） |
| 增量提交 | `b794e89`（R4 四组 + Prep-E）→ `379cdc1`（3 处 check 修复）→ `404d82e`（ThreadArchived 保留驻留后继 + 测试偏好隔离） |
| 变更文件 | 7 个：`bridge/{dispatch,mod,pump,recovery,reducer}.rs`、`contracts/viewport.rs`、`store/mod.rs`；+3733 / −436。与 7 文件白名单完全一致；无 205a 文件、features、core、Cargo/third_party 等越界改动 |
| `bridge/mod.rs` 范围 | `#[cfg(test)] mod tests` 起于第 50 行；该文件最早改动 hunk 为第 140 行（`mod tests` 上下文），全部改动均在测试模块内 |
| 补丁一致性 | 去除 `REVIEW_DIFF_R1.patch` 的 UTF-8 BOM 与 CRLF 后，与 `git diff a96ff888..404d82e` 逐字节相同（`diff -q` 一致） |
| 测试面 | 新增 5 个 `r4_*` 测试；旧测试共 87 项仅做与新三态/FIFO 栅栏显式冲突的断言升级，无删除、无改名；87 + 5 = 92 与 S 报告的 `92 passed; 0 failed; 0 ignored` 对应 |

未复核 S 的 `cargo check` / `rustfmt` / 测试运行；本报告所有反例均为静态推演，未声称已在运行时复现。

## 2. `R2-03` 三态核验 + 无通道/断连回滚 + 未匹配本地创建保护

### 已确认闭合的部分

- **真 3 态**：`store/mod.rs:421-426` 新增 `ExpiredAwaitingVerification { command_id, accepted_at, expired_at, reason }`；`is_timed_out` 对 `QueuedUnaccepted` 与 `ExpiredAwaitingVerification` 均返回 false（`store/mod.rs:536-548`），因此**受理前绝不超时**；`is_accepted()` 仅对 `AcceptedAwaitingReply` 为真，`accepted_at()` 对 expired 仍可读。
- **超时 / 恢复不明迁移而非清槽**：`dispatch.rs:2952-2977`（`check_pending_thread_create_timeout`）与 `dispatch.rs:2985-3018`（`mark_pending_thread_create_uncertain_on_recovery`）均只把 `AcceptedAwaitingReply` 迁到 `ExpiredAwaitingVerification`，并保留全部身份字段；`pump.rs:527-547` 在恢复回 `Idle` 后用 `accepted_at <= recovery_started_at` 判定，恢复期间新建的仍保持 `AcceptedAwaitingReply`（旧测试断言同步升级，未削弱）。
- **单槽阻断**：`dispatch.rs:2850-2878` 单槽检查覆盖三态，expired 时直接给出待核验提示并保留草稿；测试场景 A 断言 `CreateRemoteThread` 实际发送数仍为 1、`latest_selection` 不变、v2 草稿完好、槽仍为 expired。
- **无通道 / 首次 Disconnected 不假受理且回滚**：`dispatch.rs:2895-2925` 在 `!has_live_command_transport` 时不再调用 `on_pending_create_accepted`，改为 `clear_pending_create_if_matches` + 错误提示；`dispatch.rs:563-584` 的 `clear_pending_create_if_matches` 在移除槽位时检查 `latest_selection.is_new_thread_with_gen(pending.selection_gen)` 并回滚到 `prev_latest_selection`（`dispatch.rs:2775-2790` 记录提交前选择）。`dispatch.rs:760-765` 在首次发送 `Disconnected` 时走同一清理；失败重试/关闭退出/取消 exhausted 队列（`dispatch.rs:1147`、`2536-2542`）也走同一回滚。场景 C 覆盖无通道与直连断连两种。
- **本地 `PromptSubmitted { created_new_thread: true }` 保护**：`reducer.rs:908-975` 仅在 `AcceptedAwaitingReply` 且 `origin_draft_key` 与 `draft_version` 同时匹配时才走前景激活/清稿；`pending == None`、`ExpiredAwaitingVerification`（键版本匹配时对账并清槽）或版本不匹配时均走 `Background Origin` 摘要路径，不激活、不清草稿、不驱逐当前会话（`reducer.rs:946,973-990`）。`created_new_thread == false` 不受影响（`unmatched_local_create` 以 `created_new_thread` 为前提）；测试场景 D 用三组断言覆盖 None、版本不匹配、expired 三态，且保留当前本地新稿文本。
- **`ThreadCreated` 本地 expired 对账**：`reducer.rs:306-325` 在本地创建晚到且槽为 expired 时仅清槽 + 后台摘要，不清草稿。
- **旧测试升级**：`r_205c_p2_boundary_regression_suite` 的超时断言由“槽为空”升级为“`is_expired_awaiting_verification` + 草稿完好 + 有提示”，以及恢复完成前/期间创建的差异保持；属于新三态不变量的必要同步，未放宽原保护意图。

### P1-1（阻断）：`unresolved_expired_remote_creates` 计数在 `CoreEvent::Error`、远端快照对账、已被快照收录及显式选中路径漏清理，可永久吞掉后续合法远端创建

**位置**

- 增加计数：`dispatch.rs:3025-3052`（`finish_expired_pending_create_verification` 仅当 `origin == Remote` 且有 `host_id`/`shared_workspace_id` 时 `saturating_add(1)`）。
- 唯一减少位置：`reducer.rs:1949-1967`（`RemoteThreadOpened` 中**仅当** `!explicitly_selected_remote && !is_preexisting_for_active_pending` 且该键存在时减 1）。
- `CoreEvent::Error` 分支：`reducer.rs:2664-2745`（槽已被 `finish` 清空后 `matches_pending == false`，只记提示/清槽，**不触碰** `unresolved_expired_remote_creates`）。
- 快照对账：`reducer.rs:2899-2934`（`maybe_reconcile_expired_remote_create_from_model` 只在槽仍为 `ExpiredAwaitingVerification` 时清槽；`finish` 后槽为 None，直接 `return false`，**不减少**计数）；调用点 `reducer.rs:232`、`1878`。
- 已被新 pending 的 `preexisting_remote_thread_ids` 收录时：`reducer.rs:1944-1967`（`is_preexisting_for_active_pending == true` 时整个 taint 分支被跳过，计数不减）。

**反例序列（全部使用公开入口，不含测试专用注入）**

1. 远端 H/W 上 v1 创建 X 已受理；15 秒超时（或恢复后结果不明）→ `ExpiredAwaitingVerification`。
2. 用户调用 `finish_expired_pending_create_verification`（或 `UiIntent::Custom{domain:"composer", action:"finish_expired_create_verification"}`）→ 槽清空，`unresolved_expired_remote_creates[(H,W)] = 1`。
3. 之后发生以下任一事件，计数均保持 1：
   - **3a（`CoreEvent::Error`）**：`CreateRemoteThread(H/W)` 失败晚到。槽已为 None，`reducer.rs:2699` 不再命中；计数不减。
   - **3b（快照对账）**：`RemoteHostThreadsLoaded` / `InitialStateLoaded` 发现 (H,W) 上新增线程；`maybe_reconcile_expired_remote_create_from_model` 因槽为 None 返回 false；计数不减。
   - **3c（已被新快照收录）**：用户随后提交 Y 之前，`RemoteHostThreadsLoaded` 已把 X 带进侧栏；Y 的 `preexisting_remote_thread_ids` 为 true 时 X 的 `RemoteThreadOpened` 跳过 taint 扣减（`is_preexisting_for_active_pending`），计数不减。
   - **3d（显式选中 X）**：用户在侧栏点开 X（`latest_selection.matches_remote(H,X)` 为真），X 的 `RemoteThreadOpened` 因 `explicitly_selected_remote` 跳过扣减，计数不减。
4. 用户编辑 v2 并提交同一 (H,W) 的创建 Y（`AcceptedAwaitingReply`，`latest_selection` 为 NewThread）。
5. Y 的 `RemoteThreadOpened(H,W,Ty)` 到达：`explicitly_selected_remote == false`（NewThread 不匹配任何 remote）、`is_preexisting_for_active_pending == false`（Ty 不在 Y 的 preexisting 集）→ `consumed_unresolved_taint == true`，计数被扣到 0，**只更新侧栏摘要**；Y 的等待槽不被认领，保持 `AcceptedAwaitingReply`。
6. 15 秒后 Y 超时 → `ExpiredAwaitingVerification`；用户走 `finish` 再次放行 → 计数从 0 重新 `saturating_add(1)` 回到 1。循环成立：**该 (H,W) 上每一次后续合法远端新建的打开回包都会被当作失效 X 的迟到包吞掉，且每次人工核验都会重新补给计数**；若用户不点 finish，则 Y 只能靠快照自动对账（且仍然不消费原计数）。
7. 反向顺序同样触发：若 Y 的打开包先于 X 到达（X 的包在途或已丢），Y 直接被扣计数吞掉；随后 X 到达时计数已为 0，走正常 claim 分支但因不匹配 Y 的 `preexisting`/ID 也无人认领——最终 Y 仍超时。

**影响**

- 不直接清掉 v2 草稿（保守分支只写摘要），但会**永久性破坏**同 `(H, W)` 后续合法远端新建的确认链路，使 `AcceptedAwaitingReply` 永远等不到认领、15 秒后反复落入 `ExpiredAwaitingVerification`，且每次 `finish_expired_pending_create_verification` 都会把计数加回 1，形成自维持污染。
- 直接落在任务书要求核查的“计数是否有泄漏、溢出或漏清理场景（如 `CoreEvent::Error`、远端快照对账、跨 host 隔离）”内；`saturating_add` 只防溢出，未防泄漏。

**修复方向（供 S/205e 执行侧参考，非本人实施）**

- `CoreEvent::Error` 精确命中 `CreateRemoteThread(H/W)` 时：若槽为 `ExpiredAwaitingVerification` 或槽为空但 `unresolved_expired_remote_creates[(H,W)] > 0`，应消耗/清理一个计数。
- `maybe_reconcile_expired_remote_create_from_model` / 权威远端快照发现新增线程时，若存在对应 `(H,W)` 的未决计数应同步扣减（即使槽已由手动 `finish` 清空）。
- 当 `RemoteThreadOpened(X)` 命中某 active pending 的 `preexisting_remote_thread_ids`，或命中用户显式选中（`matches_remote`）时，若 `(H,W)` 计数 > 0 且 X 属于该计数对应的历史创建（至少应扣减一次），否则计数会永久残留；需与 3c/3d 的语义一起设计，避免把真实用户打开误算成消歧并反噬正常 Y。
- 更稳妥的做法是把计数改为“带时间/线程记录的有界待消歧队列”或一次性消耗标记，并在 `CoreEvent::Error`、权威快照对账、达到上限时清理；同时补场景 B 的 `X 先 Error / X 先被快照收录 / 用户显式打开 X` 后的下一个 Y 断言。

### 其他 R2-03 观察

- 远端 `ExpiredAwaitingVerification` 期间 `is_remote_open_blocked_by_pending_create`（`dispatch.rs:2940-2949`）对同 `(H,W)` 的所有远端打开（不只是新建）继续返回 true，用户必须先 finish 或等迟到包/快照对账才能浏览该工作区其他会话。若这是有意的单槽保守策略可接受；但界面上是否真的暴露了 `finish_expired_create_verification` 入口需 208/UI 侧确认，否则构成“看起来锁死”的体验缺陷（非本层 P1）。
- 远端超时场景没有直接测试 `CoreEvent::Error` 清 expired 槽的用例（场景 B 测的是 Y 的 Error），建议补一条。
- 无通道时 `handle_submit_draft` 对所有提交（含非新建跟进发言）走新的失败提示分支，不再设置 `transport_disconnected = true` 且不走 `dispatch_core_command_with_tracking` 的断连提示/去重；与旧行为有细微差异（P2）。

## 3. `R2-04` FIFO 快照栅栏 + `page_size == 0` 归一 + 断连排空

### 已确认闭合的部分

- **`page_size` 归一**：`dispatch.rs:3065` 在 `enqueue_or_dispatch_search` 共享入口 `page_size.max(1)`，两条入口（`UiIntent::SearchThreads`：`dispatch.rs:1970-1980`；`UiIntent::DispatchCore(SearchThreads)`：`dispatch.rs:2605-2617`）均汇入该函数；`on_read_track_released`、fence 释放、错误重试都复用已归一化的 `ActiveSearchRequest`。测试 `r4_r2_04` 第 2 段断言 `page_size == 0` 发出 `page_size: 1` 且回包匹配清槽。
- **栅栏布防**：`pump.rs:345 → 1177-1300` 在 `Lagged` 时对两个协调器置 `lagged_fence_until_initial_snapshot = true`，回收 `in_flight` 并 bump 对应代，同消费域排队后继同步升代（P1-01），把 `pending_dispatch` 退回到 `queued_*`，同时清掉 `pending_backpressure` 中相应 read_track 条目；**不**在当帧派发后继。
- **栅栏全部入口封锁**：`dispatch.rs:326,399,440,502,516,3088,3190` 的 `on_read_track_released`、`invalidate_search_consumer_and_pump`、`invalidate_page_consumer_and_pump`、`enqueue_or_dispatch_search`、`enqueue_or_dispatch_page` 在栅栏期间均不派发，只更新 queued；`reducer.rs:505-516,603-614,706-717` 对 `SearchResults`、`OlderTranscriptPageLoaded`、`NewerTranscriptPageLoaded` 在建栅栏后**首行 return**，不触碰任何槽/模型；`reducer.rs:2666-2688` 对 `SearchThreads` / `LoadOlderTranscriptPage` / `LoadTranscriptUntilSeq` / `LoadNewerTranscriptPage` 的旧 `CoreEvent::Error` 同样丢弃（不弹误导 toast）。正/反重叠游标、空页、UntilSeq、双域相同搜索参数、旧错误晚到均由 `r4_r2_04` 第 1/2 段覆盖并在栅栏解除后验证了 `earliest_loaded_seq == 40`、`latest_loaded_seq == 69`、正文 30 条且无 stale 项（无中间缺页）。
- **解除边界**：`pump.rs:884-903` 仅当 classify 返回 `Accept`（`DropStale` / `DropAmbiguousAndRefetch` 已提前 return）且 stage 为 `AwaitingInitialState` 时调用 `release_lagged_read_fence_and_promote`；`pump.rs:1303-1378` 解除后至多提升 1 条搜索 + 1 条 Older + 1 条 Newer，并携带完整 `ReadTrackMeta` 走 `push_tracked_read`；`InitialStateLoaded` 已先被 `reduce` 归约后才提升。
- **恢复失败/超时解除并显式失败**：`pump.rs:212-232`（`check_recovery_timeout`）、`pump.rs:925-930`（在途 `on_recovery_failure`）、`pump.rs:1741`（恢复 hook 断开/重试耗尽）、`pump.rs:1834`（事件通道关闭）均调用 `fail_fenced_reads_on_recovery_abort`；仅在栅栏仍布防时执行 `fail_all_reads_on_disconnect`，清空两个协调器的 in_flight / pending / queued 并写 `last_error`、清 `active_search` / `active_page_request` 与对应 `pending_backpressure` 读条目。`r4_r2_04` 第 3 段用 `check_recovery_timeout` 验证了被围栏扣住的 queued 搜索被显式失败清空。
- **断连排空**：`dispatch.rs:150-153`（无通道派发读）、`dispatch.rs:760-765`（发送读即 Disconnected）、`dispatch.rs:982-988`（重试中 Disconnected）都走 `fail_all_reads_on_disconnect`（`dispatch.rs:160-180`），两消费域排队后继一并失败交付并清槽；`r4_r2_04` 第 3 段验证断连清空与重连后新请求立即可发（`sent.len() == 2`，两协调器重新 `in_flight.is_some()`）。
- 旧 `P1-01` 测试（`mod.rs:8153` 起）把“Lagged 当帧直接发出同域后继”的断言改为“栅栏暂留 → 确认快照后各恰发 1 次 → 真回包写入”，并保留旧包丢弃断言；`r3_r2_04`（`mod.rs:6532`）同样改为栅栏前后两段断言。未削弱原不变量。

### P2 观察（不单独阻断）

1. **同批 `[Lagged, InitialStateLoaded, Lagged]` 可使一条已在 `outcome.commands` 的读在第二道栅栏下逃逸派发**：第一道 `InitialStateLoaded` 被接受时 `release_lagged_read_fence_and_promote` 已把后继写入协调器 `pending_dispatch` 并 `outcome.push_tracked_read`；同一批后续再遇 `Lagged`，`reset_in_flight_reads_on_lagged` 把该 `pending_dispatch` 退回到 `queued_*`（不 bump 代），但 `outcome.commands` 里那条读仍在；批尾派发时 `dispatch_tracked_read_command_with` 只校验 `is_read_track_valid`（代仍相等）而不检查栅栏，于是读命令在栅栏已布防状态下被真实发出（其回包随后被栅栏丢弃，栅栏解除后再补发一份重复命令）。违反“栅栏期间不绕过栅栏提前发出”，但不造成错误数据，仅多一次命令；触发需同一批三帧特殊交错。
2. **`CoreEvent::Error` 触发恢复失败时 `fail_fenced_reads_on_recovery_abort` 会向从未发起搜索/分页的协调器写入 `last_error`**（`pump.rs:1382-1393` + `store/mod.rs:197-204,274-285`）；`release_lagged_read_fence_and_promote` 在无后继时也不清 `last_error`。可能让侧栏/检查器在恢复超时后显示与自身无关的错误横幅。
3. **前向 gap（`AcceptedWithGap`）路径未布防栅栏**：`pump.rs:389-408` 仅 `begin_resync` 并推 `LoadInitialState`，不复用 `reset_in_flight_reads_on_lagged`；若事件通道以 gap 而非 `Lagged` 丢帧，在途读回复仍可能串入后继。R4 审计只点名 `Lagged`，但同一 FIFO 假设适用于 gap，属同源缺口。
4. **`has_pending_mutating` 早退分支丢失 `recovery`/`read_track` 元数据**（`dispatch.rs:664-684`，为基线已有写法）：当恢复命令或读命令因前面有写命令等待而进入该分支时，`BackpressuredCommand` 的 `recovery: None`、`read_track: None` 会削弱 `classify_incoming_event_with_context` 的 `current_stage_queued_in_backpressure` 判定，也绕过 `has_queued_read_backpressure`。在“写命令阻塞 + 恢复快照背压 + 旧 `InitialStateLoaded` 晚到”的组合下可能误判受理状态。R2-04 本轮未修此项，建议后续统一。
5. **`retry_backpressured_commands` 在 `!has_live_command_transport` 时直接 `return 0`**（`dispatch.rs:809-811`），不会对 `pending_backpressure` 中滞留的读请求做失败交付；生产环境 `ui.core` 常为 `Some` 故影响有限，但在 core 尚未建立或测试替身缺失时会留下与“无通道应显式失败”不一致的悬挂读条目。

## 4. `R2-05` 活动会话重载确认补取与排清

### 已确认闭合的部分

- **本地 FIFO 排清**：`recovery.rs:459-488` 将 `stale_local_to_drain` 改为按 `thread_id` 计数（上限 `MAX_STALE_DRAIN_PER_STAGE = 16`，`saturating_add(...).min(16)`）；`recovery.rs:982` 在 `on_initial_state_loaded`（仅由 pump 对 **Accept** 的 Gen N 新鲜 `InitialStateLoaded` 调用，`pump.rs:884-903`）清空 `< N` 代本地记录。Core 同步 FIFO 处理本地 `SelectThread` 与 `LoadInitialState`，因此旧代本地 `ThreadSelected` 必然在 Gen N 快照回包之前已回包或已丢；同代目标切换留下的记录在 `AwaitingActiveThreadReload` 阶段继续保留（只有新代初始快照才会清），不会漏杀。
- **远端不被本地快照误清**：`stale_remote_to_drain` 为 `BTreeMap<(String,String), usize>`（`recovery.rs:274,477-487`），`on_initial_state_loaded` 只清 `stale_local_to_drain`（`recovery.rs:982`），远端记录仅在 `finish_recovery`（`recovery.rs:1216`）整体收尾时清零。
- **有界确认补取**：`recovery.rs:720-830` 对 `AwaitingActiveThreadReload`：
  - 目标不匹配（本地非 `target_local_thread`、或远端 host/tid 不匹配、或 stage 预期远端而来本地包）→ 扣减对应旧计数并 `DropStale`；
  - `unaccepted_in_backpressure` → 扣减并 `DropStale`；
  - 命中当前目标且 `decrement_stale_count` 返回 true 且 `stage_command_state == Accepted` 且 `confirm_refetch_count < 16` → 递增计数、重置 `stage_deadline`、返回 `DropAmbiguousAndRefetch(RecoveryCommand{ generation, target, command })`（本地 `SelectThread`、远端 `OpenRemoteThread` 均带完整 `shared_workspace_id` 与 `tail_limit`）。`pump.rs:820-824` 将其推入 `outcome.recovery_commands` 走正式 `dispatch_recovery_command` 派发与 `record_command_accepted` 受理记账。
- **双 Lagged 场景测试**：`mod.rs:10061` 起用真实容量 1 的 `EventSubscriptionRegistry` 覆盖：本地 Gen1 `SelectThread(T)` 已受理、`ThreadSelected(T)` 被第 2 次 `Lagged` 跳过 → Gen2 快照后唯一新 `ThreadSelected(T)` 直接 `Accept` 并收敛 `Idle`、正文含 `fresh-g2-local`；远端 Gen1 `OpenRemoteThread` 被跳过 → Gen2 首次 `RemoteThreadOpened` 触发 `DropAmbiguousAndRefetch` 再发同目标命令 → 下一份确认回包收敛 `Idle`、正文 `confirmed-rem-g2`；容量 2 下旧+新双包场景最终正文为 `fresh-rem-g2` 且不含 `stale-rem-g1`。
- **Idle 隔离保护**：`recovery.rs:1123-1194` 在 `AwaitingActiveThreadReload` 已 `Accepted` 的失败/超时下记录 `block_unsolicited_idle_local_reload` / `block_unsolicited_idle_remote_reload`，`classify_incoming_event_with_context` 的 Idle 分支（`recovery.rs:618-647`）消费一次并 `DropStale`；`update_user_target`（`recovery.rs:496-497`，甚至在 Idle 下也会清）与新 `begin_resync`（`recovery.rs:940-941`）清除旧 block。测试第 3 段覆盖远端换目标 mid-recovery（旧目标回包 `DropStale` 且不写模型）与超时回 Idle 后的迟到旧 `RemoteThreadOpened` 被拒。

### P2 观察

1. **远端异步回包的“新包先到、旧包后到”顺序未被现有确认算法防护（建议连同反向顺序断言一起补齐）**：`recovery.rs:797-810` 对首份匹配回包只做一次 `decrement_stale_count` 并 `DropAmbiguousAndRefetch`，`stale_count` 归零后下一份回包直接 `Accept`。远端 `OpenRemoteThread` 是异步 RPC（`core/src/command/remote_views.rs` 每次独立 `spawn`），Gen2 新鲜回包可能先于 Gen1 旧回包到达：
   - 首包（新鲜）被当作 ambiguous 丢弃并触发一次 refetch；
   - 次包（旧）命中 `stale_count == 0` → `Accept` → `reducer` 将旧 `snapshot`/`subscription_id` 写入活动远端视图并推进到 `Idle`；
   - 若 refetch 在背压队列中，`Idle` 后 `is_recovery_meta_valid` 已为 false，重试时被丢弃，旧正文将一直保留到下一次打开/事件；即便 refetch 已被受理，也要等其第三份回包才恢复新鲜正文，期间恢复状态被提前宣告成功。
   - 现有 `r4_r2_05` 的“旧+新均到”只覆盖旧先新后（seq 7 old → seq 8 fresh），未覆盖新先旧后。该算法与 `DISPATCH.md` 的字面规定一致，属协议无请求 ID 下的固有取舍，建议至少在测试中补反向顺序用例并记录限制，或改为在 refetch 受理后要求额外确认边界。
2. **`block_unsolicited_idle_*` 只消费第一份迟到包，且会把超时后真正新鲜的回包也一并丢弃**：超时已把隔离目标标 `NeedsPageReload`，若回包在超时后 6.1s 才到（其实是同目标有效正文），Idle 保护会将其 `DropStale` 且不再重试；反之若迟到两份，旧包被拒后第二份被 `Accept`。这是防御性权衡，但建议在测试/注释中说明并评估是否在 `Idle` 只拦截“恢复失败那一代的旧包”而非同目标所有首包。
3. **本地失败回 Idle 的迟到 `ThreadSelected(T)` 保护没有直接测试**（现有第 3 段仅测远端）；代码对称，但缺少镜像断言。

## 5. `R2-06` 泵批次内即时同步恢复目标与命令剪枝

### 已确认闭合的部分

- **根因修复**：`pump.rs:101-200` 新增 `PumpDriver::consume_pending_recovery_target_in_batch(&mut self, ui, effects, outcome)`，直接以 `&mut self` 消费 `ui.take_pending_recovery_target()`；`pump.rs:444` 在**每帧** `apply_sequenced_event` 返回后调用，`pump.rs:461` 在返回 `outcome` 前调用，`pump.rs:533` 在执行完 `effects` 后再调用一次，`pump.rs:1887-1893` 在生产 `spawn_event_pump` 派发命令前再兜底调用一次。彻底绕开 `try_borrow_mut()` 失败导致延后到下批的问题。
- **旧目标命令全通道剪枝**：`consume_pending_recovery_target_in_batch` 先 `update_user_target(new_local, new_remote)`，再：
  - `outcome.recovery_commands.retain(|rc| self.recovery.is_command_valid(rc))`；
  - `outcome.post_ack_commands.retain(...)`；
  - `prune_stale_target_commands(effects, &mut outcome.commands, &mut outcome.command_read_metas, ...)`（`pump.rs:1413-1437`），对 `EffectRequest::DispatchCommand` 与 `outcome.commands` 用 `command_matches_active_target` 剔除不匹配新目标的 `SelectThread` / `SelectThreadAtSeq` / `OpenRemoteThread`，并按原索引逐项重建 `command_read_metas`，索引与命令保持 1:1 同步；`take_plain_local_load` / `take_plain_remote_load`（`pump.rs:1439-1510`）与 `dedup_plain_loads_covered_by_recovery`（`pump.rs:1512-1527`）均同样成对重建，不产生错位。
- **三种目标形态**：
  - 新目标 `(None, None)` → `update_user_target` 在 `AwaitingActiveThreadReload` 直接 `finish_recovery()`（`recovery.rs:519-522`），剪除旧目标命令，`stage == Idle`，无发送；
  - 本地 `B` 已驻留（`model.threads` 中 `transcript_loaded == true`）且 reducer 未发普通加载 → `complete_active_reload_already_resident()` 直接回 `Idle`，0 次冗余 `SelectThread(B)`；
  - 本地 `B` 未驻留 / reducer 已发普通 `SelectThread(B)` → `take_plain_local_load` 摘除普通命令并经 `build_active_reload_command()`（`recovery.rs:543-585`）升级为 1 条 `RecoveryCommand(LocalThread(B))`，经 `dispatch_recovery_command` 走统一背压与受理记账；`ThreadSelected(B)` 到达后被 `on_active_thread_reloaded` 收敛到 `Idle`。远端后继同样去重为 1 次 `OpenRemoteThread`。
- **归档保留驻留后继**：`reducer.rs:2503-2516` 在 `affected_active` 且 `model.active_thread_id` 属于 `archived_set` 时先把 `active_thread_id = None` 再调用 `apply_threads_archived`。核对 `core/src/model/mod.rs:7565-7620`：`active_was_archived` 因此为 false，函数完成列表移除、缓存回收、`archived_threads` 更新与 `search_total_matches` 扣减后提前返回，不再走 `updated_at_ms` 旧回退 `select_thread`，从而不会驱逐真正标签后继 `B` 的已驻留正文；未受影响或未归档场景完全保持原逻辑。随后 `remove_session_tabs_authoritative` + `converge_active_target_after_removal`（`reducer.rs:2952-3139`）统一收敛活动标签、偏好、模型、`latest_selection`、恢复目标与保留集，并按 `unloaded` 决定是否发 1 次 `SelectThread`。
- **矩阵测试**：`mod.rs:10543` 用 `for event_kind in 0..3` × `for b_mode in 0..3` × `for reverse_order in [false,true]` 共 18 组合覆盖 `[PinnedThreadsHydrated, Revocation/Removal/ThreadArchived]` 与反序；测试特意在 `Rc<RefCell<PumpDriver>>` 借用下运行以复现 `try_borrow_mut` 失败，并按生产顺序派发 `recovery_commands` 与 `commands` 到真实 `command_sink`。断言覆盖：`outcome.recovery_commands`、`outcome.commands` 与 `sent` 中旧目标命令均 0 次；六处状态一致；非驻留 B 恰好 1 次加载并可经 `ThreadSelected(B)` 收敛 `Idle`；无 B 回新稿且 `Idle`；B 已驻留正序 0 次加载且 `Idle`。

### P2 观察

1. **反序 `[Revocation/Archive, PinnedThreadsHydrated]` 且 `B` 已驻留时会多发 1 次冗余 `SelectThread(B)`**：`advance_to_active_thread_reload`（`recovery.rs:1012-1060`）在 `AwaitingPinnedHydration` 收到补页后，无条件用 `pending_local_thread = B` 生成 `SelectThread(B)`，未查询 `B.transcript_loaded`；测试也据此断言 `b_loads_sent == 1`。该路径仍无旧目标命令、恰好 1 次、可收敛 `Idle`，且对 Lagged 后刷新 B 正文有正面意义；但与 `DISPATCH.md` “B 已驻留 → 0 次冗余加载”的字面要求只在正序满足，建议在说明/测试标题中明确这一顺序差异。
2. **同目标重复 `notify_recovery_target` 的边缘重复/提前完成**：`consume_pending_recovery_target_in_batch` 对 `update_user_target` 后的同目标也会进入驻留判定分支——若处于 `AwaitingActiveThreadReload` 且已受理的当前目标被某个事件（如收敛到原目标的归档/创建通知）再次通知，`had_plain_load == false` 且 `is_resident == true` 时会调用 `complete_active_reload_already_resident()` 提前结束恢复；`is_resident == false` 时则补发第二条重复恢复命令。当前调用点（归档收敛、ThreadCreated、PromptSubmitted、远端创建认领）通常伴随目标变化，触发概率低，属边缘健壮性问题。

## 6. `Prep-E` 失效代闭环与测试锁纪律

### 已确认闭合的部分

- `GhostPresentReceipt` 新增 `invalidation_generation`（`contracts/viewport.rs:87`），`pending_by_owner` 改为 `HashMap<String, (GhostPresentKey, u64)>`（`:109`）。
- `mark_candidate_pending` 以当前 `invalidation_generation` 绑定登记（`:212-218`）；`confirm_presented` 强校验 `receipt.invalidation_generation == self.invalidation_generation`（`:237`）且待确认登记代与回执代、当前代三者一致（`:240-246`）；`is_presented`（`:269`）与 `is_presented_for`（`:290`）同样校验回执代等于当前代。
- 同键重登记场景在 `r4_prep_e_same_key_reregister_invalidation_generation_guard`（`mod.rs:10873`）覆盖：失焦→重聚焦→同 K 重登记→旧帧 11（gen0）被拒 → 新帧 11（gen1）立即通过；遮挡解除、切窗切回同理；`invalidation_generation` 仅在真正失效时单调推进（重复失焦/遮挡不漂移，旧测试保留），无多丢帧。
- `LatencyTestGuard::acquire`/`Drop`（`mod.rs:135-160`）补充 `set_ghost_present_hook(None)` 与 `set_ghost_present_receipt_hook(None)`，关闭 `R-205d R3 N-01`；新增/修改测试凡同时持锁均严格 `PrefsTestGuard` 在前、`LatencyTestGuard` 在后（`mod.rs:402-403,750-751,1259-1260,2014-2015,3251-3252` 等），`r4_prep_e` 仅持延迟锁且不触碰全局偏好；`GhostPresentReceipt` 构造点全仓仅在 `contracts/viewport.rs` 与 `bridge/mod.rs` 测试内（grep 28 处），无外部破坏。

### P2 观察

无新增阻断项。`r4_prep_e` 未同时占用 `PrefsTestGuard`，符合“仅当两者都用时先偏好后延迟”的约定。

## 7. 5 组新增回归断言逐组评价

| 测试 | 断言强度 / 缺口 |
|---|---|
| `r4_r2_03_expired_verification_taint_guard_no_transport_disconnect_and_unmatched_local` | 场景 A（超时→expired→阻断 Y→迟到 X 只补摘要且结束核验）、C（无通道/直连断连回滚选择）、D（None/版本不匹配/expired 三态本地保护）断言到位，计数 `actual_creates`、选择代、草稿、保存回执均核对。**缺口**：场景 B 只覆盖“X 先到消耗 taint → Y 再 Error”，未覆盖 P1-1 的 X 先 Error、X 被快照对账、X 已被快照收录（preexisting 跳过扣减）、显式打开 X 四条清理路径；也未覆盖 Y 先于 X 到达的反向顺序。 |
| `r4_r2_04_lagged_fifo_snapshot_fence_overlapping_pages_same_search_zero_page_size_and_disconnect` | 使用真实 `Handle` 与 `command_sink` 记录命令；覆盖正/反重叠游标、空页、UntilSeq、双域同参数搜索、旧错误、`InitialStateLoaded` 后恰 1 次派发、正文连续（earliest 40 / latest 69 / 30 条）、`page_size=0→1` 回包匹配、断连清空两域与重连即发、超时清栅栏。断言强度充分；未覆盖同批 `[Lagged, InitialStateLoaded, Lagged]` 逃逸（P2-1）。 |
| `r4_r2_05_active_thread_reload_double_lag_local_and_remote_confirm_refetch` | 真实容量 1/2 `EventSubscriptionRegistry`，覆盖本地双 Lag 唯一新包直收、远端双 Lag 触发 `DropAmbiguousAndRefetch` 后确认回包收敛、旧+新（旧先）双包、换目标排除旧目标、超时后 Idle 迟到包被拒。**缺口**：未测“新包先、旧包后”的远端反序（P2-1）；本地换目标/背压未受理/失败后 Idle 迟到 `ThreadSelected` 无对应镜像断言。 |
| `r4_r2_06_intra_batch_recovery_target_sync_revocation_removal_archive` | 18 组合矩阵 + 生产等价 `try_borrow_mut` 失败路径 + 真实 `command_sink`；分别断言 `outcome.recovery_commands`/`outcome.commands`/`sent` 中旧目标 0 次、六处状态、必要加载恰 1 次并可收敛 `Idle`。断言强度高；反序+驻留 B 断言为 1 次加载（P2-1 的说明项）。 |
| `r4_prep_e_same_key_reregister_invalidation_generation_guard` | 失焦/遮挡/切窗三路径 × 同键重登记，旧代回执必拒、新代同帧号立即通过、`is_presented_for` 同步核对；持锁正确。无缺口。 |

## 8. 结论与最小复审范围

**Verdict：`request_changes`（针对 `404d82efa23faa873c62f2e86651ec8937d5939d`）**。

- **P1-1 必须修复**：`unresolved_expired_remote_creates` 在 `CoreEvent::Error`、权威远端快照对账、以及 `preexisting` / 显式选中条件下没有消耗或清理路径，导致人工完成核验后同 `(H, W)` 的后续合法远端新建可被永久吞包并反复进入 `ExpiredAwaitingVerification`。修复需覆盖 `dispatch.rs:3025-3052`、`reducer.rs:1949-1967`、`reducer.rs:2664-2745`、`reducer.rs:2899-2934`，并补充对应回归断言（X 先 Error / 先被快照收录 / 已 preexisting / 显式打开 X 之后的 Y 正常认领与草稿清理）。
- **P2 清单（建议同轮/下一轮处理，不单独阻断除 P2-1 需说明）**：
  1. R2-05 远端 `DropAmbiguousAndRefetch` 在新包先到、旧包后到时接受旧回包（并补反向顺序测试/说明，见 §4 P2-1）；
  2. R2-04 同批 `[Lagged, InitialStateLoaded, Lagged]` 可使已提升读命令在栅栏下逃逸（§3 P2-1）；
  3. 恢复 abort 时 `fail_all_reads_on_disconnect` 给无请求的搜索/分页协调器写入 `last_error`，且栅栏解除无后继时不清理（§3 P2-2）；
  4. 前向 gap 恢复未布防 FIFO 栅栏（§3 P2-3）；
  5. `dispatch.rs` `has_pending_mutating` 早退分支丢失 `recovery`/`read_track` 元数据（§3 P2-4，基线既有）；
  6. `retry_backpressured_commands` 在 `!has_live_command_transport` 时直接返回 0 不做读失败交付（§3 P2-5）；
  7. `R2-05` Idle block 只消费首包且可能丢弃超时后的新鲜回包（§4 P2-2）；本地失败后迟到 `ThreadSelected` 无镜像测试（§4 P2-3）；
  8. `R2-06` 反序 + 已驻留 B 多 1 次 `SelectThread(B)`（§5 P2-1）；同目标重复通知的重复/提前完成边缘（§5 P2-2）；
  9. `R2-03` expired 远端状态继续经 `is_remote_open_blocked_by_pending_create` 阻断同工作区其他远端打开、无通道非新建提交分支行为细微变化、缺少 expired 槽直接 `CoreEvent::Error` 用例（§2 其他观察）。

复审建议：仅复看 P1-1 涉及的 `dispatch.rs` / `reducer.rs` 改动与新增断言，以及 `r4_r2_03` 的扩展场景；其余 P2 可在说明中登记为后续共享层/216/217 观察项。P0 未发现。7 文件白名单、`bridge/mod.rs` 仅测试区、`bridge/mod.rs` 之外的 6 个文件改动均落在允许范围内，补丁与工作区 HEAD 完全一致。
