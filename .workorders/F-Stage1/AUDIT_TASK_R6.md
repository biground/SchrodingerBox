# `F-Stage1` Round 6 增量终审任务书（GPT 6.3 Astra Ultra — Stage 2 并发放行终审）

## 1. 审计目标与基线坐标

- **目标分支**：`feat/nsh-migration`
- **待审核精确 HEAD SHA**：`f2415ffceb74cfbe082afeaafdeaadf19109477e`
- **上一轮（Round 5）基线 SHA**：`36ddfc3f299a2bd87fec7e8d72d65efb0542a812`（你在 `AUDIT_REPORT_R5.md` 中已通过 42/42 冻结散列、Prep-E 独立失效代守卫与既有签收，并将全部阻断收敛为 4 组精确反例：R2-03 翻页误清保护、R2-04 补载标签时分页早发及超时/非读断连边界、R2-05 远端 A→B→A 普通打开未挂恢复受理、R2-06 背压普通打开未被撤权剪枝）
- **本轮单笔增量工单**：`205f`（分支 `wo/205f-stage1-r5-closure`，交付头 `4fd782b32bdaf8ac3f95e2368beed0ed29317417`，`git diff 4fd782b..f2415ff` 为空树、零差异）
- **本轮增量文件（仅 6 个既有共享父文件，`36ddfc3..f2415ff`，+3139 / -439）**：
  1. `crates/app-nsh/src/bridge/dispatch.rs`
  2. `crates/app-nsh/src/bridge/mod.rs`（全部位于 `#[cfg(test)] mod tests`，42 个测试函数净增 0）
  3. `crates/app-nsh/src/bridge/pump.rs`
  4. `crates/app-nsh/src/bridge/recovery.rs`
  5. `crates/app-nsh/src/bridge/reducer.rs`
  6. `crates/app-nsh/src/store/mod.rs`
- **零变动保证**：`205a` 构建/锁/vendor、`contracts/**`、`features/**`、`crates/{app,core,cli,relay}/**` 以及既签收项零回退变动。
- **更新后的 42 文件三口径冻结清单**：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\F-Stage1\FROZEN_BASELINE_SHA256.json`（`headSha: f2415ffceb74cfbe082afeaafdeaadf19109477e`，BOM-free UTF-8，42/42 文件，`allLfNormalizedMatchGitBlob: true`）

## 2. 主监督 S 串行验证与 DeepSeek 独立审查事实（供核对，禁止审计者运行 cargo/rustc）

- **DeepSeek `R-205f` 两轮独立代码审查（`thr-1a2ab7f2e06-78`）**：
  - R1（`.workorders/205f/REVIEW_R1.md`）对 `3416adf` 给出 `approve_with_notes`（0 P0 / 0 P1 / 5 P2）；
  - 为确保本轮零残留，S 主动派 `D-205f` 将全部 5 项 R1 P2（含 P2-2 活动重载超时 abort 显式报错排空被 defer 的 Transcript 分页、P2-1 空 peers 启动期放行、P2-3 NewThread 先 invalidate 后 notify、P2-4 DispatchCore 本地选择对齐、P2-5 Custom 畸形 payload 拒绝与清提示）全部修完；
  - R2（`.workorders/205f/REVIEW_R2.md`）对交付头 `4fd782b32bdaf8ac3f95e2368beed0ed29317417` 给出 **`approve_with_notes`**（**0 P0 / 0 P1**，全部 5 项 R1 P2 均闭合，仅余 1 条文案子串可维护性建议）。
- **主监督 S 串行 `--locked` 实测（`CARGO_BUILD_JOBS=2`）**：
  - `rustfmt --edition 2024 --check`（全部 6 文件）：`EXIT=0`
  - `cargo tree -p workbench-app-nsh -i nsh-core --locked`：唯一 `nsh-core v0.11.0`；全部 321 个去重 crate 名中 `gpui`/`quickjs`/`rquickjs` = `0`
  - `cargo check -p workbench-app-nsh --bins --tests --locked`：`EXIT=0`，`workbench-app-nsh` **0 warnings**
  - `cargo test -p workbench-app-nsh --locked`（默认多线程）：合入前连续 5 次 + 合入后连续 3 次，**8/8 全通过**（`92 passed; 0 failed; 0 ignored`，~0.59s）
  - 全部 11 张 Stage 1 工单（`201, 202, 203, 204, 205, 205a, 205b, 205c, 205d, 205e, 205f`）交付提交均为 `f2415ff` 直接祖先。

## 3. 本轮重点核查清单（逐项对应 `AUDIT_REPORT_R5.md §2`）

1. **`R2-03`**：`reducer.rs` `maybe_reconcile_expired_remote_create_from_model` 移除对 `ExpiredAwaitingVerification` 槽与 `unresolved_expired_remote_creates` 的两处自动清理，仅非破坏提示；`dispatch.rs` 补齐 `UiIntent::Custom { domain: "composer", action: "acknowledge_unresolved_remote_creates" }`（仅 `None` 回退当前目标，非空畸形 payload 拒绝）；`mod.rs` 双场景（过期槽仍在 & 已 `finish`）翻页/换搜加载旧 `U` → 提交 `Y`(v2+脏标记) → 迟到 `X` → `Y` 失败全链路断言 + 9a/9b + `Custom` 确认后 `Z` 认领。
2. **`R2-04`**：拆分 `unconfirmed_live_channel_lag` 与 `deferred_until_active_reload_thread`；确认 `InitialStateLoaded` 后 `Search` 立即解栅栏，存在 `AwaitingPinnedHydration`/`AwaitingActiveThreadReload` 本地重载目标 `T` 时延后 `Transcript` 分页至 `ThreadSelected(T)` 落地且 `Idle` 后按模型最新游标刷新提升；非断连超时 abort 保持 `unconfirmed_live_channel_lag = true` 拦旧页并受控重同步；`InitialStateLoaded` 后活动重载超时 abort 显式清空被 defer 的 Transcript 分页并写 `last_error`；非读命令先报断连与 `Idle` 期事件通道关闭均无条件 `fail_all_reads_on_disconnect`；`mod.rs` 覆盖有/无本地标签真实 FIFO（`Older`/`UntilSeq`/`Newer`）、超时重读拦旧页 `10..=19`、非读断连/通道关闭及 `NewThread` 零冗余派发。
3. **`R2-05`**：`RecoveryCoordinator::active_reload_meta()` + `recovery_active_reload_meta_hook` + `dispatch_navigation_command` 让 `UiIntent::SelectThread` / 标签切换 / `DispatchCore(OpenRemoteThread/SelectThread/SelectThreadAtSeq)` 共享 `recovery_accepted_hook`、背压剪枝与 `DropAmbiguousAndRefetch`；`mod.rs` 真实 `UiIntent::SelectThread` + 生产钩子驱动远端与本地 `A -> B -> A` 快速切换，唯一最终回复触发有界补取并收敛至 `A` 正文完整、`Idle`、无 6s 假超时。
4. **`R2-06`**：`is_ordinary_navigation_command_valid` + `prune_invalid_navigation_backpressure` 在撤权/移除/归档/切目标同步剪枝普通背压导航命令并清 `in_flight_remote_opens`（不干扰写队列与无关命令，空 peers 启动期兼容），且 `retry_backpressured_with` 发送前再次校验拦截；`mod.rs` 8 组真实背压 + 无关写命令保序 + 批尾与定时重试回归断言旧目标输出/队列/实发均为 0。
5. **Stage 2 放行决策**：
   - 核验 `FROZEN_BASELINE_SHA256.json`（`f2415ffceb74cfbe082afeaafdeaadf19109477e`）42/42 三口径一致；
   - 若 P0/P1 清零，给出 **`Verdict: go`** 并明确批准从 `feat/nsh-migration @ f2415ffceb74cfbe082afeaafdeaadf19109477e` 立即并发扇出 Wave 2A（`206`/`207`/`208`/`209`）及其他零文件/符号冲突的 Stage 2 域（`211`/`212`/`213`/`214`/`216`，保持 `210` 等 `207`、`215` 等 `208` 合入后再切出，且每单过 `R-*`、每波过 `F-*`）。

## 4. 纪律与输出格式

- **严格只读**：严禁修改任何业务源码、Git 状态或运行 `cargo` / `rustc` / 测试 / 格式化器；仅将终审报告写入：
  `D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\F-Stage1\AUDIT_REPORT_R6.md`
- 报告顶部与最终回复明确给出 `Verdict: go | block`、`Checked Commit SHA: f2415ffceb74cfbe082afeaafdeaadf19109477e`、`Wave 2A: GO | HOLD` 与 P0/P1 计数。
