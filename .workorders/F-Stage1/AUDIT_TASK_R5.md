# `F-Stage1` Round 5 增量终审任务书（GPT 6.3 Astra Ultra — Wave 2A 放行终审）

## 1. 审计目标与基线坐标

- **目标分支**：`feat/nsh-migration`
- **待审核精确 HEAD SHA**：`36ddfc3f299a2bd87fec7e8d72d65efb0542a812`
- **上一轮（Round 4）基线 SHA**：`a96ff8887b911b8b4d9ca744979c87f78a140f1a`（你在 `.workorders/F-Stage1/AUDIT_REPORT_R4.md` 中保留了 `205a`、R2-01/02/07、Prep-A/B/C/D、退出封口与零可见行签收，并将全部阻断收敛为 4 组残余 P1：`R2-03` / `R2-04` / `R2-05` / `R2-06` + `Prep-E` 同键重登记交接条件）
- **本轮单笔增量工单**：`205e`（分支 `wo/205e-stage1-r4-closure`，交付头 `e805b7b55c9a6576354ec1b23b5f1a1602d3279f`，`git diff e805b7b..36ddfc3` 仅含 `.workorders/` 跨机台账检查点 `a4ff1ab`，业务源码与构建文件逐字节一致）
- **本轮增量业务文件（仅 7 个既有共享父文件，`a96ff88..36ddfc3`，+6262 / -457）**：
  1. `crates/app-nsh/src/bridge/dispatch.rs`
  2. `crates/app-nsh/src/bridge/mod.rs`（除顶部重导出 `acknowledge_unresolved_remote_creates` 外全部位于 `#[cfg(test)] mod tests`）
  3. `crates/app-nsh/src/bridge/pump.rs`
  4. `crates/app-nsh/src/bridge/recovery.rs`
  5. `crates/app-nsh/src/bridge/reducer.rs`
  6. `crates/app-nsh/src/contracts/viewport.rs`
  7. `crates/app-nsh/src/store/mod.rs`
- **零变动保证**：`205a`（`Cargo.toml` / `Cargo.lock` / `crates/app-nsh/Cargo.toml` / `crates/app-nsh/build.rs` / `third_party/nsh/**`）、`features/**`、`crates/{app,core,cli,relay}/**` 以及既签收项零回退变动。
- **更新后的 42 文件三口径冻结清单**：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\F-Stage1\FROZEN_BASELINE_SHA256.json`（`headSha: 36ddfc3f299a2bd87fec7e8d72d65efb0542a812`，BOM-free UTF-8，42/42 文件，`allLfNormalizedMatchGitBlob: true`）

## 2. 主监督 S 串行验证与 DeepSeek 独立审查事实（供核对，禁止审计者运行 cargo/rustc）

- **DeepSeek `R-205e` 四轮独立代码审查**：
  - R1（`.workorders/205e/REVIEW_R1.md`）与 R2（`.workorders/205e/REVIEW_R2.md`）逐轮揪出未决过期创建泄漏与 Y-first/快照提前弹空反例；
  - R3（`.workorders/205e/REVIEW_R3.md`，`thr-1a2ab42bda5-45`）揪出 R3-1（`finish X -> Y(m=1) -> 超时 -> Z -> 迟到 X` 污染载体丢失）及 6 项小 P2；
  - R4（`.workorders/205e/REVIEW_R4.md`，`thr-1a2ab42bda5-45`）对交付头 `e805b7b55c9a6576354ec1b23b5f1a1602d3279f` 给出 **`approve_with_notes`**（**0 P0 / 0 P1**，4 项 P2 观察已登记，其中 `acknowledge_unresolved_remote_creates` 已通过 `pub fn` 同时导出于 `crate::bridge` 与 `UiStore` 供 `208` 消费）。
- **主监督 S 串行 `--locked` 实测（`CARGO_BUILD_JOBS=2`）**：
  - `rustfmt --edition 2024 --check`（全部 7 文件）：`EXIT=0`
  - `cargo tree -p workbench-app-nsh -i nsh-core --locked`：唯一 `nsh-core v0.11.0`；全部 321 个去重 crate 名中 `gpui`/`quickjs`/`rquickjs` = `0`
  - `cargo check -p workbench-app-nsh --bins --tests --locked`：`EXIT=0`，`workbench-app-nsh` **0 warnings**
  - `cargo test -p workbench-app-nsh --locked`（默认多线程）：合入前连续 5 次 + 合入后连续 3 次，**8/8 全通过**（`92 passed; 0 failed; 0 ignored`，~0.58s）
  - `verify-delivery.mjs --verify-merge`：`201, 202, 203, 205, 205a, 205b, 205c, 205d, 205e` 全部 `verified` + `204`（`7a82097` & `50b7673`）`merge-base --is-ancestor` = `0`

## 3. 本轮重点核查清单（逐项对应 `AUDIT_REPORT_R4.md` §2–§3）

1. **`R2-03`（`ExpiredAwaitingVerification` 持久保留 + 守恒律污染铁律 + 无通道/断连/本地不匹配边界）**：
   - `PendingCreateLifecycle::ExpiredAwaitingVerification` 持久保留并在 `finish_expired_pending_create_verification` 放行时写入有界 `unresolved_expired_remote_creates[(H,W)]`（满 16 保守拒绝不丢最旧）；
   - `tainted_at_creation` + 精确守恒律：`RemoteThreadOpened` 首次到达（`m==1`）只吸收进 `Y.observed_tainted_remote_ids`、`ReconciledExpiredRemoteIdRing`（FIFO 256）与未决条目的 `preexisting`，不弹队列；`observed_count >= 2` 才抵扣 1 条；显式点击不碰未决队列；`ReconciledViaObservedTainted` 清槽且不追加未决（零自维持增长）；提供 `acknowledge_unresolved_remote_creates` 显式退场；
   - 无通道/首包断连不假受理且撤回刚写入的 `NewThread` 选择；本地不匹配旧稿不误激活新稿页；
   - 回归：`r4_r2_03_expired_verification_taint_guard_no_transport_disconnect_and_unmatched_local`（含 Scene E/6/7/8/9a/9b + FIFO 256 淘汰）。
2. **`R2-04`（Lagged FIFO 快照栅栏防重叠区间串页 + `page_size=0` 归一 + 断连显式失败交付）**：
   - `Lagged` 与前向 `AcceptedWithGap` 布防 FIFO 读栅栏直到恢复快照确认，并按 `fence_notice_active` 干净管理提示；`dispatch_tracked_read_command_with`、`dispatch_core_command_with_tracking`、`retry_backpressured_with` 统一守卫栅栏；
   - `page_size=0` 在共享入口归一为 `>= 1`；断连时显式排空并失败交付读请求；
   - 回归：`r4_r2_04_lagged_fifo_snapshot_fence_overlapping_pages_same_search_zero_page_size_and_disconnect`。
3. **`R2-05`（活动重载连续溢出 `AwaitingActiveThreadReload` 有界确认补取，覆盖本地与远端同 H/T）**：
   - 真实容量 1/2 订阅下旧 `SelectThread(T)` 回包触发溢出、新代唯一回复/旧新均到/换目标/远端同 H/T 及 Idle 迟到旧包拦截；
   - 回归：`r4_r2_05_active_thread_reload_double_lag_local_and_remote_confirm_refetch`。
4. **`R2-06`（恢复批次内 `consume_pending_recovery_target_in_batch` 同步目标变更，剪枝并阻止旧目标派发）**：
   - 单批 `[补页, 撤权/移除/归档]` 与 `[撤权/移除/归档, 补页]` 全部 18 组矩阵（B 已驻留/未驻留/无 B），输出与实际发送均无旧 H/T，且同目标重复通知不误提前完成或重复补发；
   - 回归：`r4_r2_06_intra_batch_recovery_target_sync_revocation_removal_archive`。
5. **`Prep-E` 失效代独立守卫**：
   - `GhostPresentTracker` 新增单调 `invalidation_gen` 并随登记/回执核验，独立闭合“失焦→重聚焦按同键重登记→旧帧 11 迟到”反序，不再仅靠 `208` 自律；
   - 回归：`r4_prep_e_same_key_reregister_invalidation_generation_guard`。
6. **42 文件三口径冻结散列与 Wave 2A（及无冲突 Stage 2 域）放行决策**：
   - 核验 `FROZEN_BASELINE_SHA256.json` 对应 `36ddfc3f299a2bd87fec7e8d72d65efb0542a812` 的 42/42 精确一致性；
   - 若所有 P0/P1 清零，给出 **`Verdict: go`** 并批准从 `feat/nsh-migration @ 36ddfc3f299a2bd87fec7e8d72d65efb0542a812` 立即并发扇出 Stage 2 独立 worktree！

## 4. 纪律与输出格式

- **严格只读**：严禁修改任何业务源码、Git 状态或运行 `cargo` / `rustc` / 测试 / 格式化器；仅将终审报告写入：
  `D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\F-Stage1\AUDIT_REPORT_R5.md`
- 报告顶部使用与 R4 一致的结构化元数据块（含 `Verdict: go | block`、`Checked Commit SHA: 36ddfc3f299a2bd87fec7e8d72d65efb0542a812`、`Wave 2A: GO | HOLD`、P0/P1 计数）。
