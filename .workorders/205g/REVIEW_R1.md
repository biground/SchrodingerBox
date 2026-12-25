# R-205g 独立对抗性代码审查报告（Round 1）

```text
Verdict: approve_with_notes
Ticket: 205g (Stage 1 / F-Stage1 Round 6 剩余 4 项根因收官: R2-03 / R2-04 / R2-05 / R2-06)
Worktree: D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__205g-stage1-r6-closure
Branch: wo/205g-stage1-r6-closure
Baseline SHA: f2415ffceb74cfbe082afeaafdeaadf19109477e
Reviewed SHA: 45f1cf76ad2ac19496551121695c5e3253eaa97b (含 3d137c5 / 8742715 / 45f1cf7)
Diff: .workorders/205g/REVIEW_DIFF_R1.patch (4711 行, 6 文件)
P0: 0
P1: 0
P2: 8
审查方式: 仅静态只读（未修改任何业务源码；未运行 cargo / rustc / rustfmt / 测试）
```

**结论摘要**：四组根因（`R2-03`/`R2-04`/`R2-05`/`R2-06`）在 `AUDIT_REPORT_R6.md §2` 给出的**全部精确反例**上都已被结构性闭合，且修复落在共享父层（`bridge/{dispatch,mod,pump,recovery,reducer}.rs` + `store/mod.rs`）而非外壳打补丁；新增的 4 条回归测试均走生产路径（真实 `handle_intent` / `PumpDriver` / `install_driver_recovery_hooks` / 真实 cap=1 `EventSubscriptionRegistry` + `retry_backpressured_commands`），无 mock 自嗨；6 文件白名单外 0 改动；92 条既有测试的断言**无一条被删除或弱化**（唯一 3 处被改写的既有用例均为“必须补齐权威配对记录/去掉旧 `in_flight` 手工注入”，语义与 R6 要求一致，详见 §6）。未发现可复现的 P0/P1。以下 8 条 P2 建议在 Round 2 或后续增量中顺手收敛，不阻塞 Stage 2 放行。

---

## 1. 范围与白名单核验

| 核验项 | 结果 | 证据 |
| --- | --- | --- |
| 改动文件白名单 | 6/6，无越界 | `git diff --name-status f2415ff..45f1cf7` 仅 `bridge/{dispatch,mod,pump,recovery,reducer}.rs`、`store/mod.rs` |
| `bridge/mod.rs` 仅测试模块 | 成立 | `#[cfg(test)] mod tests` 位于 `bridge/mod.rs:51-52`；全部改动 hunk 首行号 ≥ 190 |
| 生产导出未变 | 成立 | `mod.rs` 改动只在 `mod tests` 内；其余 5 文件新增类型/字段均为 `pub(crate)` 语义的内部共享状态，`RecoveryTargetHook` 签名变更仅由 `install_driver_recovery_hooks`（`pump.rs:2026-2031`）与测试实现 |
| 既有测试名/数量 | 92 既有 + 4 新增 = 96 | 新增 `r4_r2_03_*`、`r4_r2_04_*`、`r4_r2_05_*`、`r4_r2_06_*`（`bridge/mod.rs:14898+`） |
| 断言删除 | 0 条 | 对 patch 中全部 `-` 行做 `assert|panic|expect` 过滤，仅命中 3 处**生产代码**行（`dispatch.rs:157` 旧分支、`recovery.rs:838` 旧分支、`reducer.rs:2096` 旧闭包） |
| `PrefsTestGuard` 纪律 | 成立 | 4 条新测试均在 `create_root` 后立刻取 `PrefsTestGuard::with_prefs`，且循环内 `update_ui_preferences` 复位 |
| 契约/构建/锁 | 未触碰 | 无 `contracts/`、`features/`、`Cargo.*`、`third_party/` 改动 |

*(S 的串行编译/测试事实为任务书所载；本轮按铁律未复跑 cargo/rustc。)*

---

## 2. R2-03（远端打开来源区分 / 过期新建污染守卫 / 键控确认提醒）

### 2.1 R6 §2.1 反例逐事件复核（通过）

反例序列：`X 受理→恢复完成无 X→ExpiredAwaitingVerification→finish X→翻第二页出现 U→点击 U(已受理)→回包前切回 NewThread→交付 RemoteThreadOpened(U)→提交 Y(v2)→迟到 X→Y 失败`。

- 来源标记在**清除之前**捕获：`reducer.rs:1999-2007`
  `was_in_flight_open = in_flight_remote_opens.remove(&(host,tid))`；`from_known_open = explicitly_selected_remote || was_in_flight_open`。
- `from_known_open && !explicitly_selected_remote` → 仅写 `remote_host_states` 摘要 + `dirty.sidebar`（`reducer.rs:2013-2027`），**不**触碰 `pending_thread_create`、**不**弹 `unresolved_expired_remote_creates`、**不**写 `observed_tainted_remote_ids`/`reconciled_expired_remote_ids`、**不**改 `latest_selection`、**不**发 `RebindRemoteStreamScope`。→ 未决队列保持 1。
- `reconciled_expired` 分支加了 `if from_known_open { false }` 硬门（`reducer.rs:2028-2046`），因此已知打开在 `ExpiredAwaitingVerification` 期间**无法**清槽/写 ring。
- `suppress_tainted_claim` 与 `(matched_pending_create, released_switched_create)` 均对 `from_known_open` 硬短路（`reducer.rs:2096-2098`、`2223-2226`），因此迟到 X 不可能扣减 Y 的槽、不可能 `clear_draft_if_version_matches` / `record_draft_saved`。
- Y 的 `tainted_at_creation` 由 `handle_submit_draft` 依据 `unresolved_expired_remote_creates[(h,sw)]` 非空计算（`dispatch.rs:3139-3147`），未决队列仍为 1 ⇒ Y 必为 `tainted_at_creation == true`；随后 Y 迟到走 `active_pending_is_tainted` 抑制认领（`reducer.rs:2143-2190`）。

### 2.2 来源登记路径覆盖（通过）

| 主动打开路径 | 登记点 | 是否覆盖 |
| --- | --- | --- |
| 点击 `UiIntent::SelectThread(host)` | `dispatch.rs:2188-2190` + `dispatch.rs:951-956`（Queued/Coalesced 双写 `in_flight`+`accepted`） | ✓ |
| 会话标签 `SwitchSessionTab` | `dispatch.rs:4043-4046` + `dispatch.rs:951-956` | ✓ |
| 恢复 `dispatch_recovery_command` | `dispatch.rs:407-417` → `dispatch_core_command_with_tracking` → `951-956` | ✓ |
| `DispatchCore(OpenRemoteThread)` | `dispatch.rs:3008-3018` + `951-956` | ✓ |
| 启动活动标签加载 | `reducer.rs:4053-4056` | ✓ |
| 收敛到合法远端后继 | `reducer.rs:3941-3943` | ✓ |
| 背压未受理 | `dispatch.rs:969-975` 只写 `in_flight`（不写 `accepted`），故后续 prune/Disconnected 可清 | ✓ |

### 2.3 守恒性边界核查

- **`in_flight` / `accepted` 在 prune / Disconnected / retry 下的守恒**：`prune_invalid_navigation_backpressure`（`dispatch.rs:272-280`）、`Disconnected`（`1004-1011`、`2201-2207`、`3013-3018`、`4057-4062`）、`retry_backpressured_with`（`1112-1123`、`1143-1151`）全部改为“仅当 `accepted` 不含该键才移除”，避免背压丢弃误清已受理打开的来源标记；`RemoteThreadOpened`（`reducer.rs:1999-2000`）与 `Error(OpenRemoteThread(h/t))`（`reducer.rs:2936-2940`）成对移除；`PairedPeerRevoked/Removed`（`reducer.rs:1761-1766`、`1880-1885`）与 `reconcile_authoritative_paired_peers`（`reducer.rs:3736-3741`）按 host 清理。逻辑自洽。
- **`Queued|Coalesced` 双写 + `Backpressure` 单写**：背压后由 `retry_backpressured_with` 成功时补写 `accepted`（`dispatch.rs:1186-1197`），链条闭合。
- **键控提醒**：`TransientPayloads.remote_create_verification_notice: Option<(String,String)>`（`store/mod.rs:926-930`），写入点 `reducer.rs:3237`、`3264` 与 `dispatch.rs:3341-3348`，清理点 `dispatch.rs:3504-3518`、`3392`、`3442`、`3482`、`reducer.rs:341/1014/2058/3050`；`is_remote_create_verification_reminder` 中文字串匹配已彻底删除（全仓 grep 0 命中），R-205f R2 唯一 P2 清零。
- **`acknowledge` 隔离**：`cleared == 0` 时仅在 `notice == Some(key)` 才清 `last_submit_rejection`，`(other_host, other_sw)` 不会误清（`dispatch.rs:3512-3518`，新测试第 2 段断言覆盖）。

### 2.4 残余（P2）

- **P2-1** `accepted_remote_opens` 无回收路径：若已受理 `OpenRemoteThread` 的 `RemoteThreadOpened`/`Error` 被 `Lagged` 吞掉，键会永久留在 `in_flight`+`accepted`（`dispatch.rs:954-955`；`reducer.rs:1999-2000` 是唯一常规回收点），`begin_resync_at`/`finish_recovery` 未清理。后果：(a) 长会话内集合无界增长；(b) 因 `accepted` 命中，后续同键的背压/prune 永远无法清 `in_flight`（`dispatch.rs:273-279`、`1120`、`1147`），该陈旧标记会把此后任何同 `(H,T)` 的 `RemoteThreadOpened` 永久升级为 `from_known_open`。已核查的所有可达序列里该升级是良性（重开/重放本就属于已知打开），但属未登记的不变量缺口。建议在 `begin_resync_at` 或 `finish_recovery` 对当前恢复目标做一次定向回收，或加代数/容量上界。
- **P2-2** `from_known_open` 短路了“同 `(H,tid)` 的待定新建槽释放”（`reducer.rs:2223-2226` 直接返回 `(None, None)`）：若某 `RemoteThreadOpened` 既是已知打开、其 `tid` 又等于在途新建结果，`pending_thread_create` 既不被认领也不被 `released_switched_create` 释放，将滞留 `Accepted` 直至 `PENDING_THREAD_CREATE_TIMEOUT` → 转入 `ExpiredAwaitingVerification` + 未决队列，期间 `is_remote_open_blocked_by_pending_create`（`dispatch.rs:3279-3291`）会阻断该 `(H,W)` 全部远端打开并弹窗。当前**不可达**（点击在 `dispatch.rs:2143-2158`、标签切换在 `3974`/`4018` 均被同一守卫拦住，收敛/启动加载又只能取自已存在标签 ⇒ `tid` 必在 `preexisting_remote_thread_ids` 内），故降为 P2；建议在 `from_known_open` 分支补一条“同 `(H,W)` 且 `tid` 非 preexisting 时按 `released_switched_create` 释放槽”的对称处理，锁死该不变量。
- **P2-6** `acknowledge_unresolved_remote_creates`（`dispatch.rs:3506-3511`）在 `cleared > 0` 时仍无条件清 `last_submit_rejection`，即使当前显示的是无关错误（如普通 `SendDraft` 校验失败）且 `notice` 为 `None`/指向别的键；反向地，当 `cleared > 0` 且 `notice` 指向别的键时会留下“`notice` 非空但 `last_submit_rejection` 为空”的短暂不一致。既有行为，但既然已引入类型化 `notice`，建议把清理条件也收敛到 `notice == Some(key)`（或同时接受“提醒文案来自该键”的显式标记）。

---

## 3. R2-04（同线程 `target_seq` 窗口切换 / 分页单调性 / `origin_window_*`）

### 3.1 R6 §2.2 反例逐事件复核（通过）

反例：300 条正文，窗口 42..=89；恢复受理 `SelectThread(T)`（尾页 261..=300）→ 用户 `SelectThreadAtSeq(T,50)` → `Older(T,42,10)`。

1. `SelectThread(T)` 受理后 `stage_command_state = Accepted{count:1}`（`recovery.rs:485-497` + `dispatch.rs:183-199` 附着 meta）。
2. 用户定点点击：`handle_intent` 先写 `latest_selection.target_local_seq = Some(50)`（`dispatch.rs:2166-2175`）并 `notify_recovery_target(Some(T), Some(50), None)`（`2192-2194`）→ `update_user_target`（`recovery.rs:585-640`）判定 `pending_local_seq (None) != Some(50)` ⇒ `target_changed = true` ⇒ `note_superseded_in_flight()`（`recovery.rs:533-563`）把 `stale_local_to_drain[T] = 1` 并把阶段命令态复位 `PendingDispatch`，随后 `*stage_local_seq = Some(50)`、刷新 `stage_deadline`。用户命令因 `query_active_reload_recovery_meta` 的 seq 精确匹配（`dispatch.rs:154-166`）被计入 `Accepted{count:1}`。
3. `Older(T,42,10)`：`enqueue_or_dispatch_page` 记 `origin_window_earliest/latest = (42,89)`、`cursor_seq = 42`（`dispatch.rs:3729-3762`）；因 `deferred_until_active_reload_thread == T`（`pump.rs:1606-1635` + `recovery.pending_local_reload_thread()`）落入 `queued_older_transcript`，**不**派发（新测试断言零 `LoadOlderTranscriptPage`）。
4. 旧尾页 261..=300 到达：`classify` 命中 `matches_expected` 且 `decrement_stale_count(stale_local_to_drain, T)` 为真（`recovery.rs:862-866`）→ `DropAmbiguousAndRefetch(SelectThreadAtSeq(T,50))`（`875-889`，seq 保真由 `build_local_select_command` 保证 `recovery.rs:189-200`），**不进入 `reduce`**，故 261..=300 不会落地、不会转 `Idle`、不会把 `Older` 游标改写为 261。
   - 同批投递：后续 42..=89 直接 `Accept` → `on_active_thread_reloaded` → `finish_recovery` → `Idle`；批末 `recovery_commands.retain(is_command_valid)`（`pump.rs:569-576`）因 stage 已是 `Idle` 剪掉多余补取（新测试断言 `recovery_commands.is_empty()`）。
   - 分批投递：补取在 Core FIFO 中排在用户定点命令之后；42..=89 落地时 `Accepted{count:2}` ⇒ `on_active_thread_reloaded` 记 `idle_extra_local_reload_to_drain = Some((T,1))`（`recovery.rs:1235-1245`），补取回包在 `Idle` 被 `classify` 吞掉（`recovery.rs:734-744`）。
5. `Idle` 后 `sync_deferred_page_reload_and_promote` 才刷新 `queued_older` 游标为 42 并提升（`pump.rs:1616-1629`、`1553-1560`），故只发 1 次 `before=42`。

### 3.2 双重守卫（分页单调性 + 窗口替换）核查

- 归约侧：`OlderTranscriptPageLoaded`/`NewerTranscriptPageLoaded` 在 `apply_*` 前强制 `is_older_page_monotonic_for_thread` / `is_newer_page_monotonic_for_thread`（`reducer.rs:698-706`、`809-817`，定义 `3273-3363`）。R6 错位页 `251..=260`（`page_max 260 ≥ cur_earliest 42`）在 `matched_req` 存在时还需 `origin_window_earliest == Some(42)` 且 `cursor_seq > 42` 且 `page_max < cursor_seq`，被提升请求的 `origin_window_earliest` 是 261（或已被 `reconcile` 刷新为 42 但 `cursor_seq == 42`）⇒ 两条通路都拒绝。新增用例第 2 段直接验证 `251..=260` 与 `42..=50` 均被丢弃。
- 窗口替换侧：`reconcile_transcript_pagination_on_window_replace`（`reducer.rs:3365-3510`）在 `ThreadSelected`（`451`、`513`）与 `ThreadTailPageLoaded`（`513`）落地后，对 `earliest/latest` 与游标不符的在途/待派发 Transcript 请求 `bump_generation` 作废旧回包，并按新窗口重排/重派（含 `cancelled_bp` 清理 `pending_backpressure` 中同代 tracked read，`3488-3495`），同时刷新 `active_page_request`。
- `origin_window_*` 记录完备性：唯一构造点 `dispatch.rs:3745-3760`；刷新点 `pump.rs:1539-1573`（`origin_window_*` 写入在 1556/1569）、`reducer.rs:3436-3449`、`3453-3463`、`3500-3508`。全仓 `ActivePageRequest {` 仅 1 处构造（grep 确认），无漏字段。
- `LoadOlderTranscript` / `LoadNewerTranscript` / `LoadTranscriptUntilSeq` 一致性：三者同走 `enqueue_or_dispatch_page`（`dispatch.rs:2300-2333`、`2938-2985`），`until_seq` 在 Core 侧返回 `item_seq ∈ [target_seq, before_seq)`（`core/src/store/mod.rs:3922-3960`）⇒ `page_max < cursor`，与守卫一致；`reconcile` 的 `until_seq` 满足条件（`new_earliest <= target`）时直接丢弃已满足请求（`3407-3413`、`3428-3431`），与 `refresh_queued_transcript_cursors_from_model`（`pump.rs:1551-1555`）语义一致。
- `Lag` / `Reset` 边界：`reset_in_flight_reads_on_lagged`（`pump.rs:1352-1364`）对 `in_flight` 取走并 bump 代数、把同 consumer 的 queued 请求代数同步到新代；`release_lagged_read_fence_and_promote`（`pump.rs:1464-1537`）在本地标签补载/尾页未落地时置 `deferred_until_active_reload_thread`，仅在 `deferred` 为空时刷新游标；`fail_fenced_reads_on_recovery_abort`（`pump.rs:1672-1734`）在失败/超时排空延后页并报错。

### 3.3 残余（P2）

- **P2-3** `is_older_page_monotonic_for_thread` 第二子句（`reducer.rs:3304-3315`）比 R6 要求的“`page_max >= cur_earliest` 严禁前插”更宽：它允许 `cursor_seq > cur_earliest` 且 `origin_window_*` 未变时前插。该子句是为既有“反向重叠 Newer”用例（`bridge/mod.rs:12550-12690`，`after_seq=79` 而窗口已到 89，回包 80..=89 需 dedupe 接受）而加的（commit `45f1cf7`）。内部全部路径 `cursor_seq == earliest_loaded_seq`（`dispatch.rs:3745-3760`、`pump.rs:1539-1562`、`reducer.rs:3436-3449`），故只有当外壳把 `UiIntent::LoadOlderTranscript.before_seq` 传成“大于当前 earliest”的陈旧游标（`dispatch.rs:2300-2316` 原样透传）时才可能落入该子句；此时若同窗口未变（`origin_window_earliest == cur_earliest`）且 `page_max < cursor`，仍可把落在窗口之后的页前插。建议：Older 方向改为**只用 `origin_window_earliest` 相等 + `page_max < cursor_seq` 且 `cursor_seq <= cur_earliest`**（即仅在“请求游标不超过当前最早序号”时放行重叠页），或对 `before_seq > earliest_loaded_seq` 的入口做一次钳制。
- **P2-4** 反向重叠 Older 请求在 `latest_loaded_seq` 变化时会被误杀：`older_inflight_mismatch`（`reducer.rs:3396-3409`）只比较 `earliest`，因此“窗口最早不变、仅追加了新尾页”时不会重排该请求；回包到达时守卫的 `req.origin_window_latest == thr.latest_loaded_seq`（`reducer.rs:3310`）已不成立，于是本应合法的重叠旧页被丢弃（槽位已 `take`，无重试）。后果仅是一次“加载更早历史”静默无效（`has_older_history` 仍为真，用户可再点）。建议 Older 守卫只比对 `origin_window_earliest`，Newer 守卫只比对 `origin_window_latest`（对称裁剪）。
- **P2-5** `idle_extra_local_reload_to_drain`（`recovery.rs:291`、`1235-1245`）在“多余的已受理回包根本没回来”（例如被下一次 `Lagged` 吞掉，而 `begin_resync_at` 之前用户未做任何导航）时不会被递减，残留计数会吞掉该线程随后一次 `Idle` 下的 `ThreadSelected`。缓解：`update_user_target` 顶部即清零（`recovery.rs:594`），而点击/标签/恢复/收敛/`ThreadCreated` 等所有用户导航都会触发 `notify_recovery_target` ⇒ 被吞的只可能是“无 notify 前置”的回包（如 `maybe_schedule_startup_active_tab_load` 的 `DispatchCommand`），且只吞一次。建议给该计数器加一次性截止（stage deadline 复用）或在收到任何非 recovery 命令成功时清零。
- **P2-7** `UiIntent::DispatchCore(SelectThread | SelectThreadAtSeq)`（`dispatch.rs:2986-2988`）不调用 `notify_recovery_target`，因此若该意图在恢复期被使用，`update_user_target` 不会执行 ⇒ `stale_local_to_drain` 不累加、`stage_local_seq` 不更新、用户命令也因 `query_active_reload_recovery_meta` 的 seq 严格相等而不被计入 `accepted_count`。已按事件序号推演：此时旧窗口可能先落地并提前转 `Idle` 并提升 `Older(before=261)`，但**最终仍收敛**——(a) 定点窗口随后在 `Idle` 落地触发 `reconcile_transcript_pagination_on_window_replace`（`3396-3452`）把 `Older` 代数 bump 并按 42 重排；(b) 若旧请求已发出，其回包 `251..=260` 被守卫（`3304-3315`，`origin_window_earliest=261 != 42`）丢弃。当前 `UiIntent::DispatchCore` 仅测试可达（生产 NSH 外壳走 `UiIntent::SelectThread`；GPUI 旧外壳有独立 `core.try_send` 通道，见 `crates/app/src/layout/mod.rs:2947-2962`），故记 P2；建议把这两个分支并入 `notify_recovery_target` 同一路径。
- **P2-8** `reconcile_transcript_pagination_on_window_replace` 在“在途失配 + `queued_older_transcript` 已被**另一线程**请求占用”时，`old_req` 因 `coord.queued_older_transcript.is_none()` 不成立（`reducer.rs:3442`）被直接丢弃而非重排；另外 `store/mod.rs:475-490` 的 `take_next_queued` 先 `take()` 再比对代数，代数不符的排队请求会被静默丢弃。两者都导致用户一次分页请求无声丢失（无错误提示）。概率极低（切线程走 `invalidate_consumer` 会清空 `queued_*`，`enqueue_or_dispatch_page` 也是单槽覆盖），建议 `take_next_queued` 改为“先判代数再 `take`”，并在 `old_req` 无处安放时把被挤掉的请求显式置错。

---

## 4. R2-05（本地 ABA `target_seq` 二次确认拉取窗口保真）

### 4.1 R6 §2.3 反例逐事件复核（通过）

反例：恢复 `SelectThread(A)` 受理 → 用户 `SelectThread(B)` → 用户 `SelectThreadAtSeq(A,50)`；投递顺序 旧 A 尾页 → B → 定点 A(42..=89) → 实际补取回包。

1. 计数归属：`update_user_target` 的 `note_superseded_in_flight()` 依据**变更前**的 `stage` 目标累加（`recovery.rs:604-608` → `553-583`）：
   - `A(None) → B(None)`：`stale_local_to_drain[A] += 1`（stage 当时为 A）；
   - `B(None) → A(Some(50))`：`stale_local_to_drain[B] += 1`（stage 当时为 B）。
   （累加实现见 `recovery.rs:533-566`，阶段目标取自变更前的 `self.stage`，`recovery.rs:557-566`。）
   两条旧命令各有一份待排清回复，账实相符。
2. 旧 A 尾页到达：`matches_expected`（`target_local_thread == A`）为真，`decrement_stale_count(A)` 命中 1→0（`recovery.rs:862-866`）⇒ `DropAmbiguousAndRefetch(SelectThreadAtSeq(A, 50))`，**绝不再退化为普通 `SelectThread(A)`**（`build_local_select_command`，`recovery.rs:189-200`；`875-889`）。新测试断言 `sent` 中 `SelectThreadAtSeq(A,50)` 之后不存在任何 `SelectThread(A)`。
3. B 回包：`matches_expected` 为假 → `decrement_stale_count(B)` 命中并 `DropStale`（`recovery.rs:851-855`）。
4. 定点 A(42..=89)：`stale_local_to_drain[A]` 已为 0 ⇒ `Accept` → `reduce` 应用 42..=89 → `on_active_thread_reloaded` 精确匹配 → `finish_recovery` → `Idle`，同时 `idle_extra_local_reload_to_drain = Some((A, count-1))`（`recovery.rs:1235-1245`）。
5. 补取回包（42..=89，FIFO 必排在定点之后）：`Idle` 下被 `idle_extra_local_reload_to_drain` 吞掉（`recovery.rs:734-744`）⇒ 正文保持 `42..=89`，序号 50 在位，无假超时（新测试断言 `seqs == (42..=89)`、`recovery_error is none`、stage `Idle`）。

### 4.2 `target_local_seq` 全链路保真核查（通过）

- `LatestSelectionTarget::Thread.target_local_seq`（`store/mod.rs:835`）在 `handle_intent`（`dispatch.rs:2166-2175`）、标签切换（`4010`、`4033`）、收敛（`reducer.rs:3889`、`3934`、`4021`、`4048`）、`ThreadCreated`（`reducer.rs:382`）全部显式置值（本地 `Some(*target_seq)` / 远端 `None`）。
- `active_reload_targets` 返回 `target_local_seq`（`pump.rs:1264-1296`），`begin_resync_at` 存入 `pending_local_seq`（`recovery.rs:1068-1079`），`advance_to_active_thread_reload` 用它建 `SelectThreadAtSeq`（`recovery.rs:1186-1200`）；`RecoveryCommandMeta.target_local_seq` 由 `RecoveryCommand::meta()` 从命令变体反推（`recovery.rs:176-186`），`is_meta_valid` 对本地目标做 `*target_local_seq == meta.target_local_seq` 精确比对（`recovery.rs:447-476`，比对在 474）；`query_active_reload_recovery_meta` 对 `SelectThread` 要求 `meta.target_local_seq.is_none()`、对 `SelectThreadAtSeq` 要求 `Some(*target_seq)`（`dispatch.rs:154-166`）。
- `PendingRecoveryTarget` 三字段（`store/mod.rs:1067-1079`）、`RecoveryTargetHook` 三参（`1082-1083`）、`notify_recovery_target`（`1696-1712`）、`flush_pending_recovery_target`（`pump.rs:90-99`）、`consume_pending_recovery_target_in_batch` 的 `target_changed` 均携带 `target_local_seq`（`pump.rs:113-146`）。
- 重置路径：`finish_recovery`（`recovery.rs:1355`）、`begin_resync_at`（`1082`）、`update_user_target` 对 `remote_thread.is_some()` / `local_thread.is_none()` 强制 `effective_local_seq = None`（`recovery.rs:599-603`）、`converge_active_target_after_removal` 三个分支分别传 `(Some(tid), None, None)` / `(None, None, Some(..))` / `(None, None, None)`（`reducer.rs:3889`、`3934`、`3970`）、`NewThread` 意图传 `(None, None, None)`（`dispatch.rs:2257`）。→ 切离线程/切远端/收敛均不残留旧 `target_local_seq`。
- 反向核对（`SelectThread` 被误判为匹配）：`meta.target_local_seq` 由命令变体决定，`SelectThread` 恒为 `None`，因此当阶段目标为 `Some(50)` 时普通 `SelectThread(T)` 不会被计入 `accepted_count`（`dispatch.rs:155-157`），计数不会虚增。

---

## 5. R2-06（`paired_peers_authoritative` / `has_valid_explicit_active` / 陈旧远端标签收敛）

### 5.1 R6 §2.4 反例逐事件复核（通过）

反例：唯一配对 `H`，当前选择 `H/T`，`PairedPeerRemoved(H)` 被 cap=1 订阅溢出替换为 `Lagged`；`LoadInitialState` 已派发、尚未归约；用户从旧列表再点 `H/T` 进背压；只交付 `InitialStateLoaded(paired_peers = [])`。

1. 权威态区分：`paired_peers_authoritative: Cell<bool>`（`store/mod.rs:1147`，初值 `false`，`1398`）。`is_ordinary_navigation_command_valid` 改为 `!paired_peers_authoritative || 存在非 revoked 记录`（`dispatch.rs:207-215`）→ 启动期未知仍放行、权威空表严格无效；`is_recovery_meta_valid` 对远端目标做同一核验（`dispatch.rs:431-444`），因此恢复命令的**派发与每次背压重试**都被同一判据约束。
2. 快照归约先收敛再建恢复命令：`InitialStateLoaded` 在 `apply_initial_snapshot`（`core/src/model/mod.rs:4690` 写入含 revoked 的完整 `paired_peers`）后同步 `session_tabs`，随即调用 `reconcile_authoritative_paired_peers`（`reducer.rs:205-211`），该函数（`3586-3762`）：
   - 置 `paired_peers_authoritative = true`；
   - 汇总无效 host：`active_remote_thread`、`remote_new_thread_draft`、`latest_selection`（`Thread`/`NewThread` 的 `host_id`）、`session_tabs` 全部远端标签、`active_tab`、`in_flight_remote_opens`；
   - 清 `active_remote_thread`/`remote_new_thread_draft`、`mark_dispose_thread`、按 host 清 `in_flight`+`accepted`、`remove_session_tabs_authoritative`（含 prefs 持久化与 `sync_preferences_from_authoritative`，`store/mod.rs:1634-1673`）、`clear_unread_prefix_preference`；
   - `affected_active` 时推 `ClearRemoteStreamScope` 并调用 `converge_active_target_after_removal`（`3786-3985`）→ 写入合法后继 `latest_selection` 并 `notify_recovery_target`（本地 `Some(tid),None,None` / 远端 `None,None,Some(..)` / 空稿 `None,None,None`）；
   - 末尾 `prune_invalid_navigation_backpressure`（`3761`）。
3. `pump.rs` 在 `reduce(InitialStateLoaded)` 之后、`on_initial_state_loaded` **之前**调用 `flush_pending_recovery_target(ui)`（`pump.rs:992-996`），把收敛后的目标写进 `RecoveryCoordinator.pending_*`（`recovery.rs:1068-1079`）；因此 `advance_to_active_thread_reload` 只可能构造 B 的 `SelectThread` 或直接 `finish_recovery`（`recovery.rs:1200-1210`），绝不会再按旧 `H/T` 建 `OpenRemoteThread`。
4. 普通背压重试：`retry_backpressured_with` 对无 recovery meta 的普通导航走 `is_ordinary_navigation_command_valid`（`dispatch.rs:1142-1151`），对带 recovery meta 的走 `is_recovery_meta_valid`（`1112-1123`），两路在权威空表/revoked 下均丢弃，且仅在 `accepted` 不含该键时清 `in_flight`。
5. 启动期无权威数据（场景 C）保留：`paired_peers_authoritative == false` 时 `is_ordinary_navigation_command_valid` 的 `peer_valid` 恒真，`converge_active_target_after_removal` 的远端标签判定亦保留 `!paired_peers_authoritative` 兼容（`reducer.rs:3834-3841`）；`maybe_schedule_startup_active_tab_load` 的远端分支要求 `paired_peers` 中存在非 revoked 记录（`reducer.rs:4036-4042`），而此时它只在 `InitialStateLoaded` 之后被调用，语义正确。
6. 新测试用真实 cap=1 订阅使移除/撤权帧**真的**被 `Lagged` 吞掉（断言 `stats.newly_lagged == 1`），随后 `channel_full` 使普通 `OpenRemoteThread(H,T)` 进背压、再恢复容量并执行生产派发 + 两次 `retry_backpressured_commands`，对 `snap_out.recovery_commands` / `snap_out.commands` / `pending_backpressure` / `sent` 四路断言 `OpenRemoteThread(peer-last)` 计数为 0、`in_flight` 空、`active_remote_thread` 空、远端标签清零、无关写 `SetBackgroundHostMode` 恰好 1 次、后继 B 加载严格 1 次（或无 B 回空稿且 `latest_selection == NewThread{host:None}`、`active_tab == None`）。覆盖 `is_revoked_case ∈ {false,true} × b_mode ∈ {0,1,2}` 六组。

### 5.2 `has_valid_explicit_active` 双向核查（通过）

- 三处定义（`reducer.rs:1705-1725`、`1837-1861`、`3666-3690`）均以“当前是否已有合法的显式活动目标”判定：合法远端选择 / 本地或空白 `NewThread` / 其他主机的新建草稿 / 其他主机的活动远端视图 / 本地 `active_thread_id`。
- **防误杀**：`tab_invalid/tab_removed && !has_valid_explicit_active` ⇒ 只要用户已切到合法的本地会话、合法远端会话、合法远端新建草稿或空稿，陈旧远端标签的移除**不再**触发 `converge_active_target_after_removal`，从而不会清掉当前合法草稿/选择/活动正文（commit `45f1cf7` 的“stale-tab convergence”修正）。
- **防漏收敛**：若活动视图本身就是已移除/已吊销主机（`active_remote.is_some()`、`draft_remote`、`sel_invalid/sel_removed/sel_revoked`），`affected_active` **无条件**为真，与 `has_valid_explicit_active` 无关 ⇒ 当前活动远端/草稿必被收敛；`reconcile` 版本另外把 `in_flight_remote_opens` 中指向无效 host 的键也计入 `invalid_hosts`（`reducer.rs:3672-3677`），保证泄漏标记也会被清。

### 5.3 残余（P2）

- 见 **P2-2**（`from_known_open` 短路待定新建槽释放，理论不变量缺口）。
- 见 **P2-1**（`accepted_remote_opens` 无回收路径，会让 `in_flight` 的陈旧键无法被 prune 清理）。
- 轻微观察（不单列编号）：`reconcile_authoritative_paired_peers` 未收敛 `pending_thread_create` / `unresolved_expired_remote_creates` 中指向已移除 host 的条目，它们会走原超时/确认路径自然退出；且该路径下 `is_remote_open_blocked_by_pending_create` 会临时拦截（受已移除 host 已被 peer 校验挡住的同一前提，无实际影响）。

---

## 6. 既有测试完整性核验（逐条）

被改写的既有用例只有 3 类，全部**不弱化**原有断言：

1. `empty_initial_snapshot()` → `initial_snapshot_with_peers(&[host])`（`mod.rs:4148`、`5504`、`5554`、`9229`、`9711`、`13382`、`13434`、`13543`、`13576`、`13649`、`13808`）。原因：权威空表在 R2-06 下必须判定“该 host 已被移除”，若快照仍为空表，这些用例里的远端目标会被正确收敛掉、原断言（远端恢复/远端打开/远端补取）无从成立。补入配对记录后，被验证的行为与断言一字未改，且这 12 处均为**使用远端目标的用例**，不涉及“启动期未知配对”的正例（后者由新用例场景 C 与 `r4_r2_06` 覆盖）。
2. `recovery_target_hook` / `update_user_target` / `notify_recovery_target` / `RecoveryCommandMeta` / `LatestSelectionTarget::Thread` 的签名与字段补齐（`mod.rs:821`、`4001-4011`、`4084`、`5762`、`5842`、`7472`、`7677`、`8611`、`8825`、`8899`、`11199`、`13245`、`13363`、`13525`、`13633`、`13659`、`13721`、`13789`、`13933`、`14121`、`14129`、`14140-14151`、`14371`、`14414`、`14437`）。纯类型适配，断言未动。
3. 两处语义改写：
   - `mod.rs:9949-9982`（P2-5）：由“写入中文子串提醒”改为写入类型化 `remote_create_verification_notice`，并**加强**为同时断言 `notice.is_none()`；另新增负向守卫（异键确认不清、`notice == None` 时不清普通错误）。
   - `mod.rs:10037-10050`（4a）：删除手工 `in_flight_remote_opens.insert((host,"rem-e4a-x"))`，改为在 `remote_host_states` 预置 `rem-e4a-x`。这是**必要且正确**的改写：新语义下“已在 `in_flight` 的显式打开”被归类为 `from_known_open`，按 R6 要求**禁止**扣减未决队列；而 4a 要验证的是“Core 新建完成回包（候选路径）+ 命中 Y 的 `preexisting` ⇒ 弹出未决、不抢 Y”。`rem-e4a-x` 仍在 Y 的 `preexisting_remote_thread_ids`（由 `remote_host_states` 快照而来，`dispatch.rs:3130-3138`），因此该用例继续精确命中 `is_preexisting_for_active_pending` 分支（`reducer.rs:2100-2122`），断言全保留。

4 条新增用例的生产路径命中情况：见 §2.1 / §3.1 / §4.1 / §5.1 末尾；均使用真实 `UiStore`、真实 `PumpDriver::process_frames`、真实 `install_driver_recovery_hooks`（`pump.rs:2018-2155`）、真实 `handle_intent` / `dispatch_recovery_command` / `dispatch_tracked_read_command` / `retry_backpressured_commands`，并断言了 Core 侧真正收到的 `UiCommand` 序列（而非只断言内部字段）。

---

## 7. 放行建议

- **Verdict: approve_with_notes**（0 P0 / 0 P1 / 8 P2）。R6 的 4 组根因反例与 4 条验收断言在静态推演下全部闭合，且新实现没有引入新的可达状态不守恒；P2 均为窄边界/清理类问题，不构成对 Stage 2 并发放行的阻断。
- 建议（非阻断）：Round 2 或 205 收尾提交里顺手处理 **P2-1（`accepted_remote_opens` 定向回收）**、**P2-3/P2-4（Older/Newer 守卫的对称裁剪）**、**P2-7（`DispatchCore(SelectThreadAtSeq)` 同步 notify）** 三项，其余 P2 可留档到 Stage 2 后续维护项。
- 本报告为唯一写入文件；未修改任何业务源码，未运行 `cargo` / `rustc` / `rustfmt` / 测试。
