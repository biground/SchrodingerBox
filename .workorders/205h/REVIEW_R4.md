# R-205h 独立对抗性代码审查报告（Round 4 增量复审）

Verdict: approve_with_notes

- 工单：`205h`（F-Stage1 Round 7 四组根因不变量闭合，Round 4 增量复审）
- Worktree：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__205h-stage1-r7-closure`
- 分支：`wo/205h-stage1-r7-closure`
- 基线：`c18b4769d981dfbff3f93b71c8ff8f36f8548111`
- 上一轮被审提交：`a7b378e41547f35dd0efe02c60cb981d101fbea9`
- 本轮被审提交：`592c2fbaf98d19b576d70de8241c0e07de772a59`（父提交 `a7b378e`）
- 审查方式：**只读静态核查**。未修改任何业务源码，未运行 `cargo` / `rustc`。编译/测试事实沿用 S 提供的串行验证结果（`cargo check` 0 告警、5 次 `cargo test` 均 `100 passed; 0 failed`），本轮独立核查了增量 diff 与 worktree 源码。

---

## 0. 结论摘要

| 级别 | 数量 | 结论 |
| --- | --- | --- |
| P0 | 0 | 未发现编译阻断、越界修改或越权访问 |
| P1 | 0 | Round 3 的最后 1 个 P1（前向 gap 未标记镜像不确定）已修复；`maybe_reset` 顺序与条件已修正 |
| P2 | 6 | 仅剩非阻断的保守性/边界观察（不确定标志可能长期保持、ring 512 溢出、同键 opened+uncertain 短路残留、单键 1024 饱和、部分测试缺口、R2-06 timeout 检查次序） |

**Verdict 说明**：Round 3 报告中的 P1 及 P2-1 均已完成修复并通过静态推演与新增测试核对；未发现新的 P0/P1。按任务书要求给出 `approve_with_notes`（0 P0 / 0 P1，保留若干非阻断 P2 观察供后续维护参考）。

---

## 1. 白名单与验证范围

- `git diff --name-status c18b4769..592c2fba` 严格为 5 个文件：`crates/app-nsh/src/bridge/{dispatch,mod,pump,reducer}.rs`、`crates/app-nsh/src/store/mod.rs`，5 文件之外 0 改动。
- `mod.rs:51-52` 为 `#[cfg(test)] mod tests {`；全量 diff 的 hunk 起始行为 3840、15839、16326，全部大于 52；`mod.rs` 全量 diff 无删除行（基线 `c18b4769` 尚无新增测试文本）。
- 桥接测试 `#[test]` 数量保持 50（Round 4 在既有 `r7_r2_03` 内追加 Part 9，未新增/删除测试函数）；全应用测试总数按 S 报告仍为 100 passed。
- Round 4 增量仅涉及 `pump.rs`、`reducer.rs`、`store/mod.rs`、`mod.rs` 四个文件，均为极小修复。

---

## 2. 核验项 1：前向 gap 与 unconfirmed 恢复均标记镜像不确定（通过）

- `pump.rs:329`：`request_unconfirmed_read_resync` 在 `arm_hydration_guard` 之后、`begin_resync` 之前调用 `ui.mark_remote_stream_mirror_uncertain()`；覆盖“gap 恢复中止后 `unconfirmed_live_channel_lag` 置位、用户新读触发再次 resync”的入口。
- `pump.rs:457`：`SubscriberFrame::Lagged` 分支继续调用 `ui.mark_remote_stream_mirror_uncertain()`（Round 3 已有）。
- `pump.rs:498-503`：`SeqCheck::AcceptedWithGap { .. }` 分支在分支入口、`flush_all_streams_with_kind` 与 `is_recovering()` 判断之前**无条件**调用 `ui.mark_remote_stream_mirror_uncertain()`，不再受当前恢复状态影响。
- 所有进入恢复的路径均已覆盖：`Lagged`（`:457`）、前向 gap（`:502`）、`request_unconfirmed_read_resync`（`:329`）；`recovery.rs` 的 `begin_resync` 调用点（`pump.rs:331,463,514`）均被上述三处覆盖。
- 静态推演 Round 3 反例：前向 gap 丢失无 token 的 `RemoteThreadOpened` → `remote_stream_mirror_uncertain=true`；用户 `SelectThread(H,U)` 获受理（accepted=1）；旧流 `Error("RemoteThreadStream(H/U)")` 在 `reducer.rs:2933-2939` 因 `remote_stream_mirror_uncertain.get()==true` 不扣 accepted；`Opened(U)` 仍能消费 accepted token，`from_known_open=true`，X 不被弹、Y(v2) 保持 tainted。反例被阻断。

结论：核验项 1 通过。

---

## 3. 核验项 2：`maybe_reset` 覆盖完整且不再提前复位（通过）

### 3.1 条件覆盖

`store/mod.rs:2058-2084`：

```rust
pub fn maybe_reset_remote_stream_mirror_uncertain(&self) {
    if !self.remote_stream_mirror_uncertain.get() {
        return;
    }
    let no_pending_remote_create = ...;
    let no_unresolved = ...;
    if self.accepted_remote_opens.borrow().is_empty()
        && self.opened_unclosed_streams.borrow().is_empty()
        && self.backpressured_remote_opens.borrow().is_empty()      // :2074
        && self.pending_effect_remote_opens.borrow().is_empty()     // :2075
        && self.uncertain_opened_streams.borrow().is_empty()        // :2076
        && self.evicted_remote_open_keys.borrow().is_empty()        // :2077
        && no_pending_remote_create
        && no_unresolved
    {
        self.remote_stream_mirror_uncertain.set(false);
    }
}
```

已覆盖 `backpressured_remote_opens`、`pending_effect_remote_opens`、`uncertain_opened_streams`、`evicted_remote_open_keys`，以及 accepted/opened/远端 pending create/unresolved。

### 3.2 顺序修正

- `store/mod.rs:1932-1950` 的 `consume_accepted_remote_open` 已**移除** `maybe_reset_remote_stream_mirror_uncertain()` 调用，不再在 `record_opened_remote_stream` 之前提前复位。
- 新的复位调用点：
  - `reducer.rs:1983`：`RemoteThreadOpened` 中在 `record_opened_remote_stream` 之后调用；
  - `reducer.rs:2924`：`Error("OpenRemoteThread")` 消费 accepted 之后调用；
  - `reducer.rs:2940`：`Error("RemoteThreadStream")` 守卫处理之后调用；
  - `store/mod.rs:2029`：`consume_opened_remote_stream` 成功消费时调用（保持）；
  - `store/mod.rs:2119`：`clear_remote_opens_for_hosts` 末尾调用（保持）；
  - `dispatch.rs:3536`：`acknowledge_unresolved_remote_creates` 中调用（保持）。
- 所有 `consume_accepted_remote_open` 调用点（`reducer.rs:1980,2923,2938`）之后均有显式 `maybe_reset` 调用；`RemoteThreadOpened` 顺序为 consume → record_opened → maybe_reset，复位时已能看到刚记录的 opened 状态，不会提前清零。

结论：核验项 2 通过。

---

## 4. 核验项 3：新增回归测试（通过）

`mod.rs:17984-18172`（Part 9，位于 `r7_r2_03` 测试函数内）：

1. **前向 gap 测试**（`mod.rs:17990-18140`）：
   - 先以 seq=1 `InitialStateLoaded` 建立基线（断言 `remote_stream_mirror_uncertain == false`）；
   - 提交远端创建 X 并 sleep 2ms；
   - 直接投递 seq=5 事件（无 `SubscriberFrame::Lagged`），触发 `SeqCheck::AcceptedWithGap`；
   - 断言 `remote_stream_mirror_uncertain == true`（`mod.rs:18049-18052`）且 `recovery_commands.len() == 1`；
   - 派发恢复命令、投递 seq=6 `InitialStateLoaded`、`finish_expired_pending_create_verification`；
   - `SelectThread(host, u_id)` 受理 accepted=1，投递 `Error("RemoteThreadStream(H/U)")` 后断言 accepted 仍为 1（`mod.rs:18096-18102`）；
   - 切 `NewThread`、投递 `Opened(u_id)` 后断言 accepted 清空、unresolved X 仍为 1（`mod.rs:18120-18131`）；
   - 提交 `Y(v2)` 后断言 `pending_thread_create.tainted_at_creation == true`（`mod.rs:18155-18161`）。
2. **`backpressured` 不提前复位测试**（`mod.rs:18164-18172`）：
   - `mark_remote_stream_mirror_uncertain()` → `record_backpressured_remote_open` → `maybe_reset` 后断言仍为 true；
   - `release_backpressured_remote_open` → `maybe_reset` 后断言复位为 false。

测试路径真实（使用 `PumpDriver` + `install_driver_recovery_hooks` + `handle_intent` + 真实 reducer 路径），无手工绕过。S 报告 100 passed 与静态推演一致。

结论：核验项 3 通过。

---

## 5. 非阻断 P2 观察（不影响 approve）

以下为 Round 3 已记录、本轮未要求修复且不构成数据损失链的保守性/边界项，供后续维护参考：

1. **不确定标志可能长期保持（保守）**：`maybe_reset` 现在要求 `evicted_remote_open_keys` 与 `uncertain_opened_streams` 为空；只要曾发生过一次淘汰或 DropStale 记录，且这些 ring 未因主机清理/512 环溢出移除，`remote_stream_mirror_uncertain` 会保持 true。加上 Lagged/gap 后若发生 pre-open `RemoteThreadStream` 错误，accepted 残留使 `maybe_reset` 无法满足 accepted 为空，形成保守锁存。后果是后续 pre-open `RemoteThreadStream` 失败不再扣 accepted（残留 token 保守保留），不会造成误弹或数据丢失。
2. **`RemoteThreadClosed` 的复位次序**：`reducer.rs:2475-2476` 先 `consume_opened_remote_stream`（内部可能调用 `maybe_reset`），再 `consume_uncertain_opened_stream`，之后没有再次调用 `maybe_reset`。若同键 opened 与 uncertain 同时被 Closed 清空且其余条件满足，全局标志会延迟到下一次事件/ack/clear 才复位（偏保守，非缺陷）。
3. **同键 opened + uncertain 短路残留**：`reducer.rs:2933-2938` 中若 `consume_opened_remote_stream` 返回 true，`consume_uncertain_opened_stream` 不会执行，残留的 per-key uncertain 标记可能让后续同键 pre-open 错误不扣 accepted（保守残留）。
4. **512 辅助环溢出与单键 1024 饱和**：`evicted_remote_open_keys` / `uncertain_opened_streams` 容量 `MAX_REMOTE_STREAM_AUX_KEYS=512`（`store/mod.rs:586,608-621,2007-2012`），超过 512 次淘汰/记录后最旧项失去保守保护；`MAX_REMOTE_OPEN_COUNT_PER_KEY=1024` 的 `saturating_add(...).min(...)`（`store/mod.rs:578,1827,1897,1985`）在极端压测下仍会截断计数。均为极长会话/压测边界。
5. **`protected_hosts` 整机保护可超 512 增长**：`store/mod.rs:1808-1818,1835-1846` 对存在 pending create 或非空 unresolved 的主机保护全部 accepted 键，全部受保护时允许暂时超过 512（Part 7(d) `mod.rs:17727-17747` 断言 517 保留）；若未决状态长期不确认，该主机 accepted map 可继续增长，属内存上界弱化而非数据正确性问题。
6. **测试覆盖补充**：Part 9 已覆盖前向 gap 与 `backpressured` 复位条件；尚未单独覆盖 `pending_effect_remote_opens` / `uncertain_opened_streams` / `evicted_remote_open_keys` 非空时的 `maybe_reset`、512 环溢出、同键 opened+uncertain 短路，以及 post-Lagged 首包 `Error(RemoteThreadStream)` 的保守残留语义（`first_reply_kind == 2` 测试已改为非 Lagged 路径以保留 2→1 断言）。

---

## 6. 逐项裁定汇总

| 编号 | 级别 | 裁定 | 证据 |
| --- | --- | --- | --- |
| R4-核验1 | — | **通过**：`AcceptedWithGap` 与 `request_unconfirmed_read_resync` 均置位 `remote_stream_mirror_uncertain`，覆盖全部 `begin_resync` 入口 | `pump.rs:329,457,498-503`；测试 `mod.rs:17984-18162` |
| R4-核验2 | — | **通过**：`maybe_reset` 已覆盖 bp/pending_effect/uncertain/evicted；已从 `consume_accepted_remote_open` 移除，改在 `record_opened_remote_stream` 之后及 Error 处理之后调用 | `store/mod.rs:1932-1950,2058-2084`；`reducer.rs:1980-1983,2921-2941`；`dispatch.rs:3536` |
| R4-核验3 | — | **通过**：新增前向 seq 跳变 `AcceptedWithGap` 回归与 `backpressured` 非空不提前复位测试，走真实 `PumpDriver`/`handle_intent`/reducer 路径 | `mod.rs:17984-18172` |
| R3-P1 前向 gap | — | **已修复** | `pump.rs:498-503`；测试 `mod.rs:17984-18162` |
| R3-P2-1 reset 条件/顺序 | — | **已修复** | `store/mod.rs:2058-2084`；`reducer.rs:1983,2924,2940` |
| P0/P1 | 0/0 | 无阻断项 | — |
| P2 | 6 | 非阻断观察，见 §5 | — |

---

## 7. 最终结论

- **0 P0 / 0 P1**；Round 1–3 提出的全部阻断项（R2-03 计数守恒、512 淘汰保守环、`opened_unclosed_streams` 镜像丢失、前向 gap 镜像不确定、`maybe_reset` 条件与顺序）均已闭合。
- 既有 R2-04 P2-1、R2-05、R2-06 P2-1/2/3/4 与测试保持通过；白名单 5 文件、`mod.rs` 仅 `mod tests`、无删除行；S 报告 `cargo check` 0 告警、5 次 `cargo test` 均 `100 passed; 0 failed`。
- 非阻断 P2 观察见 §5，均属保守性/极端边界/测试覆盖补充，不影响本轮放行。

**Verdict: approve_with_notes**

---

## 8. 只读边界声明

本轮仅读取了 `REVIEW_DIFF_R4_INCR.patch` 与 worktree 相关源码，仅执行了 `git` 只读查询与文本检索；未修改任何业务源码，未运行 `cargo` / `rustc` / 测试。唯一写入为本报告 `D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\205h\REVIEW_R4.md`。
