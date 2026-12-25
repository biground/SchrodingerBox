# 独立代码审查任务书：`R-205e` R1（对抗性审查 `a96ff88..404d82e`）

## 1. 审查目标与基线

- **工单**：`205e`（F-Stage1 Round 4 四组残余 P1 + Prep-E 失效代最终收口）
- **Worktree 路径**：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench.worktrees\wo__205e-stage1-r4-closure`
- **分支**：`wo/205e-stage1-r4-closure`
- **基线 SHA**：`a96ff8887b911b8b4d9ca744979c87f78a140f1a`（`feat/nsh-migration`）
- **待审查精确 HEAD SHA**：`404d82efa23faa873c62f2e86651ec8937d5939d`
- **必读参考文档**：
  1. `C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\F-Stage1\AUDIT_REPORT_R4.md`（GPT 6.3 Astra Ultra R4 全部 4 组 P1 与 §3 Prep-E 要求）
  2. `C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\205e\DISPATCH.md`
  3. `C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\205e\REVIEW_DIFF_R1.patch`

## 2. 主监督 S 串行验证事实（供核对，审查者严禁运行 cargo/rustc）

- **白名单（仅 7 个既有共享父文件）**：`store/mod.rs`、`bridge/{dispatch,pump,recovery,reducer,mod}.rs`（`mod.rs` 仅改测试区）、`contracts/viewport.rs`；`205a`/其他 35 个冻结文件零改动。
- **`rustfmt --edition 2024 --check`**（7 文件）：`EXIT=0`
- **`CARGO_BUILD_JOBS=2 cargo test -p workbench-app-nsh --locked`**（连续 3 次默认多线程）：3/3 均为 **`92 passed; 0 failed; 0 ignored`**（~0.27s）
- **`CARGO_BUILD_JOBS=2 cargo check -p workbench-app-nsh --bins --tests --locked`**：`EXIT=0`，`workbench-app-nsh` **0 warnings**

## 3. 逐项对抗审查重点（请按 GPT 6.3 Astra Ultra 级别反例标准狠查）

1. **`R2-03`（真 3 态 `ExpiredAwaitingVerification` + 人工放行后防串稿 + 无通道/直连断连回滚 + 未匹配本地创建保护）**：
   - 核查受理前（`QueuedUnaccepted`）是否仍绝不超时、取消/无通道/直连断连是否原子清槽并回滚 `latest_selection`；
   - 核查 15s 超时与 `Lagged`/恢复不明是否真正迁移至 `ExpiredAwaitingVerification` 且阻断不可区分再次创建；
   - 核查用户经 `finish_expired_pending_create_verification` 人工解锁后再编辑 v2 提交同 `(H, W)` 创建 Y 时，迟到 X 是否**严格**先扣减 `unresolved_expired_remote_creates[(H, W)]`、仅更新摘要、绝不认领 Y、绝不清 v2 草稿、绝不改选 X；检查计数是否有泄漏、溢出或漏清理场景（如 `CoreEvent::Error`、远端快照对账、跨 host 隔离）；
   - 核查本地 `PromptSubmitted { created_new_thread: true }` 在 `pending == None` / `ExpiredAwaitingVerification` / 版本键不匹配时是否绝对不前景激活、不清草稿、不驱逐当前会话；核查是否误伤 `created_new_thread == false` 的正常跟进发言；
   - 核查对旧测试（如 `r_205c_p2_boundary_regression_suite`）的断言更新是否合理、未削弱原不变量。
2. **`R2-04`（Lagged 后同步本地读 FIFO 快照栅栏 + `page_size == 0` 入口归一 + 断连清空排队后继）**：
   - 核查 `page_size == 0` 在 `SearchThreads` 与 `DispatchCore(SearchThreads)` 两条入口是否均归一为 `>= 1`；
   - 核查 `Lagged` 后栅栏是否严密阻断**全部**栅栏前晚到回复（正/反重叠游标 `Older`/`Newer`、空页、`UntilSeq`、两域同参数搜索、旧 `CoreEvent::Error`），绝不触碰任何槽位或改模型；
   - 核查栅栏仅在 `RecoveryDriver` 对本轮 `InitialStateLoaded` 返回 `Accept` 后解除，并恰发 1 次最新有效后继（附完整 `ReadTrackMeta`）；核查连续两次 `Lagged`、或恢复失败/超时回 `Idle` 时栅栏如何解除且排队请求显式失败交付（不挂死）；
   - 核查断连（`Disconnected` / `!has_live_command_transport`）是否真正向两个消费域的排队后继显式失败交付并清空槽位，通道恢复后新请求立即可发。
3. **`R2-05`（活动会话重载 `ThreadSelected` / `RemoteThreadOpened` 确认补取与 FIFO 排清）**：
   - 核查本地 `stale_local_to_drain` 在 Gen `N` 确认 `InitialStateLoaded` 被 `Accept` 时清空 `< N` 代旧记录是否严格安全（不会漏杀同代目标变更后仍未回包的旧请求），且同代/目标切换下的 `DropAmbiguousAndRefetch` 是否按上限 16 有界收敛；
   - 核查异步远端 `stale_remote_to_drain` 是否**绝不**被本地 `InitialStateLoaded` 误清空，且在双重 `Lagged` 后收到唯一新 `RemoteThreadOpened(H, T)` 时通过 `DropAmbiguousAndRefetch` 正确重发并由下一份确认回包收敛至 `Idle`；
   - 核查恢复期间更换目标、背压未受理时来包、以及恢复失败转 `Idle` 后迟到旧 `ThreadSelected` / `RemoteThreadOpened` 的隔离保护。
4. **`R2-06`（泵批次内即时同步恢复目标与命令剪枝 + 归档防误驱逐后继）**：
   - 核查 `PumpDriver::process_stamped_frames_with_budget` 每帧后及返回前消费 `pending_recovery_target` 是否彻底解决 `try_borrow_mut()` 失败导致的延迟到下批问题；
   - 核查同批 `[PinnedThreadsHydrated, PairedPeerRevocationUpdated / PairedPeerRemoved / ThreadArchived]` 及反序时，`outcome.recovery_commands`、`outcome.post_ack_commands`、`outcome.commands` 与实际发送通道中是否 **0 次**发出已撤权/移除/归档旧目标命令，且 `command_read_metas` 索引严格同步不错位！
   - 核查 `B` 已驻留（0 次冗余加载 + `Idle`）、`B` 未驻留（恰 1 次 `SelectThread(B)` 且可结束恢复）、无 `B`（回新稿 + `Idle`）全部 3 种形态；核查 `ThreadArchived` 在调用 `apply_threads_archived` 前清 `model.active_thread_id = None` 是否无副作用地保留了已驻留后继 `B` 的缓存且不影响归档统计/未归档场景。
5. **`Prep-E` 失效代闭环与测试锁纪律**：
   - 核查 `GhostPresentReceipt.invalidation_generation` 与 `GhostPresentTracker` 在失焦/遮挡/切窗再恢复后“先用完全相同 `GhostPresentKey` 重登记 → 旧帧 11 先到 → 新帧 11 后到”场景是否 100% 拒旧放新且不多丢帧；
   - 核查 `LatencyTestGuard` 锁序（先 `PrefsTestGuard` 后 `LatencyTestGuard`）与新增 5 组测试是否存在未持锁修改全局状态或断言弱于实现的问题。

## 4. 纪律与输出要求

- **严格只读**：严禁修改任何业务源码、Git 状态或运行 `cargo`/`rustc`/格式化器。
- **报告落盘路径**：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\205e\REVIEW_R1.md`
- **报告头部必须明确给出**：`verdict`（`approve` / `approve_with_notes` / `request_changes`）、`checked_commit_sha: 404d82efa23faa873c62f2e86651ec8937d5939d`、P0 / P1 / P2 精确清单。
