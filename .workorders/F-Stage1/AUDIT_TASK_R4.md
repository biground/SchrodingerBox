# `F-Stage1` Round 4 增量终审任务书（GPT 6.3 Astra Ultra — Wave 2A 放行终审）

## 1. 审计目标与基线坐标

- **目标分支**：`feat/nsh-migration`
- **待审核精确 HEAD SHA**：`a96ff8887b911b8b4d9ca744979c87f78a140f1a`
- **上一轮（Round 3）基线 SHA**：`06be8d5cd53e945226d34c8cfa1c41d14c0ae7c2`（你在 `.workorders/F-Stage1/AUDIT_REPORT_R3.md` 中已保持 `205a` 签收、解除 `R2-01` / `R2-02` / `R2-07` 与 `Prep-A` / `Prep-C` / `Prep-D`、并将全部阻断收敛为 4 组 P1：`R2-03` / `R2-04` / `R2-05` / `R2-06` + 第 4 节 3 项交接守卫）
- **本轮单笔增量工单**：`205d`（分支 `wo/205d-stage1-r3-closure`，交付头 `780e06c967805f0080f22c17497f956e9c219627`，`git diff 780e06c..a96ff88` 为空树）
- **本轮增量文件（仅 7 个既有共享父文件，`06be8d5..a96ff88`，+5168 / -409）**：
  1. `crates/app-nsh/src/bridge/dispatch.rs`
  2. `crates/app-nsh/src/bridge/mod.rs`（全部位于 `#[cfg(test)] mod tests`）
  3. `crates/app-nsh/src/bridge/pump.rs`
  4. `crates/app-nsh/src/bridge/recovery.rs`
  5. `crates/app-nsh/src/bridge/reducer.rs`
  6. `crates/app-nsh/src/contracts/viewport.rs`
  7. `crates/app-nsh/src/store/mod.rs`
- **零变动保证**：`205a`（`Cargo.toml` / `Cargo.lock` / `crates/app-nsh/Cargo.toml` / `crates/app-nsh/build.rs` / `third_party/nsh/**`）、`features/**`、`crates/{app,core,cli,relay}/**` 以及 `R2-01` / `R2-02` / `R2-07` / `Prep-A` / `Prep-C` / `Prep-D` 均零回退变动。
- **更新后的 42 文件三口径冻结清单**：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\F-Stage1\FROZEN_BASELINE_SHA256.json`（`headSha: a96ff8887b911b8b4d9ca744979c87f78a140f1a`，BOM-free UTF-8，42/42 文件，`allLfNormalizedMatchGitBlob: true`）

## 2. 主监督 S 串行验证与 DeepSeek 独立审查事实（供核对，禁止审计者运行 cargo/rustc）

- **DeepSeek `R-205d` 独立代码审查（`thr-1a2aac8c2c4-235`）**：
  - R1（`.workorders/205d/REVIEW_R1.md`）揪出 `P1-01` + `P2-01..P2-06`；
  - R2（`.workorders/205d/REVIEW_R2.md`）核验 7 项全闭合，给出 `approve_with_notes`（0 P0 / 0 P1 / 0 P2，附 4 条低风险交接观察 `N-01..N-04`）；
  - R3（`.workorders/205d/REVIEW_R3.md`）对并发测试锁增量 `30ce699..780e06c`（仅 `#[cfg(test)]` +57 行）给出纯 **`approve`**（0 P0 / 0 P1 / 0 P2，精确 SHA `780e06c967805f0080f22c17497f956e9c219627`）。
- **主监督 S 串行 `--locked` 实测（`CARGO_BUILD_JOBS=2`）**：
  - `rustfmt --edition 2024 --check`（全部 7 文件）：`EXIT=0`
  - `cargo tree -p workbench-app-nsh -i nsh-core --locked`：唯一 `nsh-core v0.11.0`；全部 321 个去重 crate 名中 `gpui`/`quickjs`/`rquickjs` = `0`
  - `cargo test -p workbench-app-nsh --locked`（默认多线程）：合入前连续 3 次 + 合入后连续 2 次，**5/5 全通过**（`87 passed; 0 failed; 0 ignored`，~0.28s）
  - `cargo check -p workbench-app-nsh --bins --tests --locked`：`EXIT=0`，`workbench-app-nsh` **0 warnings**
  - `verify-delivery.mjs --verify-merge`：`201, 202, 203, 205, 205a, 205b, 205c, 205d` 全部 `verified`（`direct_ancestor`）+ `204`（`7a82097` & `50b7673`）`merge-base --is-ancestor` = `0`

## 3. 本轮重点核查清单（逐项对应 `AUDIT_REPORT_R3.md` 第 3–4 节）

1. **`R2-03`（Delegation/WatchWake 隔离 + 非驱逐切走分支 + 3 态创建队列生命周期）**：
   - `SubmitOrigin::Delegation` / `WatchWake` 的 `PromptSubmitted { created_new_thread: true }` 不消耗本地 `pending_thread_create`、不改 `latest_selection` / 恢复目标 / 活动标签，仅走后台摘要插入；
   - 切走后（`active` 已到已加载的 B）收到 A 的本地首发结果，不调用驱逐 B 正文的完整激活路径，B 的正文、活动序号、草稿、筛选和焦点完好，且按原键+版本精确清理 A 原稿；
   - `PendingCreateLifecycle`（`QueuedNotAccepted` / `AcceptedAwaitingReply` / `ExpiredAwaitingVerification`）与写队列严格同步：受理前不提前计 15s 回复超时；取消/移除联动清写队列；所有无法区分的本地/远端创建串行受单槽保护，被拒/校验失败不污染 `latest_selection`；
   - 回归测试：`r3_r2_03_delegation_isolation_non_evicting_switch_and_queued_create_lifecycle` + `r3_r1_review_p1_01_and_p2_01_through_p2_06_closure` §3。
2. **`R2-04`（读请求 `pending_dispatch` vs `in_flight` 分离 + 耗尽/断连/Lagged 释放与后继推进 + `DispatchCore(SearchThreads)` 受控）**：
   - 搜索与分页（Older/Newer/UntilSeq）不再在发送前误占 `in_flight`，无通道/5 次背压重试耗尽/断连/取消均按具体 `(consumer, generation)` 释放槽位、报告错误并在通道可用时推进合法后继；
   - `Lagged` 边界下同消费域排队后继的 `generation` 由 `prev_gen` 重标为 `next_gen` 正确提升，同时旧代晚包仍被精确丢弃；
   - `UiIntent::DispatchCore(CoreCommand::SearchThreads)` 走同一受控协调器，无旁路；
   - 回归测试：`r3_r2_04_read_backpressure_exhaustion_lagged_release_and_dispatch_core_control` + `r3_r1_review_p1_01_and_p2_01_through_p2_06_closure` §1–2。
3. **`R2-05`（真实容量 1/2 订阅下连续溢出确认补取 + 背压未受理保护 + Idle 迟到旧包保护）**：
   - 连续 Lagged 使旧快照在订阅中被跳过、仅最新代唯一快照到达时，通过有界 `DropAmbiguousAndRefetch`（`MAX_STALE_DRAIN_PER_STAGE = MAX_CONFIRM_REFETCHES_PER_STAGE = 16`）收敛到证明归属的新快照，不再 6s 假超时；
   - 恢复命令尚在背压未受理时的同型包、或失败转 `Idle` 后的迟到旧快照均不能污染模型；
   - 回归测试：`r3_r2_05_real_bounded_subscription_double_lag_confirm_refetch_idle_and_backpressure` + `r3_r1_review_p1_01_and_p2_01_through_p2_06_closure` §4。
4. **`R2-06`（归档/撤权/移除配对 6 路统一目标收敛 + 64 上限与受阻远端切换前置守卫）**：
   - `converge_active_target_after_removal` 统一同步活动标签、模型 `active_thread_id` / 远端视图、`latest_selection`、恢复目标、偏好与离线/未 hydrate 后继单次 `SelectThread` 加载（含无可用后继时统一清空回新稿）；
   - 64 标签满容量无法打开第 65 项时诚实置 `session_tab_active = None`（不在旧标签高亮下展示新正文）；远端创建受阻时先校验阻断再切换持久化标签；
   - 回归测试：`r3_r2_06_archive_revocation_unified_convergence_64_cap_and_blocked_remote_guard` + `r3_r1_review_p1_01_and_p2_01_through_p2_06_closure` §6。
5. **`AUDIT_REPORT_R3.md` 第 4 节三项交接守卫**：
   - **Prep-B**：`store.pending_preflight_review()`（`PendingPreflightReview`）显式暴露真实 `SendDraft` 产生的 `request_id` 与快照元信息，闭环验证 `SendDraft -> Loading -> 编辑/旧通知/重复通知 -> 单次续验`；
   - **Prep-E**：`GhostPresentTracker` 的 `set_window_active(false)` / `set_window_occluded(true)` / `invalidate_on_window_blur()` 幂等同步清空 `pending_by_owner` 与 `presented_by_owner` 并推进 `frame_floor = frame_floor.max(last_confirmed_frame_id)`（不固定多丢一帧），失焦前旧回执不可启用 Tab；
   - **退出封口与零可见行**：`shutdown_closing` 拦截迟到 `UiIntent::MutateDraft` 与 `UiIntent::Custom`（保留内部 `SaveDraft`/回执）；`VisibleContentScope::matches` 在 `visible_item_ids` 为空时返回 `false`；
   - 回归测试：`r3_prep_b_e_shutdown_draft_seal_and_empty_visible_scope_guards` + `r3_r1_review_p1_01_and_p2_01_through_p2_06_closure` §5, §7。
6. **42 文件三口径冻结散列与 Wave 2A 放行决策**：
   - 核验 `FROZEN_BASELINE_SHA256.json` 对应 `a96ff8887b911b8b4d9ca744979c87f78a140f1a` 的精确一致性；
   - 若所有 P0/P1 清零，给出 **`Verdict: go`** 并明确批准从 `feat/nsh-migration @ a96ff8887b911b8b4d9ca744979c87f78a140f1a` 立即四路并发扇出 Wave 2A（`206` / `207` / `208` / `209`），同时列出任何应写入 Wave 2A 派工书的最终交接注意事项（可参考 `R-205d` R2 `N-01..N-04` 与 R3 `N-01..N-02`）。

## 4. 纪律与输出格式

- **严格只读**：严禁修改任何业务源码、Git 状态或运行 `cargo` / `rustc` / 测试 / 格式化器；仅将终审报告写入：
  `C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\F-Stage1\AUDIT_REPORT_R4.md`
- 报告顶部使用与 R3 一致的结构化元数据块（含 `Verdict: go | block`、`Checked Commit SHA: a96ff8887b911b8b4d9ca744979c87f78a140f1a`、`Wave 2A: GO | HOLD`、P0/P1 计数）。
