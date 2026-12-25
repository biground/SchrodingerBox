# 派工任务书：`205g` — F-Stage1 Round 6 四组根因最终收口（放行 Stage 2）

- **Worktree（必须严格在此目录修改并提交）**：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__205g-stage1-r6-closure`
- **分支 / 基线**：`wo/205g-stage1-r6-closure`，切自 `feat/nsh-migration @ f2415ffceb74cfbe082afeaafdeaadf19109477e`
- **必读依据**：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\F-Stage1\AUDIT_REPORT_R6.md`
- **严格白名单（仅限以下 6 个共享父文件，严禁触碰任何其他文件、contracts/features/shell/build/Cargo/third_party）**：
  1. `crates/app-nsh/src/bridge/dispatch.rs`
  2. `crates/app-nsh/src/bridge/mod.rs`（仅修改 `#[cfg(test)] mod tests`，不改生产导出）
  3. `crates/app-nsh/src/bridge/pump.rs`
  4. `crates/app-nsh/src/bridge/recovery.rs`
  5. `crates/app-nsh/src/bridge/reducer.rs`
  6. `crates/app-nsh/src/store/mod.rs`
- **绝对红线**：
  - **严禁运行任何 `cargo` / `rustc` 命令**（编译与多线程单测由主监督 S 统一串行执行并回传）；
  - 允许运行 `rustfmt --edition 2024 --check` 检查修改的 `.rs` 文件与 `git status`/`git diff`/`git commit`；
  - 严禁调用任何交互式提问工具；
  - 所有涉及 `UiStore` / 全局偏好的测试必须持有 `PrefsTestGuard`（严格先于 `LatencyTestGuard`）。

---

## 四组根因精确修复方案（必须 100% 闭合 `AUDIT_REPORT_R6.md §2` 全部反例并根除同类缺陷）

### 1. `R2-03`：保留普通/恢复打开来源标记，禁止已切走的显式打开消耗创建保护 + 类型化提示标记（`reducer.rs`、`dispatch.rs`、`pump.rs`、`store/mod.rs`）

- **根因（R6 §2.1）**：`reducer.rs:1892-1895` 移除了 `in_flight_remote_opens` 却丢弃了返回值；用户点击第二页老会话 `U`（已登记 `in_flight_remote_opens`）但在回包前切回 `NewThread`，此时 `explicitly_selected_remote == false`，`reducer.rs:2052-2078` 误将 `U` 当成过期创建 `X` 的结果弹出 `X`！
- **根治方案**：
  1. **全路径登记 `in_flight_remote_opens`**：确保所有主动打开远端线程路径——点击（`UiIntent::SelectThread`）、会话标签切换（`dispatch_select_for_tab_key`）、`DispatchCore(OpenRemoteThread)`、以及 `pump.rs` 派发恢复 `OpenRemoteThread`——在发送前均向 `ui.in_flight_remote_opens` 登记 `(host_id, thread_id)`（注意背压丢弃时由 `prune_invalid_navigation_backpressure` 同步清理，或与 `in_flight_remote_opens` 对齐）。
  2. **`RemoteThreadOpened` 保留来源判定**：
     - 捕获 `let was_in_flight_open = ui.in_flight_remote_opens.borrow_mut().remove(&(host_id.clone(), tid.clone()));`；
     - 令 `let from_known_open = explicitly_selected_remote || was_in_flight_open;`；
     - 当 `from_known_open` 为 `true` 时：
       - **绝不**清除 `ExpiredAwaitingVerification` 槽，**绝不**弹出 `unresolved_expired_remote_creates`，**绝不**写入 `observed_tainted_remote_ids` 或 `reconciled_expired_remote_ids`；
       - 若 `explicitly_selected_remote == true`，按现有逻辑正常打开；
       - 若 `!explicitly_selected_remote`（用户已在回包前切回 `NewThread` 或其他会话），**仅更新侧栏摘要**（`remote_host_states` + `dirty.sidebar = true`），**绝不**认领任何在途创建、**绝不**清草稿/改选/切活动视图！
  3. **顺带清零 R-205f R2 唯一 P2**：在 `TransientUiState` 新增类型化字段（如 `pub remote_create_verification_notice: Option<(String, String)>`）并在 `reducer.rs` / `dispatch.rs` 写入/清理，彻底移除 `is_remote_create_verification_reminder` 中的硬编码中文子串匹配！
  4. **回归测试（`r4_r2_03_*`）**：覆盖 R6 精确反例（`finish X` → 翻第二页出现老会话 `U` → 点击 `U` 打开已受理 → 回包前切回 `NewThread` → 交付 `RemoteThreadOpened(U)` 断言未决队列仍为 1、选择/视图未变 → 提交 `Y`(v2+脏标记) 断言 `tainted_at_creation == true` → 迟到 `X` → `Y` 失败 → 断言 v2 正文、脏标记、无虚假 `DraftSaved`、选择与活动正文完好；再经显式确认后 `Z` 正常认领），同时覆盖标签切换打开与恢复打开来源。

### 2. `R2-04` 与 `R2-05` 联合根治：保留 `target_local_seq` + 跟踪同一 `T` 多条在途选择命令 + 分页窗口连续性双重守卫（`recovery.rs`、`pump.rs`、`dispatch.rs`、`reducer.rs`、`store/mod.rs`）

- **联合根因（R6 §2.2 & §2.3）**：
  - **R2-04**：恢复处于 `AwaitingActiveThreadReload(T)` 且普通 `SelectThread(T)`（尾页 `261..=300`）已受理时，用户再次定点点击 `SelectThreadAtSeq(T, 50)`（窗口 `42..=89`）随后请求 `Older(T, 42, 10)`；原 `recovery.rs` 只比对 `thread_id` 未区分 `target_seq` 也未按受理条数排清旧窗口，首个尾页 `261..=300` 到达就转 `Idle` 并把 `Older` 的 `before` 改写为 `261` 提前派发，随后 `42..=89` 落地，而 `251..=260` 满足 `260 < 261` 被前插成错乱顺序 `251..=260, 42..=89`！
  - **R2-05**：本地 `A`（尾页）→ `B` → `A(target_seq=50)`，旧 `A` 先单独一批到达触发确认补取，原 `recovery.rs` 丢掉了 `target_seq=50` 发出普通 `SelectThread(A)`（尾页），排在定点 `A` 之后到达 `Idle` 时把 `42..=89` 覆盖回 `261..=300`！
- **双层根治方案**：
  1. **全链路携带 `target_local_seq: Option<i64>`**：
     - `LatestSelectionTarget::Thread`、`PendingRecoveryTarget`、`UiStore::notify_recovery_target`、`RecoveryStage::AwaitingActiveThreadReload`、`RecoveryCommandMeta` 均携带 `target_local_seq: Option<i64>`；
     - `RecoveryCoordinator::build_active_reload_command` 在 `target_local_seq == Some(seq)` 时构造 **`UiCommand::SelectThreadAtSeq { thread_id, target_seq: seq }`**（绝不退化为丢失序号的普通 `SelectThread`！）；
     - `query_active_reload_recovery_meta` 同步校验 `SelectThread`（`target_local_seq == None`）与 `SelectThreadAtSeq { target_seq }`（`target_local_seq == Some(target_seq)`）精确匹配！
  2. **同线程切窗口/多条本地选择严格排队排清（根治 R2-04 与 R2-05）**：
     - 在 `RecoveryCoordinator::update_user_target` 中：在 `AwaitingActiveThreadReload` 下，即便 `target_local_thread` 相同，只要 **`target_local_seq` 发生变化**（如从 `None` 变为 `Some(50)`，或从 `Some(50)` 变为 `Some(120)`，或 `Some(50)` 变为 `None`），同样视为目标变更 → 调用 `note_superseded_in_flight()` 将先前已受理的旧窗口选择计入 `stale_local_to_drain[T]` 并将阶段命令态重置为 `PendingDispatch`！
     - 当阶段内已有 `accepted_count > 1`（例如先后受理了 2 条同 `T` 选择或额外发出了确认补取），或者 `stale_local_to_drain[T] > 0` 时：
       - **收到第 1 份旧回复**：因 `stale_local_to_drain[T] > 0`（本地 FIFO 保证了旧回复先到！），扣减 `stale_local_to_drain[T] -= 1`，**直接丢弃（`DropStale`）且保持在 `AwaitingActiveThreadReload`**（注意对本地线程：在 Core FIFO 队列中，如果用户的新 `SelectThread`/`SelectThreadAtSeq` 已经在旧命令之后被受理（`Accepted`），旧回复到达后新命令的唯一有效回复紧随其后必定按 FIFO 到达，无需再发一条会排在更后面引起多余覆盖的 `SelectThread`！而如果因 `Lagged` 导致旧回复丢失、只剩 1 条新回复时，有界确认补取发出的也严格是带 `target_local_seq` 的 `SelectThreadAtSeq(A, 50)`！）；
       - **更进一步防护多余确认补取覆盖 `Idle`**：若确已发出确认补取（`confirm_refetch_in_flight` / `accepted_count >= 2`），在 `AwaitingActiveThreadReload` 中等齐已受理的最后一份（或在进入 `Idle` 后若仍有在途多余确认回复且用户已切到新目标/新 `target_seq`，通过 `idle_blocked_local_reload` 拦截），绝不允许旧确认回复在 `Idle` 覆盖较新选取！
       - **只有最终有效窗口落地并进入 `Idle` 后**，才释放 `deferred_until_active_reload_thread` 并刷新游标提升排队的 `Older(T, before=42, limit=10)`！
  3. **分页窗口替换与单调性双保险（`reducer.rs`）**：
     - 当 `CoreEvent::ThreadSelected` 或 `CoreEvent::ThreadTailPageLoaded` 替换线程正文窗口导致 `earliest_loaded_seq` / `latest_loaded_seq` 发生非连续跳变时，检查 `page_coordinator`：若存在针对该线程的在途 `Transcript` 分页请求且其 `cursor_seq` 与新窗口边界不符，立即递增该方向 generation 使旧窗口回包失效（并在需要时按新窗口重排）；
     - 在 `reducer.rs` 处理 `CoreEvent::TranscriptOlderPageLoaded` 与 `CoreEvent::TranscriptNewerPageLoaded` 时强制单调区间守卫：
       - 对 `Older`：若当前线程非空且 `earliest_loaded_seq == Some(cur_earliest)`，而回包非空且最大序号 `>= cur_earliest`（例如 `251..=260` 落在 `42..=89` 之后！），**严禁前插**，丢弃该错位页；
       - 对 `Newer`：若当前线程非空且 `latest_loaded_seq == Some(cur_latest)`，而回包非空且最小序号 `<= cur_latest`，**严禁追加**，丢弃该错位页。
  4. **回归测试**：
     - **`r4_r2_04_*`**：补 R6 精确反例（300 条正文，已受理 `SelectThread(T)` → 用户再发 `SelectThreadAtSeq(T, 50)` → 请求 `Older(T, 42, 10)`；覆盖同批与分批两种投递顺序：`261..=300` 先到、`42..=89` 后到）：断言仅发 1 次 `before=42`（绝不发 `before=261`），最终逐项序号严格等于 `(32..=89).collect::<Vec<_>>()`，无重复、无逆序、无残留槽；保留原单尾页 `40..=89` 正例。
     - **`r4_r2_05_*`**：补 R6 精确反例（生产钩子 + 发送记录：受理恢复 `SelectThread(A)` → `SelectThread(B)` → `SelectThreadAtSeq(A, 50)`；按 **旧 `A` 尾页单独一批 → `B` → 定点 `A(42..=89)` → 实际发出的任何补取回包** 严格按序投递）：断言全部回包排尽后正文仍严格含序号 50（`42..=89` 未被 `261..=300` 覆盖！）、恢复 `Idle`、无假超时；同时保留远端仅最终回复返回时的有界补取断言。

### 3. `R2-06`：区分“启动期未知配对”与“权威空配对快照”，快照归约先收敛失效远端目标再建恢复命令（`store/mod.rs`、`reducer.rs`、`dispatch.rs`、`pump.rs`、`recovery.rs`）

- **根因（R6 §2.4）**：唯一配对 `H` 的 `PairedPeerRemoved` 事件被 `Lagged` 吞掉，用户又在快照前点了 `H/T` 使普通 `OpenRemoteThread(H,T)` 进 `pending_backpressure`；随后权威 `InitialStateLoaded` 返回 `paired_peers = []`，但 `reducer.rs:175-245` 未做目标收敛，且 `dispatch.rs:201` 把权威空列表误当成启动期未知状态放行，导致恢复命令与普通背压重试都向已移除的 `H/T` 派发！
- **根治方案**：
  1. 在 `UiStore` 新增 `pub paired_peers_authoritative: Cell<bool>`（初始 `false`；在收到 `InitialStateLoaded`、`PairedPeersLoaded`、`PairedPeerRevocationUpdated`、`PairedPeerRemoved` 时置 `true`）。
  2. `is_ordinary_navigation_command_valid`（`dispatch.rs`）改为：
     `let peer_valid = !ui.paired_peers_authoritative.get() || model.paired_peers.iter().any(|p| p.host_id == *host_id && !p.revoked);`
     - 启动尚未收到任何权威配对列表前（`!paired_peers_authoritative`）：保留启动期空列表兼容放行；
     - 权威快照/列表落地后（`paired_peers_authoritative == true`）：空表或 `revoked == true` 均严格判定无效！
  3. **`InitialStateLoaded` 权威配对收敛（`reducer.rs` + `pump.rs`）**：
     - 在 `reducer.rs` 处理 `CoreEvent::InitialStateLoaded` 时，写入 `snapshot.paired_peers` 并置 `ui.paired_peers_authoritative.set(true)` 之后，立即检查所有远端会话标签、`active_remote_thread`、`latest_selection`、`in_flight_remote_opens` 与 `pending_backpressure`：
       - 任何不在权威 `snapshot.paired_peers` 中（或 `revoked == true`）的 `host_id`，全部从 `session_tabs` / `UiPreferences` / `in_flight_remote_opens` 中清除，调用 `prune_invalid_navigation_backpressure(ui)`；
       - 若当前 `active_remote_thread` 或 `latest_selection` 指向这些已移除/已撤权主机，调用 `converge_active_target_after_removal` 立即收敛到合法后继 `B` 或本地空稿 `NewThread`（同步更新 `latest_selection`、`session_tabs`、`UiPreferences` 与 `pending_recovery_target`）！
     - 在 `pump.rs` 中，归约 `InitialStateLoaded` 之后、调用 `recovery.on_initial_state_loaded` **之前**，确保 `recovery` 读取最新收敛后的目标（消费 `pending_recovery_target` 并同步 `recovery` 的目标，不再沿用 `Lagged` 前的旧 `H/T`！），同时在 `recovery.rs` 的 `build_active_reload_command` / `is_recovery_meta_valid` 中对 `paired_peers_authoritative == true` 时的远端目标做同一主机有效性核验！
  4. **回归测试（`r4_r2_06_*`）**：
     - 用容量受限的真实订阅（`cap=1`）让 `PairedPeerRemoved(H)` / `PairedPeerRevocationUpdated(H)` 帧实际被 `Lagged` 吞掉，仅交付 `InitialStateLoaded`：
       - 场景 A（最后一台配对移除：`snapshot.paired_peers = []` + 背压普通 `OpenRemoteThread(H,T)` + 本地后继 B 驻留/未驻留/无 B）：断言批输出、恢复命令、`pending_backpressure`、批尾重试与定时重试中对 `H/T` 的发送均为 `0`，后继 B 按需加载 1 次（或无 B 回空稿），最终 `Idle`；
       - 场景 B（配对撤权仍在表：`snapshot.paired_peers = [H{revoked: true}]` + 背压普通 `OpenRemoteThread(H,T)`）：同样全部为 `0` 且收敛正确；
       - 场景 C（启动尚无任何权威配对数据，`paired_peers_authoritative == false`）：保留既有空列表启动期远端打开重试正例。

---

## 提交与回报
1. 运行 `rustfmt --edition 2024 --check` 覆盖全部 6 个白名单文件确认 `EXIT=0`；
2. 核对 `git status --short` 与 `git diff --name-only f2415ffceb74cfbe082afeaafdeaadf19109477e..HEAD` 确认 100% 仅落在这 6 个文件内（严禁运行 cargo / rustc）；
3. 提交干净 commit 至 `wo/205g-stage1-r6-closure` 并回报精确 HEAD SHA 与 4 组根因修复摘要。
