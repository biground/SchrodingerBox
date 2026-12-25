# 派工任务书：`205i` — F-Stage1 Round 8 最终三项不变量封口（R2-03 / R2-04 / R2-06）

## 1. 工作区与红线
- **Worktree 路径**：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__205i-stage1-r8-closure`
- **分支 / 基线**：`wo/205i-stage1-r8-closure`（切自 `feat/nsh-migration @ e3c1f9594f8f1ed3372be2415eaf7366075bba0b`）
- **必读上游依据**：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\F-Stage1\AUDIT_REPORT_R8.md`
- **严格最小白名单（绝对禁止触碰其他文件！）**：
  1. `crates/app-nsh/src/bridge/reducer.rs`
  2. `crates/app-nsh/src/store/mod.rs`（仅在出现 dead_code 告警或需清理死逻辑时触碰，否则尽量不动）
  3. `crates/app-nsh/src/bridge/mod.rs`（**仅限** `#[cfg(test)] mod tests` 区域，生产导出区 0 改动）
- **绝对禁止运行任何 `cargo` / `rustc` 命令**（编译和测试由主监督 S 串行执行）；改完后仅跑 `rustfmt --edition 2024 --check` 检查修改文件并提交干净 commit。
- **核心设计原则**：本次 3 处修复全部是**数学终结级极小不变量**（生产改动总计约 25–40 行），**绝不引入新复杂度或新脆弱启发式**，确保 `0 warnings`、一次性过 `R-205i` 与 `F-Stage1` Round 9 `Verdict: go`！

## 2. 三项数学终结级不变量修复

### 2.1 R2-03：`Error("RemoteThreadStream")` 永不扣减 `accepted_remote_opens`（彻底消除“空表即旧流已死”的错误假设）
- **根因（R8 §2）**：Core 的 `Error("RemoteThreadStream(H/U)")` 不携带 generation ID，可能来自创建自动打开且首帧 `Opened(U0)` 曾被 `Lagged` 丢弃的不可见旧流；当用户确认上一笔创建 `V` 后 UI 所有记录为空触发 `maybe_reset_remote_stream_mirror_uncertain`，随后的旧流 `Error("RemoteThreadStream(H/U)")` 会误扣掉新一笔显式打开 `U1` 的唯一 `accepted_remote_opens` 令牌，导致 `Opened(U1)` 丢失 `from_known_open` 并误弹未决 `X`、毁掉 `Y(v2)`。
- **终结修复（`reducer.rs`）**：
  - 在 `CoreEvent::Error { operation, .. }` 处理分支中：
    - `base_op == "OpenRemoteThread"`：Core 仅在执行单次 `OpenRemoteThread` 命令失败时发出，与 `accepted_remote_opens` 严格 1:1 对应，保留 `ui.consume_accepted_remote_open(h, t)`；
    - `base_op == "RemoteThreadStream"`：仅更新流镜像状态（`ui.consume_opened_remote_stream(h, t)` / `ui.consume_uncertain_opened_stream(h, t)`），**绝对禁止调用 `ui.consume_accepted_remote_open(h, t)`！**（无论 `opened_unclosed_streams`、`uncertain_opened_streams` 或 `remote_stream_mirror_uncertain` 为何值，均绝不扣减 `accepted_remote_opens`！）
  - 检查是否有因不再读取而产生的 dead_code 告警（如 `remote_stream_mirror_uncertain` 若仅在 `reducer.rs` 被读，去掉死读或给测试保留使用点务必确保 `cargo check --bins --tests` 零告警！注意 `pump.rs` 与 `mod.rs` 仍可能引用 `mark_remote_stream_mirror_uncertain` / `maybe_reset_remote_stream_mirror_uncertain` / `remote_stream_mirror_uncertain`，因此最稳妥是保留原方法不改 `pump.rs`、`store/mod.rs`，避免任何编译断裂或无谓大改，同时确认 `reducer.rs` 零 unused variable/import 告警！）。
  - 检查既有 `r7_r2_03` 测试（`mod.rs:16367` 起 `first_reply_kind == 2`）：若内部断言了 `Error("RemoteThreadStream")` 后 `accepted_remote_opens` 精确等于 `1`，更新该内部计数断言为 `2`（因流错误保守不扣受理令牌，后续 `Opened(U2)` 消费 `2 -> 1` 仍精准命中 `from_known_open = true`，所有业务断言：`X` 未决、`Y` tainted、`v2`/脏标记保留、无虚假 `record_draft_saved`、确认后 `Z` 正常认领，一字不弱化！）；`first_reply_kind == 1`（`Error("OpenRemoteThread")`）保持 `2 -> 1` 断言不变。
- **必补回归测试（`bridge/mod.rs`）**：
  - 完整复现 R8 §2 的 `V → X → U → Y → Z` 反例：
    1. 提交 `V`，Core 自动打开 `U0` 但 `Opened(U0)` 被 `Lagged` 吞掉 → 恢复完成后 `finish(V)` → `acknowledge(V)`（确认此时 UI 6 张表/环与全局标志全空/复位）；
    2. 在不含 `U` 的列表下提交 `X` → `X` 超时 `finish(X)` → 列表出现 `U`（仅提醒，`unresolved == 1`）；
    3. 显式打开 `U1` 获受理（并覆盖 `U1, U2` 两次受理且 `Opened(U1)` 已发布变体）→ 切回 `NewThread(H, W)` → 依次投递 `Error("RemoteThreadStream(H/U)")` → `RemoteThreadClosed(H, U)` → `RemoteThreadOpened(H, U1)`（及 `U2` 变体）；
    4. 断言 `unresolved_expired_remote_creates` 仍为 1（`X` 未被误弹）、提交非队列 `Y(v2)` 时 `tainted_at_creation == true`、迟到 `Opened(X)` 无法抢占 `Y`、不丢 `v2` 与未确认脏标记、无虚假 `record_draft_saved`、`Y` 失败不破坏 `v2`；
    5. 最后显式 `acknowledge(X)` 后提交 `Z`，断言 `Z` 正常认领。

### 2.2 R2-04：对已知请求禁止窗口外侧跳段旧游标（`Older.before < cur_earliest` / `Newer.after > cur_latest`）
- **根因（R8 §3）**：当前窗口 `42..=89` 时，对带在途请求的旧游标 `Older(30, 10)`（返回 `20..=29`）、`Older(30, 40)`（返回 `1..=29`）、`LoadTranscriptUntilSeq(before=30)`（返回 `10..=29`）或 `Newer(100, 10)`（返回 `101..=110`）、`Newer(100, 40)`（返回 `101..=140`），虽然全部新增项满足 `< 42` 或 `> 89`，但请求游标落在当前窗口外侧导致跳过了 `30..=41` 或 `90..=100` 整段真实正文并推进外沿。
- **终结修复（`reducer.rs`）**：
  - 在 `is_older_page_monotonic_for_thread`（`reducer.rs:3275+`）中，当 `cur_earliest` 为 `Some(cur_earliest)` 时，**最先检查已知请求游标不落到窗口外侧**：
    ```rust
    if let Some(req) = matched_req
        && req.cursor_seq < cur_earliest
    {
        return false;
    }
    ```
    （对空页继续保持更严格的 `req.cursor_seq == cur_earliest`；对非空页继续保持去重后全部新增项 `< cur_earliest` 及纯重复页 `page.earliest_seq < cur_earliest`；向窗口内侧的合法重叠如 `before=47 >= 42`、精确边界 `before=42 >= 42`、稀疏数据库如 `[10, 20, 42, 89]` 的 `before=42` 均完整保留！且 `LoadTranscriptUntilSeq` 走同一 `OlderTranscriptPageLoaded` 与 `ActivePageRequest.cursor_seq = before_seq` 路径自动受保护！）
  - 在 `is_newer_page_monotonic_for_thread`（`reducer.rs:3320+`）中对称增加：
    ```rust
    if let Some(req) = matched_req
        && req.cursor_seq > cur_latest
    {
        return false;
    }
    ```
    （对空页继续保持 `req.cursor_seq == cur_latest`；向窗口内侧的合法重叠 `after=84 <= 89`、精确边界 `after=89 <= 89` 完整保留！）
  - 核实拒绝后单飞槽已释放且排队中的下一项可被正常提升并刷新为当前边界。
- **必补回归测试（`bridge/mod.rs`）**：
  - 当前窗口 `42..=89`，分别带在途请求测试 R8 §3 全表 4 组非空回包 + `LoadTranscriptUntilSeq`：
    1. `Older(30, 10)` 返回 `20..=29` → 拒收；
    2. `Older(30, 40)` 返回 `1..=29`（`has_more=false`）→ 拒收；
    3. `LoadTranscriptUntilSeq { target_seq: 10, before_seq: 30 }` 返回 `10..=29` → 拒收；
    4. `Newer(100, 10)` 返回 `101..=110` → 拒收；
    5. `Newer(100, 40)` 返回 `101..=140`（`has_newer=false`）→ 拒收；
  - 对上述每组均核对：完整正文 ID 序列严格保持 `42..=89`（零缺段）、`earliest_loaded_seq == Some(42)`、`latest_loaded_seq == Some(89)`、`has_older_history` / `has_newer_history` 不被篡改、在途单飞槽释放、若此前队列里排有下一分页请求则被正常提升发送（且刷新为当前边界 `42`/`89`）；
  - 同时验证正例：`LoadTranscriptUntilSeq { target_seq: 10, before_seq: 42 }` 返回 `10..=41` 正常合入为 `10..=89`；稀疏序号库（当前窗口 `[42, 89]`，`Older(42, 10)` 返回 `[10, 20]`）正常合入为 `[10, 20, 42, 89]`；以及原有 `before=47` / `after=84` 合法重叠正例继续通过。

### 2.3 R2-06：迟到 `RemoteThreadOpened` 归约入口复核权威配对，彻底杜绝失效主机复活标签与摘要
- **根因（R8 §5）**：主机 `H` 有效时通过 `UiIntent::DispatchCore(OpenRemoteThread(H, U))`（或普通点击后收敛）已受理发往 Core；随后 `H` 被移除/撤权/权威空快照清空；之后 Core 迟到返回 `RemoteThreadOpened(H, U)` 时，`reducer.rs:1965` 未复查 `ui.is_remote_host_valid_for_open(&host_id)`，在 `latest_selection == None` 时仍会激活 `active_remote_thread`、写入 `session_tabs` 与 `UiPreferences`、推 `RebindRemoteStreamScope`（或在有合法 `B` 时仍为已移除主机重建 `remote_host_states` 摘要）。
- **终结修复（`reducer.rs`）**：
  - 在 `CoreEvent::RemoteThreadOpened { host_id, thread, .. }` 归约分支的**最顶部**（任何来源扣减、任何 `remote_host_states` 摘要更新、任何 `pending_thread_create`/`unresolved` 操作、任何 `apply_remote_thread_opened`/`open_and_activate_session_tab`/`RebindRemoteStreamScope` 之前）加入权威配对门禁：
    ```rust
    if !ui.is_remote_host_valid_for_open(&host_id) {
        ui.clear_remote_opens_for_hosts(std::slice::from_ref(&host_id));
        return;
    }
    ```
  - 同时检查 `CoreEvent::RemoteThreadSummaryUpdated` / `CoreEvent::RemoteThreadsListed` 是否也可能在权威态为已移除/撤权主机写回 `remote_host_states`；若存在且不影响任何既有测试，同样在顶部对 `!ui.is_remote_host_valid_for_open(&host_id)` 直接早退，确保失效主机零业务副作用！（保留 `!ui.paired_peers_authoritative.get()` 启动未知期 `true` 兼容！）
- **必补回归测试（`bridge/mod.rs`）**：
  - 完整复现 R8 §5 场景矩阵：`DispatchCore(OpenRemoteThread(H, U))` 在 `H` 权威有效时首发受理 → 依次覆盖 3 种失效事件（`PairedPeerRemoved(H)`、`PairedPeerRevocationUpdated(H, revoked=true)`、权威空快照 `InitialStateLoaded(paired_peers = [])`）× 2 种选择状态（`latest_selection = None` 与 `latest_selection = 合法本地 B`），并同时预置另一有效主机 `H2` 的 `pending_thread_create` / `unresolved_expired_remote_creates` → 随后通过真实 `PumpDriver::process_frames` 投递迟到的 `RemoteThreadOpened(H, U)`；
  - 断言：
    1. `H` 绝不进入 `session_tabs`、`UiPreferences`、`active_remote_thread`、`remote_host_states`；
    2. `effects` 不含 `RebindRemoteStreamScope` 且 `driver.remote_stream` 未绑定到 `H`；
    3. `pending_thread_create` 与 `unresolved_expired_remote_creates` 丝毫未动；
    4. 有合法 `B` 时 `latest_selection` 保持 `B`，随后 `ThreadSelected(B)` 正常落地且正文为 `B`；
    5. 恢复阶段不卡死；原有启动未知态、合法撤销与 64 上限正例继续通过。

## 3. 交付要求
- 全程严禁运行 `cargo` / `rustc`；
- 完成后运行 `rustfmt --edition 2024 --check` 核验所有修改文件，确认 `git status` 干净且 `git diff --name-status e3c1f9594f8f1ed3372be2415eaf7366075bba0b..HEAD` 严格仅含白名单内文件（`bridge/mod.rs` 仅限 `mod tests`）；
- 提交干净 commit 并回报精确 HEAD SHA 与修改清单。
