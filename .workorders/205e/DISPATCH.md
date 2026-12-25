# 派工任务书：`205e` — F-Stage1 Round 4 四组残余 P1 + Prep-E 失效代一次性彻底收口

- **工作目录（独立 Worktree）**：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench.worktrees\wo__205e-stage1-r4-closure`（分支 `wo/205e-stage1-r4-closure`，切自 `feat/nsh-migration @ a96ff8887b911b8b4d9ca744979c87f78a140f1a`）
- **权威审计输入**：**开工前必完整阅读** `C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\F-Stage1\AUDIT_REPORT_R4.md`（§2.1–§2.4、§3、§4）！
- **严格可写白名单（仅限以下 7 个既有共享父文件，增删新文件或改其他任何路径一律视为越界）**：
  1. `crates/app-nsh/src/store/mod.rs`
  2. `crates/app-nsh/src/bridge/dispatch.rs`
  3. `crates/app-nsh/src/bridge/pump.rs`
  4. `crates/app-nsh/src/bridge/recovery.rs`
  5. `crates/app-nsh/src/bridge/reducer.rs`
  6. `crates/app-nsh/src/contracts/viewport.rs`
  7. `crates/app-nsh/src/bridge/mod.rs`（仅改动 `#[cfg(test)] mod tests` 区域）
  - **绝对零变动**：`205a` 全部文件（`Cargo.toml`、`Cargo.lock`、`crates/app-nsh/Cargo.toml`、`crates/app-nsh/build.rs`、`third_party/nsh/**`）、`features/**`、`crates/{app,core,cli,relay}/**` 及其他 35 个冻结父文件**一个字节都不许动**！
- **绝对红线**：
  - **严禁运行任何 `cargo` / `rustc` 命令**（编译与多线程测试由主监督 S 统一串行跑 `CARGO_BUILD_JOBS=2` 并回传）；
  - 允许运行 `rustfmt --edition 2024 --check` 检查上述 7 个 `.rs` 文件与 `git status`/`git diff`/`git commit`；
  - 保留 R2-01、R2-02、R2-07、Prep-A/B/C/D、退出封口、零可见行守卫及全部既有 87 项测试行为无回退（仅当旧断言显式冲突新三态/FIFO栅栏不变量时同步升级该旧断言并说明）。

---

## 一、四组必须彻底清零的 P1（逐条对应 `AUDIT_REPORT_R4.md §2`）

### 1. `R2-03`：补齐真正 3 态 `PendingCreateLifecycle::ExpiredAwaitingVerification` + 无通道/直连断连回滚 + 未匹配本地创建保护（`store/mod.rs`, `dispatch.rs`, `reducer.rs`, `pump.rs`）
对应 `AUDIT_REPORT_R4.md §2.1` 全部反例：
1. **真正 3 态 `PendingCreateLifecycle`**：
   - 在 `store/mod.rs` 的 `PendingCreateLifecycle` 中新增第 3 态：
     ```rust
     ExpiredAwaitingVerification {
         command_id: u64,
         accepted_at: std::time::Instant,
         expired_at: std::time::Instant,
         reason: String,
     }
     ```
   - 在 `PendingThreadCreate` 上保存 `prev_latest_selection: LatestSelectionTarget`（提交前原选择，用于无通道/直连断连/队列取消时原子回滚！）。
   - `expire_timed_out_pending_thread_create(ui, now)` 与 `clear_pending_thread_create_on_recovery`（改名/升级为 `mark_pending_thread_create_uncertain_on_recovery(ui, recovery_started_at, now)`）：
     - 处于 `QueuedUnaccepted` 时绝不超时（保持现有未受理 20 秒测试全通过）；
     - 处于 `AcceptedAwaitingReply` 超 15 秒或遇 `Lagged`/恢复导致结果不明时，**绝不直接清空槽位**，而是将其状态迁移为 **`ExpiredAwaitingVerification`**（保留原 `host_id` / `shared_workspace_id` / `draft_key` / `origin_draft_key` / `draft_version` / `preexisting_remote_thread_ids` / `selection_gen`），并记录用户可见提示；
   - **处于 `ExpiredAwaitingVerification` 期间的严格行为**：
     - 阻止任何新的不可区分创建（单槽占位，再次 `SubmitDraft` 新建直接返回明确待核验提示，**不发送**任何新创建命令，**不修改** `latest_selection`，**不覆写**待核验槽，用户 v2 草稿完好保留！）；
     - 若迟到的 `RemoteThreadOpened(H, W, T)`（未在 `preexisting_remote_thread_ids` 中）到达，由于 Core 协议不含 `draft_key`/`draft_version`/`command_id` 无法证明归属：**只补远端摘要，绝不清当前草稿（如 v2）、绝不切活动会话/标签/焦点、绝不改 `latest_selection`**，同时将此次迟到结果记为已对账并结束 `ExpiredAwaitingVerification`；
     - 若迟到的本地 `PromptSubmitted { created_new_thread: true }` 在 `ExpiredAwaitingVerification` 期间到达：同样**只补后台摘要**，不清除不匹配版本（如 v2）的草稿、不抢占焦点，若匹配该待核验来源则结束 `ExpiredAwaitingVerification`；
     - 若收到对应创建的 `CoreEvent::Error`：确认失败，干净释放 `ExpiredAwaitingVerification`（不伤当前草稿）。
   - **可结束的核验流程（防永久锁死）+ 人工放行后的远端防串稿护栏**：
     - 提供公开且可测的核验结束入口（如 `finish_expired_pending_create_verification(ui)` 及在 `UiStore` 的配套方法，同时支持 `UiIntent::Custom { domain: "composer", action: "finish_expired_create_verification" }`，且当远端同目标在 `expired_at` 后收到权威 `RemoteHostThreadsLoaded`/`InitialStateLoaded` 新快照发现新增线程时也可自动对账结案但不清 v2 草稿）；
     - **关键防串稿（精确闭合 R4 §2.1 反例 1→3）**：当用户经 `finish_expired_pending_create_verification` 在**尚未收到 X 的 `RemoteThreadOpened` 或 `CoreEvent::Error`** 时显式放弃等待并解锁单槽，在 `UiStore` 上对 `(host_id, shared_workspace_id)` 递增 `unresolved_expired_remote_creates: BTreeMap<(String, String), usize>`（若此时后续提交了同 `(H, W)` 的 v2 创建 Y，则只要 `unresolved_expired_remote_creates[(H, W)] > 0`，先到的无关联 `RemoteThreadOpened` `X` 必须先扣减该待消歧计数并**仅作为后台摘要处理，绝不认领 Y 的等待槽、绝不按 Y 的键/v2 清稿、绝不切换选中 X**！待 Y 失败则 v2 完整保留，待 Y 晚到且计数已归零再正常核验 Y！）。
2. **无通道 / 首次发送直连断连不假受理且回滚选择（`dispatch.rs:93-115, 716-723, 2832-2850`）**：
   - `send_command_with_backpressure` 在 `!has_live_command_transport`（无 `core` 且无 `command_sink`）时，**严禁调用 `on_command_accepted`**，必须返回 `Disconnected` 并释放 `pending_thread_create` + 回滚 `latest_selection` 到 `prev_latest_selection`！
   - 首次发送即 `Disconnected` 时，同样原子清理 `pending_thread_create` 并把 `latest_selection` 恢复为 `prev_latest_selection`！
   - 取消排队中的 `QueuedUnaccepted` 创建时，若 `latest_selection` 仍指向该取消的 `selection_gen`，同样回滚为 `prev_latest_selection`。
3. **无匹配等待项或版本不匹配的本地 `PromptSubmitted { created_new_thread: true }` 保护（`reducer.rs:862-902, 929-958`）**：
   - 仅当存在 `PendingCreateLifecycle::AcceptedAwaitingReply` 的本地 `PendingThreadCreate` 且 `origin_draft_key` 与 `draft_version` 均匹配时，才执行前景激活与清稿；
   - 若 `pending_thread_create` 为 `None`、为 `ExpiredAwaitingVerification`、或版本/键不匹配（即使当前停在本地 `NewThread` 页），一律走**后台摘要插入路径**，绝不激活切走、绝不清当前草稿、绝不驱逐当前会话！
   - *(检查既有 `bridge/mod.rs` 单测，若有仅注入 `PromptSubmitted` 未先建 `pending` 的旧测试，确认语义并确保不误伤合法非创建 `created_new_thread == false` 分支；`bridge/mod.rs:5398-5408` 的超时断言按新 3 态不变量升级。)*

---

### 2. `R2-04`：Lagged 后同步本地读的 FIFO 快照栅栏 + `page_size == 0` 入口归一 + 断连排空排队后继（`store/mod.rs`, `dispatch.rs`, `pump.rs`, `recovery.rs`, `reducer.rs`）
对应 `AUDIT_REPORT_R4.md §2.2` 全部反例：
1. **入口参数归一（`dispatch.rs`）**：
   - 在 `UiIntent::SearchThreads` / `UiIntent::DispatchCore(CoreCommand::SearchThreads)` 与 `SearchCoordinatorState` 共享入口将 `page_size` 统一归一为 `page_size.max(1)`（对齐 Core `K/store/search.rs`），彻底杜绝 `page_size == 0` 导致回包永久无法匹配。
2. **Lagged 后读请求 FIFO 确认快照栅栏（彻底闭合重叠游标、反向 Newer、空页、UntilSeq、双域相同搜索参数、旧错误晚到）**：
   - Core 在单命令循环按 FIFO 同步处理 `SearchThreads`、`LoadOlderTranscriptPage`、`LoadNewerTranscriptPage`、`LoadTranscriptUntilSeq` 与 `LoadInitialState`。
   - **当 `Lagged` 发生时**：
     - 若存在已受理 `in_flight` 搜索或分页（或恢复进入 `AwaitingInitialState`），不要在 `Lagged` 当帧立刻派发后继读请求！
     - 在 `SearchCoordinatorState` / `PageCoordinatorState` 上设置显式栅栏状态（如 `lagged_fence_until_initial_snapshot: bool`），释放并 bump 旧 `in_flight`（仍保留同消费域与异消费域的最新有效 `queued_*` 后继，并按 `P1-01` 把同消费域后继的 `generation` 从 `prev_gen` 同步更新为 `next_gen`），把最新后继暂留在 `queued_*` 槽中**暂不发送**。
     - **栅栏生效期间（确认的 post-Lagged `InitialStateLoaded` 被 `RecoveryDriver` `Accept` 之前）**：
       - 任何到达的 `SearchResults`、`TranscriptPageLoaded`（含重叠游标 10–19 vs 50、反向 Newer、空页、`UntilSeq`、同参数搜索）或读请求 `CoreEvent::Error`，均 100% 源自 `LoadInitialState` 之前的旧命令 → 在 `reducer` / `pump` 入口**一律直接丢弃，绝不触碰任何槽位或修改模型**！
       - 栅栏生效期间新发起的搜索或分页也仅更新最新 `queued_*`（不绕过栅栏提前发出）。
     - **解除栅栏边界**：
       - 当 `RecoveryDriver` 对本轮 `Lagged` 后的 `InitialStateLoaded` 返回 **`Accept`** 的那一刻：Core FIFO 保证全部 `Lagged` 前的同步本地读回复均已在它之前结束（到达且已被丢弃，或已被 `Lagged` 跳过）！
       - 立即解除 `lagged_fence_until_initial_snapshot = false`，并在该步 `outcome` 中一次性提升并派发最新有效的 `queued_*` 搜索（至多 1 条）与 `Older`/`Newer` 分页（各至多 1 条，附完整 `ReadTrackMeta`）！
       - 若恢复失败/超时退出回 `Idle` 而从未拿到确认 `InitialStateLoaded`：解除栅栏并对所有被暂留的 `queued_*` 显式失败交付（写 `last_error`、清 `queued_*` 与 `active_*`、bump 信号），绝不永久挂起！
3. **断连时对已排队异域后继的明确失败交付（`dispatch.rs:716-723, 941-958`）**：
   - 当 `Disconnected` 或 `!has_live_command_transport` 释放 `in_flight`/`pending_dispatch` 时，**同时显式失败交付并清空**搜索与分页协调器中所有滞留的 `queued_*`（设置明确 `last_error = Some("后台核心命令通道已断开")`、清空 `queued_*` 与 `active_search`/`active_page_request`、bump `search_rev`/`transcript_rev`），确保两个消费域绝不默默滞留死等；通道恢复后新请求立即可正常派发。

---

### 3. `R2-05`：活动会话重载（`ThreadSelected` / `RemoteThreadOpened`）纳入有界确认机制（`recovery.rs`, `pump.rs`）
对应 `AUDIT_REPORT_R4.md §2.3` 全部反例：
1. **本地活动会话重载（`ThreadSelected(T)`）**：
   - **FIFO 证明排清**：Core 同步 FIFO 执行本地 `SelectThread(T)` 与 `LoadInitialState`。当 `RecoveryDriver` 在 Gen `N` 真正 **`Accept`** 了一份确认新鲜的 `InitialStateLoaded` 时，所有 Gen `< N`（发在 Gen `N` `LoadInitialState` 之前）受理的本地 `SelectThread` 要么已经早于这份 `InitialStateLoaded` 回包、要么已在之前的 `Lagged` 中丢失 → 此时可安全清空来自 `< N` 代的 `stale_local_to_drain`（不再误杀 Gen `N` 的唯一有效 `ThreadSelected(T)`！）。
   - **同代/目标切换有界确认补取（`DropAmbiguousAndRefetch`）**：把 `stale_local_to_drain` 升级为按 `thread_id` 计数（上限 `MAX_STALE_DRAIN_PER_STAGE = 16`），若 `AwaitingActiveThreadReload` 收到匹配当前 `target_local_thread` 的 `ThreadSelected` 且该 `thread_id` 仍有 `stale_count > 0`：
     - 目标不匹配 → `DropStale`；
     - 命令尚未受理（背压中）→ 扣减并 `DropStale`；
     - 命令已受理且 `stale_count > 0` 且 `confirm_refetch_count < MAX_CONFIRM_REFETCHES_PER_STAGE` → 扣减 `stale_count`、递增 `confirm_refetch_count`、返回 **`DropAmbiguousAndRefetch(SelectThread(T))`**（绝不再无条件 `DropStale` 后空等 6 秒超时！）。
2. **远端活动会话重载（`RemoteThreadOpened(H, T)`，异步、不可靠本地快照排清）**：
   - `stale_remote_to_drain` 升级为按 `(host_id, thread_id)` 计数（上限 `MAX_STALE_DRAIN_PER_STAGE = 16`），**不随本地 `InitialStateLoaded` 清空**（因为远端 RPC 是异步的！）。
   - 在 `AwaitingActiveThreadReload` 阶段收到匹配当前 `target_remote == Some((H, T, sws))` 的 `RemoteThreadOpened(H, T)`：
     - 目标不匹配 → `DropStale`；
     - 命令尚未受理（背压中）→ 扣减并 `DropStale`；
     - 命令已受理且 `stale_count > 0` 且 `confirm_refetch_count < MAX_CONFIRM_REFETCHES_PER_STAGE` → 扣减 `stale_count`、递增 `confirm_refetch_count`、重置 `stage_deadline`、返回 **`DropAmbiguousAndRefetch(OpenRemoteThread { host_id: H, shared_workspace_id: sws, thread_id: T })`**；下一份确认回包命中 `stale_count == 0` → **`Accept`**！
     - 同步确保 `pump.rs` 处理 `AwaitingActiveThreadReload` 的 `DropAmbiguousAndRefetch` 时，将重发命令推入 `outcome.recovery_commands` 并经 `dispatch_recovery_command` / `record_command_accepted` 走统一背压与受理校验。
3. **Idle 防护一致**：在恢复失败/超时转 `Idle` 时，对仍未排清的过期远端/本地恢复目标保留与初始/补页一致的防污染保护（或避免将已放弃的恢复回包错当成当前恢复成功）。

---

### 4. `R2-06`：泵批次内即时同步恢复目标与命令剪枝（`pump.rs`, `recovery.rs`, `reducer.rs`, `store/mod.rs`）
对应 `AUDIT_REPORT_R4.md §2.4` 全部反例：
- 根因已定位：`pump.rs:1479-1489` 在整批 `process_stamped_frames_with_budget` 期间持有 `driver_loop.borrow_mut()`，导致同批内第二帧（`PairedPeerRevocationUpdated` / `PairedPeerRemoved` / `ThreadArchived`）回调 `sync_recovery_target` 时 `try_borrow_mut()` 失败，直到下批开头才消费 `pending_recovery_target`，结果本批已生成的 `OpenRemoteThread(H, T)`（或旧 `SelectThread(A)`）照样通过剪枝并被实际派发！
- **精确修复**：
  1. 在 `PumpDriver::process_stamped_frames_with_budget` 内部（此处直接持有 `&mut self`，无需 `try_borrow_mut`！）：
     - **每一帧 `reduce` 之后**，以及**返回 `outcome` 之前**，立即调用 `self.consume_pending_recovery_target_in_batch(ui, &mut outcome)`；
     - 该方法直接取出 `ui.take_pending_recovery_target()`：
       - 立即更新 `self.recovery.update_active_target(new_local, new_remote)`；
       - **立刻剪除 `outcome.recovery_commands`、`outcome.post_ack_commands` 以及 `outcome.commands` 中指向已被撤销/移除/归档旧目标的 `OpenRemoteThread` / `SelectThread` 命令**（同时保持 `outcome.command_read_metas` 索引严格对齐！）；
       - 若当前正处于 `AwaitingActiveThreadReload`：
         - 若新目标为 `None`（无可用后继，已收敛回新稿）→ 直接结束恢复到 `Idle`（不发出任何旧目标加载，不悬空等超时）；
         - 若新目标为本地 `B` 且 `B` 已驻留（`transcript_loaded == true`）→ 直接结束恢复到 `Idle`（不重复发 `SelectThread(B)`）；
         - 若新目标为本地 `B` 且 `B` 未驻留（`transcript_loaded == false`）→ 检查 `outcome.commands` / `outcome.recovery_commands` 中是否已有针对 `B` 的加载：若 `reducer` 刚发了普通 `SelectThread(B)`，将其升级/统一归入 `outcome.recovery_commands`（确保**恰发 1 次 `SelectThread(B)`**，绝不发 0 次也不发 2 次！）；若尚未发出，则补发 1 条 `RecoveryCommand(SelectThread(B))`！
         - 新目标为其他有效远端目标同理去重确保恰发 1 次；
  2. 在 `pump.rs:1508-1518` 实际派发 `outcome.commands` / `outcome.recovery_commands` 前，再次核验（如先确保 `driver_loop.borrow_mut().consume_pending_recovery_target_in_batch(...)` 已清零且 `is_command_valid` / 活跃目标校验通过），杜绝任何已撤权/已移除/已归档旧目标逃逸到发送通道！

---

### 5. `Prep-E` 父接口完全闭环（`contracts/viewport.rs` + `LatencyTestGuard` 顺手清 `N-01`）
对应 `AUDIT_REPORT_R4.md §3` 及 `R-205d R3 N-01`：
1. 在 `GhostPresentReceipt` 新增 `pub invalidation_generation: u64`（全仓仅 `contracts/viewport.rs` 与 `bridge/mod.rs` 测试构造它，0 破坏外部文件！）；
2. `GhostPresentTracker`：
   - `pending_by_owner` 记录 `(GhostPresentKey, u64)`（登记时刻的 `self.invalidation_generation`）；
   - `confirm_presented(&mut self, receipt: GhostPresentReceipt) -> bool` 额外强校验：`receipt.invalidation_generation == self.invalidation_generation && receipt.invalidation_generation == pending_invalidation_generation`；
   - `is_presented` / `is_presented_for` 同样校验已呈现回执的 `invalidation_generation == self.invalidation_generation`；
   - 效果：即使失焦/遮挡/切窗再恢复后，调用方用**完全相同的 `GhostPresentKey`** 先重新登记、失焦前发出的旧帧 11（`invalidation_generation = g`）先到 → **100% 必拒**；随后新帧 11（`invalidation_generation = g + 1`）到达 → **立刻通过**（零多丢帧）！
3. `bridge/mod.rs` 的 `LatencyTestGuard::acquire` 与 `Drop` 顺手补上 `crate::contracts::set_ghost_present_hook(None)` 与 `crate::contracts::set_ghost_present_receipt_hook(None)`（彻底消除 `R-205d` R3 `N-01`），且所有新增涉及全局延迟/偏好/视口钩子的测试均严格遵循先 `PrefsTestGuard` 后 `LatencyTestGuard` 锁序！

---

## 二、必补回归测试（在 `crates/app-nsh/src/bridge/mod.rs` 新增，严格对应 `AUDIT_REPORT_R4.md` 全部反例）

1. **`r4_r2_03_expired_verification_taint_guard_no_transport_disconnect_and_unmatched_local`**：
   - H/W 同目标 v1 已受理 → 15s 超时进入 `ExpiredAwaitingVerification`（不断言为空！）→ 编辑 v2 后直接提交 Y 被阻断（`actual_creates == 1`，v2 完好）；
   - 场景 A：待核验期晚到 X → 仅更新摘要、v2 完好、不改选、结束待核验；
   - 场景 B：恢复后结果不明进入 `ExpiredAwaitingVerification` → 用户经 `finish_expired_pending_create_verification` 显式结束核验并提交 v2 (Y) → 晚到 X 先到仅消歧并补摘要，**绝不认领 Y、绝不清 v2、绝不切选 X** → 随后 Y 返回 `CoreEvent::Error` → Y 清理且 **v2 草稿与保存回执完好**；
   - 场景 C：无通道（无 core 且无 sink）与首次发送即 `Disconnected` 提交新建 → 不假受理、`pending_thread_create` 清空、`latest_selection` 精确回滚到提交前目标；
   - 场景 D：本地 `PromptSubmitted { created_new_thread: true }` 在 `pending == None` 或版本不匹配时（即使停在本地新稿页）→ 仅补后台摘要，不激活、不清当前本地新稿；
   - 保留既有未受理 20 秒不超时测试通过。
2. **`r4_r2_04_lagged_fifo_snapshot_fence_overlapping_pages_same_search_zero_page_size_and_disconnect`**：
   - 正/反游标重叠：`Inspector` `in_flight` `Older(T, before=20, limit=10)` + `Transcript` `queued` `Older(T, before=50, limit=10)` → `Lagged` 后 `Transcript` 被栅栏暂留（未提前发）→ 迟到旧页 `10..=19`（满足 `19 < 50`！）到达被栅栏直接丢弃 → 确认 `InitialStateLoaded` 到达解除栅栏并恰发 1 次 `Older(T, before=50)` → 真新页 `40..=49` 正确写入 `Transcript` 且序号连续、无中间缺页；
   - 同步验证 `Newer` 反向重叠、空页、`UntilSeq`、双域（Sidebar/Palette）完全相同搜索参数 + 旧 `CoreEvent::Error` 晚到；
   - `page_size == 0` 归一为 `1` 后正常匹配 Core 回包；
   - 断连时已有异域排队后继 → 明确失败交付并清空两个域槽位（零死等），通道恢复后新请求立即正常发送。
3. **`r4_r2_05_active_thread_reload_double_lag_local_and_remote_confirm_refetch`**：
   - 真实容量 1/2 `EventSubscriptionRegistry`：
     - 本地同一活动目标 `T`：Gen 1 `SelectThread(T)` 已受理，其 `ThreadSelected(T)` 恰好触发第 2 次 `Lagged` 被跳过 → Gen 2 完成快照后仅有一份新 `ThreadSelected(T)` → 成功收敛到 `Idle` 且正文更新，无 6s 假超时；
     - 远端同一活动目标 `(H, T)`：Gen 1 `OpenRemoteThread(H, T)` 已受理，第 2 次 `Lagged` 跳过旧回包 → Gen 2 收到唯一新回包触发有界 `DropAmbiguousAndRefetch` → 下一份确认回包成功收敛到 `Idle`；再测旧+新均到、以及恢复期间换目标（旧目标直接被排除）。
4. **`r4_r2_06_intra_batch_recovery_target_sync_revocation_removal_archive`**：
   - 单批事件序列 `[PinnedThreadsHydrated, PairedPeerRevocationUpdated(H)]` 与反序 `[PairedPeerRevocationUpdated(H), PinnedThreadsHydrated]`，以及轮换 `PairedPeerRemoved(H)`、`ThreadArchived(A)`，覆盖 `B 已驻留`、`B 未驻留`、`无 B（回新稿）` 全部组合；
   - 严格断言：**`outcome` 输出与实际发送命令通道中 `OpenRemoteThread(H, T)` / 旧 `SelectThread(A)` 均为 0 次**，六处状态（活动标签、模型活动 ID/远端视图、`latest_selection`、恢复目标、偏好、保留集）完全一致，必要新加载（如未驻留 B）**恰好 1 次**且可顺利结束恢复！
5. **`r4_prep_e_same_key_reregister_invalidation_generation_guard`**：
   - 确认帧 10 → 候选 K 登记 → 失焦 → 重聚焦 → **先用完全相同的 K 重新登记** → 失焦前旧帧 11（旧 `invalidation_generation`）先到 → 必拒（`is_presented == false`）→ 新帧 11（新 `invalidation_generation`）到达 → 立刻通过（`is_presented == true`）！
   - 同样覆盖遮挡→解除遮挡、切窗→切回场景。

---

## 三、收尾自检与提交要求

1. 对 7 个修改文件运行 `rustfmt --edition 2024 --check` 确认退出码 `0`；
2. 核对 `git status --short` 与 `git diff --name-only a96ff88..HEAD` 确认 **100% 仅限上述 7 个文件**，绝无 `205a`/其他文件误改；
3. **严禁运行 `cargo`/`rustc`**；提交干净 commit 到 `wo/205e-stage1-r4-closure`，回报精确 HEAD SHA 与 5 项闭合证据摘要。
