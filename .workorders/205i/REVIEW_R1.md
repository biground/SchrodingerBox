# R-205i 独立对抗性代码审查报告（Round 1）

Verdict: approve_with_notes

- 工单：`205i`（Stage 1 `F-Stage1` Round 8 最终三项不变量封口：`R2-03` / `R2-04` / `R2-06`；`R2-05` 已于 R8 签收）
- Worktree：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__205i-stage1-r8-closure`
- 分支：`wo/205i-stage1-r8-closure`
- 基线：`e3c1f9594f8f1ed3372be2415eaf7366075bba0b`
- 被审提交：`e36327fc86ab467d6138d73ac7169bacb382bbdb`
- 审查方式：**只读静态核查**。未修改任何业务源码，未运行 `cargo` / `rustc`。编译、rustfmt 与测试结果沿用任务书 §2 中 S 的串行验证事实（`cargo check -p workbench-app-nsh --bins --tests --locked` 0 告警，5 次 `cargo test -p workbench-app-nsh --locked` 均 `103 passed; 0 failed`）；本轮独立核查了完整 diff、白名单、worktree 源码与反例时序。

---

## 0. 结论摘要

| 级别 | 数量 | 结论 |
| --- | --- | --- |
| P0 | 0 | 未发现编译阻断、越界修改或白名单违规 |
| P1 | 0 | `R2-03` / `R2-04` / `R2-06` 三项生产修复经静态推演均成立，R8 的三条 P1 反例路径均被闭合；未发现新的功能性 P1 |
| P2 | 6 | 主要是 R2-04 负例回归测试被代数失效掩盖（高优先级建议）、排队游标刷新逻辑与既有刷新路径的语义差异、R2-03 残留 token 与自动打开错误名的观测点、早退跳过 observer 通知、失效主机 pending create 的 UX 边界、少量测试断言覆盖缺口 |

**Verdict 说明**：生产代码改动极小且方向正确，三项 R8 不变量均已按“最小终结不变量”方式闭合，未发现新的 P0/P1 行为缺陷。但 R2-04 新增负例测试当前不能实际触发新加的旧游标拒收守卫（见 P2-1），强烈建议在后续 R2 或 Stage 2 前补单请求无排队变体，以免该 P1 未来回归时测试仍全绿。

---

## 1. 白名单、范围与既有测试完整性

- `git diff --name-status e3c1f959..e36327fc` 严格为 2 个文件：
  - `crates/app-nsh/src/bridge/mod.rs`
  - `crates/app-nsh/src/bridge/reducer.rs`
- `crates/app-nsh/src/store/mod.rs`、`dispatch.rs`、`pump.rs`、`recovery.rs` 均 0 改动，符合任务书“至多 3 文件”白名单。
- `mod.rs:51-52` 为 `#[cfg(test)] mod tests {`；全部 diff hunk 起始行为 `16435` 及以后（新增测试自 `19657` 起），`mod.rs` 生产导出区零改动。
- 桥接测试 `#[test]` 数量 50 → 53（+3，无删除）；新增测试：
  - `r8_r2_03_unobserved_auto_open_stream_error_after_ack_v_preserves_x_and_y_v2`（`mod.rs:19656-20082`）
  - `r8_r2_04_reject_out_of_window_jump_cursors_and_allow_sparse_and_until_seq`（`mod.rs:20084-20473`）
  - `r8_r2_06_late_remote_thread_opened_after_host_invalidation_zero_side_effects`（`mod.rs:20475-20790`）
- 既有测试仅 `r7_r2_03` 有调整（`mod.rs:16336` 起）：
  - `first_reply_kind == 2` 的 `Error("RemoteThreadStream")` 内部计数预期由 `2 -> 1` 改为保持 `2`（`mod.rs:16571-16579`），后续 `Opened(U2)` 消费后由“键不存在 / `in_flight` 空”改为断言 `Some(1)`（`mod.rs:16630-16645`）；
  - 该调整只反映 R2-03 的保守不扣减语义，业务断言（`X` 未决保持 1、`!is_reconciled_expired_remote_id`、选择不被抢占、无 active remote、`Y(v2)` tainted、v2/脏标记保留、无虚假 `DraftSaved`、确认后 `Z` 正常认领）逐条保留，零弱化。
- `git diff --check` 无空白错误；`reducer.rs` 共 +131 / -55，`mod.rs` +1158 / -10。

---

## 2. 核验项 1：R2-03（`Error("RemoteThreadStream")` 永不扣减 `accepted_remote_opens`）——通过

### 2.1 代码改动核查

- `reducer.rs:2990-2995`：`base_op == "OpenRemoteThread"` 仍严格调用 `consume_accepted_remote_open(h, t)` + `maybe_reset_remote_stream_mirror_uncertain()`，与 Core 单次打开命令 1:1。
- `reducer.rs:2996-3007`：`base_op == "RemoteThreadStream"` 仅调用 `consume_opened_remote_stream(h, t)`、`consume_uncertain_opened_stream(h, t)`、`maybe_reset_remote_stream_mirror_uncertain()`；**不再**调用 `consume_accepted_remote_open`，也不再受 `remote_stream_mirror_uncertain` / 空表状态影响。
- `store/mod.rs:1932-1951`：`consume_accepted_remote_open` 仍只消费一份 accepted（或退化 pending-effect），R8 §2 的“空表即旧流已死”假设已从归约入口彻底消除。

### 2.2 R8 §2 完整反例闭合性推演

`V -> Lagged 丢 U0 -> finish(V) -> ack(V) -> X(不含 U 的筛选列表) -> X 超时 finish(X) -> 列表出现 U（unresolved=1） -> 显式 U1/U2 受理 -> 切回 NewThread(H,W) -> Error("RemoteThreadStream(H/U)") -> Closed(U) -> Opened(U1)/(U2)`：

1. `ack(V)` 后六张表/环为空、`remote_stream_mirror_uncertain=false` 只说明 UI 当前无记录，不再被当作 U0 旧流已终止的证据。
2. U0 的迟到 `Error("RemoteThreadStream")` 只清理 opened/uncertain 镜像，`accepted_remote_opens[(H,U)]` 保持 1（单受理）或 2（双受理），`Closed(U)` 同样不触碰 accepted。
3. `Opened(U1)`/`Opened(U2)` 消费 accepted 后 `from_known_open=true`，且因选择已切回 `NewThread(H,W)` 走 `from_known_open && !explicitly_selected_remote` 的“仅更新侧栏摘要”分支（`reducer.rs:2058-2071`），不执行未决弹出、不认领 pending create、不抢活动视图/选择。
4. `X` 保留 unresolved=1 → 后续非队列 `Y(v2)` 的 `tainted_at_creation=true`；迟到 `Opened(X)` 无法认领 Y、无法清 v2 或脏标记、无虚假 `record_draft_saved`；确认 X 后 Z 正常认领。

**新增测试真实性**：`mod.rs:19657-20082` 使用真实 `handle_intent`、真实 `PumpDriver::process_frames` 与 `install_driver_recovery_hooks`，覆盖单受理与双受理两个变体，并逐步断言六表/全局标志、X 未决、Y tainted、v2/脏标记/confirmed 版本、迟到 X 不抢占、Y 失败不破坏 v2、ack X 后 Z 认领。若撤销本修复（恢复旧扣减），单受理分支在 `Opened(U1)` 时 `from_known_open=false` 会弹出 unresolved X，断言 `Some(1)` 立即失败；双受理分支在 `Opened(U2)` 同样失败。测试有效。

---

## 3. 核验项 2：R2-04（窗口外侧跳段旧游标拒收 + 排队提升刷新）——通过（含 1 条高优先级测试缺口 P2-1）

### 3.1 单调性守卫改动核查

- `reducer.rs:3363-3367`（Older）：在 `cur_earliest` 存在且 `matched_req` 存在时，先拒绝 `req.cursor_seq < cur_earliest`；`reducer.rs:3417-3421`（Newer）对称拒绝 `req.cursor_seq > cur_latest`。
- R8 §3 五组非空跳段回包在“单请求代数有效”下均被拒：
  - `Older(30,10) -> 20..29`、`Older(30,40) -> 1..29`：`30 < 42` → 拒收；
  - `LoadTranscriptUntilSeq(before=30)` 走同一 `OlderTranscriptPageLoaded` / `ActivePageRequest{cursor_seq:30, until_seq:Some(10)}` 路径：`30 < 42` → 拒收；
  - `Newer(100,10) -> 101..110`、`Newer(100,40) -> 101..140`：`100 > 89` → 拒收。
- 全部保留路径：
  - 合法向内侧重叠 `before=47 >= 42` / `after=84 <= 89`；
  - 精确边界 `before=42` / `after=89`；
  - 空页仍保持更严格的 `req.cursor_seq == cur_earliest/cur_latest`（`reducer.rs:3368-3374,3422-3428`），错位空页 30/100 因新守卫更早拒绝；
  - 稀疏序号库 `[42,89]` 的 `Older(42,10) -> [10,20]`：`42 < 42` 为假，逐项新增 `10/20 < 42` 通过，合入 `[10,20,42,89]`；
  - `LoadTranscriptUntilSeq(before=42) -> 10..41`：`42 < 42` 为假，逐项通过，合入 `10..=89`。
- 归档线程查找与 `viewing_archived_thread` 分支两处守卫保持一致（`reducer.rs:3348-3353,3402-3407`）。

### 3.2 排队游标刷新改动核查

- `OlderTranscriptPageLoaded`：`matched_req` 仍在原 borrow 内先取走并计算代数有效（`reducer.rs:631-669`），页面校验与应用移至 `reducer.rs:671-700`，随后 `had_matched_req` 时再取队列下一项并刷新游标（`reducer.rs:702-747`）；`Newer` 对称（`reducer.rs:766-882`）。
- 关键边界核对：
  - **代数校验**：`is_valid_gen` 仍按请求自身 `(consumer, direction)` 与当前 generation 比较（`reducer.rs:658-660,793-795`）；排队项取用仍由 `take_next_queued` 校验其 generation（`store/mod.rs:470-505`），刷新游标不修改 generation，无代数绕过。
  - **`LibraryInspector` 隔离**：刷新闭包显式限定 `if n.consumer == PageConsumer::Transcript`（`reducer.rs:707,842`）；Inspector 页仍只写 `transient.library_inspector_page`，排队 Inspector 游标不受 Transcript 边界影响；`take_next_queued` 的 transcript/inspector 优先级未变。
  - **`LoadTranscriptUntilSeq` 已满足**：新刷新逻辑只做 `n.cursor_seq < e` 时钳到 `e`（或 `> l` 钳到 `l`），不会丢弃 `until_seq` 已满足（`e <= target_seq`）的排队项；随后 `build_page_command` 会发出 `target_seq >= before_seq` 的请求，Core 走 `crates/core/src/store/mod.rs:3938-3961` 的空页早退分支，`page.earliest_seq=None` 且 `has_more=EXISTS(item_seq < before_seq)`。该空页命中 `reducer.rs:3368-3374` 的精确边界空页守卫（钳后 `cursor==cur_earliest`），`apply_older_transcript_page` 对空页不清空/不伪造 `has_older_history`（`has_more` 恰等于 `EXISTS < 当前 earliest`），随后 `latest_loaded_seq` 不变。静态推演未发现错置历史标志或正文缺口；只是多一次冗余 RPC（见 P2-2）。
  - **拒绝后槽释放**：被拒或代次失效后 `older/newer_in_flight` 已为空，满足条件即从队列提升并设置 `pending_dispatch`/`active_page_request`，随后推 `DispatchTrackedRead`（`reducer.rs:733-759,868-894`）。
- **新增测试真实性（重要缺口见 P2-1）**：`mod.rs:20085-20473` 的 5 组负例和 2 组正例均走真实 `handle_intent`/`DispatchCore` + `PumpDriver::process_frames`，断言最终 ID/seq 序列、两端边界、历史标志、槽释放与提升命令 `before_seq=42/after_seq=89`；正例确实进入并验证了新守卫的接受分支。但 5 组负例在投递跳段回包前又入队了一个 follow-up 请求，`enqueue_or_dispatch_page` 每次都会 bump generation，导致跳段回包到达时 `is_valid_gen=false`，新守卫实际未被调用（详见 P2-1）。

---

## 4. 核验项 3：R2-06（迟到 `RemoteThreadOpened` / `RemoteHostThreadsLoaded` 入口复核权威配对）——通过

### 4.1 代码改动核查

- `reducer.rs:2012-2015`：`RemoteHostThreadsLoaded` 顶部 `!ui.is_remote_host_valid_for_open(&page.host_id)` 直接 `return`，在任何 `apply_remote_host_threads_loaded`、对账提醒与 dirty 标记之前，零模型/偏好/队列副作用。
- `reducer.rs:2028-2042`：`RemoteThreadOpened` 顶部先复核 `!ui.is_remote_host_valid_for_open(&host_id)`，失效主机仅调用 `clear_remote_opens_for_hosts` 清理该主机的打开追踪后 `return`；早于 `consume_accepted_remote_open`、`record_opened_remote_stream`、摘要更新、pending/unresolved 处理、`apply_remote_thread_opened_with_pending`、`open_and_activate_session_tab`、`RebindRemoteStreamScope` 与所有 dirty 标记。
- `store/mod.rs:1745-1754`：`is_remote_host_valid_for_open` 在 `!paired_peers_authoritative` 时返回 `true`，保留启动未知态兼容；权威态要求存在且 `!revoked`。`store/mod.rs:2088-2120` 的 `clear_remote_opens_for_hosts` 清理 accepted/evicted/opened/uncertain/backpressured/pending-effect/in-flight 并收尾 `maybe_reset_remote_stream_mirror_uncertain`，不触碰 `pending_thread_create` / `unresolved_expired_remote_creates`。
- 本次协议中实际存在的远端列表/摘要入口只有 `RemoteHostThreadsLoaded` 与 `RemoteThreadOpened`（`crates/core/src/command/protocol.rs:1325-1335`），不存在 DISPATCH 提到的 `RemoteThreadSummaryUpdated` / `RemoteThreadsListed` 变体；`RemoteThreadUpdated/Resynced/Closed` 只作用于已存在活动视图或镜像消费，不会凭空重建失效主机标签/偏好。

### 4.2 副作用与恢复边界推演

- 失效主机（移除 / 撤权 / 权威空快照）后迟到 `RemoteThreadOpened(H,U)` 与 `RemoteHostThreadsLoaded(H)`：
  - 不写 `remote_host_states`、`session_tabs`、`UiPreferences`、`active_remote_thread`、`latest_selection`；
  - 不产生 `RebindRemoteStreamScope`，pump 的 `accepted_remote_scope` 检测（`pump.rs:994-1006`）不会绑定 `driver.remote_stream`；
  - 不修改预置的其他有效主机 `H2` 的 `pending_thread_create` / `unresolved_expired_remote_creates`；
  - 授权统合法在途 `B` 的 `latest_selection` 保留，随后 `ThreadSelected(B)` 仍可正常落地；
  - **恢复可推进**：pump 在调用 `reduce()` 之前计算 `recovery_advance`（`pump.rs:959-977`），随后无论 `reduce` 是否早退都调用 `on_active_thread_reloaded`（`pump.rs:1054-1062`），因此失效主机迟到 `RemoteThreadOpened` 不会卡死 `AwaitingActiveThreadReload` 阶段。
- **新增测试真实性**：`mod.rs:20475-20790` 覆盖 3 种失效事件 × 2 种选择状态矩阵，真实 `PumpDriver::process_frames` 投递迟到事件，断言 H 不进入 tabs/偏好/active/remote_host_states、不绑流、H2 pending/unresolved 原封不动、recovery 保持 Idle、合法本地 B 可落地；并直接调用 `reduce` 断言无 `RebindRemoteStreamScope`。若移除两处早退，至少 `remote_host_states.contains_key("peer-h")` 断言（`mod.rs:20722` 附近）会在 6 个矩阵格中失败，测试有效。

---

## 5. P0 / P1 / P2 分级清单（带行号证据）

### P0

无。

### P1

无。

### P2

1. **P2-1（高优先级测试缺口）R2-04 五组跳段负例未实际执行新增的旧游标拒收守卫，测试被代数失效掩盖。**
   - 证据：`mod.rs:20226-20262` 在投递跳段回包前再入队一个 follow-up 请求；`dispatch.rs:3745` 每次 `enqueue_or_dispatch_page` 都 `bump_generation`，于是 `older/newer_in_flight` 中的跳段请求持有旧 generation；回包到达时 `reducer.rs:658-660` / `793-795` 计算 `is_valid_gen=false`，`reducer.rs:672-691` / `807-826` 直接跳过 `is_older_page_monotonic_for_thread` / `is_newer_page_monotonic_for_thread`（含 `reducer.rs:3363-3367` / `3417-3421` 新守卫）。
   - 影响：若仅回退两条新守卫（保留排队刷新逻辑），`r8_r2_04` 仍会全绿，无法防止 R8 §3 的原始单请求跳段 P1 回归；当前生产守卫本身经静态推演正确（单请求有效代数时 `30<42` / `100>89` 必拒）。
   - 建议：补 5 组**无排队 follow-up** 的单请求负例（断言槽释放、active_page_request 清理、ID/边界/历史标志不变），或先投递跳段回包/先断言其被拒再单独测试排队提升。

2. **P2-2 排队游标刷新与既有刷新路径语义不完全一致，存在冗余请求与潜在双次点击不推进（当前无数据损坏）。**
   - 证据：新逻辑仅在 `n.cursor_seq < e`（`reducer.rs:722-726`）或 `> l`（`reducer.rs:857-861`）时钳到边界，而 `pump.rs:1567-1601` 会无条件将游标设为最新边界并丢弃已满足的 `UntilSeq` / `!has_newer_history` 请求，`reducer.rs:3513-3523,3549-3556` 同样在 `e <= target_seq` 时直接丢弃 `queued_older_transcript`。
   - 影响：a) 已满足的排队 `LoadTranscriptUntilSeq` 不被丢弃，会多发一次请求（Core 早退空页或重复页被 `reducer.rs:3368-3374/3388-3390` 安全吸收，已核对不会错写 `has_older_history`）；b) 若前一分页把 earliest 从 42 推进到 32，排队中的 `Older(before=42)` 因 `42 < 32` 为假不刷新，重发后返回纯重复页被 `reducer.rs:3388-3390` 拒绝，双次快速点击第二次右击退化为无效往返（改动前也存在，但与 pump 刷新路径不一致）；c) `CoreEvent::Error` 分支提升排队项（`reducer.rs:3162-3186`）以及 `dispatch.rs` 的 `on_read_track_released` / `invalidate_page_consumer_and_pump` 提升路径仍未刷新游标，只靠新守卫兜底拒收，安全但多一次往返。
   - 建议：抽出与 `refresh_queued_transcript_cursors_from_model` 一致的刷新/丢弃 helper 复用到所有提升路径。

3. **P2-3 R2-03 保守残留 accepted token；`OpenRemoteThread` 1:1 假设对 Core 自动打开同步错误仍有理论缺口。**
   - 证据：`reducer.rs:3000-3006` 不再消费 accepted，因此“打开后首帧前流失败/静默取消”会留下同键 token（`store/mod.rs` 有单键 1024 上限与 512 键有界环，属 R8 明确允许的保守残留）；残留会令 `in_flight_remote_opens` 保留该键（`store/mod.rs:1755-1764`），影响后续同主机创建的预存快照（偏保守）。
   - 另：Core 的 `CreateRemoteThread` 自动打开失败也使用 `Error("OpenRemoteThread(host/tid)")`（`crates/core/src/command/remote_views.rs:884-895`），该错误无 generation 且不经过 UI 显式受理；若它因异步排序晚于对同一 `(H,tid)` 的显式受理，`reducer.rs:2990-2995` 会按 1:1 消费该显式 token。实际需要 V 的自动打开在创建成功后仍同步 dial-target 失败且与列表/显式打开竞态，概率极低；建议后续给自动打开错误加区分前缀或记录假设。

4. **P2-4 失效主机早退跳过 `NotifyObservers`。**
   - 证据：`reducer.rs:2014` / `2041` 的 `return` 位于 `reducer.rs:3248` 的 `EffectRequest::NotifyObservers` 之前；`event_observers` 不再收到被丢弃的失效主机 `RemoteHostThreadsLoaded` / `RemoteThreadOpened`。
   - 说明：现有 `Older/NewerTranscriptPageLoaded` 隔离早退（`reducer.rs:631,766`）与隔离 `Error` 早退（`reducer.rs:2981,2988`）同样不通知 observer，行为一致；若插件/审计依赖全事件流需在契约中明确“被过滤事件不通知”。

5. **P2-5 失效主机在途 pending create 不会被迟到 Opened 清理，可能暂占全局单槽最长 15 秒。**
   - 证据：`reducer.rs:2039-2042` 早退按要求不触碰创建槽；三种失效分支（`reducer.rs:1720-1935`、`3837` 附近对账）也未清理该主机自己的 `pending_thread_create`。全局创建槽单飞（`dispatch.rs:3203-3220`）且超时转 `ExpiredAwaitingVerification`（`dispatch.rs:3323-3381`），需用户手动完成核验（`dispatch.rs:3434-3505`）才释放。
   - 说明：这符合 R8“不误动创建槽或未决队列”的约束（避免误清 H2 的槽），但建议后续在主机失效路径中精准清理 `p.host_id == 失效主机` 的 pending create，避免跨主机创建被短暂阻塞。

6. **P2-6 少量测试断言覆盖缺口。**
   - `r8_r2_06` 直接 `reduce` 段（`mod.rs:20660-20679`）只断言无 `RebindRemoteStreamScope`，未断言 `effects.is_empty()` 与 `dirty` 全零；当前状态断言可兜底但不够直接。
   - `r8_r2_03` 在 `ack(V)` 后注释称检查六张表/环（`mod.rs:19767-19775`），未包含派生表 `in_flight_remote_opens.is_empty()`（虽由其余表同步保证）。
   - R2-04 新排队刷新逻辑缺专用 `LibraryInspector` 断言（“Transcript 响应推进 earliest 后，队列中的 Inspector 请求游标不得被钳到 Transcript 边界”）；现有 `mod.rs:3841` 测试覆盖 Inspector/Transcript 缓冲隔离但未覆盖该刷新分支。

---

## 6. 最终结论

- 白名单与改动范围合规；3 组新增测试与既有测试调整无业务断言弱化；R2-03 / R2-04 / R2-06 三项生产不变量修复经独立静态推演均闭合 R8 的三条 P1 反例，未发现新的 P0/P1 缺陷。
- 保留 0 P0 / 0 P1 / 6 P2 观察项；其中 P2-1（R2-04 负例测试未触发新守卫）建议在后续迭代补齐单请求负例，以防未来回归。

**Verdict: approve_with_notes**
