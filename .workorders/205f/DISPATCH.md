# 派工任务书：`205f` — F-Stage1 Round 5 四组残余 P1 一次性闭环（放行 Stage 2）

- **Worktree（必须严格在此目录修改并提交）**：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__205f-stage1-r5-closure`
- **分支 / 基线**：`wo/205f-stage1-r5-closure`，切自 `feat/nsh-migration @ 36ddfc3f299a2bd87fec7e8d72d65efb0542a812`
- **必读依据**：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\F-Stage1\AUDIT_REPORT_R5.md`（完整四组反例与复审条件）
- **严格白名单（仅限以下 6 个共享父文件，严禁触碰任何其他文件、build/Cargo/third_party/features/contracts）**：
  1. `crates/app-nsh/src/bridge/dispatch.rs`
  2. `crates/app-nsh/src/bridge/mod.rs`（尽量仅修改 `#[cfg(test)] mod tests`，无必要不改生产代码）
  3. `crates/app-nsh/src/bridge/pump.rs`
  4. `crates/app-nsh/src/bridge/recovery.rs`
  5. `crates/app-nsh/src/bridge/reducer.rs`
  6. `crates/app-nsh/src/store/mod.rs`
- **绝对红线**：
  - **严禁运行任何 `cargo` / `rustc` 命令**（编译与多线程单测由主监督 S 统一串行执行并回传）；
  - 允许运行 `rustfmt --edition 2024 --check` 检查修改的 `.rs` 文件与 `git status`/`git diff`/`git commit`；
  - 严禁调用任何交互式提问工具；
  - 所有涉及 `UiStore` / 全局偏好的新增或既有测试必须持有 `PrefsTestGuard`（且严格先于 `LatencyTestGuard`）。

---

## 四组 P1 精确修复要求（必须 100% 闭合 `AUDIT_REPORT_R5.md §2` 全部反例）

### 1. `R2-03`：禁止列表快照/翻页自动清除过期创建槽或弹出未决队列（`reducer.rs`、`dispatch.rs`、`store/mod.rs`）

- **问题根因（R5 §2.1）**：`maybe_reconcile_expired_remote_create_from_model`（由 `InitialStateLoaded` 与 `RemoteHostThreadsLoaded` 调用）扫描合并后的远端列表，只要发现同 `(H,W)` 下不在 `preexisting` 且未对账的旧线程 `U`（例如列表翻到第 2 页加载出的老会话，或换搜索条件出现），就会：
  1. 在 `reducer.rs:3089-3117` 自动清掉 `ExpiredAwaitingVerification` 槽；
  2. 在 `reducer.rs:3132-3163` 自动 `pop_front()` 弹掉 `unresolved_expired_remote_creates[(H,W)]`；
  从而使随后新建 `Y` 变为 `tainted_at_creation = false`，迟到 `X` 认领 `Y` 并误清 `v2` 草稿、写入虚假 `DraftSaved` 回执、清脏并切换选择！
- **修复要求**：
  1. **彻底移除列表快照对两处保护的自动清除/自动弹出**：在 `maybe_reconcile_expired_remote_create_from_model` 中，无论 `InitialStateLoaded` 还是 `RemoteHostThreadsLoaded`（追加页或首页或换搜索条件），**绝不**自动清除 `ExpiredAwaitingVerification` 槽，也**绝不**自动 `pop_front()` `unresolved_expired_remote_creates[(H,W)]`！当列表发现同 `(H,W)` 候选未在 `preexisting` 的新出现 ID 时，仅可发出非破坏性提示（更新 `dirty.composer` / `dirty.transient` 或保留核验提醒），**始终保持防误认状态**直到用户显式确认退出（`finish_expired_pending_create_verification` + `acknowledge_unresolved_remote_creates`）或收到明确的归属错误/守恒退场！
  2. **补齐生产入口（顺带清零 R-205e R4 P2-1）**：在 `dispatch.rs` 的 `UiIntent::Custom` 分派处（紧邻 `finish_expired_create_verification`）新增 `domain == "composer" && action == "acknowledge_unresolved_remote_creates"` 分派（从 `payload` 解析 `host_id` / `shared_workspace_id` 或读取当前远端草稿目标调用 `acknowledge_unresolved_remote_creates`），确保显式确认退场路径 100% 经 `handle_intent` 可达。
  3. **回归测试（扩展 `r4_r2_03_*`）**：
     - 场景 1（过期槽仍在）与场景 2（已 `finish` 入未决队列）：分别通过 `RemoteHostThreadsLoaded`（追加分页）注入老会话 `U`（不在首页 `preexisting`），断言过期槽与未决队列**均未被清除**；随后提交 `Y`（v2 草稿，含脏标记）→ 交付迟到 `X`（`RemoteThreadOpened(X)`）→ 再交付 `Y` 失败（`CoreEvent::Error`）：断言实际发送数、Y 的槽状态、v2 草稿正文与脏标记完好、无虚假 `DraftSaved` 回执、`latest_selection` 与 `active_remote_thread` 未被劫持；
     - 保留 Scene 9a/9b 及显式调用 `acknowledge_unresolved_remote_creates`（含经 `UiIntent::Custom`）后可正常自动认领新创建 Z 的断言；同步更新原 Scene E(3) 以匹配“快照只提示不误清，需显式确认退场”的新铁律。

### 2. `R2-04`：区分“旧回复排清”与“活动正文已重载” + 超时/非读断连边界（`pump.rs`、`dispatch.rs`、`reducer.rs`、`store/mod.rs`）

- **问题根因（R5 §2.2）**：
  1. **补载本地标签时分页早发被尾页覆盖**：`InitialStateLoaded` 后若偏好含本地标签（`AwaitingPinnedHydration`），`pump.rs` 立刻释放分页栅栏并发出 `Older(T, 50, 10)`，随后补载完成才发 `SelectThread(T)`；Core FIFO 执行使 `40–49` 先到并消费 Transcript 槽，随后 `ThreadSelected(T)` 整页替换正文回 `50–89`，永久丢掉 `40–49`！
  2. **恢复超时后无确认边界仍让旧页占新槽**：`pump.rs:230-235,1436-1447` 在未收到 `InitialStateLoaded` 就超时 abort 时，失败交付并**同时清除了栅栏**；若通道未断、旧读 `10–19` 仍在 Core 队列，用户重发 `before=50` 时旧 `10–19` 满足 `19 < 50` 仍可抢占新槽！
  3. **非读命令先发现断连 / 非恢复期事件通道关闭**：`dispatch.rs:790-802` 仅在本次失败命令带 `read_track` 时排空读；`pump.rs:1876-1895` 仅在恢复失败且有栅栏时排空读；普通非读命令先报断连或空闲期事件通道关闭时，在途与排队的 Search/Page 读请求可能残留不报错！
- **修复要求**：
  1. **分离“旧包排清边界”与“活动正文装载边界”**：
     - `InitialStateLoaded` 确认后，`SearchCoordinator` 可解除栅栏（搜索不被 `ThreadSelected` 覆盖）；
     - `PageCoordinator` 在确认 `InitialStateLoaded` 后，若当前恢复状态仍处于 `AwaitingPinnedHydration` 或 `AwaitingActiveThreadReload`（即活动正文尚未完成重载，包括等待本地补载后再发 `SelectThread(T)`），**不得**对尚待重载的目标线程 `T` 提前派发排队分页（保持 `page_coordinator` 延后至 `recovery.stage == RecoveryStage::Idle` 且活动正文尾页已落地后再按最新有效游标提升派发！）；对于非正在重载的其他线程或无待重载目标（恢复已 `Idle`）时正常立即提升！
  2. **超时 abort 无快照确认时保留未确认活通道边界**：
     - 在 `SearchCoordinatorState` / `PageCoordinatorState` 增加独立状态（如 `unconfirmed_live_channel_lag: bool` 或保留隔离边界）：当恢复因超时 abort（未收到确认 `InitialStateLoaded` 且命令/事件通道未断连重置）时，`fail_fenced_reads_on_recovery_abort` 显式失败交付所有当前等待方并清掉 `fence_notice_active`（不留陈旧“已暂停”文案），**但保持 `unconfirmed_live_channel_lag = true`**（仅在真正收到确认 `InitialStateLoaded` 或通道断连重置 `fail_all_reads_on_disconnect` 时清零！）；
     - 当 `unconfirmed_live_channel_lag == true` 时：用户新发起的读请求走受控栅栏排队（或先触发恢复快照重同步，不直接裸发并裸占 `in_flight`），任何未跨过确认快照到达的旧 `TranscriptOlderPageLoaded` / `TranscriptNewerPageLoaded` / `ThreadsSearched` **绝不允许**消费新槽！
  3. **全路径断连排空读**：
     - `dispatch.rs` 中任何命令发送返回 `CommandSendError::Closed`（无论是否带 `read_track`）均调用 `fail_all_reads_on_disconnect` 排空并报错通知所有 Search/Page 等待方（同时清 `unconfirmed_live_channel_lag`）；
     - `pump.rs` 收到事件通道关闭（即使处于 `RecoveryStage::Idle`）亦无条件调用 `fail_all_reads_on_disconnect`。
  4. **回归测试（扩展 `r4_r2_04_*`）**：
     - 真实 FIFO 派发顺序测试（含本地标签 `AwaitingPinnedHydration` 路径 + 无标签直接 `AwaitingActiveThreadReload` 路径）：验证 `HydratePinnedThreads -> SelectThread(T) -> ThreadSelected(T)(50..89) -> 恢复 Idle -> 派发 Older(T, 50, 10) -> 40..49` 最终正文 `40..89` 完整连续且仅交付一次；同时覆盖 `UntilSeq` 与 `Newer`；
     - 覆盖“恢复超时 abort（未收快照）→ 立即重发 `before=50` → 旧 `10–19` 迟到”断言旧页被拒、绝不占新槽、新快照确认后 `40–49` 正常交付；
     - 覆盖“非恢复期普通非读命令先报断连”与“Idle 期事件通道关闭”断言在途/排队两域读全部清空并带明确错误。

### 3. `R2-05`：恢复期间普通切换 `SelectThread` / `OpenRemoteThread` 接入统一恢复受理与背压跟踪（`dispatch.rs`、`pump.rs`、`recovery.rs`、`store/mod.rs`）

- **问题根因（R5 §2.3）**：恢复处于 `AwaitingActiveThreadReload`（已受理 `Open(H,A)`）时，用户在两次泵之间经 `UiIntent::SelectThread` 快速切 `H/B` 再切回 `H/A`：`notify_recovery_target` 把 `A` 记了 1 份 `stale_remote_to_drain` 并把阶段命令态重置为 `PendingDispatch`，随后 `dispatch.rs` 以 `recovery: None` 发送普通 `Open(H,A)`，导致 `recovery_accepted_hook` 未被调用、阶段停留在 `PendingDispatch`；Core 取消前两个流只返回最终 `A` 的 `RemoteThreadOpened(H,A)` 时，`recovery.rs:788-838` 见 `PendingDispatch` 直接 `DropStale` 不补取 → 6s 假超时！
- **修复要求**：
  1. 在 `UiStore` 增加只读查询钩子 `recovery_active_reload_meta_hook: RefCell<Option<Rc<dyn Fn(&UiStore) -> Option<RecoveryCommandMeta>>>>`（由 `pump.rs` 在绑定 `driver` 时与 `recovery_target_sync_hook`/`recovery_accepted_hook` 一同安装；若 `driver` 正在借用则返回 `None` 由批内同步接管）；
  2. 在 `dispatch.rs` 派发 `UiCommand::SelectThread`、`UiCommand::SelectThreadAtSeq`、`UiCommand::OpenRemoteThread`（含 `handle_select_thread`、会话标签切换等所有触发 `notify_recovery_target` 的普通切换路径）时：调用 `notify_recovery_target` 之后、发送命令之前，调用 `query_active_reload_recovery_meta(ui, &cmd)`：若返回与该命令目标（本地 `thread_id` 或远端 `(host_id, thread_id)`）精确匹配的 `RecoveryCommandMeta`，则直接将该 `Some(rmeta)` 附着到本次 `dispatch_core_command_with_tracking` 调用！
  3. 如此该普通切换命令自动共享与恢复命令完全一致的：`recovery_accepted_hook` 受理登记（立刻转 `Accepted`）、背压队列 `is_recovery_meta_valid` 失效剪枝、以及 `DropAmbiguousAndRefetch` 有界确认补取！
  4. **回归测试（扩展 `r4_r2_05_*`）**：
     - 完整真实 `UiIntent::SelectThread` + 真实钩子驱动的 `A -> B -> A` 切换链（A 恢复已受理 → 切 B → 切回 A，模拟 Core 取消前两个流仅交付最终 A 的 `RemoteThreadOpened(H,A)`），断言阶段正确变为 `Accepted`、触发有界确认补取并最终收敛到 `A` 正文完整、`RecoveryStage::Idle`、无 6s 假超时；
     - 同时验证本地快速 `A -> B -> A` 与保留原有双溢出和 Idle 晚包断言。

### 4. `R2-06`：目标失效同步剪枝/拦截 `pending_backpressure` 中的普通导航命令（`dispatch.rs`、`reducer.rs`、`pump.rs`）

- **问题根因（R5 §2.4）**：等待补页期间用户点 `H/T`，普通 `OpenRemoteThread(H,T)` 因通道满进入 `pending_backpressure`（无 `recovery`/`read_track` 元数据）；随后同批 `[PinnedThreadsHydrated, PairedPeerRevocationUpdated(H)]` 撤权并收敛至 `B`，批内剪枝移除了新恢复命令，但批尾 `pump.rs:1973-1978` 重试 `pending_backpressure` 时仍把旧 `OpenRemoteThread(H,T)` 发给了 Core！移除配对与归档前的普通 `SelectThread` / `SelectThreadAtSeq` 同理！
- **修复要求**：
  1. 在 `dispatch.rs` 实现精确的普通导航命令有效性检查与清理函数：
     - `is_ordinary_navigation_command_valid(ui: &UiStore, cmd: &UiCommand) -> bool`：
       - 对 `UiCommand::OpenRemoteThread { host_id, thread_id, .. }`：要求 `host_id` 仍是未撤权的已配对主机，**且**当前活动目标/`latest_selection` 仍指向 `(Some(host_id), thread_id)`；
       - 对 `UiCommand::SelectThread { thread_id, .. }` 与 `UiCommand::SelectThreadAtSeq { thread_id, .. }`：要求 `thread_id` 未被归档/移除，**且**当前活动目标/`latest_selection` 仍指向 `(None, thread_id)`；
       - 其他一切命令（写操作、变更、非导航读）均返回 `true`，绝不干扰写队列次序与无关命令！
     - `prune_invalid_navigation_backpressure(ui: &UiStore) -> usize`：在目标失效/归档/撤权/移除配对/切换新目标时从 `ui.pending_backpressure` 中剔除失效的普通导航命令（同步清理其 `in_flight_remote_opens`）。
  2. 在 `converge_active_target_after_removal`（覆盖 `ThreadArchived`、`PairedPeerRevocationUpdated`、`PeerRemoved`）与 `notify_recovery_target` 处调用 `prune_invalid_navigation_backpressure(ui)`，**并且**在 `retry_backpressured_with` 发送前再次校验 `is_ordinary_navigation_command_valid(ui, &entry.command)`，不满足则直接丢弃绝不发送！
  3. **回归测试（扩展 `r4_r2_06_*`）**：
     - 在 3 种变更（撤权 / 移除配对 / 归档）× 真实背压场景中：先让普通 `OpenRemoteThread(H,T)` / `SelectThread(A)` / `SelectThreadAtSeq(A, seq)` 真实命中 `CommandSendError::Backpressure` 入 `pending_backpressure`（同时放一条无关写/配置命令验证保序不受影响），再投递同批 `[PinnedThreadsHydrated, Revocation/Removal/Archive]`，恢复发送容量后执行批尾 `retry_backpressured_commands` 与下一次定时重试；
     - 断言旧目标在批输出、`pending_backpressure` 与实际发送记录中均为 `0`，无关命令正常保序发送，新目标 `B` 必要加载恰好 1 次且恢复 `Idle`！

---

## 提交与回报
1. 运行 `rustfmt --edition 2024 --check` 覆盖全部 6 个白名单文件确认 `EXIT=0`；
2. 核对 `git status --short` 与 `git diff --name-only 36ddfc3f299a2bd87fec7e8d72d65efb0542a812..HEAD` 确认 100% 仅落在这 6 个文件内（严禁运行 cargo / rustc）；
3. 提交干净 commit 至 `wo/205f-stage1-r5-closure` 并回报精确 HEAD SHA 与 4 组 P1 的逐项改动摘要。
