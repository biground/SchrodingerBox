# 派工任务书：`205h` — F-Stage1 Round 7 四组根因不变量闭合（R2-03 / R2-04 / R2-05 / R2-06）

## 1. 工作区与硬性红线
- **Worktree 路径**：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__205h-stage1-r7-closure`
- **分支 / 基线**：`wo/205h-stage1-r7-closure`（切自 `feat/nsh-migration @ c18b4769d981dfbff3f93b71c8ff8f36f8548111`）
- **必读上游依据**：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\F-Stage1\AUDIT_REPORT_R7.md`
- **唯一可写 6 文件白名单（绝对禁止越界修改任何其他文件）**：
  1. `crates/app-nsh/src/store/mod.rs`
  2. `crates/app-nsh/src/bridge/dispatch.rs`
  3. `crates/app-nsh/src/bridge/pump.rs`
  4. `crates/app-nsh/src/bridge/recovery.rs`
  5. `crates/app-nsh/src/bridge/reducer.rs`
  6. `crates/app-nsh/src/bridge/mod.rs`（**仅限** `#[cfg(test)] mod tests` 区域，严禁修改 `mod tests` 之前的生产导出！）
- **严禁运行任何 `cargo` / `rustc` 命令**（编译、单测由主监督 S 统一串行执行）；改完后务必执行 `rustfmt --edition 2024 --check` 核验全部修改文件，并提交干净 commit。

## 2. 四组根因结构性修复清单（按不变量彻底闭合，非补丁）

### 2.1 R2-03：同一 `(host, tid)` 重复打开不丢失来源标记（顺手收口 P2-1 与 P2-6）
- **根因（R7 §2.1）**：`in_flight_remote_opens` 与 `accepted_remote_opens` 使用 `HashSet<(String, String)>`，同键两次已受理打开（`U1`、`U2`）合并成一项；`Opened(U1)` 或 `Error(U1)` 到达时清空标记，随后的 `Opened(U2)` 在用户切回 `NewThread(H, W)` 后丢失 `from_known_open` 标记，误弹未决 `X` 并将 `U` 写入已对账环，进而使新提交的 `Y(v2)` 丧失 `tainted_at_creation` 保护。
- **不变量修复**：
  1. 将 `UiStore` 的远端打开追踪升级为**精确计数映射**（`HashMap<(String, String), usize>`）：
     - `accepted_remote_opens: RefCell<HashMap<(String, String), usize>>`（记录已由 Core 受理 `Queued|Coalesced` 或重试成功的 `OpenRemoteThread(H, T)` 次数；可用上界保护防长会话无界增长）；
     - `backpressured_remote_opens: RefCell<HashMap<(String, String), usize>>`（或保留 `in_flight_remote_opens` 作为背压/在途计数，确保每个实际发往 Core 的 `OpenRemoteThread` 在唯一记账点 `dispatch_core_command_with_tracking` / `retry_backpressured_with` 精确 `+1`，**严禁**调用点与派发层双倍计数！注意检查全部 6 条显式打开路径：点击 `SelectThread`、切标签 `SwitchSessionTab`、直通 `DispatchCore`、恢复 `dispatch_recovery_command`、启动活动标签 `maybe_schedule_startup_active_tab_load`、收敛 `converge_active_target_after_removal`——若存在测试直接取 `out.commands` 而不走 `dispatch_core_command_with_tracking` 的路径，务必核实记账不丢不重！）。
  2. **回收与守恒（同时收口 P2-1）**：
     - 收到 `CoreEvent::RemoteThreadOpened { host_id, thread_id, .. }` 时，先判断 `was_accepted_open = decrement_remote_open_count(&ui.accepted_remote_opens, &(host, tid))`（计数 `> 0` 时返回 `true` 并减 1，归零时移除键），`from_known_open = explicitly_selected_remote || was_accepted_open`；
     - 收到 `CoreEvent::Error { operation, .. }` 时，同时识别 `OpenRemoteThread` **以及** `RemoteThreadStream`（按 `K/command/remote_views.rs:1039-1051` 的格式解析 `(host, tid)`），仅递减 `accepted_remote_opens` 一次（旧 `U1` 报错 `2 -> 1`，绝不抹掉仍在途的 `U2`！）；
     - 背压剪枝（`prune_invalid_navigation_backpressure`）、`Disconnected`、以及幂等重试耗尽（`dispatch.rs:1168-1182,1212-1225`）仅递减 `backpressured_remote_opens`，绝不触碰 `accepted_remote_opens`；
     - `PairedPeerRemoved` / `PairedPeerRevocationUpdated(revoked)` / `reconcile_authoritative_paired_peers` 按失效主机清除两张表的全部对应键；
     - 注意 GPT R7 要求：“不能假设每次换流必有终态回包”——即便 `U1` 被取消未发终态、`U2` 到达时计数从 `2 -> 1`，`U2` 仍准确识别为 `from_known_open`，且后续在 `acknowledge` 后新建的新线程 `Z`（新 ID `!= U`）不受任何影响，可正常认领。
  3. **顺手闭合 P2-6**：在 `acknowledge_unresolved_remote_creates`（`dispatch.rs:3499-3519`）中，**无论 `cleared > 0` 还是 `cleared == 0`**，仅当 `tr.remote_create_verification_notice.as_ref() == Some(&(host_id, shared_workspace_id))` 时才同时清 `last_submit_rejection` 与 `remote_create_verification_notice`，绝不无条件抹掉无关错误或另一键的提醒。
- **必补回归测试**：
  - 复用真实 `handle_intent` + `PumpDriver` + `install_driver_recovery_hooks` 覆盖 R7 §2.1 完整序列：`X` 超期 `finish` → 翻页旧会话 `U` 连续两次受理打开 `U1`、`U2` → 依次交付 `Opened(U1)` → 切回 `NewThread(H, W)` → `Closed(U)` → `Opened(U2)` → 提交 `Y(v2)` → 迟到 `X` 打开 → `Y` 失败；断言未决 `X` 始终保持 1、`Y.tainted_at_creation == true`、`v2` 与脏标记不丢、无虚假 `record_draft_saved`、明确确认后新建 `Z` 正常认领；
  - 覆盖变体：`U1` 首个回包为 `Error(OpenRemoteThread)`（及 `Error(RemoteThreadStream)`）后 `Opened(U2)` 到达，同样不消耗 `X`、保护 `Y(v2)`；
  - 覆盖 `P2-6`：`cleared > 0` 时若 `last_submit_rejection` 属于普通校验错误或另一 `(host2, sw2)` 的提醒，确认 `(h1, sw1)` 绝不误清该文案/提醒键。

### 2.2 R2-04：去重感知逐项严格单调守卫（同时根治 P2-3 与 P2-4）
- **根因（R7 §2.2）**：`is_older_page_monotonic_for_thread` / `is_newer_page_monotonic_for_thread` 的“显式游标豁免子句”允许在换窗（`42..=89`）后新登记带旧游标（`before=261` 或 `after=40`）的请求把 `251..=260` 前插到 `42` 之前、或把 `41` 追加到 `89` 之后；且比对对侧 `origin_window_latest`/`earliest` 会在对侧边界变化时误杀合法重叠页（P2-4）。
- **不变量修复**：
  1. 彻底移除 `is_older_page_monotonic_for_thread` 与 `is_newer_page_monotonic_for_thread` 中按 `origin_window_*` 放行错向页的豁免分支（不再需要无意义的 `origin_window_*` 字段则一并清理，保持代码精炼）；
  2. 改为**去重感知逐项严格单调守卫**（严格对齐 `K/model/mod.rs:6548-6575` 与 `6602-6637` 的去重键）：
     - 先收集 `thread.transcript` 现有条目的去重 ID 集合；
     - 过滤出 `page.items` 中去重后**真正要合入的新增项 `new_items`**；
     - **Older (`OlderTranscriptPageLoaded`)**：若 `thread.earliest_loaded_seq` 为 `Some(cur_earliest)`：
       - 若 `!new_items.is_empty()`：必须**每一条新增项**均满足 `item.item_seq < cur_earliest`，否则**拒绝**（不调用 `apply_older_transcript_page`，不污染正文顺序、不污染 `earliest_loaded_seq` 与 `has_older_history`）；
       - 若 `new_items.is_empty()`（纯重复页）：仅当 `page.earliest_seq.is_some_and(|e| e < cur_earliest)` 时才允许更新元数据，否则拒绝（防止右侧重复旧页污染 `has_older_history` / `earliest_loaded_seq`）；
     - **Newer (`NewerTranscriptPageLoaded`)**：对称地，若 `thread.latest_loaded_seq` 为 `Some(cur_latest)`：
       - 若 `!new_items.is_empty()`：必须**每一条新增项**均满足 `item.item_seq > cur_latest`，否则**拒绝**（不污染正文顺序、`latest_loaded_seq` 与 `has_newer_history`）；
       - 若 `new_items.is_empty()`：仅当 `page.latest_seq.is_some_and(|l| l > cur_latest)` 时才允许，否则拒绝；
     - 被拒绝的在途分页回包仍正常释放对应 consumer 的在途槽并维持泵正常推进（不卡死单飞队列）。
  3. **既有夹具对齐（严禁弱化任何断言）**：在 `bridge/mod.rs` 的 `r2_04_consumer_isolated_single_flight_search_and_history_paging` 第 2 段开头（`before_seq: 20` 之前）仅补一行 `ui.model.borrow_mut().threads[0].earliest_loaded_seq = Some(20);` 使夹具起始边界与自身 `before_seq: 20` / `item_seq: 10` 自洽（原测试所有断言一字不改）。
- **必补回归测试**：
  - 窗口 `42..=89`，**带在途请求**调用公开入口 `LoadOlderTranscript(Transcript, T, 261, 10)` 返回 `251..=260` → 必须被拒，正文仍为 `42..=89` 且 `earliest_loaded_seq` / `has_older_history` 未被污染；
  - 窗口 `42..=89`，**带在途请求**调用公开入口 `LoadNewerTranscript(Transcript, T, 40, 10)` 返回 `41..=50` → 必须被拒，条目 `41` 不得追加到 `89` 后且 `latest_loaded_seq` / `has_newer_history` 未被污染；
  - 合法重叠正例 1：`42..=89` 带在途 `LoadOlderTranscript(T, 47, 10)`（且期间允许 `latest_loaded_seq` 变化验证 P2-4）返回 `37..=46` → 正常去重 `42..=46` 并前插 `37..=41`，结果为 `37..=89`；
  - 合法重叠正例 2：`42..=89` 带在途 `LoadNewerTranscript(T, 84, 10)`（且期间允许 `earliest_loaded_seq` 变化）返回 `85..=94` → 正常去重 `85..=89` 并追加 `90..=94`，结果为 `42..=94`；
  - 保留原有 `40..=89`、`32..=89` 与 `50..=79 -> 80..=89` 正例。

### 2.3 R2-05：普通本地导航背压剪枝与重试精确匹配 `target_local_seq`
- **根因（R7 §2.3）**：`dispatch.rs:228-241` 的 `is_ordinary_navigation_command_valid` 将 `SelectThread` 与 `SelectThreadAtSeq` 合并判断且仅比对本地 `thread_id`，不比对 `target_local_seq`；导致在 `Idle` / `AwaitingInitialState` / `AwaitingPinnedHydration` 下先积压普通 `SelectThread(A)`、再切 `SelectThreadAtSeq(A, 50)` 受理后，批尾/定时重试仍放出旧 `SelectThread(A)` 覆盖 `42..=89` 定点窗口。
- **不变量修复**：
  1. 在 `is_ordinary_navigation_command_valid`（`dispatch.rs`）中拆分 `SelectThread` 与 `SelectThreadAtSeq`：
     - `UiCommand::SelectThread { thread_id, .. }` 仅当 `latest_selection` 为 `LatestSelectionTarget::Thread { host_id: None, thread_id: tid, target_local_seq: None }` 且 `tid == thread_id` 时有效；
     - `UiCommand::SelectThreadAtSeq { thread_id, target_seq, .. }` 仅当 `latest_selection` 为 `LatestSelectionTarget::Thread { host_id: None, thread_id: tid, target_local_seq: Some(s) }` 且 `tid == thread_id && s == target_seq` 时有效；
  2. 核查所有修改 `latest_selection` 的本地导航路径（`SelectThread`、`SwitchSessionTab`、收敛、创建等）在更新 `latest_selection` 后均调用 `prune_invalid_navigation_backpressure(ui)`，且 `retry_backpressured_with` 每次重试前仍过 `is_ordinary_navigation_command_valid`，同时保持不相关写命令在 `pending_backpressure` 中的严格 FIFO 顺序。
- **必补回归测试**：
  - 分别在 **Idle**、**AwaitingInitialState**、**AwaitingPinnedHydration** 三种状态下覆盖：`SelectThread(A)` 进背压 → 用户 `SelectThreadAtSeq(A, 50)`（以及不同定位 `A(50) -> A(80)`）获受理 → 恢复容量执行批尾重试与定时重试（附带一条普通写命令验证 FIFO 不受影响）；
  - 断言最后一次定位受理之后旧 `SelectThread(A)` 实发次数严格为 `0`、恢复正常进入 `Idle`、排尽全部回复后正文仍为 `42..=89` 且包含序号 `50`；
  - 保留本地 ABA 与远端只回最终目标的有界确认正例（并在本地 ABA 回归中显式断言补取命令非空）。

### 2.4 R2-06：失效主机撤销栈净化 + 首发前配对校验 + 保留合法在途选择
- **根因（R7 §2.4）**：
  1. `reconcile_authoritative_paired_peers` / `PairedPeerRevocationUpdated` / `PairedPeerRemoved` 仅从当前打开标签收集键，未按主机过滤 `session_tabs.closed_stack`；恢复后按 `Ctrl+Shift+T`（`ReopenClosedTab`）可在未检配对有效性的情况下把已关闭的失效主机标签 `H/U` 写回偏好、改选并在 Idle 首发 `OpenRemoteThread(H, U)`（首发路径未走配对有效性校验）。
  2. 若旧远端视图 `active_remote_thread = Some(H/T)` 仍驻留，但快照前用户已点选不在标签中的合法本地 `B`（尚未回包），`reconcile_authoritative_paired_peers`（及撤权/移除）因旧视图失效仍无条件触发 `converge_active_target_after_removal`，把合法在途选择 `B` 误改为空稿，导致 `B` 回包被判旧丢弃。
- **不变量修复**：
  1. **撤销栈按主机净化（`store/mod.rs` + `reducer.rs`）**：
     - 在 `UiStore` 新增 `remove_remote_hosts_from_session_tabs_authoritative(&self, hosts: &[String]) -> bool`（或扩展现有方法），同时从 `prefs.session_tabs`、`prefs.session_tab_active` **以及** `self.session_tabs.borrow_mut().closed_stack` 中按 `remote:{host}:` 前缀彻底清除全部失效主机标签，并同步权威偏好；
     - 在 `reconcile_authoritative_paired_peers`、`PairedPeerRevocationUpdated(revoked)` 与 `PairedPeerRemoved` 三处统一调用该方法，覆盖“当前打开标签不含该主机但 `closed_stack` 含有该主机历史关闭标签”的情况！
  2. **恢复标签与普通 Open 首发双门禁（`store/mod.rs` + `dispatch.rs`）**：
     - 抽取统一判据 `is_remote_host_valid_for_open(ui: &UiStore, host_id: &str) -> bool`：`!ui.paired_peers_authoritative.get() || ui.model.borrow().paired_peers.iter().any(|p| p.host_id == host_id && !p.revoked)`（保持启动期 `!paired_peers_authoritative` 兼容！）；
     - 在 `UiStore::reopen_closed_session_tab_authoritative` 中（写入偏好与激活之前），循环检查栈顶候选键：若是 `remote:{host}:{tid}` 且 `!is_remote_host_valid_for_open(self, host)`，则直接丢弃该失效项并继续看下一项，绝不写入偏好、绝不激活、绝不改选；遇到合法项则正常走 64 上限权威恢复；
     - 在 `dispatch_core_command_with_tracking` 中对所有 `UiCommand::OpenRemoteThread { host_id, .. }` 的**首发前**也执行 `is_remote_host_valid_for_open(ui, host_id)` 拦截：若权威态下主机已移除或吊销，则直接拦截不调用 `try_send`、不入背压队列、不记 `accepted_remote_opens`。
  3. **清理失效旧远端视图时保留合法在途选择（`reducer.rs`）**：
     - 在 `reconcile_authoritative_paired_peers`、`PairedPeerRevocationUpdated(revoked)` 与 `PairedPeerRemoved` 三处区分两件事：
       - **清理旧视图**：只要 `active_remote_thread` 属于失效主机，无条件清除 `model.active_remote_thread`、`mark_dispose_thread` 并推 `EffectRequest::ClearRemoteStreamScope`（同时照常清失效 `remote_new_thread_draft`、失效标签与 `closed_stack`、偏好、未读、打开计数与背压队列）；
       - **是否重写 `latest_selection`**：若 `latest_selection` 本身已是合法的显式活动目标（例如指向未归档本地 `B`、或其他未撤权合法远端主机、或合法新建草稿），则**严禁**调用 `converge_active_target_after_removal` 覆写 `latest_selection`（确保在途 `B` 保持选中且 `ThreadSelected(B)` 回包正常落地！）；仅当 `latest_selection` 本身失效、或无合法显式目标且旧活动标签失效时才调用 `converge_active_target_after_removal`。
- **必补回归测试**：
  - 标签模式下同主机 `H` 有活动标签 `H/T` 与已关闭标签 `H/U`（压入 `closed_stack`，并可另备一个合法已关闭本地标签 `L`）→ cap=1 订阅 `Lagged` 吞掉移除/撤权帧（覆盖移除与撤权两变体，以及直接移除/撤权变体）→ 交付权威快照至 `Idle` → 执行 `ReopenClosedTab`（模拟 `Ctrl+Shift+T`）：断言 `H/U` 绝不复活到 `session_tabs` / 偏好 / `latest_selection`、`OpenRemoteThread(H, U)` 实发为 `0`，同时合法关闭标签 `L` 可正常撤销恢复；
  - 验证 Idle 下直接派发失效主机的 `OpenRemoteThread(H, U)` 被首发门禁拦截（实发 `0`），而启动期 `!paired_peers_authoritative` 仍正常放行；
  - 覆盖 `B` 在途场景：`active_remote_thread = Some(H/T)` 驻留，快照前用户点选不在标签中的合法本地 `B`（未回包）→ 收到不含 `H` 的权威快照（及直接 `PairedPeerRemoved`/`PairedPeerRevocationUpdated`）→ 断言 `active_remote_thread` 已清且发 `ClearRemoteStreamScope`，`latest_selection` 保持本地 `B` 不被改为空稿，随后 `ThreadSelected(B)` 正常落地且正文为 `B`。

## 3. 交付要求
- 全程严禁运行 `cargo` / `rustc`；
- 完成后运行 `rustfmt --edition 2024 --check` 核验 6 个白名单文件，检查 `git status` 与 `git diff --name-status c18b4769d981dfbff3f93b71c8ff8f36f8548111..HEAD` 严格仅含这 6 个文件；
- 在 `wo/205h-stage1-r7-closure` 提交干净 commit 并回报精确 HEAD SHA 与 4 组不变量修复清单。
