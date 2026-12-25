# R-205i 独立对抗性代码审查报告（Round 2 增量确认）

Verdict: approve_with_notes

- 工单：`205i`
- Worktree：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__205i-stage1-r8-closure`
- 分支：`wo/205i-stage1-r8-closure`
- 基线：`e3c1f9594f8f1ed3372be2415eaf7366075bba0b`
- 上一轮提交：`e36327fc86ab467d6138d73ac7169bacb382bbdb`
- 本轮提交：`d6cbebfe7e453e14e482ab9c3eec6dcb1a8045b8`
- 审查方式：**只读静态核查**。未修改任何业务源码，未运行 `cargo` / `rustc`；编译/测试事实沿用 S 的串行验证记录（`cargo check` 0 告警，5 次 `cargo test` 均 `103 passed; 0 failed`）。

---

## 1. 范围与白名单

- `git diff --name-status e36327fc..d6cbebfe` 严格仅 1 个文件：`crates/app-nsh/src/bridge/mod.rs`（+291 / −224），全部位于 `#[cfg(test)] mod tests`（起始 `mod.rs:51-52`；最早 hunk `19764` 起）。
- `git diff --name-status e3c1f959..d6cbebfe` 仍严格仅 2 个文件：`crates/app-nsh/src/bridge/reducer.rs` + `crates/app-nsh/src/bridge/mod.rs`；`reducer.rs`/`store/mod.rs`/`dispatch.rs`/`pump.rs` 零改动。
- `git diff --check e36327fc..d6cbebfe` 无空白错误；桥接 `#[test]` 数量保持 53（未新增/删除测试函数）。

---

## 2. P2-1 核验（R2-04 负例未命中新守卫）——已闭合

- 新增外层 `for with_queued_followup in [false, true]`（`mod.rs:20164`），对全部 5 组 R8 §3 跳段反例同时运行两遍。
- 第一遍 `with_queued_followup = false`（`mod.rs:20275-20303`）：
  - 仅发一次请求，无 follow-up 入队；显式断言 `older_in_flight` / `newer_in_flight` 中 `req.generation == coord.current_generation(PageConsumer::Transcript, PageDirection::{Older,Newer})`，并断言 `queued_*` 为 `None`。因此回包到达时 `is_valid_gen == true`，`reduce()` 必进入 `is_older_page_monotonic_for_thread` / `is_newer_page_monotonic_for_thread`。
  - 回包投递后断言完整 ID/seq 仍为 `42..=89`、`earliest_loaded_seq == Some(42)`、`latest_loaded_seq == Some(89)`、`has_older_history`/`has_newer_history` 不变（`mod.rs:20377-20392`），并断言 `older/newer_in_flight`、`older/newer_pending_dispatch`、`active_page_request` 全为 `None` 且 `out.commands.is_empty()`（`mod.rs:20433-20453`）。
- 覆盖性反证：若撤回 `reducer.rs:3363-3367` / `3417-3421` 的两条新守卫（保留排队刷新逻辑），5 组单请求回包均会通过旧单调性校验并把 `20..29`、`1..29`、`10..29`、`101..110`、`101..140` 合入窗口，第一遍的 ID/seq 与边界断言立即失败。该测试现已真实锁定 P1 反例。
- 第二遍 `with_queued_followup = true`（`mod.rs:20236-20274`）保留原排队提升刷新验证（提升命令 `before_seq=42` / `after_seq=89`，`mod.rs:20402-20431`）。P2-1 闭合。

---

## 3. P2-6 核验（测试断言覆盖缺口）——主体闭合，含 2 条非阻断残余

- 已闭合部分：
  - `r8_r2_03` 在 `ack(V)` 后的六表断言补充 `ui.in_flight_remote_opens.borrow().is_empty()`（`mod.rs:19767-19776`），派生集合也已覆盖。
  - `r8_r2_06` 直接 `reduce()` 检查在原有“无 `RebindRemoteStreamScope`”之外补充 `assert!(effects.is_empty(), ...)`（`mod.rs:20739-20748`），失效主机迟到 `RemoteThreadOpened` 现在明确验证零效果请求。
- 残余非阻断项（均为测试覆盖细节，不影响本轮结论）：
  1. `dirty` 仍只在 `reduce()` 前初始化、未断言 `dirty.is_empty()`；`DirtyFlags` 已提供 `is_empty()`（`store/signals.rs:322-347`），建议顺手补一行断言，直接锁定“零 dirty”契约。
  2. Round 1 P2-6 第 3 项提出的 `LibraryInspector` 排队刷新专项断言仍未新增（现有 `mod.rs:3841` 段覆盖缓冲隔离，但未覆盖“Transcript 响应更新 earliest 后队列 Inspector 游标不得被钳到 Transcript 边界”的新分支）；生产代码 `reducer.rs:707,842` 已静态确认按 consumer 隔离，仅属测试补充建议。
- 此前 Round 1 的其余 P2（P2-2 刷新语义差异、P2-3 残留 token/自动打开错误名、P2-4 observer 通知、P2-5 失效主机 pending create）本轮未改变，仍为非阻断观察项。

---

## 4. 最终结论

- 本轮为纯测试补强，白名单与改动范围合规，生产代码零改动。
- `P2-1` 已彻底闭合：单请求 5 组负例现在直接命中 `reducer.rs:3363-3367` / `3417-3421` 守卫，且排队提升正例保留。
- `P2-6` 主体已闭合（新增 `in_flight_remote_opens` 与 `effects.is_empty()` 断言），仅余 `dirty.is_empty()` 与 `LibraryInspector` 刷新专项两条测试层小建议，不构成阻断。
- 未发现新的 P0/P1 缺陷；0 P0 / 0 P1。

**Verdict: approve_with_notes**
