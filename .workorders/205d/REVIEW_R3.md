# 独立代码审查报告 `R-205d` R3（精确 SHA 增量复核：`30ce699..780e06c`）

```text
verdict: approve
checked_commit_sha: 780e06c967805f0080f22c17497f956e9c219627
branch: wo/205d-stage1-r3-closure
baseline: feat/nsh-migration @ 06be8d5cd53e945226d34c8cfa1c41d14c0ae7c2
increment: 30ce699c7bc56e36d1a7a297a7bab913c40d4936..780e06c967805f0080f22c17497f956e9c219627（2 文件，+57 / -0）
P0: 0
P1: 0
P2: 0（需修改项）；另有 2 条非阻断观察 N-01 / N-02
```

审查方式：**纯静态只读**。全程未运行任何 `cargo` / `rustc` / 测试 / 格式化器，未修改任何业务源码、Git 状态或 worktree 文件；仅新建本报告文件。

---

## 1. 精确 SHA、白名单与材料核验

| 项目 | 核验结果 |
|---|---|
| HEAD / 分支 | worktree `gpui-harness-workbench.worktrees/wo__205d-stage1-r3-closure` 的 `git rev-parse HEAD` = `780e06c967805f0080f22c17497f956e9c219627`，分支 `wo/205d-stage1-r3-closure`，`git status --porcelain` 为空。 |
| 祖先关系 | `30ce699c7bc56e36d1a7a297a7bab913c40d4936` 为 HEAD 祖先（`merge-base --is-ancestor` 通过）；本轮仅 1 个提交 `780e06c`。 |
| 增量范围 | `git diff --stat 30ce699..HEAD` = 2 文件、`+57 / -0`：`crates/app-nsh/src/bridge/mod.rs`（+39）、`crates/app-nsh/src/contracts/viewport.rs`（+18）。 |
| 全量白名单 | `git diff --name-only 06be8d5..HEAD` 仍为 7 个既有共享父文件（`bridge/{dispatch,mod,pump,recovery,reducer}.rs`、`contracts/viewport.rs`、`store/mod.rs`）；无 `Cargo.toml` / `Cargo.lock` / `build.rs` / `third_party/**` / `features/**` / `crates/{app,core,cli,relay}/**` 变更。 |
| 补丁材料 | `.workorders/205d/REVIEW_DIFF_R3.patch`（177 行）恰含 `bridge/mod.rs` 与 `contracts/viewport.rs` 两文件，与 `git diff 30ce699..HEAD` 一致。 |
| 验证数据 | 由主监督 S 提供（`rustfmt --check` 0；默认多线程 `cargo test -p workbench-app-nsh --locked` 连续 3 次 87 passed / 0 failed / 0 ignored；`cargo check --bins --tests` 0 告警），本审查未独立复跑。 |

---

## 2. 重点核查项

### 2.1 零生产代码改动（通过）

- `contracts/viewport.rs`：新增的 `GLOBAL_LATENCY_TEST_LOCK`（`viewport.rs:522-523`）与 `test_latency_telemetry_lock()`（`viewport.rs:532-537`）**均带 `#[cfg(test)]`**，生产构建不参与编译；另一处改动位于 `#[cfg(test)] mod tests`（`viewport.rs:753-754`）内的测试函数首行。
- `bridge/mod.rs`：全部 39 行位于 `#[cfg(test)] mod tests`（`bridge/mod.rs:50-51`）内，包含 `LatencyTestGuard` 结构体 / `acquire` / `Drop`（125-151）与 13 处 `let _latency_guard = LatencyTestGuard::acquire();`。
- 未修改任何既有测试断言、未放宽任何断言强度（`git diff` 全部为 `+` 行，零 `-` 行）。

### 2.2 双锁锁序与死锁风险（通过）

- 两把锁均为 `std::sync::Mutex<()>` 阻塞锁：`GLOBAL_PREFS_TEST_LOCK`（`theme/preferences.rs:1850-1860`，经 `PrefsTestGuard` 获取）与 `GLOBAL_LATENCY_TEST_LOCK`（`viewport.rs:522-537`，经 `LatencyTestGuard::acquire` 获取）；两者都对 poison 做 `unwrap_or_else(|e| e.into_inner())` 恢复，不会因前序 panic 连锁失败。
- 全仓 `test_preferences_lock` / `PrefsTestGuard` 与 `test_latency_telemetry_lock` / `LatencyTestGuard` 的调用点已穷举：跨文件只有 `bridge/mod.rs` 同时持有两把锁（`viewport.rs` 测试仅持延迟锁；`theme/preferences.rs:1881` 仅持偏好锁）。`bridge/mod.rs` 中同时获取两把锁的 5 个测试（`396<397`、`744<745`、`1253<1254`、`2008<2009`、`3245<3246`）全部是 **先 `PrefsTestGuard` 后 `LatencyTestGuard`**，无反向获取；其余持锁测试只持其中一把。锁序一致，无 ABBA 死锁路径。
- `LatencyTestGuard` 的 `Drop` 在 `_lock` 字段释放**之前**执行清理（Rust 先跑 `Drop::drop` 再 drop 字段），清理期间仍持锁，不会出现“刚清完就被另一线程写入”的窗口。

### 2.3 全局延迟/视口状态覆盖（通过）

写入面穷举（全仓 grep）：`record_render_latency` / `reset_render_latency_telemetry` / `take_render_latency_samples` / `render_latency_summary` / `mark_render_latency_*` / `set_replay_enqueue_time_lookup` / `set_render_latency_sink` / `set_table_viewport*_hook` 在测试代码中只出现于 `bridge/mod.rs` 与 `contracts/viewport.rs`（`features/platform/mod.rs` 仅注释）。`bridge/pump.rs` 的 `record_render_latency` 调用点只有 `commit_local_flushes`（818）与 `commit_remote_flushes`（861），即只在实际 flush 了驻留线程的本地/远端流式增量时写入 `LATENCY_STATE`。

| 测试 | 持锁 | 首个触碰点 | 说明 |
|---|---|---|---|
| `sixty_tps_stream_coalescing_matches_sync_reference_byte_for_byte` | 259 | 272 | 持锁 |
| `lagged_recovery_flushes_prefix_requires_ack_before_commands_and_preserves_unsaved_draft` | 397 | 420 | 持锁（396 先取 prefs） |
| `p1_2_remote_open_and_stream_deltas_in_same_batch_preserve_all_tokens` | 600 | 643 | 持锁 |
| `p1_3_non_resident_stream_flush_marks_needs_page_reload_without_advancing_last_applied` | 705 | 718 | 持锁 |
| `p1_4_lagged_isolates_affected_domain_deltas_and_unblocks_on_thread_switch` | 745 | 766 | 持锁（744 先取 prefs） |
| `p1_5_graceful_quit_seals_new_commands_and_flushes_buffered_streams` | 851 | 864 | 持锁 |
| `p1_r2_1_same_batch_snapshot_and_trailing_deltas_are_not_isolated_and_preserve_generations` | 1254 | 1264 | 持锁（1253 先取 prefs） |
| `f6_tabs_deferred_reconcile_field_level_patch_and_identical_memory_suppression` | 2009 | — | 持锁（2008 先取 prefs） |
| `f7_f8_narrow_right_drawer_reachability_and_budget_yield_with_unified_latency` | 2120 | 2150 | 持锁（`reset_render_latency_telemetry` 2150 / `take_render_latency_samples` 2187） |
| `r2_03_draft_target_isolation_local_and_remote_creation_identity_conversion` | 3246 | 3512 | 持锁（3245 先取 prefs） |
| `r2_07_pump_128_yield_2ms_budget_ab_timestamps_tail_flush_and_scoped_latency_present` | 4609 | 4614 | 持锁 |
| `prep_a_b_c_e_per_event_transitions_composite_preflight_host_contexts_and_narrow_overlay` | 4869 | 5093 | 持锁（`set_table_viewport_context_hook` 5093/5098） |
| `r3_prep_b_e_shutdown_draft_seal_and_empty_visible_scope_guards`（本轮竞态原发点） | 7662 | 7904 | 持锁（8037-8068 的 `reset/take` 均在内） |
| `viewport.rs:884 latency_presented_backfill_scopes_strictly_by_window_id_and_visible_content` | 885 | 886 | 持锁 |

未持延迟锁的 `PumpDriver` 测试经逐条核对**均不写入** `LATENCY_STATE`：`p1_7` / `p1_8` / `p2_2_p2_4_p2_8` / `f2_...` / `f4_...` / `f5_...` / `p1_1_cold_start` / `p2_1_p2_3` / `r2_01_*` / `r2_04` / `r2_05` / `r2_06` / `r3_r2_03` / `r3_r2_04` / `r3_r2_05` / `r3_r2_06` / `r3_r1_*` 均不含本地/远端流式增量（无 `StreamTextDelta`/`ReasoningDelta`/`ToolOutputDelta`）或 `poll_tail_flush`，因此不会触发 `commit_*_flushes → record_render_latency`。两处疑似命中已核实为误报：`r_205c_p2_boundary_regression_suite`（5815 行）只有 `RemoteThreadUpdated{ThreadStateUpdated}`（走 pump 的通用 `other` 分支，无缓冲增量不 flush，不调用 `record_render_latency`）；`r3_r1_...`（8515-8551）使用的是**局部** `GhostPresentTracker::new(...)` 实例，不触碰任何进程全局 hook/状态。

清理覆盖：`LatencyTestGuard::acquire` 在持锁后立即 `reset_render_latency_telemetry()` + `set_replay_enqueue_time_lookup(None)` + `set_render_latency_sink(None)`（`bridge/mod.rs:136-140`）；`Drop` 在释放锁前同样重置这三项，并额外清理 `set_table_viewport_context_hook(None)` 与 `set_table_viewport_hook(None)`（144-151）。`viewport.rs` 测试自持锁并在开头 reset、结尾 `take_render_latency_samples()` 排空。因此本轮 `r3_prep_b_e` 的 `samples.len() == 2` 竞态（共享 `LATENCY_STATE`）已被进程级互斥彻底消除。

---

## 3. 非阻断观察（无需修改）

- **N-01（文档/未来加固）**：`test_latency_telemetry_lock()` 的文档注释把 `GHOST_PRESENT_*_HOOK` 列为覆盖对象，但 `LatencyTestGuard` 的 acquire/drop 目前只清理 `table_viewport_*_hook`、`render_latency_sink`、`replay_enqueue_time_lookup` 与延迟遥测状态，并未调用 `set_ghost_present_hook(None)` / `set_ghost_present_receipt_hook(None)`。当前全仓测试均未设置这两个 hook（grep 确认），不影响本轮签收；若后续测试开始注入 GhostPresent hook，建议在 `LatencyTestGuard::drop` 一并清理。
- **N-02（信息）**：`viewport.rs:885` 的测试直接持有 `test_latency_telemetry_lock()` 而不在 drop 时重置状态，依赖“每个持有者在开头 reset”（bridge 侧 `acquire` 与自身 886 行均已 reset）。当前顺序安全，仅作提示。

---

## 4. 结论

- 增量 `30ce699..780e06c` 仅 2 个测试相关文件（+57 / -0），全部位于 `#[cfg(test)]` 范围，零生产代码改动、零断言削弱；
- 双锁锁序全仓一致（先 `PrefsTestGuard` 后 `LatencyTestGuard`），无死锁路径，poison 可恢复，清理发生在锁释放之前；
- 所有读写 `LATENCY_STATE` / `replay_enqueue_time_lookup` / `render_latency_sink` / `table_viewport_*_hook` 及经 `PumpDriver` 写入 `record_render_latency` 的测试均已持锁并在获取/释放时清理；未持锁的 `PumpDriver` 测试均不产生延迟写入；
- 精确 SHA `780e06c967805f0080f22c17497f956e9c219627` 与 `06be8d5..780e06c` 7 文件白名单核验通过；
- R1/R2 已签收内容（P1-01、P2-01..P2-06、R2-01/02/03/05/06/07、Prep-A..E、退出封口、零可见行守卫）在本增量中零改动，无回退风险。

**裁决：`approve`**（针对 `780e06c967805f0080f22c17497f956e9c219627`）。
