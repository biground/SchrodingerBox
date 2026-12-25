# R-205h 独立对抗性代码审查报告（Round 1）

Verdict: request_changes

- 工单：`205h`（F-Stage1 Round 7 剩余四组根因不变量闭合：`R2-03` / `R2-04` / `R2-05` / `R2-06` + `P2-1/4/6`）
- Worktree：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__205h-stage1-r7-closure`
- 分支：`wo/205h-stage1-r7-closure`
- 基线：`c18b4769d981dfbff3f93b71c8ff8f36f8548111`
- 被审提交：`250a43c9505a89c80221da6cc70afbb13cc741e0`（父提交 `ab7d3d5`）
- 审查方式：**只读静态核查**。未修改任何业务源码，未运行 `cargo` / `rustc`。编译与测试事实沿用任务书 §2 中 S 提供的串行验证结果，本轮独立核查了 Git 差异、白名单、测试新增与生产源码不变量。

---

## 0. 结论摘要

| 级别 | 数量 | 结论 |
| --- | --- | --- |
| P0 | 0 | 未发现编译阻断、越界修改或直接越权访问 |
| P1 | 1 | **R2-03 计数守恒仍有一个漏口**：已 `Opened` 的远端流随后发出的 `Error(RemoteThreadStream)` 会无条件消耗同键另一笔已受理打开（U2）的 token，可在合法事件交错下重新触发 R7 §2.1 的“误弹 X → Y(v2) 失保护 → 迟到 X 窃取 Y 并清 v2”数据链 |
| P2 | 8 项观察（P2-6 已闭合） | 计数残留/无全局上界/上限饱和、R2-04 空页游标边界、R2-05 `DispatchCore(SelectThreadAtSeq)` 兼容性变化、R2-06 选择提前写入/测试缺口/dirty 标记等；P2-6 经核对已按 R7 要求闭合 |

**Verdict 说明**：R2-04、R2-05、R2-06 的主体修复经静态推演均成立；R2-03 对 R7 列出的 `Opened(U1)→Closed(U)→Opened(U2)` 与“首个回包为 `Error(OpenRemoteThread | RemoteThreadStream)`”两种变体也确实成立。但 `RemoteThreadStream` 错误并不只发生在“打开前失败”：Core 在 `Opened` 之后仍可能对同一 generation 发出 `RemoteThreadStream` 错误（`crates/core/src/peer/runtime.rs:746-751` 发 `Opened`，`:889-894` 在重连耗尽后发 `Error`；`crates/core/src/command/remote_views.rs:1039-1051` 只要 `active_gen` 仍匹配就转发）。归约层把该错误与 `Opened` 同等当作“消耗一个已受理打开”，会让旧流的迟到错误吃掉后一次受理 U2 的 token，重新打开 R7 原始 P1 的入口。因此本轮判 `request_changes`。

---

## 1. 白名单与既有测试完整性核查

### 1.1 文件白名单

`git diff --name-status c18b4769..250a43c9` 输出严格为 5 个文件：

- `crates/app-nsh/src/bridge/dispatch.rs`
- `crates/app-nsh/src/bridge/mod.rs`
- `crates/app-nsh/src/bridge/pump.rs`
- `crates/app-nsh/src/bridge/reducer.rs`
- `crates/app-nsh/src/store/mod.rs`

任务书 §2 所列 5 文件白名单全部命中，5 文件之外 0 改动。派工单 DISPATCH 列出的第 6 个文件 `bridge/recovery.rs` 实际未修改（无越界，只是未用到该文件）。

### 1.2 `mod.rs` 仅测试区变更

- `crates/app-nsh/src/bridge/mod.rs:51-52` 为 `#[cfg(test)] mod tests {`。
- `git diff c18b4769..250a43c9 -- crates/app-nsh/src/bridge/mod.rs` 仅 3 个 hunk：`@@ -3840,6 +3840,7 @@ mod tests {`、`@@ -15839,6 +15840,10 @@ mod tests {`、`@@ -16326,4 +16331,1659 @@ mod tests {`，全部位于第 52 行之后，生产导出区零改动。
- `mod.rs` diff 无任何删除行（仅文件头 `---`），既有断言未被删除或弱化。
- 桥接测试 `#[test]` 数量 46 → 50（+4）；新增测试为：
  - `r7_r2_03_duplicate_accepted_remote_open_and_error_p2_1_p2_6`（`mod.rs:16336-16878`）
  - `r7_r2_04_dedup_aware_strict_monotonic_paging_with_in_flight_requests`（`mod.rs:16881-17158`）
  - `r7_r2_05_ordinary_local_navigation_backpressure_exact_target_seq`（`mod.rs:17161-17528`）
  - `r7_r2_06_revoked_removed_closed_tab_stack_first_send_and_inflight_local_b`（`mod.rs:17531-17989`）
- 既有测试仅两处增强/夹具对齐：
  - `mod.rs:3843` 为 `r2_04_consumer_isolated...` 第 2 段补 `earliest_loaded_seq = Some(20)`，使夹具与其 `before_seq: 20` / `item_seq: 10` 自洽；原断言未改。
  - `mod.rs:15844-15846` 为 R2-05 本地 ABA 测试新增 `confirm_cmds_sent` 非空断言（增强）。
- 4 个新测试均使用真实 `handle_intent` + `PumpDriver`（`install_driver_recovery_hooks`）或真实 reducer 入口，不是手工拼命令的伪路径。

### 1.3 其他文件测试代码

`dispatch.rs` / `pump.rs` / `reducer.rs` / `store/mod.rs` 的 diff 中没有删除任何 `fn` / `#[test]` / `assert`（已 grep 核对）。S 提供的结果为 `cargo check -p workbench-app-nsh --bins --tests --locked` 退出码 0、应用 0 告警，连续 5 次 `cargo test -p workbench-app-nsh --locked` 均 `100 passed; 0 failed`。

---

## 2. R2-03（同键重复打开计数守恒 + P2-1 + P2-6）

### 2.1 六条显式打开路径与记账点核查（成立部分）

| 路径 | 入口/派发链 | 记账结论 |
| --- | --- | --- |
| 点击 `SelectThread`（远端） | `dispatch.rs:2187-2224` → `dispatch_navigation_command` → `dispatch_core_command_with_tracking` | 已移除旧的手工 `in_flight_remote_opens.insert`，由 `dispatch.rs:973-979` / `991-997` 统一记账 |
| 切标签 `SwitchSessionTab` | `dispatch.rs:3960-4036` → `dispatch_navigation_command` | 同上，无调用点双计 |
| 直通 `DispatchCore` | `dispatch.rs:3002-3023` → `dispatch_navigation_command` | 同上 |
| 恢复命令 | `dispatch_recovery_command` → `dispatch_recovery_command_with` → `dispatch_core_command_with_tracking` | 同上 |
| 启动活动标签 | `reducer.rs:4013-4024` 记录 `record_pending_effect_remote_open` 后推 `DispatchCommand` | 经 pump 入 `outcome.commands`，最终走 `dispatch_core_command`；被剪枝/去重时由 `pump.rs:1763-1789,1836-1876,1890-1894` 释放 pending |
| 收敛恢复 | `reducer.rs:3901-3912` 同样记录 pending 后推 effect | 同上 |

记账实现核查：

- `store/mod.rs:1670-1791` 提供 `record_pending_effect` / `release_pending_effect` / `record_accepted` / `record_backpressured` / `promote_backpressured_to_accepted` / `release_backpressured` / `consume_accepted` / `clear_remote_opens_for_hosts`。
- `record_accepted`（`store/mod.rs:1693-1706`）先从 pending 转移 1，再 accepted +1；`record_backpressured`（`:1709-1721`）先从 pending 转移 1，再 backpressured +1；`promote`（`:1725-1741`）从 backpressured 转移 1 到 accepted；三者都调用 `sync_in_flight_remote_open_key`（`:1657-1668`）维护派生集合 `in_flight_remote_opens`。
- 背压剪枝（`dispatch.rs:254-279`）、重试前恢复元数据失效（`:1130-1140`）、普通导航失效（`:1153-1166`）、重试耗尽（`:1189-1196,1240-1247`）只调用 `release_backpressured_remote_open`，不触碰 accepted。
- 断开/预发送门禁（`dispatch.rs:858-861,875-880,887-893,1027-1031`）只释放 pending；`retry_backpressured_with` 的 `Disconnected` 分支保留队列项（`:1258-1275`），不会误清 accepted。
- 主机移除/撤权/权威快照对账（`reducer.rs:1762,1864,3706`）调用 `clear_remote_opens_for_hosts`（`store/mod.rs:1774-1791`），四张表一并按主机清理。
- `RemoteThreadClosed`（`reducer.rs:2462-2475`）不触碰计数，符合 R7 “换流不必有终态回包”的要求。

**结论**：上述常规路径的“不双计、不漏计、不负数、不误清”成立；R7 列出的 `Opened(U1) → 切 NewThread → Closed(U) → Opened(U2)` 以及首个回包为 `Error(OpenRemoteThread)` / `Error(RemoteThreadStream)` 的两个变体（测试 `mod.rs:16367` 的 `first_reply_kind 0..3`）静态推演均通过：第一次终态把 2 降为 1，`Opened(U2)` 仍能消费 1→0 得到 `from_known_open=true`，只更新侧栏摘要，不弹 X。

### 2.2 【P1】已 `Opened` 的流随后发出的 `RemoteThreadStream` 错误会消耗后一次受理的 token

**证据链：**

1. `reducer.rs:1971`：`RemoteThreadOpened` 调用 `consume_accepted_remote_open` 消费 1 个 token。
2. `reducer.rs:2904-2909`：`CoreEvent::Error` 对 `base_op == "OpenRemoteThread" || base_op == "RemoteThreadStream"` 且 `target_arg` 为 `H/T` 时，**无条件**调用 `consume_accepted_remote_open(h, t)`；没有区分该流是否已经 `Opened` 过。
3. `store/mod.rs:1757-1770`：`consume_accepted_remote_open` 在 accepted 为 0 时还会回退消耗 pending；只要 accepted>0 就扣 1。
4. Core 确实可能在 `Opened` 之后对**同一个 generation** 发出 `RemoteThreadStream` 错误：
   - `crates/core/src/peer/runtime.rs:746-751` 发出 `RemoteViewStreamSignal::Opened`；
   - `crates/core/src/peer/runtime.rs:889-894` 在流断开且重连耗尽后发出 `RemoteViewStreamSignal::Error`；
   - `crates/core/src/command/remote_views.rs:1039-1051` 只要 `active_gen == Some(generation)` 就把其转发为 `CoreEvent::Error { operation: "RemoteThreadStream(H/U)", ... }`。

**反例顺序（沿用 R7 §2.1 初态）：**

- 初态：X 已 `finish_expired_pending_create_verification`（`pending_thread_create=None`，`unresolved_expired_remote_creates[(H,sw)]` 长度 1）；第二页加载旧线程 U（不在 X 的 `preexisting_remote_thread_ids` 中）。
- 对 `(H,U)` 连续两次 `SelectThread`，两次均被 Core 受理 → `accepted_remote_opens[(H,U)] = 2`（`dispatch.rs:973-979`、`store/mod.rs:1693-1706`）。
- Core 先处理 U1 并完成打开：`Opened(U1)` 到达，`reducer.rs:1971` 消费 2→1；当前选择为 H/U，`explicitly_selected_remote=true`，正常打开视图。
- U1 的流随后在 Core 侧重连耗尽并发出 `Error("RemoteThreadStream(H/U)")`。只要此时 Core 尚未处理队列中的 U2（命令通道有积压，或 selector 在 `cmd_rx` 与 `async_rx` 同时就绪时先取到异步结果），`active_gen` 仍是 U1 的 generation，`remote_views.rs:1045` 不会过滤，该 Error 会进入 NSH。
- `reducer.rs:2904-2909` 收到该 `RemoteThreadStream` 错误，再消费一次：**accepted 1→0**（被扣掉的是 U2 的受理 token）。
- 用户切回 `NewThread(H,W)`（`latest_selection` 不再是 `matches_remote(H,U)`）。
- Core 随后处理 U2，发出 `Opened(U2)`。此时：
  - `reducer.rs:1971` 的 `consume_accepted_remote_open` 返回 `false`（accepted=0、pending=0）；
  - `explicitly_selected_remote=false`（当前是 NewThread）；
  - 所以 `from_known_open=false`（`reducer.rs:1972-1979`）。
- 进入 `reducer.rs:1998-2034` 的 else 分支：
  - `reconciled_expired` 为 false（X 的 pending slot 已为 None）；
  - `is_preexisting_for_active_pending=false`（无活动创建）；
  - `active_pending_same_remote_target=false`（无活动创建）；
  - 最终落入 `reducer.rs:2149-2180` 的兜底分支：`front_matches` 为真（U 不在 X 的 preexisting 集合）→ `pop_front()` 弹掉未决 X，并 `record_reconciled_expired_remote_id(H,sw,U)`。
- 用户提交非队列新稿 `Y(v2)`：`dispatch.rs:3151-3158` 检查 `unresolved_expired_remote_creates[(H,sw)]` 已空 → `tainted_at_creation=false`。
- 迟到的 X 异步打开成功，`Opened(X)` 到达：`from_known_open=false`、`reconciled_expired=false`、`active_pending_same_remote_target=true`，且 `has_unresolved_for_key=false`、`active_pending_is_tainted=false` → `suppress_tainted_claim=false`（`reducer.rs:2067-2147`）；随后 `matched_pending_create`（`reducer.rs:2194-2220`）满足 `!p.tainted_at_creation && observed_tainted_remote_ids.is_empty() && !preexisting.contains(X)`，直接取走 Y 的槽；`reducer.rs:2267-2284` 应用 X 视图，并在 `clear_draft_if_version_matches(owner, v2)` 成功时调用 `ui.record_draft_saved(..., true)` 造成虚假保存确认。这正是 R7 R2-03 判 P1 的同一条数据损失链。

**可达性说明（不夸大）**：该反例要求 U1 的流在 `Opened` 之后、Core 尚未处理已受理的 U2 之前发出 `RemoteThreadStream` 错误。Core 的 selector 同时监听 `cmd_rx` / `async_rx`（`crates/core/src/command/driver.rs:1448-1453,1516-1523`），且命令通道允许积压；当存在前序慢命令或命令洪峰（Lagged 恢复、批量保存等）时，U2 可仍在通道内等待，而流任务在 tokio 线程上独立推进并发出错误。这是静态上合法的 Core 事件顺序，且 R7 的要求原文是“旧成功或错误不能抹掉后一次受理”，并未排除“同一流先 Opened 后 Error”。

**建议的最小修复方向（非强制实现）**：

- 增加按 `(host_id, thread_id)` 的 `opened_unclosed_streams` 计数：
  - `RemoteThreadOpened`：消费一个 accepted token（保持现状），同时 `opened_unclosed_streams[key] += 1`；
  - `RemoteThreadClosed`：若 `opened_unclosed_streams[key] > 0` 则减 1（Core 只在 `remote_views.close_active_view()` 返回 Some 时才发 Closed，见 `remote_views.rs:925-933`，所以 Closed 必对应一次真实 Opened）；
  - `Error("RemoteThreadStream")`：若 `opened_unclosed_streams[key] > 0`，只减该计数并**不**调用 `consume_accepted_remote_open`；否则（打开前失败）才消费 accepted。这样 R7 测试的 `first_reply_kind=2`（首回包即 Error）仍按 2→1 消耗，测试可继续通过；
  - `clear_remote_opens_for_hosts` 同时清 `opened_unclosed_streams`。
- 新增回归测试：`Opened(U1)` → `Error("RemoteThreadStream(H/U)")` → 切 `NewThread(H,W)` → `Opened(U2)` → 提交 Y(v2) → 迟到 X 打开 → Y 失败；断言 X 未决仍为 1、Y `tainted_at_creation=true`、v2/脏标记不丢、无 `record_draft_saved` 虚假确认、确认后 Z 正常认领；另加“U 旧流已打开 → 新受理 U1/U2 → 旧流 Error”变体。

### 2.3 【P2】静默取消残留、无全局上界与上限饱和

- **静默取消残留**：若 U1 受理后 Core 在处理 U2 时直接取消 U1（取消分支 `runtime.rs:754-757` 直接 return，不发 Opened/Error），仅 `Opened(U2)` 到达，则 accepted 2→1 残留 1。该残留按 `(H,U)` 精确键存储，**不会影响同主机其他新线程 Z**（Z 的 key 不同，`Opened(Z)` 的 `consume` 不会看到 U 的计数；`dispatch.rs:3142` 的 `preexisting_remote_thread_ids` 快照只会把 U 视为已存在线程，属保守方向）。但该残留会永久保留到主机移除/撤权（`RemoteThreadClosed` 不释放，`reducer.rs:2462-2475`），并可能让后续同键的非用户打开被保守判为 known-open（不误弹，但可能推迟对账，需人工确认）。R7 P2-1 要求的“按代回收/区分取消”只被部分闭合。
- **无全局键数上界**：`MAX_REMOTE_OPEN_COUNT_PER_KEY = 1024`（`store/mod.rs:578`）只限制单键计数，不限制 key 数量；长会话中大量不同线程各被静默取消一次，会各自留下一个 key，`accepted_remote_opens` 与派生 `in_flight_remote_opens` 无界增长。建议增加全局条目上限或按会话/恢复周期回收仍为 valid host 的残留。
- **上限饱和破坏精确性**：`record_accepted_remote_open` 使用 `saturating_add(1).min(MAX_REMOTE_OPEN_COUNT_PER_KEY)`（`store/mod.rs:1702-1703`）；同一 key 受理超过 1024 次且无终态时计数被截断，后续 1024 次终态消耗后仍会提前归零，理论上可在极端压测下重现“少计”。属低概率 P2。

### 2.4 【P2】R2-03 测试覆盖缺口

- `mod.rs:16367` 的 `first_reply_kind in 0..3` 覆盖了 `Opened(U1)`、`Error(OpenRemoteThread)`、`Error(RemoteThreadStream)` 三种首回包，但未覆盖：
  1. **U1 被静默取消、仅 `Opened(U2)` 到达** 的残留计数路径（以及残留后新建 Z 正常认领的断言）；
  2. **已 `Opened` 的旧流再发 `RemoteThreadStream` Error**（即 §2.2 的 P1 反例）；
  3. `prune_invalid_navigation_backpressure` 释放 backpressured token 的路径（当前 Part 2 只覆盖重试耗尽）；
  4. `PairedPeerRemoved` / `PairedPeerRevocationUpdated` / `reconcile` 清 accepted/backpressured/pending 的断言。
- 这些缺口不影响已通过路径的正确性，但不足以让 Round 8 审阅者信服“每一处守恒漏口都已封死”。

### 2.5 P2-6 判定：已正确闭合

`dispatch.rs:3501-3524` 的 `acknowledge_unresolved_remote_creates` 现在在 `cleared > 0` 与 `cleared == 0` 两种情况下都只做：

```rust
if tr.remote_create_verification_notice.as_ref() == Some(&key) {
    tr.last_submit_rejection = None;
    tr.remote_create_verification_notice = None;
    ...
}
```

- `cleared > 0` 且 `notice == None`（普通校验错误）：保留 `last_submit_rejection`（新测试 `mod.rs` 中 Part 3(a) 覆盖）。
- `cleared > 0` 且 `notice == Some((h2, sw2))`：保留另一键的文案和键（Part 3(b) 覆盖）。
- `cleared > 0` 且 `notice == Some((h1, sw1))`：同时清文案与键（Part 3(c) 覆盖）。
- `cleared == 0` 的两条既有负例（`mod.rs:15262-15299`）保持通过。
- 唯一语义注意点：若 `cleared > 0` 但 `notice == None`，`last_submit_rejection` 仍会保留（即使它来自 `CreateRemoteThread` 错误，见 `reducer.rs:3013-3020`）；这是“只按提醒键清文案”的必然结果，符合 R7 P2-6 要求，非缺陷。

---

## 3. R2-04（去重感知逐项严格单调守卫 + P2-3/P2-4）

### 3.1 去重口径一致性（成立）

- Core 去重键：`crates/core/src/model/mod.rs:6548-6565`（`apply_older_transcript_page`）与 `:6602-6619`（`apply_newer_transcript_page`）均构造 `BTreeSet<String>`，键为 `item.id().to_string()`；查找目标线程顺序为 `threads` 优先、`viewing_archived_thread` 兜底（`:6539-6547`、`:6593-6601`）。
- NSH 守卫：`reducer.rs:3269`（Older）与 `:3314`（Newer）均以 `thr.transcript.iter().map(|item| item.id())` 构造 `BTreeSet<&str>`；目标线程查找顺序与 Core 一致（`:3250-3257`、`:3295-3302`）。**去重键完全同口径**，未发现 Core 按 ID 去重而 NSH 用其他字段提取导致误判的漏口。
- 对重复 ID、页内重复、跨页重复的处理与 Core 的 `filter(|item| !existing_ids.contains(item.id()))` 一致：只检查真正会被 Core 合入的新增项；重复项不参与单调性检查，也不会被 Core 插入。

### 3.2 严格单调守卫与负例/正例（成立）

- Older 守卫 `reducer.rs:3243-3285`：
  - 若 `page.items` 非空：对每条 `existing_ids` 之外的新增项要求 `item_seq < cur_earliest`，否则整页拒绝（`:3271-3279`）。
  - 若为纯重复页：要求 `page.earliest_seq.is_some_and(|e| e < cur_earliest)`，否则拒绝（`:3282`）。
- Newer 守卫 `reducer.rs:3288-3331` 对称：新增项必须 `item_seq > cur_latest`（`:3316-3324`）；纯重复页要求 `page.latest_seq.is_some_and(|l| l > cur_latest)`（`:3327`）。
- `origin_window_*` 已从 `ActivePageRequest`（`store/mod.rs:289-296`）及所有刷新/重排路径删除（全仓 grep `origin_window` 无结果）；显式游标豁免分支已彻底移除。
- 负例 1：窗口 `42..=89` 带在途 `LoadOlderTranscript(Transcript, T, 261, 10)` 返回 `251..=260` → `matches_older` 通过（`260 < 261`），守卫对新增项 251..=260 判定 `>=42` → 拒绝；测试 `mod.rs:16941-16981` 断言正文仍 42..=89、`earliest_loaded_seq=Some(42)`、`latest_loaded_seq=Some(89)`、`has_older_history=true`、`older_in_flight.is_none()`。
- 负例 2：`LoadNewerTranscript(T, 40, 10)` 返回 `41..=50` → 42..=50 去重后新增 41，`41 <= 89` → 拒绝；测试 `mod.rs:16982-17022` 断言正文未追加 41、`latest_loaded_seq=Some(89)`、`has_newer_history=true`、`newer_in_flight.is_none()`。
- 合法重叠正例：`before=47` 返回 `37..=46`（期间 `latest_loaded_seq` 89→90）→ 新增 37..=41 均 `<42` → 允许，Core 去重后前插 37..=41，结果 37..=90；`after=84` 返回 `85..=94`（期间 `earliest_loaded_seq` 42→41）→ 新增 90..=94 均 `>89` → 允许，结果 41..=94；测试 `mod.rs:17023-17121` 覆盖。对侧边界变化不再影响判定，P2-4 的“合法重叠被误杀”已闭合。
- 单飞槽释放：归约在调用守卫前已 `take` 掉 `older_in_flight` / `older_pending_dispatch`（`reducer.rs:639-687`、`:744-792`），并在守卫拒绝后仍照常处理 `next_queued`（`:689-718`、`:794-823`）；测试断言 `older_in_flight/newer_in_flight.is_none()`，不会卡死后续分页。
- 既有 `r2_04_consumer_isolated...` 夹具第 3843 行对齐 `earliest_loaded_seq=Some(20)` 后，原测试仍通过且断言未弱化。

### 3.3 【P2】空页分支的游标条件比 DISPATCH 规定更宽，可污染分页元数据

`reducer.rs:3265-3268`（Older）与 `:3310-3313`（Newer）：

```rust
if page.items.is_empty() {
    return matched_req.is_none_or(|req| req.cursor_seq <= cur_earliest)
        && page.earliest_seq.is_none_or(|e| e < cur_earliest);
}
```

```rust
if page.items.is_empty() {
    return matched_req.is_none_or(|req| req.cursor_seq >= cur_latest)
        && page.latest_seq.is_none_or(|l| l > cur_latest);
}
```

- DISPATCH §2.2 要求 `new_items.is_empty()` 时“仅当 `page.earliest_seq.is_some_and(|e| e < cur_earliest)` 才允许更新元数据，否则拒绝”。实现为兼顾真正到顶时 Core 返回空页（`build_transcript_page` 对空 items 返回 `earliest_seq=None`、`latest_seq=None`、`has_more=false`、`has_newer=false`，见 `crates/core/src/store/mod.rs:4107-4132`）而使用了 `is_none_or` + `cursor_seq <= cur_earliest` / `>= cur_latest`。
- 副作用：当窗口为 `42..=89`，公开入口 `LoadOlderTranscript(Transcript, T, 30, 10)`（游标小于当前最早 42，属于错位游标）返回空页时，`30 <= 42` 且 `earliest_seq=None` → 守卫放行 → `apply_older_transcript_page` 将 `has_older_history` 设为 `false`（`crates/core/src/model/mod.rs:6580-6581`），即使库中仍存在未加载的 30..=41。对称地，`LoadNewerTranscript(T, 100, 10)` 空页可把 `has_newer_history` 置 false。该问题只影响分页元数据/按钮可用性，不改变正文顺序，故记 P2；但在严格 Round 8 标准下属于“错向游标污染分页元数据”的残留，建议把空页条件收紧为 `req.cursor_seq == cur_earliest`（Older）/ `== cur_latest`（Newer）再配合 `is_none_or(|e| e < cur_earliest)`，既拒绝错位小/大游标，又保留真正到顶空页清零历史的合法路径。

### 3.4 【P2】R2-04 测试覆盖缺口

- 只测了纯重复 Older 页（`mod.rs:17122-17158`），未测纯重复 Newer 页（`page.latest_seq <= cur_latest` 时应拒绝且不覆盖 `has_newer_history`）。
- 未测无在途请求的 unsolicited 空页/错位页。
- 未测 `LoadTranscriptUntilSeq` 走 Older 守卫的合法/非法边界（现有 `r2_04_consumer_isolated` 中 UntilSeq 只走到 Error，未投递页面）。
- 以上为测试覆盖建议，不影响主路径判定。

---

## 4. R2-05（普通本地导航背压剪枝与重试精确匹配 `target_local_seq`）

### 4.1 判定逻辑（成立）

- `LatestSelectionTarget::matches_local_with_seq`（`store/mod.rs:865-878`）要求 `host_id: None`、`thread_id == tid` 且 `target_local_seq == expected_seq`。
- `dispatch.rs:202-249` 已将 `SelectThread` 与 `SelectThreadAtSeq` 拆分：
  - `SelectThread { thread_id, .. }`：`latest_selection` 为 `Thread { host_id: None, thread_id, target_local_seq: None }` 时有效；`None` 时保持旧的 `active_remote_thread.is_none() && active_thread_id == thread_id` 兜底。
  - `SelectThreadAtSeq { thread_id, target_seq, .. }`：仅当 `latest_selection` 为 `Thread { host_id: None, thread_id, target_local_seq: Some(s) }` 且 `s == target_seq` 时有效；`latest_selection=None` 时返回 `false`。
- `prune_invalid_navigation_backpressure`（`dispatch.rs:254-280`）仅处理 `recovery.is_none() && read_track.is_none()` 的条目，写命令与其他命令不受影响；被移除的 `OpenRemoteThread` 仅释放 `backpressured_remote_opens`。
- `retry_backpressured_with`（`dispatch.rs:1130-1166`）在每次重试发送前依次校验恢复元数据、读跟踪、普通导航有效性；失效条目在发送前 `continue` 并释放 backpressured 计数，不会实发。
- 写命令严格 FIFO 未被破坏：剪枝只移除导航命令，剩余条目相对顺序保持；测试 `mod.rs:17161-17529` 对 3 种状态（Idle / AwaitingInitialState / AwaitingPinnedHydration）断言 `[true, false]` 写顺序与旧 `SelectThread(A)` 实发 0 次。

### 4.2 所有 `latest_selection` 更新路径均覆盖剪枝（成立）

已逐一核对非测试源码中全部 `latest_selection` 赋值点：

| 位置 | 更新后是否剪枝 |
| --- | --- |
| `dispatch.rs:2194-2200`（`SelectThread`） | 随后 `notify_recovery_target`（`:2207-2213`），其内部 `store/mod.rs:1925-1940`（第 1931 行）调 `prune_invalid_navigation_backpressure` |
| `dispatch.rs:2265-2274`（`NewThread`） | 随后 `notify_recovery_target(None,None,None)` |
| `dispatch.rs:3234-3236`（`handle_submit_draft`） | 显式 `prune_invalid_navigation_backpressure` |
| `dispatch.rs:3982-3989` / `:4013-4021`（`dispatch_select_for_tab_key`） | 随后 `notify_recovery_target` |
| `dispatch.rs:795-808`（`clear_pending_create_if_matches` 回滚） | 回滚成功时显式 prune |
| `reducer.rs:395-402` / `:1062-1069` / `:2288-2298`（ThreadCreated / RemoteThreadOpened 等） | 随后 `notify_recovery_target` |
| `reducer.rs:3850-3859` / `:3895-3903` / `:3929-3938`（`converge`） | 随后 `notify_recovery_target` |
| `reducer.rs:3980-3991` / `:4008-4019`（启动活动标签） | 显式 prune |

未发现更新 `latest_selection` 后既不调用 `notify_recovery_target` 也不显式 prune 的生产路径。

### 4.3 R2-05 复现路径核查（成立）

- Idle：旧 `SelectThread(A)` 背压 → 用户 `SelectThreadAtSeq(A,50)` 受理并更新 `latest_selection` → notify 时 prune 因 `matches_local_with_seq(A, None)` 对 `target_local_seq=Some(50)` 为 false 而删除旧条目 → 批尾/定时重试不会发出旧尾页。
- AwaitingInitialState / AwaitingPinnedHydration：旧条目 `recovery=None`，同样在 `latest_selection` 更新时被 prune；恢复命令生成 `SelectThreadAtSeq(A,50)` 的路径不受影响。
- AwaitingActiveThreadReload：旧条目若带 `recovery: Some(meta)`，`prune` 会跳过，但 `notify_recovery_target` 更新恢复阶段 `target_local_seq` 为 `Some(50)` 后，`recovery.rs:447-475` 的 `is_meta_valid` 因 `target_local_seq` 不匹配而判失效；重试前 `dispatch.rs:1130-1140` 将其丢弃并释放 bp。不会实发。
- 既有本地 ABA 正例测试（`mod.rs:15839-15846`）新增 `confirm_cmds_sent` 非空断言，且 S 报告 100 通过。

### 4.4 【P2】`DispatchCore(SelectThreadAtSeq)` 在 `latest_selection=None` 时的兼容性变化

旧实现在 `latest_selection=None` 时对 `SelectThread`/`SelectThreadAtSeq` 共用兜底 `active_remote_thread.is_none() && active_thread_id == thread_id`；新实现 `dispatch.rs:241-244` 对 `SelectThreadAtSeq` 在 `None` 时直接返回 `false`。因此，如果 Stage 2 某个域通过 `UiIntent::DispatchCore(UiCommand::SelectThreadAtSeq { .. })` 在尚未设置 `latest_selection` 的启动态发送定位命令，且该命令进入 `pending_backpressure`，它会被 prune/retry 直接丢弃（实发 0）。按 R7 §3 P2-7，当前 NSH 业务模块没有走该分支的用户定位；且任务书 §2.3 明确要求 `SelectThreadAtSeq` 仅在 `latest_selection` 为 `Some(Some(seq))` 时有效，因此不作为缺陷，但建议在 Stage 2 接入文档中注明：定位必须走 `handle_intent(SelectThread)` 或先建立 `latest_selection`。

---

## 5. R2-06（失效主机撤销栈净化 + 首发前配对校验 + 保留合法在途选择 B）

### 5.1 撤销栈按主机净化（成立）

- 新增 `UiStore::remove_remote_hosts_from_session_tabs_authoritative`（`store/mod.rs:1815-1860`）：
  - `update_ui_preferences_if_changed` 中按 `matches_host` 过滤 `prefs.session_tabs`，若 `session_tab_active` 指向失效主机则按原位置/末尾/首项选后继；
  - `self.session_tabs.borrow_mut().closed_stack.retain(|k| !matches_host(k))` 清撤销栈；
  - `sync_preferences_from_authoritative()` + `session_tabs.sync_from_preferences(&synced)` 同步内存（`session_tabs.rs:50-53` 确认 `sync_from_preferences` 不清 `closed_stack`）。
- 三处调用均已覆盖：
  - `reconcile_authoritative_paired_peers`：`reducer.rs:3610-3617` 从 `tabs.tabs.iter().chain(tabs.closed_stack.iter())` 收集失效主机（即使当前打开标签不含该主机，仅 `closed_stack` 含也会被收集），`:3706-3709` 调 `clear_remote_opens_for_hosts` + `remove_remote_hosts_from_session_tabs_authoritative`；
  - `PairedPeerRevocationUpdated`：`reducer.rs:1762-1764` 用 `revoked_hosts` 调用；
  - `PairedPeerRemoved`：`reducer.rs:1864-1866` 用 `[host_id]` 调用。
- 因此 R7 反例“关闭 U 后撤销/移除 H，仅剩 T 活动，再按 Ctrl+Shift+T 恢复 U”中的 U 在 `closed_stack` 已被清除，且即使有人为残留，下述恢复循环也会再次拦截。

### 5.2 `reopen_closed_session_tab_authoritative` 恢复门禁（成立）

`store/mod.rs:1795-1811`：

```rust
loop {
    let candidate = self.session_tabs.borrow().closed_stack.last()?.clone();
    if let Some(rest) = candidate.strip_prefix("remote:")
        && let Some((host_id, _)) = rest.split_once(':')
        && !self.is_remote_host_valid_for_open(host_id)
    {
        let _ = self.session_tabs.borrow_mut().closed_stack.pop();
        continue;
    }
    if !self.open_and_activate_session_tab(candidate.clone()) {
        return None;
    }
    let _ = self.session_tabs.borrow_mut().closed_stack.pop();
    return Some(candidate);
}
```

- 检查发生在 `open_and_activate_session_tab` 写偏好、激活之前；失效远端候选直接 pop 并继续看下一项，能跳过失效项恢复底层合法本地/远端关闭标签。
- 当合法候选因 64 标签上限导致 `open_and_activate_session_tab` 返回 false 时，函数直接 `return None`，**不会 pop 该合法候选**（不会误删）。
- `is_remote_host_valid_for_open`（`store/mod.rs:1647-1655`）在 `!paired_peers_authoritative` 时返回 true，保留启动未知期兼容。
- `ReopenClosedTab` 处理器（`dispatch.rs:2680-2685`）恢复成功后调用 `dispatch_select_for_tab_key`；远端分支随后经 `dispatch_navigation_command` → 首发门禁再次校验主机。

### 5.3 首发前配对门禁（成立）

- `dispatch_core_command_with_tracking`（`dispatch.rs:884-894`）在 `shutdown`、恢复元数据校验之后、任何 `try_send`/背压入队/记账之前，对所有 `UiCommand::OpenRemoteThread { host_id, thread_id, .. }` 执行 `is_remote_host_valid_for_open(host_id)`；失效主机直接 `release_pending_effect_remote_open` 并返回 `Err(Disconnected)`，实发 0、不入 `pending_backpressure`、不记 accepted/backpressured。
- 重试路径：`retry_backpressured_with` 对普通导航调用 `is_ordinary_navigation_command_valid`（`dispatch.rs:204-217` 内含主机校验），对恢复条目调用 `is_recovery_meta_valid`（`dispatch.rs:425-438` 改用 `is_remote_host_valid_for_open`），因此已入队的失效主机 Open 也会在发送前被丢弃。
- 测试 Part B（`mod.rs:17780-17838`）验证：`!paired_peers_authoritative` 时首发放行；权威态无 `peer-h` 时 `dispatch_core_command(OpenRemoteThread)` 返回 Err、`sent` 为空、`pending_backpressure` 为空、accepted/in_flight 均无该键。

### 5.4 保留合法在途选择 B（成立）

三处清理逻辑（`PairedPeerRevocationUpdated` `reducer.rs:1685-1730`、`PairedPeerRemoved` `:1802-1845`、`reconcile_authoritative_paired_peers` `:3587-3670`）统一为：

```rust
let latest_selection_validity = latest_selection.map(|sel| match sel {
    Thread/NewThread { host_id: Some(h) } => 主机有效（未撤销/未移除）,
    Thread { host_id: None, thread_id } => !model.is_thread_archived(thread_id),
    NewThread { host_id: None } => true,
});
let should_converge = match latest_selection_validity {
    Some(true) => false,
    Some(false) => true,
    None => active_remote.is_some() || draft_remote || (tab_invalid && !has_valid_model_active),
};
```

- 清理旧视图独立于 `should_converge`：只要 `active_remote_thread` 属于失效主机，无条件清 `model.active_remote_thread`、`dirty.mark_dispose_thread`，并在 `cleared_active_remote || should_converge` 时推 `EffectRequest::ClearRemoteStreamScope`（`reducer.rs:1775-1779`、`:1869-1873`、`:3721-3725`）。
- 若 `latest_selection` 是合法在途本地 `B`（未归档），`latest_selection_validity = Some(true)` → `should_converge=false`，不调用 `converge_active_target_after_removal`，`latest_selection` 保留为 `B`；`B` 的 `ThreadSelected` 到达后按 `latest_selection.matches_local(B)` 正常落地（测试 Part C `mod.rs:17839-17988` 三种 case 均断言 active_remote 清空、发 `ClearRemoteStreamScope`、`latest_selection` 仍匹配 B、`ThreadSelected(B)` 落地正文含 `m-b-landed`）。
- 若 `latest_selection` 本身失效（指向被撤销/移除主机、归档本地线程等）→ `Some(false)` → `should_converge=true` → 正常收敛到后继或空稿。若 `latest_selection=None`，保持旧语义（`active_remote.is_some() || draft_remote || (tab_invalid && !has_valid_model_active)`）。
- `has_valid_model_active` 在 `None` 分支中只把有效主机的 draft/active_remote/active_thread 视为有效，避免“仅剩陈旧活动标签”触发误收敛（R7 已确认的边界保持）。

### 5.5 【P2】R2-06 的次要缺口与测试覆盖

1. **`reopen_closed_session_tab_authoritative` 丢弃失效项后无 dirty 标记**：若 `closed_stack` 顶部只有失效远端项，循环 pop 后返回 `None`；`dispatch.rs:2680-2685` 仅在 `Some(restored)` 时置 `dirty.session_tabs = true`。`closed_stack` 虽不直接展示，但内存状态已变而 UI 未收到刷新标记。建议在 `reopen_closed_session_tab_authoritative` 返回类型或调用处暴露“仅清理”状态并置 dirty。
2. **`handle_intent SelectThread` 远端失效目标仍先写 `latest_selection`**：`dispatch.rs:2194-2213` 在校验主机前就更新 `latest_selection` 与恢复目标；随后 `dispatch.rs:884-894` 首发门禁拦截（实发 0、不复活偏好/标签），但选择/恢复目标会暂时指向失效主机，直到下一次 reconcile/converge 或超时。无发送、无越权，属状态卫生 P2；若希望更严格，可在 `handle_intent` 的远端 `SelectThread` 分支开头先判 `is_remote_host_valid_for_open` 并拒绝（保留 `!paired_peers_authoritative` 兼容）。
3. **`PairedPeerRevocationUpdated` 的 `revoked_hosts` 仅从事件 `peers` 推导**（`reducer.rs:1668-1672`），未并集事件自身的 `host_id`/`revoked` 字段。Core 在 `crates/core/src/command/dispatch.rs:2258-2273` 发送的是 `list_paired_peers(true)` 全表，当前无问题；但若未来有生产者发送部分 `peers` 列表而 `revoked=true`，将漏净化。建议在 `revoked == true` 时把 `host_id` 并入 `revoked_hosts` 作为防御。
4. **测试缺口**：
   - Part A 只测了“失效项位于栈顶且其下为空”的防御路径（`mod.rs:17754-17778`），未测“失效项在栈顶、其下仍有合法本地/远端关闭标签”时跳过并成功恢复底层合法项（代码循环逻辑正确，但缺回归）。
   - 未测 64 标签上限下 `ReopenClosedTab` 不误删合法候选。
   - 未测合法**远端**关闭标签的撤销正例（仅测了本地 `thr-l`）。
   - Part C 只断言 `effects` 含 `ClearRemoteStreamScope`，未断言 `effects` 不含 `DispatchCommand(OpenRemoteThread)`（虽然 `should_converge=false` 时不会产生）。

---

## 6. 逐项裁定汇总

| 编号 | 级别 | 裁定 | 证据 |
| --- | --- | --- | --- |
| R2-03-P1 | P1 | **阻断**：`Opened` 后同流 `Error(RemoteThreadStream)` 无条件消耗另一笔已受理打开 token，可重现 X 误弹 / Y(v2) 失保护 / 虚假 `DraftSaved` 链 | `reducer.rs:1971,2904-2909,1999-2034,2149-2180,2194-2220,2267-2284`；`store/mod.rs:1757-1770`；`crates/core/src/peer/runtime.rs:746-751,889-894`；`crates/core/src/command/remote_views.rs:1039-1051` |
| R2-03-P2-1 | P2 | 静默取消残留按 key 保守存在，不影响同主机 Z，但无全局键数上界、`RemoteThreadClosed` 不释放、`MAX_REMOTE_OPEN_COUNT_PER_KEY=1024` 饱和会破坏精确计数 | `store/mod.rs:578,1693-1706,1757-1791`；`reducer.rs:2462-2475` |
| R2-03-P2-2 | P2 | R2-03 新测试未覆盖静默取消残留、Opened 后流 Error、prune 释放、主机失效清表 | `mod.rs:16336-16878` |
| R2-03-P2-6 | P2 | **已正确闭合**：`cleared > 0` 与 `== 0` 均严格按键匹配提醒，不误清无关错误/其他键 | `dispatch.rs:3501-3524`；`mod.rs:15262-15299` 及新测试 Part 3 |
| R2-04-main | — | **主体成立**：去重键与 Core 同为 `item.id()`，逐项严格单调，负例拒收且释放单飞槽，合法重叠（含对侧边界变化）放行，P2-3/P2-4 闭合 | `reducer.rs:3243-3331,639-687,744-792`；`crates/core/src/model/mod.rs:6548-6565,6602-6619`；测试 `mod.rs:16941-17158` |
| R2-04-P2-1 | P2 | 空页分支用 `cursor_seq <= cur_earliest` / `>= cur_latest` + `is_none_or`，错位小/大游标空页可清除 `has_older_history`/`has_newer_history`，偏离 DISPATCH 的元数据保护口径 | `reducer.rs:3265-3268,3310-3313`；`crates/core/src/store/mod.rs:4107-4132`；`crates/core/src/model/mod.rs:6580-6581` |
| R2-04-P2-2 | P2 | 未测纯重复 Newer 页、unsolicited 空页、UntilSeq 页面边界 | `mod.rs:17122-17158` |
| R2-05-main | — | **主体成立**：`SelectThread`/`SelectThreadAtSeq` 精确区分 `None`/`Some(seq)`；全部 `latest_selection` 更新点均 prune；重试前校验；写 FIFO 不变；三态与 ABA 正例覆盖 | `dispatch.rs:202-249,254-280,1130-1166`；`store/mod.rs:865-878,1929-1940`；测试 `mod.rs:17161-17529,15839-15846` |
| R2-05-P2 | P2 | `DispatchCore(SelectThreadAtSeq)` 在 `latest_selection=None` 时由旧兜底改为直接失效；当前无生产路径使用，但需对 Stage 2 接入方注明 | `dispatch.rs:241-244`（对比旧代码） |
| R2-06-main | — | **主体成立**：三处按主机净化 `closed_stack`（含仅存于撤销栈的主机）；恢复前校验主机、跳过失效项、64-cap 不误删合法候选；首发门禁拦截且启动未知兼容；B 在途保留选择并正常落地；失效选择正常收敛 | `store/mod.rs:1647-1655,1795-1860`；`reducer.rs:1685-1730,1802-1845,3545-3730`；`dispatch.rs:884-894,1130-1166,2680-2685`；测试 `mod.rs:17531-17989` |
| R2-06-P2-1 | P2 | 仅丢弃失效 closed_stack 项并返回 None 时未置 `dirty.session_tabs` | `store/mod.rs:1795-1811`；`dispatch.rs:2680-2685` |
| R2-06-P2-2 | P2 | 远端 `SelectThread` 失效主机在校验前先写 `latest_selection`/恢复目标（不发送） | `dispatch.rs:2194-2213,884-894` |
| R2-06-P2-3 | P2 | `revoked_hosts` 仅从 `peers` 推导，未并集事件 `host_id`/`revoked`（Core 当前发全表，防御性） | `reducer.rs:1668-1672`；`crates/core/src/command/dispatch.rs:2258-2273` |
| R2-06-P2-4 | P2 | 未测“失效项在栈顶且其下有合法项”的跳过恢复、64-cap 不误删、合法远端撤销正例、Part C 无 `DispatchCommand(OpenRemoteThread)` 断言 | `mod.rs:17754-17988` |

---

## 7. 复审最小条件

1. **必须修复 P1（R2-03）**：区分“已 `Opened` 的流”与“打开前失败”，确保已 `Opened` 流的 `Error(RemoteThreadStream)` 不会消耗同键后一次受理的 accepted token（参考 §2.2 的 `opened_unclosed_streams` 方案或等价方案），并补回归测试：
   - `Opened(U1) → Error(RemoteThreadStream(H/U)) → 切 NewThread(H,W) → Opened(U2)`：断言未决 X 仍为 1、Y `tainted_at_creation=true`、v2 与脏标记保留、无虚假 `record_draft_saved`、确认后 Z 正常认领；
   - 保留现有 `first_reply_kind=2`（首个回包为 `RemoteThreadStream` 错误时 2→1 消耗）不断言回退；
   - 补“U 已有活动流 → 新受理 U1/U2 → 旧流 Error”变体。
2. **建议顺手收口 P2**：
   - R2-04 空页条件改为精确边界游标（`cursor_seq == cur_earliest` / `== cur_latest`），并补纯重复 Newer 页测试；
   - R2-03 为 `accepted_remote_opens` 增加全局条目上界/回收策略，明确 1024 饱和语义；
   - R2-06 补“失效项位于合法项之上”的跳过恢复、64-cap、合法远端撤销正例测试，并在仅清理无效项时置 `dirty.session_tabs`。
3. 修复后由 S 重新串行执行任务书 §2 的编译/格式/测试命令并回报新 SHA 与结果。

---

## 8. 本轮只读边界声明

本轮仅读取了任务书、R7 终审报告、`REVIEW_DIFF_R1.patch`、worktree 源码与 Core 去重/流错误相关源码，仅执行了 `git` 只读查询与文本检索；未修改任何业务源码，未运行 `cargo` / `rustc` / 测试。唯一写入为本报告 `D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205h\REVIEW_R1.md`。
