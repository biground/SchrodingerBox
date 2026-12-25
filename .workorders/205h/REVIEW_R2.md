# R-205h 独立对抗性代码审查报告（Round 2 增量复审）

Verdict: request_changes

- 工单：`205h`（F-Stage1 Round 7 四组根因不变量闭合，Round 2 增量复审）
- Worktree：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__205h-stage1-r7-closure`
- 分支：`wo/205h-stage1-r7-closure`
- 基线：`c18b4769d981dfbff3f93b71c8ff8f36f8548111`
- 上一轮被审提交：`250a43c9505a89c80221da6cc70afbb13cc741e0`
- 本轮被审提交：`661cc8882eb4b5b56a4aa037c1ba8716d354cf6b`（父提交 `250a43c`）
- 审查方式：**只读静态核查**。未修改任何业务源码，未运行 `cargo` / `rustc`。编译/测试事实沿用 S 提供的串行验证结果（`cargo check` 0 告警、5 次 `cargo test` 均 `100 passed; 0 failed`），本轮独立核查了增量 diff、全量 diff、worktree 源码与 Core 流/创建路径。

---

## 0. 结论摘要

| 级别 | 数量 | 结论 |
| --- | --- | --- |
| P0 | 0 | 未发现编译阻断、越界修改或越权访问 |
| P1 | 1 | **`MAX_ACCEPTED_REMOTE_OPEN_KEYS = 512` 全局淘汰只保护当前活跃视图键与当前选中远端线程键，会淘汰“已受理但尚未收到回包、且用户已切走”的待决键（以及仅与 backpressured / pending_effect / opened 状态关联的键）**，在 512 键满载时可重新打开 R2-03 的误弹 X / 创建抢占链，并把该键从 `in_flight_remote_opens`（创建时的 `preexisting_remote_thread_ids` 快照来源）移除 |
| P2 | 5 | `opened_unclosed_streams` 镜像在 Lagged / 恢复期 DropStale 丢失 `RemoteThreadOpened`（尤其对无 accepted token 的 Core `CreateRemoteThread` 结果流）时可能误扣 accepted token；`MAX_REMOTE_OPEN_COUNT_PER_KEY=1024` 饱和仍会破坏精确性；`opened_unclosed_streams` 无全局键数上界；`SelectThread` 选前门禁跳过 timeout 检查；测试覆盖缺口（含 R2-05 既有 P2 说明） |

**Verdict 说明**：Round 1 的 1 个 P1（`Opened(U1) → Error(RemoteThreadStream) → NewThread → Opened(U2)` 及“已有活动流 U0 → U1/U2 受理 → 旧流 Error”“首包即 Error”三种场景）在正常事件顺序下已由 `opened_unclosed_streams` 正确闭合；R2-04 P2-1、R2-06 P2-1/P2-2/P2-3/P2-4 及对应测试均已落地。但本轮新增的全局键上限淘汰策略在满载时仍会删除待决 provenance key，属于同一 R2-03 不变量在边界条件下的漏口，因此判 `request_changes`。

---

## 1. 白名单与验证范围

### 1.1 文件白名单

`git diff --name-status c18b4769..661cc888` 严格为 5 个文件：

- `crates/app-nsh/src/bridge/dispatch.rs`
- `crates/app-nsh/src/bridge/mod.rs`
- `crates/app-nsh/src/bridge/pump.rs`
- `crates/app-nsh/src/bridge/reducer.rs`
- `crates/app-nsh/src/store/mod.rs`

`pump.rs` 为 Round 1 已修改文件，Round 2 增量（`250a43c..661cc888`）仅涉及 `dispatch.rs`、`mod.rs`、`reducer.rs`、`store/mod.rs` 四个文件。5 文件之外 0 改动。

### 1.2 `mod.rs` 仅测试区

- `crates/app-nsh/src/bridge/mod.rs:51-52` 为 `#[cfg(test)] mod tests {`。
- 全量 diff 的 hunk 起始行：3840、15839、16326，全部大于 52；增量 diff 的 hunk 位于 16874 及之后，也全部在 `mod tests` 内。
- 桥接测试 `#[test]` 数量 46 → 50（Round 1 新增 4 个测试函数），Round 2 在既有测试函数内部追加 Part 4/5/6、Part 6/7、Part D 等子块，未减少测试函数；`mod.rs` 全量 diff 无删除行（基线 `c18b4769` 尚无 Round 1 测试文本，Round 2 的改写相对基线表现为纯新增）。

---

## 2. R2-03 P1 修复核验（`opened_unclosed_streams`）

### 2.1 三种目标场景：全部通过

新增机制：

- `store/mod.rs:1164-1167` 新增 `opened_unclosed_streams: RefCell<HashMap<(String, String), usize>>`；
- `store/mod.rs:1842-1848` `record_opened_remote_stream`：`RemoteThreadOpened` 时 `+1`（饱和上限 1024）；
- `store/mod.rs:1851-1854` `consume_opened_remote_stream`：`RemoteThreadClosed` 或 post-open `RemoteThreadStream` 错误时 `-1`（归零移除键）；
- `reducer.rs:1980-1981`：`RemoteThreadOpened` 在消费 accepted token 后记录 opened；
- `reducer.rs:2472-2473`：`RemoteThreadClosed` 先消费 opened；
- `reducer.rs:2915-2932`：
  - `Error("OpenRemoteThread")` 仍直接 `consume_accepted_remote_open`；
  - `Error("RemoteThreadStream")` 先 `consume_opened_remote_stream`，返回 true（已有 opened 流）则**不**碰 accepted；返回 false（打开前失败）才 `consume_accepted_remote_open`；
- `store/mod.rs:1858-1875` `clear_remote_opens_for_hosts` 同时清 `accepted_remote_open_order` 与 `opened_unclosed_streams`；`reducer.rs:3681-3685` 在权威快照对账时把 `opened_unclosed_streams` 的失效主机键并入清理主机集合。

静态推演：

| 场景 | 推演结果 |
| --- | --- |
| `U1/U2 accepted(2) → Opened(U1)(accepted 1, opened 1) → Error(RemoteThreadStream)(opened 0, accepted 保持 1) → 切 NewThread → Opened(U2)(accepted 0, from_known=true)` | 通过；X 保持未决、Y(v2) 受 `tainted_at_creation` 保护、无虚假 `record_draft_saved`。新测试 `mod.rs:16877-17189`（Part 4）覆盖。 |
| 已有活动流 `U0`（Opened 后 opened=1）→ `U1/U2 accepted(2)` → 旧流 `Error(RemoteThreadStream)`（opened 1→0，accepted 保持 2）→ 切 NewThread → `Opened(U1)`（accepted 2→1, opened 1）、`Opened(U2)`（accepted 1→0, opened 2） | 通过；两笔 accepted 均被保留并正确消费。新测试 `mod.rs:17190-17329`（Part 5）覆盖。 |
| 首包即 `Error("RemoteThreadStream")`（opened=0） | 通过；仍按 2→1 消费 accepted，R7 的 `first_reply_kind=2` 测试（`mod.rs:16367` 循环）继续成立。 |

补充核查：

- `RemoteThreadClosed` 不触碰 accepted，只减 opened，符合 R7 “换流不必有终态回包”。
- Core 只在 `remote_views.close_active_view()` 返回 Some 时发 `RemoteThreadClosed`（`crates/core/src/command/remote_views.rs:925-933`），因此 Closed 必对应一次真实 Opened；`Opened` 过滤由 `active_gen` 保证（`remote_views.rs:945-947`），`Closed` 后旧 generation 的 post-open Error 会被 `active_gen` 过滤（`remote_views.rs:1039-1051`），正常顺序下不会出现“Closed 先减 opened，随后同流 Error 再误扣 accepted”。
- `clear_remote_opens_for_hosts` 与 `reconcile_authoritative_paired_peers` 已覆盖 opened 映射，不会在主机失效后残留。

### 2.2 【P1】`MAX_ACCEPTED_REMOTE_OPEN_KEYS = 512` 全局淘汰会误删待决 accepted 键

**证据：**

- 常量：`store/mod.rs:582` `MAX_ACCEPTED_REMOTE_OPEN_KEYS = 512`。
- 淘汰实现：`store/mod.rs:1704-1754` `insert_accepted_remote_open_bounded`：
  - `active_key`（`:1705-1710`）仅来自 `model.active_remote_thread`；
  - `selected_key`（`:1711-1721`）仅来自 `latest_selection` 的 `Thread { host_id: Some(h), thread_id, .. }`；
  - 淘汰条件（`:1732-1741`）只排除 `active_key` 与 `selected_key`，按 `accepted_remote_open_order` 取最老键；
  - 兜底 `.or_else(|| order.iter().position(|k| accepted.contains_key(k)))`（`:1742`）甚至在无候选时允许淘汰受保护键；
  - 淘汰后 `sync_in_flight_remote_open_key(&old_key)`（`:1750-1752`）会在该键没有 backpressured / pending_effect 时把它从 `in_flight_remote_opens` 移除（`store/mod.rs:1670-1680`）。

**反例顺序：**

1. 长会话中累计 512 个不同的 accepted 键（例如 512 个不同远端线程被快速打开后静默取消/尚未回包；每个键的 accepted 计数 ≥1）。
2. 在 `(H,U)` 上已有待决 accepted 计数（R7 初态：U1、U2 两次 `SelectThread` 均被受理 → `accepted_remote_opens[(H,U)] = 2`），用户已切回 `NewThread(H,W)`（或本地线程/其他远端线程）。此时：
   - `selected_key` 为 `None`（`NewThread` 不是 `Thread { host_id: Some }`）或指向其他键；
   - `active_key` 为 `None` 或旧视图键；
   - `(H,U)` 不在任何保护集合中。
3. 用户再受理任意一个新的远端 `OpenRemoteThread`（新键）触发 `insert_accepted_remote_open_bounded`；当 `accepted.len() >= 512` 时，最老的非保护键 `(H,U)` 被淘汰：`accepted_remote_opens[(H,U)]` 整体删除，`accepted_remote_open_order` 移除，`in_flight_remote_opens` 若仅有 accepted 支撑也同步移除。
4. 之后 `Opened(U2)`（或 U1）迟到：`reducer.rs:1977` 的 `consume_accepted_remote_open` 返回 `false`（accepted=0、pending=0）；`explicitly_selected_remote=false` → `from_known_open=false`。若未决 X 仍在 `unresolved_expired_remote_creates`，进入 `reducer.rs:2149-2180` 兜底分支弹掉 X 并记录 U 已对账；后续提交 `Y(v2)` 时 `dispatch.rs:3151-3158` 得到 `tainted_at_creation=false`，迟到 X 经 `reducer.rs:2194-2220,2267-2284` 窃取 Y 槽、清 v2 并产生虚假 `record_draft_saved`——与 R7 原始 P1 完全同链。
5. 另一条独立影响：被淘汰键从 `in_flight_remote_opens` 消失后，`dispatch.rs:3142` 的 `preexisting_remote_thread_ids` 快照不再包含该键；若其 `Opened` 随后到达且存在同主机/共享工作区的新建 `Y`，该旧线程可能被 `reducer.rs:2194-2220` 误判为 Y 的结果而直接抢占（无需未决 X），清空 v2 并虚假确认保存。

**对任务书追问的直接回答**：淘汰保护了“当前活跃视图键”和“当前选中远端线程键”，但**会误删待决相关键**：

- 已受理但回包未到、用户已切走（`latest_selection` 为 `NewThread`/本地/其他远端键）的键；
- 同时存在 `backpressured_remote_opens` 或 `pending_effect_remote_opens` 同键条目的 accepted 键（这些 map 不在保护条件内）；
- 同时存在 `opened_unclosed_streams` 同键条目的 accepted 键（同样不在保护条件内）。

**建议的最小修复方向：**

- 至少把保护集合扩展为：`active_key` ∪ `selected_key` ∪ `backpressured_remote_opens` 键 ∪ `pending_effect_remote_opens` 键 ∪ `opened_unclosed_streams` 键；
- 更关键的是：**淘汰不能静默降级为 `from_known_open=false`**。建议增加一个有界的 `evicted_remote_open_keys` 环形集合（可复用 `ReconciledExpiredRemoteIdRing` 风格，容量如 512），淘汰时把 key 放入该环；`RemoteThreadOpened` 的 `from_known_open` 计算与 `handle_submit_draft` 的 `preexisting_remote_thread_ids` 快照都把环内键视为已知/已存在（保守抑制弹 X 与创建抢占），即使其 accepted 计数已被淘汰；
- 兜底 `.or_else(...)` 不应淘汰 `active_key`/`selected_key`；在 order 与 accepted 失同步时宁可突破上限或保守处理，也不应误删受保护键（可记 P2 硬化）。
- 补回归测试：填满 512 键并放入一个“已受理未回包、已切走”的键 U，再插入新键触发淘汰；断言 U 的迟到 `Opened` 不弹未决 X、不抢占 pending create、不产生虚假 `record_draft_saved`，且 `in_flight_remote_opens`/preexisting 语义保持保守。

### 2.3 【P2】`opened_unclosed_streams` 镜像在事件丢失/恢复丢弃下可能误扣 accepted

- `opened_unclosed_streams` 只在 reducer 的 `RemoteThreadOpened` 中递增（`reducer.rs:1981`）；但 `pump.rs:926-938` 会在恢复分类为 `DropStale` / `DropAmbiguousAndRefetch` 时**在 `reduce` 之前**丢弃 `RemoteThreadOpened`；`SubscriberFrame::Lagged` 也会丢失 `Opened` 帧。`RemoteThreadClosed` 与 `Error` 则总是 `Accept`（`recovery.rs:964` 的 `_ => Accept`）。
- Core 存在**无 NSH accepted token 的远端打开**：`CreateRemoteThread` 成功后的 `WorkerAsyncResult::RemoteThreadCreated` 直接调用 `dispatch_open_remote_thread`（`crates/core/src/command/driver.rs:622-641`；命令路径 `crates/core/src/command/dispatch.rs:2395`），不经过 NSH `OpenRemoteThread` 记账。其 `RemoteThreadOpened` 到达 NSH 时 `was_accepted_open=false`，但仍会 `record_opened_remote_stream`（正确）。
- 若该无 token 流的 `RemoteThreadOpened` 被 Lagged 丢失或被恢复期 `DropStale` 丢弃，则 `opened_unclosed_streams` 保持 0；之后该流 post-open 的 `Error("RemoteThreadStream(H/U)")` 会被误判为“打开前失败”，进而消费同键另一笔 accepted token（例如超时 `finish_expired_pending_create_verification` 清掉 pending create 后用户重新打开 U 产生的 token）。随后该用户打开的 `Opened(U)` 因 accepted 被扣而 `from_known_open=false`，在已切走选择时可重演误弹 X。
- 另外，`opened_unclosed_streams` 没有全局键数上界；若 `RemoteThreadClosed` 帧因 Lagged 丢失，键会长期保留（过计数方向，通常只造成保守残留，但长会话可无界增长）。

建议：在 Lagged/恢复开始或 `RemoteThreadOpened` 被 `DropStale`/`DropAmbiguousAndRefetch` 时记录“opened 镜像不确定”标记；或采取更保守策略——`RemoteThreadStream` 错误在镜像不确定时不消费 accepted token（只减 opened，必要时保留残留）。补一条“Lagged/恢复丢弃无 token 的 creation-result Opened → 用户受理 U → 旧流 Error → Opened(U)”的回归测试。

### 2.4 【P2】单键上限 1024 饱和仍破坏精确计数

`store/mod.rs:1740`（accepted）、`:1785`（backpressured）、`:1846`（opened）仍使用 `saturating_add(1).min(MAX_REMOTE_OPEN_COUNT_PER_KEY)`（`MAX_REMOTE_OPEN_COUNT_PER_KEY = 1024`，`store/mod.rs:578`）。同一键受理/打开超过 1024 次且无终态时计数被截断，后续终态消耗会提前归零，理论上可重新出现少计/误弹。属极端压测边界 P2；Round 2 未处理，可保留为已知边界说明或改为超限时记入“uncertain”保守集合。

### 2.5 【P2】测试覆盖缺口（R2-03）

- `mod.rs:17494-17513` 的全局上限测试只断言 `accepted_remote_opens.len() <= 512` 且当前 active/selected 键 `rem-cancel-z` 仍在，**未覆盖**：
  - 已受理未回包、已切走（非 active/非 selected）键在淘汰后的保守行为；
  - 同时带 `backpressured_remote_opens` / `pending_effect_remote_opens` / `opened_unclosed_streams` 的同键保护；
  - 淘汰键从 `in_flight_remote_opens` 移除后对 `preexisting_remote_thread_ids` 快照的影响；
  - selected 与 active 不同键时 selected 的保护。
- `mod.rs:17190-17329` 的“已有活动流 U0”变体使用的是**经过 `SelectThread` 受理的 U0**（其 token 在 Opened 时已消费），未覆盖无 token 的 `CreateRemoteThread` 结果流，也未覆盖 `RemoteThreadOpened` 被 Lagged/恢复期丢弃的场景。

---

## 3. R2-04 P2-1 核验（空页精确边界游标）

### 3.1 代码与行为（通过）

- Older 空页：`reducer.rs:3287-3294`：

```rust
if page.items.is_empty() {
    return match matched_req {
        Some(req) => {
            req.cursor_seq == cur_earliest && page.earliest_seq.is_none_or(|e| e < cur_earliest)
        }
        None => page.earliest_seq.is_some_and(|e| e < cur_earliest),
    };
}
```

- Newer 空页：`reducer.rs:3336-3343` 对称，要求 `req.cursor_seq == cur_latest` 且 `page.latest_seq.is_none_or(|l| l > cur_latest)`；unsolicited（`None`）要求 `page.latest_seq.is_some_and(|l| l > cur_latest)`。

核对结果：

| 用例 | 结果 |
| --- | --- |
| 错位空页 `before=30`（窗口 `earliest=42`，`earliest_seq=None`） | `30 != 42` → 拒绝；不修改 `has_older_history`，`older_in_flight` 正常释放 |
| 错位空页 `after=100`（窗口 `latest=89`，`latest_seq=None`） | `100 != 89` → 拒绝；不修改 `has_newer_history`，`newer_in_flight` 正常释放 |
| 精确边界空页 `before=42`（`earliest_seq=None`） | `42 == 42` 且 `None.is_none_or(...)` 为真 → 放行；`apply_older_transcript_page` 将 `has_older_history` 置为 `page.has_more=false` |
| 精确边界空页 `after=89`（`latest_seq=None`） | `89 == 89` → 放行；`has_newer_history` 置 false |
| 无在途请求的 unsolicited 空页（`earliest_seq/latest_seq=None`） | `None` 分支要求 `is_some_and` → 拒绝，不污染历史标志 |
| 纯重复 Newer 页 `81..=89`（`latest_seq=89`，`has_newer=false`） | 非空纯重复分支要求 `page.latest_seq > cur_latest`（`89 > 89` false）→ 拒绝；`has_newer_history` 保持 true |

- 新测试 `mod.rs:17790-17824`（纯重复 Newer）与 `mod.rs:17825-17984`（unsolicited / 错位 / 精确边界空页）均断言上述结果；S 报告 100 通过。
- `matches_older`/`matches_newer` 在空页 `latest_seq/earliest_seq=None` 时仍会取走 in-flight 请求，守卫拒绝后槽位已释放，不会卡死单飞队列。
- 既有 `r2_04_consumer_isolated` 夹具（`mod.rs:3843` 设置 `earliest_loaded_seq=Some(20)`）与 `r7_r2_04` 负例/合法重叠用例继续成立。

### 3.2 次要观察（P2，不阻断）

- 对 `matched_req=None` 的 unsolicited 空页，若 `page.earliest_seq=Some(e<cur_earliest)` 仍会放行并更新元数据；Core `build_transcript_page` 对空 items 固定返回 `earliest_seq=None`（`crates/core/src/store/mod.rs:4107-4132`），因此实际不可达，但测试未覆盖（可忽略）。
- `LoadTranscriptUntilSeq` 若返回空页且 `cursor_seq` 不等于当前 earliest/latest，会被精确边界条件拒绝（不再更新元数据）。由于无新增项，仅影响 `has_*_history` 的一次更新，属可接受保守行为；当前测试未覆盖 UntilSeq 空页，可补一条说明性用例。

---

## 4. R2-06 P2-1 / P2-2 / P2-3 / P2-4 核验

### 4.1 P2-1：仅清理失效 `closed_stack` 项时置 dirty（通过）

- `store/mod.rs:1887-1912` 新增 `reopen_closed_session_tab_authoritative_with_change() -> (Option<String>, bool)`：
  - 循环 pop 失效远端候选时置 `purged_invalid = true`；
  - 空栈返回 `(None, purged_invalid)`；
  - 合法候选 `open_and_activate_session_tab` 失败（64-cap）返回 `(None, purged_invalid)`，不 pop 合法候选；
  - 恢复成功返回 `(Some(candidate), true)`。
- 旧 `reopen_closed_session_tab_authoritative()` 保留为 `.0` 包装（`store/mod.rs:1910-1912`）。
- `dispatch.rs:2687-2695` `ReopenClosedTab` 使用新方法：`restored Some` 时派发选择；`changed` 为真时置 `dirty.session_tabs = true`。
- 新测试 `mod.rs:18590-18593` 断言仅清理失效项后 `session_tabs_rev` 递增。通过。

### 4.2 P2-2：远端 `SelectThread` 选前校验（通过）

- `dispatch.rs:2171-2177` 在 `UiIntent::SelectThread` 的 `host_id: Some` 分支最前面检查 `ui.is_remote_host_valid_for_open(host_id)`，失效则直接 `return`，发生在 `check_pending_thread_create_timeout`、`flush_all_dirty_drafts`、`latest_selection` 写入、`invalidate_page_consumer_and_pump`、`notify_recovery_target` 之前。
- `is_remote_host_valid_for_open`（`store/mod.rs:1647-1655`）在 `!paired_peers_authoritative` 时返回 true，保留启动未知期兼容。
- `dispatch.rs:3966-3968`（`switch_to_session_tab_key`）与 `dispatch.rs:4013-4015`（`dispatch_select_for_tab_key`）也增加同样的选前校验，防止失效远端标签激活/改选。
- 新测试 `mod.rs:18684-18690` 断言权威态失效 `SelectThread(peer-h)` 不覆盖 `latest_selection`（保持本地 `thr-keep`），且 `sent` 为空、`pending_backpressure` 为空、accepted/in_flight 无该键。
- 次要观察（P2）：选前校验放在 `check_pending_thread_create_timeout` 之前，用户点击失效主机时不会顺带推进 pending create 的超时状态（依赖定时器或其他交互），属极小行为差异；测试未显式断言恢复目标未被修改（代码在 `notify_recovery_target` 之前 return，静态成立）及非权威态 `handle_intent SelectThread` 的兼容放行（`is_remote_host_valid_for_open` 静态成立）。

### 4.3 P2-3：`revoked_hosts` 并集事件 `host_id`（通过）

- `reducer.rs:1662-1675` 解构 `host_id, revoked, peers`；先由 `peers.iter().filter(|p| p.revoked)` 收集，再在 `revoked == true` 且未包含时 `revoked_hosts.push(host_id)`。
- 后续 `clear_remote_opens_for_hosts(&revoked_hosts)`（`reducer.rs:1769`）、`remove_remote_hosts_from_session_tabs_authoritative(&revoked_hosts)`（`:1770`）、`converge_active_target_after_removal(..., &revoked_hosts, ...)`（`:1778`）全部使用并集后的列表；`revoked == false` 不强制加入。
- 新测试 Part D（`mod.rs:18952-18982`）用 `PairedPeerRevocationUpdated { host_id: "peer-part", revoked: true, peers: [] }` 断言 `tabs`、`closed_stack`、`accepted_remote_opens`、`in_flight_remote_opens` 均清空。通过。
- 次要观察：`revoked == false` 且 `peers` 为部分/空列表时，`model.set_paired_peers(peers)` 会以该列表覆盖模型配对表（Core 当前始终发送 `list_paired_peers(true)` 全表，`crates/core/src/command/dispatch.rs:2258-2273`，生产无问题）；若未来存在部分列表事件需另处理。

### 4.4 P2-4：测试覆盖（通过）

- `mod.rs:18858-18950` Part D 1：`closed_stack = [remote:peer-ok:rem-ok, local:thr-l2, remote:peer-dead:rem-bad]`，第一次 `ReopenClosedTab` 跳过栈顶 `peer-dead/rem-bad` 恢复底层 `local:thr-l2`；第二次恢复合法远端 `remote:peer-ok:rem-ok`，断言 `OpenRemoteThread(peer-ok, rem-ok)` 发送 1 次、`peer-dead` 发送 0 次。覆盖“失效项在栈顶、其下有合法本地与合法远端项”的跳过恢复与合法远端撤销正例。
- Part D 2（`mod.rs:18929-18950`）：填满 `MAX_SESSION_TABS` 后 push 合法 `local:thr-cap-keep`，`ReopenClosedTab` 失败但 `closed_stack.last()` 仍为该合法候选，覆盖 64 上限不误删。
- Part C（`mod.rs:18824-18829`）：新增断言 `effects` 不含 `DispatchCommand(OpenRemoteThread)`，覆盖 B 在途保留时零重发。
- Part B（`mod.rs:18684` 起）：覆盖 P2-2 的选前校验。

---

## 5. R2-05 回归检查

Round 2 未修改 R2-05 相关生产逻辑与测试（`dispatch.rs` 的 `is_ordinary_navigation_command_valid` / `prune_invalid_navigation_backpressure` / `retry_backpressured_with` 保持 Round 1 状态）。静态复核：

- `SelectThread`（`target_local_seq=None`）与 `SelectThreadAtSeq`（`Some(seq)`）仍精确区分（`dispatch.rs:202-249`）；
- 所有 `latest_selection` 更新点仍经 `notify_recovery_target` 或显式 `prune_invalid_navigation_backpressure`；
- 写命令 FIFO 与三态测试（`mod.rs:17985-18354`）保持，S 报告 100 通过。
- Round 1 已记录的 P2（`DispatchCore(SelectThreadAtSeq)` 在 `latest_selection=None` 时收紧为失效）本轮未变更，仍作为 Stage 2 接入注意事项保留。

---

## 6. 逐项裁定汇总

| 编号 | 级别 | 裁定 | 证据 |
| --- | --- | --- | --- |
| R2-03 原 P1 三场景 | — | **已修复（正常事件顺序）**：`opened_unclosed_streams` 区分 post-open 流错误与 pre-open 失败 | `store/mod.rs:1164-1167,1842-1855`；`reducer.rs:1980-1981,2472-2473,2915-2932`；测试 `mod.rs:16877-17329` |
| R2-03 新 P1 | P1 | **阻断**：`MAX_ACCEPTED_REMOTE_OPEN_KEYS=512` 淘汰仅保护 active/selected，会淘汰已受理未回包且已切走的待决键（及 backpressured/pending_effect/opened 关联键），并移出 `in_flight_remote_opens`，在满载时可重演误弹 X / 创建抢占 / 虚假 `DraftSaved` | `store/mod.rs:582,1670-1680,1704-1754`；`dispatch.rs:3142,3151-3158`；`reducer.rs:1977-1981,2149-2180,2194-2220,2267-2284`；测试缺口 `mod.rs:17494-17513` |
| R2-03 P2-1 | P2 | `opened_unclosed_streams` 镜像在 Lagged / 恢复期 DropStale 丢失 `RemoteThreadOpened`（尤其无 token 的 `CreateRemoteThread` 结果流）时，post-open `RemoteThreadStream` Error 可误扣 accepted token；`RemoteThreadClosed` 总是 Accept，可能造成 opened 计数偏移 | `pump.rs:926-938`；`recovery.rs:964`；`reducer.rs:1981,2920-2931`；`crates/core/src/command/driver.rs:622-641`；`crates/core/src/command/dispatch.rs:2395` |
| R2-03 P2-2 | P2 | 单键 1024 饱和仍会破坏精确计数（accepted/backpressured/opened 三处） | `store/mod.rs:578,1740,1785,1846` |
| R2-03 P2-3 | P2 | `opened_unclosed_streams` 无全局键数上界；Lagged 丢 Closed 时键可长期残留 | `store/mod.rs:1164-1167,1842-1855` |
| R2-03 P2-4 | P2 | 全局上限测试未覆盖待决非选中键、selected≠active、bp/pending/opened 同键保护、preexisting 快照影响；已有流变体未覆盖无 token creation 流与 Opened 丢失 | `mod.rs:17190-17329,17494-17513` |
| R2-04 P2-1 | — | **已修复**：错位空页（`before=30`/`after=100`）拒收且不污染历史标志；精确边界空页（`before=42`/`after=89`）正常清标志；纯重复 Newer 页拒收 | `reducer.rs:3287-3294,3336-3343`；测试 `mod.rs:17790-17984` |
| R2-06 P2-1 | — | **已修复**：仅清理失效 `closed_stack` 项也返回 changed 并置 `dirty.session_tabs` | `store/mod.rs:1887-1912`；`dispatch.rs:2687-2695`；测试 `mod.rs:18590-18593` |
| R2-06 P2-2 | — | **已修复**：远端 `SelectThread` 选前校验，保留 `!paired_peers_authoritative` 兼容，不污染 `latest_selection`/恢复目标 | `dispatch.rs:2171-2177,3966-3968,4013-4015`；`store/mod.rs:1647-1655`；测试 `mod.rs:18684-18690` |
| R2-06 P2-3 | — | **已修复**：`revoked == true` 时并集事件 `host_id` | `reducer.rs:1662-1675`；测试 `mod.rs:18952-18982` |
| R2-06 P2-4 | — | **已修复**：失效栈顶跳过恢复底层合法本地/远端项、64-cap 不误删、合法远端撤销正例、Part C 零 `DispatchCommand(OpenRemoteThread)` 断言 | `mod.rs:18824-18829,18858-18982` |
| R2-05 | — | 无回归；Round 1 P2（`DispatchCore(SelectThreadAtSeq)` 收紧）仍保留为接入注意项 | `dispatch.rs:202-249,254-280,1130-1166`；测试 `mod.rs:17985-18354` |

---

## 7. 复审最小条件

1. **必须修复 P1（R2-03 全局上限淘汰）**：
   - 扩展淘汰保护集合至 `active_key`、`selected_key`、`backpressured_remote_opens`、`pending_effect_remote_opens`、`opened_unclosed_streams` 同键条目；
   - 对仍可能被淘汰的 accepted 键，使用有界“已淘汰键”保守环（`evicted_remote_open_keys`）：淘汰时入环；`RemoteThreadOpened` 对环内键按 `from_known_open=true` 保守处理（不弹未决 X、不抢占创建）；`handle_submit_draft` 的 `preexisting_remote_thread_ids` 快照包含环内键；环有界（如 512/1024）并随主机失效清理；
   - 兜底 `.or_else(...)` 不应淘汰 `active_key`/`selected_key`；
   - 补回归测试：512 键满载 + 一个“已受理未回包、已切走”键 U + 新键插入触发淘汰 → 断言 U 的迟到 `Opened` 不弹未决 X、不抢占 pending create、不产生虚假 `record_draft_saved`、`in_flight_remote_opens`/preexisting 语义保守正确。
2. **建议同时收口 P2**：
   - `opened_unclosed_streams` 在 Lagged / 恢复期 `RemoteThreadOpened` 被 DropStale/DropAmbiguousAndRefetch 时标记不确定，或对 `RemoteThreadStream` 错误采取保守不扣 accepted 策略，并补“无 token creation 结果流 + Opened 丢失”回归；
   - 为 `opened_unclosed_streams` 增加全局键数上界/随恢复清理；
   - 明确单键 1024 饱和的超限保守语义（记入 uncertain 或测试说明）。
3. 修复后由 S 重新串行执行任务书 §2 的编译/格式/测试命令并回报新 SHA 与结果。

---

## 8. 只读边界声明

本轮仅读取了增量 diff、全量 diff、worktree 源码及 Core `remote_views` / `driver` / `dispatch` 相关代码，仅执行了 `git` 只读查询与文本检索；未修改任何业务源码，未运行 `cargo` / `rustc` / 测试。唯一写入为本报告 `D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205h\REVIEW_R2.md`。
