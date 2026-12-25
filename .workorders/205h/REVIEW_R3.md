# R-205h 独立对抗性代码审查报告（Round 3 增量复审）

Verdict: request_changes

- 工单：`205h`（F-Stage1 Round 7 四组根因不变量闭合，Round 3 增量复审）
- Worktree：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__205h-stage1-r7-closure`
- 分支：`wo/205h-stage1-r7-closure`
- 基线：`c18b4769d981dfbff3f93b71c8ff8f36f8548111`
- 上一轮被审提交：`661cc8882eb4b5b56a4aa037c1ba8716d354cf6b`
- 本轮被审提交：`a7b378e41547f35dd0efe02c60cb981d101fbea9`（父提交 `661cc88`）
- 审查方式：**只读静态核查**。未修改任何业务源码，未运行 `cargo` / `rustc`。编译/测试事实沿用 S 提供的串行验证结果（`cargo check` 0 告警、5 次 `cargo test` 均 `100 passed; 0 failed`），本轮独立核查了增量 diff、worktree 源码与 Core/pump/recovery 相关路径。

---

## 0. 结论摘要

| 级别 | 数量 | 结论 |
| --- | --- | --- |
| P0 | 0 | 未发现编译阻断、越界修改或越权访问 |
| P1 | 1 | **前向序列 gap 恢复路径未置位 `remote_stream_mirror_uncertain`**：`pump.rs:497-520` 的 `SeqCheck::AcceptedWithGap` 分支会启动恢复，但不像 `SubscriberFrame::Lagged`（`pump.rs:456`）那样标记镜像不确定；gap 中丢失的 `RemoteThreadOpened`（尤其无 accepted token 的 Core `CreateRemoteThread` 结果流）可让后续 post-open `Error("RemoteThreadStream")` 误扣 accepted token，重演 R2-03 的 X 误弹 / Y(v2) 失保护链 |
| P2 | 5 | `maybe_reset_remote_stream_mirror_uncertain` 重置条件遗漏 backpressured/pending_effect/uncertain/evicted 且存在“残留 accepted 导致永不重置”的锁存；`protected_hosts` 保护整台主机可使 accepted map 超过 512 无界增长；`evicted_remote_open_keys` / `uncertain_opened_streams` 512 环溢出后丢失保守保护；`consume_opened_remote_stream` 短路会残留 per-key uncertain 标记；`first_reply_kind=2` 测试改为非 Lagged 路径（post-Lagged 首包 Error 语义已变为保守不扣）与测试缺口 |

**Verdict 说明**：Round 2 的 P1（512 键淘汰误删待决键）与主要 P2 已按报告修复：保护集合完整、无强删受保护键兜底、淘汰键进入 `evicted_remote_open_keys` 并在 `RemoteThreadOpened` / `handle_submit_draft` / `reconcile` / 主机清理中闭环；`opened_unclosed_streams` 全局上限、`uncertain_opened_streams`、`remote_stream_mirror_uncertain` 与 `DropStale`/`DropAmbiguousAndRefetch`/`Lagged` 守卫均已落地，新增 Part 7/Part 8 测试覆盖了要求场景。但镜像不确定性守卫遗漏了 `SeqCheck::AcceptedWithGap` 这一受支持的前向 gap 丢失路径（以及 `request_unconfirmed_read_resync` 恢复入口），同一条数据损失链仍可在该路径下复现，因此本轮仍判 `request_changes`。

---

## 1. 白名单与验证范围

- `git diff --name-status c18b4769..a7b378e4` 严格为 5 个文件：`crates/app-nsh/src/bridge/{dispatch,mod,pump,reducer}.rs`、`crates/app-nsh/src/store/mod.rs`，5 文件之外 0 改动。
- `mod.rs:51-52` 为 `#[cfg(test)] mod tests {`；全量 diff 的 hunk 起始行为 3840、15839、16326，全部大于 52；`mod.rs` 全量 diff 无删除行（基线 `c18b4769` 尚无新增测试文本）。
- 桥接测试 `#[test]` 数量保持 50（Round 3 在既有 `r7_r2_03` 内追加 Part 7/8，未新增/删除测试函数）；全应用测试总数按 S 报告仍为 100 passed。
- Round 3 增量仅修改 `dispatch.rs`、`mod.rs`、`pump.rs`、`reducer.rs`、`store/mod.rs` 五个文件（`pump.rs` 自 Round 1 后再次改动）。

---

## 2. 核验项 1：`insert_accepted_remote_open_bounded` 保护集合与兜底移除（通过）

`store/mod.rs:1789-1865`：

- `active_key`：`model.active_remote_thread`（`:1790-1795`）；
- `selected_key`：`latest_selection` 的远端 `Thread { host_id: Some, thread_id }`（`:1796-1807`）；
- `protected_hosts`（`:1808-1818`）：
  - `pending_thread_create.host_id`（活跃/待核验远端创建主机）；
  - `unresolved_expired_remote_creates` 中队列非空的主机；
- 淘汰条件（`:1835-1843`）同时排除：
  - `active_key` / `selected_key`；
  - `backpressured_remote_opens` 同键（`:1839`）；
  - `pending_effect_remote_opens` 同键（`:1840`）；
  - `opened_unclosed_streams` 同键（`:1841`）；
  - `protected_hosts` 主机键（`:1842`）。
- **强删受保护键的兜底 `.or_else(...)` 已彻底移除**：`let Some(pos) = evict_pos else { break; };`（`:1844-1846`）；若全部键受保护则允许暂时超过 512（`:1833-1834` 注释与测试 Part 7(d) `mod.rs:17727-17747` 断言 517 键保留）。
- 非保护键淘汰后写入 `evicted_remote_open_keys`（`:1858-1862`，容量 `MAX_REMOTE_STREAM_AUX_KEYS=512`，`store/mod.rs:586`），并 `sync_in_flight_remote_open_key`。

结论：核验项 1 通过。注意 `protected_hosts` 保护整台主机意味着受保护主机上的 accepted 键不会被淘汰，长期存在未决 X 时该主机 accepted map 可超过 512 增长（见 §5 P2-2）。

---

## 3. 核验项 2：`evicted_remote_open_keys` 保守环闭环（通过）

- 结构：`BoundedRemoteKeyRing`（`store/mod.rs:592-641`）以 `VecDeque + HashSet` 维护有界 FIFO；`insert` 在达到 `max_len` 时淘汰最旧项，`remove`/`retain_hosts` 同步清理 set 与 order。
- 写入：`insert_accepted_remote_open_bounded` 淘汰循环把 `old_key` 插入环（`store/mod.rs:1858-1862`），容量 512（`:586`）。
- 主机清理：`clear_remote_opens_for_hosts` 对 `evicted_remote_open_keys` 调 `retain_hosts`（`store/mod.rs:2095-2098`）；`PairedPeerRemoved` / `PairedPeerRevocationUpdated` / `reconcile` 均走该函数。
- 权威快照扫描：`reconcile_authoritative_paired_peers` 遍历 `evicted_remote_open_keys` 与 `uncertain_opened_streams` 的 key，把不在 `paired_peers`（或 revoked）中的主机并入 `hosts`（`reducer.rs:3693-3702`），从而清标签、清计数、清环。
- `RemoteThreadOpened` 读取：`reducer.rs:1980-1989`：
  - `was_evicted_open = ui.is_evicted_remote_open(&host_id, &tid)`；
  - `from_known_open = explicitly_selected_remote || was_accepted_open || was_evicted_open`。
- `handle_submit_draft` 读取：`dispatch.rs:3156-3160` 在构建 `preexisting_remote_thread_ids` 时把 `evicted_remote_open_keys` 中同 host 的 `tid` 全部加入，防止迟到 `Opened` 抢占新建槽或触发虚假 `record_draft_saved`。
- 测试 Part 7（`mod.rs:17529-17748`）验证：
  - 512 键满载时 `k_active`、`k_selected`（与 active 不同）、`k_bp`、`k_pend_eff`、`k_opened`、`k_unres_host` 全部保留，未保护的 `k_u` 被淘汰入环（`mod.rs:17597-17612`）；
  - 切 `NewThread(host, sw)` 后迟到 `Opened(U)` 不弹未决 X、不标记 reconciled（`mod.rs:17614-17646`）；
  - 无未决 X 时提交 Y(v2)，`preexisting_remote_thread_ids` 包含被淘汰键 `rem-evicted-u`，迟到 `Opened(U)` 不抢占 Y、不丢 v2/脏标记、无虚假确认（`mod.rs:17648-17700`）；
  - 全部 512+ 键受保护时上限被临时突破而非强删（`mod.rs:17727-17747`）。

结论：核验项 2 通过。

---

## 4. 核验项 3：`opened_unclosed_streams` 上限与镜像不确定性守卫

### 4.1 已实现部分（通过）

- 全局上限 512：`MAX_REMOTE_STREAM_AUX_KEYS = 512`（`store/mod.rs:586`）；`record_opened_remote_stream`（`store/mod.rs:1960-2013`）维护 `opened_unclosed_streams` 与 `opened_unclosed_stream_order`，满 512 时把最旧的非 active/非 selected 键移入 `uncertain_opened_streams`（`:2007-2012`）。
- `consume_opened_remote_stream`（`store/mod.rs:2017-2033`）归零时同步清理 order，并在消耗后调用 `maybe_reset_remote_stream_mirror_uncertain`（`:2029-2031`）。
- `uncertain_opened_streams`：
  - `record_uncertain_opened_stream`（`store/mod.rs:2038-2042`）在 `pump.rs:931-957` 的 `DropStale` / `DropAmbiguousAndRefetch` 丢弃 `RemoteThreadOpened` 时记录 key；
  - `consume_uncertain_opened_stream`（`store/mod.rs:2046-2050`）在 `RemoteThreadClosed`（`reducer.rs:2476`）与 `Error(RemoteThreadStream)`（`reducer.rs:2933`）消费。
- `remote_stream_mirror_uncertain`：
  - `SubscriberFrame::Lagged` 分支调用 `ui.mark_remote_stream_mirror_uncertain()`（`pump.rs:456`）；
  - `Error(RemoteThreadStream)` 守卫（`reducer.rs:2927-2935`）：仅当 `!consume_opened_remote_stream && !consume_uncertain_opened_stream && !remote_stream_mirror_uncertain.get()` 时才 `consume_accepted_remote_open`；
  - `maybe_reset_remote_stream_mirror_uncertain`（`store/mod.rs:2059-2082`）在 accepted/opened 清空、无远端 pending create、无 unresolved 时复位；调用点包括 `consume_accepted_remote_open`（`:1950`）、`consume_opened_remote_stream`（`:2030`）、`clear_remote_opens_for_hosts`（`:2116`）、`acknowledge_unresolved_remote_creates`（`dispatch.rs:3536`）。
- 首包即 `Error(RemoteThreadStream)` 的既有语义：
  - 在干净（非 Lagged/非 uncertain）状态下仍按 2→1 消费 accepted（`mod.rs:16437-16458` 对 `first_reply_kind == 2` 改为非 Lagged 的 `InitialStateLoaded + check_pending_thread_create_timeout` 路径，`mod.rs:16437` 起）；
  - 在 Lagged/uncertain 状态下保守不扣 accepted（防误扣），与 R2 报告建议一致。
- 测试 Part 8（`mod.rs:17749-17987`）覆盖：
  - `via_lagged=true`：Lagged 后 `remote_stream_mirror_uncertain` 为真，tokenless creation 结果流 `Opened` 丢失，用户 `SelectThread(H,U)` 后旧流 `Error(RemoteThreadStream)` 不扣 accepted，`Opened(U)` 后 X 仍未决、Y(v2) tainted（`mod.rs:17806-17987`）；
  - `via_lagged=false`：恢复期 `RemoteThreadOpened` 被 `DropStale` 记录到 `uncertain_opened_streams`，随后 `Error(RemoteThreadStream)` 不扣 accepted（`mod.rs:17765-17805` 及后续断言）。

### 4.2 【P1】前向序列 gap 恢复路径未标记镜像不确定

**证据：**

- `pump.rs:415-457`：`SubscriberFrame::Lagged` 分支在 `reset_in_flight_reads_on_lagged` 后调用 `ui.mark_remote_stream_mirror_uncertain()`（第 456 行）。
- `pump.rs:497-520`：`SeqCheck::AcceptedWithGap { .. }` 分支处理**没有显式 Lagged 的前向序列 gap**：
  - flush 前缀流（`:499-503`）；
  - 若未在恢复中，调用 `reset_in_flight_reads_on_lagged` 并 `self.recovery.begin_resync(None, ...)`（`:505-519`）；
  - **全程没有调用 `ui.mark_remote_stream_mirror_uncertain()`**，也没有任何 per-key uncertain 记录。
- `pump.rs:310-336`：`request_unconfirmed_read_resync` 在 `unconfirmed_live_channel_lag` 已置位时再次 `begin_resync`，同样未标记镜像不确定；若该 unconfirmed lag 源自 gap 恢复，则守卫保持 false。
- `recovery.rs:6-9,58` 明确将“无显式 Lagged 的前向序列跳变”作为受支持的丢帧/恢复路径（`SeqCheck::AcceptedWithGap`）。

**反例（与 Part 8 同构，仅将 Lagged 替换为前向 gap）：**

1. 事件通道出现前向 gap（seq 从 N 跳到 N+k），丢失的帧中包括一个无 accepted token 的 `RemoteThreadOpened(H, U)`（Core `CreateRemoteThread` 结果流，`crates/core/src/command/driver.rs:622-641` / `dispatch.rs:2395` 直接 `dispatch_open_remote_thread`）。`SeqCheck::AcceptedWithGap` 启动恢复，但 `remote_stream_mirror_uncertain` 保持 false，`opened_unclosed_streams` 也没有 U。
2. 该创建进入超时/待核验（`finish_expired_pending_create_verification` 或 `mark_pending_thread_create_uncertain_on_recovery` 后用户确认），用户随后对 `(H,U)` 发起 `SelectThread` 并获受理：`accepted_remote_opens[(H,U)] = 1`。
3. 旧的无 token 流在 Core 尚未处理新 open 前发出 `Error("RemoteThreadStream(H/U)")`。NSH 归约：
   - `consume_opened_remote_stream(H,U)` 返回 false（opened=0）；
   - `consume_uncertain_opened_stream(H,U)` 返回 false（DropStale 未发生，帧是在 gap 中丢失的，从未到达 pump）；
   - `remote_stream_mirror_uncertain.get()` 为 false（gap 路径未标记）；
   - 因此执行 `consume_accepted_remote_open(H,U)`，把用户新 open 的 accepted token 扣为 0（`reducer.rs:2927-2935`）。
4. 用户切回 `NewThread(H,W)`，Core 处理新 open 后发出 `Opened(U)`：`consume_accepted_remote_open` 返回 false，`explicitly_selected_remote=false` → `from_known_open=false`；若未决 X 存在，进入 `reducer.rs:2149-2180` 弹掉 X 并记录 reconciled；随后 `Y(v2)` 以 `tainted_at_creation=false` 提交，迟到 X 经 `reducer.rs:2194-2220,2267-2284` 窃取 Y 槽、清 v2 并虚假 `record_draft_saved`——与 R2-03 原始 P1 同链。

**说明**：Part 8 的 `via_lagged=false` 分支测试的是 `DropStale`（`RemoteThreadOpened` 到达 pump 后按恢复分类丢弃并记录 `uncertain_opened_streams`）；前向 gap 中丢失的帧根本不会到达 pump，因此既无 per-key uncertain 也无全局标记，是该守卫的明确漏口。

**最小修复方向：**

- 在 `pump.rs:497-520` 的 `SeqCheck::AcceptedWithGap` 分支中调用 `ui.mark_remote_stream_mirror_uncertain()`（建议放在分支入口/无论 `is_recovering()` 与否都标记，因为 gap 本身即代表帧丢失）；
- 在 `request_unconfirmed_read_resync`（`pump.rs:310-336`）启动恢复时也调用同一标记（防御 gap 恢复中止后再次进入恢复的路径）；
- 补回归测试：用 `SequencedEvent` 构造前向 seq 跳变触发 `AcceptedWithGap`，重复 Part 8 场景，断言 `remote_stream_mirror_uncertain` 为真且 `Error(RemoteThreadStream)` 不扣 accepted、X 未决、Y(v2) tainted。

---

## 5. 核验项 4 与其余 P2 观察

### 5.1 【P2】`maybe_reset_remote_stream_mirror_uncertain` 重置条件不完整且存在锁存

`store/mod.rs:2059-2082`：

```rust
if self.accepted_remote_opens.borrow().is_empty()
    && self.opened_unclosed_streams.borrow().is_empty()
    && no_pending_remote_create
    && no_unresolved
{
    self.remote_stream_mirror_uncertain.set(false);
}
```

- **未检查** `backpressured_remote_opens`、`pending_effect_remote_opens`、`uncertain_opened_streams`、`evicted_remote_open_keys`。当这些 map 非空但 accepted/opened 暂时为空时（例如 `acknowledge_unresolved_remote_creates` 在 `dispatch.rs:3536` 无条件调用 `maybe_reset`，或 `clear_remote_opens_for_hosts` 清理另一主机后），全局 uncertain 可被提前复位；随后 backpressured 重试成功变为 accepted，若此前 Lagged/gap 丢失的 tokenless 流随后 Error，即可误扣。
- **锁存效应**：Lagged 后 `remote_stream_mirror_uncertain=true`；若出现一次首包 `Error(RemoteThreadStream)`（pre-open 失败），守卫不消费 accepted，残留 accepted 无法清空；`maybe_reset` 要求 accepted 为空，因此全局 uncertain **永久保持 true**（除非主机移除/撤权或未来某次 Opened/Error 把残留消耗掉）。此后所有 pre-open `RemoteThreadStream` 失败都不再消费 accepted，残留累积（受 512 上限/主机保护影响），且 `in_flight_remote_opens` 长期保留这些键。
- `consume_accepted_remote_open`（`store/mod.rs:1950`）在 `record_opened_remote_stream` 之前调用 `maybe_reset`（reducer `RemoteThreadOpened` 先 consume 后 record），因此复位判断时 `opened_unclosed_streams` 尚未包含刚到达的 Opened；在无其他 tracked 项时会提前复位全局 uncertain（随后才记录 opened）。对 tokenless 丢失流场景，这也会缩短不确定保护窗口。

### 5.2 【P2】`protected_hosts` 保护整台主机可令 accepted map 超过 512 无界增长

`store/mod.rs:1808-1818,1835-1846`：只要某主机存在 `pending_thread_create` 或非空 `unresolved_expired_remote_creates`，该主机上**所有** accepted 键均受保护、不参与淘汰；若无其他可淘汰键，`while` 循环直接 `break` 并继续插入。测试 Part 7(d)（`mod.rs:17727-17747`）明确断言 517 键保留。若用户长期不确认未决 X（或 pending create 停留在待核验），同时在该主机上不断打开不同远端线程并被静默取消，`accepted_remote_opens` 可无界增长，`MAX_ACCEPTED_REMOTE_OPEN_KEYS=512` 不再构成内存上界。当前有 `evicted_remote_open_keys` 保守环，可考虑仅保护未决/创建相关共享工作区的键或依赖环保护而非整机保护，或为该主机键设置二级上限/更保守的 evicted ring 容量。

### 5.3 【P2】`evicted_remote_open_keys` / `uncertain_opened_streams` 512 环溢出后丢失保守保护

- `evicted_remote_open_keys` 容量 `MAX_REMOTE_STREAM_AUX_KEYS=512`（`store/mod.rs:586,1858-1862`）；`BoundedRemoteKeyRing::insert` 满时淘汰最旧项（`store/mod.rs:608-621`）。若同一会话发生超过 512 次淘汰，最早被淘汰的键会从环中消失，其迟到 `Opened` 将不再得到 `was_evicted_open=true`，也不再进入 `handle_submit_draft` 的 `preexisting_remote_thread_ids`，可在极端长会话中重现 R2-03 链。
- `uncertain_opened_streams` 同样容量 512（`store/mod.rs:2007-2012,2038-2042`），超过 512 个 uncertain 键后最旧项被挤出，其迟到 `Error(RemoteThreadStream)` 可能重新消费 accepted。
- `opened_unclosed_streams` 满 512 时也依赖把淘汰键转入 `uncertain_opened_streams`，但后者同样有 512 上限，形成两级有界环。

### 5.4 【P2】`consume_opened_remote_stream` 短路残留 per-key uncertain 标记

`reducer.rs:2933`：`if !ui.consume_opened_remote_stream(h, t) && !ui.consume_uncertain_opened_stream(h, t) && !mirror_uncertain`。若同键同时存在 `opened_unclosed_streams > 0` 与 `uncertain_opened_streams` 标记（例如某次 DropStale 记录 uncertain 后，同键又有新的 `RemoteThreadOpened` 被正常接收并记录 opened），第一次 `RemoteThreadStream` 错误命中 `consume_opened` 后短路，`uncertain` 标记不被清除；之后同键的另一次 pre-open 错误会命中残留 `uncertain` 标记而不扣 accepted（保守残留）。`record_opened_remote_stream` 也未清理同键 `uncertain` 标记。属保守方向，不造成误弹，但会加剧残留。

### 5.5 【P2】单键 1024 饱和与测试缺口

- `MAX_REMOTE_OPEN_COUNT_PER_KEY = 1024`（`store/mod.rs:578`）的 `saturating_add(1).min(...)` 仍用于 accepted（`:1827`）、backpressured（`:1897`）、opened（`:1985`）；极端压测下仍会截断计数，未在本轮处理。
- 测试缺口：
  - 未测前向序列 gap（`AcceptedWithGap`）路径（对应 §4.2 P1）；
  - 未测 `maybe_reset_remote_stream_mirror_uncertain` 在 bp/pending_effect/uncertain/evicted 非空时的复位边界与锁存；
  - 未测 `evicted_remote_open_keys` / `uncertain_opened_streams` 环溢出（>512）；
  - 未测 `RemoteThreadClosed` 对 `uncertain_opened_streams` 的消费及同键同时存在 opened + uncertain 的短路；
  - `first_reply_kind == 2` 的测试（`mod.rs:16437-16458`）改为非 Lagged 路径以保持 2→1 断言；Lagged/uncertain 状态下首包 `Error(RemoteThreadStream)` 已变为保守不扣（残留 accepted），该语义变化未有专门测试断言（仅 Part 8 间接覆盖 uncertain 不扣）。

### 5.6 R2-05 / R2-06 回归

- Round 3 未修改 R2-04/R2-05/R2-06 生产逻辑（仅 `store` 的 `maybe_reset` 在 `acknowledge_unresolved_remote_creates` 增加调用、`clear_remote_opens` 扩展清理、`reconcile` 扩展扫描），Round 2 已核验的 R2-04 P2-1、R2-05、R2-06 P2-1/2/3/4 保持成立；S 报告 100 passed。
- Round 2 记录的 P2（`SelectThread` 选前校验放在 `check_pending_thread_create_timeout` 之前）未变化，仍为极小行为差异。

---

## 6. 逐项裁定汇总

| 编号 | 级别 | 裁定 | 证据 |
| --- | --- | --- | --- |
| R3-核验1 | — | **通过**：保护 active/selected/bp/pending_effect/opened + pending create/unresolved 主机；移除强删兜底，全保护时允许超限 | `store/mod.rs:1789-1865`；测试 `mod.rs:17529-17748`（Part 7(a)(d)） |
| R3-核验2 | — | **通过**：淘汰键写入 `evicted_remote_open_keys`（512），主机清理、reconcile 扫描、`RemoteThreadOpened` 与 `preexisting_remote_thread_ids` 均读取 | `store/mod.rs:586,592-641,1858-1862,2095-2098`；`reducer.rs:1980-1989,3693-3702`；`dispatch.rs:3156-3160`；测试 `mod.rs:17614-17700` |
| R3-核验3 | **P1** | **部分通过**：Lagged/DropStale/DropAmbiguous 守卫与 `opened_unclosed_streams` 512 上限已落地，但 **`SeqCheck::AcceptedWithGap` 与 `request_unconfirmed_read_resync` 恢复入口未置位 `remote_stream_mirror_uncertain`**，前向 gap 丢 `Opened` 可误扣 accepted 并重演 R2-03 数据损失链 | `pump.rs:310-336,415-457,497-520`；`recovery.rs:6-9,58`；`reducer.rs:2927-2935` |
| R3-核验3-P2-1 | P2 | `maybe_reset_remote_stream_mirror_uncertain` 未检查 bp/pending_effect/uncertain/evicted；残留 accepted 导致不确定锁存；`consume_accepted_remote_open` 在 record opened 前调用复位 | `store/mod.rs:1944-1952,2059-2082`；`reducer.rs:1980-1982` |
| R3-核验3-P2-2 | P2 | `protected_hosts` 保护整机，受保护主机 accepted map 可超过 512 无界增长（Part 7(d) 明确 517） | `store/mod.rs:1808-1818,1835-1846`；测试 `mod.rs:17727-17747` |
| R3-核验3-P2-3 | P2 | `evicted_remote_open_keys` / `uncertain_opened_streams` 512 环溢出后丢失保守保护 | `store/mod.rs:586,608-621,1858-1862,2007-2012` |
| R3-核验3-P2-4 | P2 | 同键同时存在 opened + uncertain 时短路残留 uncertain 标记；单键 1024 饱和未处理 | `reducer.rs:2933`；`store/mod.rs:578,1827,1985` |
| R3-核验4 | — | **通过（有缺口）**：Part 7 覆盖满载保护/淘汰入环/保守语义，Part 8 覆盖 Lagged 与 DropStale 的 tokenless 创建流 Opened 丢失；未覆盖前向 gap、环溢出、reset 边界、post-Lagged 首包 Error 语义 | `mod.rs:17529-17987,16437-16458` |
| R2-05/R2-06 | — | 无回归；Round 2 已核验项保持 | 同 Round 2 报告 |

---

## 7. 复审最小条件

1. **必须修复 P1（前向 gap 镜像不确定）**：
   - 在 `pump.rs:497-520` 的 `SeqCheck::AcceptedWithGap` 分支调用 `ui.mark_remote_stream_mirror_uncertain()`（无论 `is_recovering()` 与否）；
   - 在 `pump.rs:310-336` 的 `request_unconfirmed_read_resync` 启动恢复时同样标记；
   - 补回归测试：用前向 seq 跳变（无 `SubscriberFrame::Lagged`）触发 `AcceptedWithGap`，重复 Part 8 的 tokenless 创建流 `Opened` 丢失场景，断言 `remote_stream_mirror_uncertain` 为真、`Error(RemoteThreadStream)` 不扣 accepted、X 未决、Y(v2) tainted。
2. **建议收口 P2**：
   - `maybe_reset_remote_stream_mirror_uncertain` 增加对 `backpressured_remote_opens`、`pending_effect_remote_opens`、`uncertain_opened_streams`、`evicted_remote_open_keys` 的空检查，并避免在 `record_opened_remote_stream` 之前提前复位（调整 `RemoteThreadOpened` 中 consume/record/maybe_reset 顺序，或移除 consume 内的 reset 调用改为在 handler 末尾统一调用）；
   - 评估 `protected_hosts` 的无界增长风险（二级上限或依赖 evicted ring 保守处理而非整机保护）；
   - 明确 evicted/uncertain 环溢出语义（溢出时保留保守标记或扩大容量/分层），补环溢出与同键 opened+uncertain 测试；
   - 补 post-Lagged 首包 `Error(RemoteThreadStream)` 的保守语义测试说明。
3. 修复后由 S 重新串行执行任务书 §2 的编译/格式/测试命令并回报新 SHA 与结果。

---

## 8. 只读边界声明

本轮仅读取了 `REVIEW_DIFF_R3_INCR.patch`、worktree 源码及 Core `remote_views` / `driver` / `dispatch` 相关代码，仅执行了 `git` 只读查询与文本检索；未修改任何业务源码，未运行 `cargo` / `rustc` / 测试。唯一写入为本报告 `D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205h\REVIEW_R3.md`。
