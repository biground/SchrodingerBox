REVIEW 213k b2e531a3c024d284edc12e9d447d8951217dc497 approve_with_notes

# WO-213k · F-Wave2B R4 父层桥接/事件泵/卡片/导入 P1 阻塞闭环 · 独立对抗审查 R1

- **审查角色**：独立单功能对抗审查官 `R-213k`（Round 1）
- **主仓库**：`D:\WorkSpace\Everything\gpui-harness-workbench`
- **被审工作树**：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__213k-wave2b-r4-bridge-cards-commands`
- **被审分支**：`wo/213k-wave2b-r4-bridge-cards-commands`
- **基线 SHA**：`6451bb2058326dff85d5b44e34b67bdcc37eec6c`
- **被审 HEAD SHA**：`b2e531a3c024d284edc12e9d447d8951217dc497`（4 个提交：`390a9f2` → `0eb0364` → `d411d8c` → `b2e531a`）
- **裁决**：**approve_with_notes**（0 P0 / 0 P1 / 8 项非阻塞 P2 观察）

本报告仅依据只读 `git` / `rg` / `rustfmt --check` 与源码静态推演；未运行任何 `cargo`/`rustc`，未修改任何业务或测试源码，唯一写入为本文件。编译/单测结果引用主监督 S 的串行实证（`10/10` `rustfmt` 退出 0；`cargo check -p workbench-app-nsh --bins --tests --locked` 退出 0 且 **0 告警**；`cargo test -p workbench-app-nsh --locked` 连续 3/3 轮各 **359 passed / 0 failed**）。

---

## 一、白名单、跨工单兼容与卫生检查

| 检查 | 结果 | 证据 |
| --- | --- | --- |
| 改动范围 | **通过**：10 个文件，全部落在 `DISPATCH.md` 7 项白名单内 | `store/mod.rs`、`bridge/{dispatch,pump,recovery,reducer}.rs`、`features/cards/{mod,tests}.rs`、`features/commands/{mod,import_modal,tests}.rs` |
| 与 `213l` 零重叠 | **通过**：`213l`（主分支 `c22ca03`）仅触 `features/{message_extras,transcript,workspace}/**`，本单 0 交集 | `git diff --name-only 6451bb20..c22ca03` vs 本单清单 |
| 工作树卫生 | **通过**：`git status --short` 为空，`git diff --check` 无输出 | 只读 git 核验 |
| `rustfmt --edition 2024 --check` | **通过**：10/10 退出码 0 | 逐文件独立执行 |
| `PageCoordinatorState` 公开字段 | **通过**：0 个删除/改名，仅新增 4 项（`remote_disambiguation_keys`、`remote_disambiguating_pending_gens`、`remote_duplicate_twin_counts`、`last_page_event_isolated`）；`older_in_flight`/`older_pending_dispatch`/`newer_in_flight`/`newer_pending_dispatch`/`remote_in_flight_pages`/`remote_pending_dispatch_pages`/`remote_queued_pages` 原签名 100% 保留 | 字段集合 `comm -23` 为空 |
| `UiStore` 公开方法 | **通过**：0 个删除/改签名（`accepted_remote_opens_count`/`record_accepted_remote_reconcile_open`/`consume_remote_reconcile_open_ticket` 仅整体搬移，签名逐字一致；`has_queued_remote_reconcile_open` 保留仅停用） | `comm -23` pub fn 签名为空 |
| 受保护枚举/结构 | **通过**：`ActivePageRequest`、`BackpressuredCommand`、`ReadTrackMeta`、`PageConsumer`、`UiIntent`、`PageOutcomeNotice` 未增删字段或变体；`contracts/**`、`crates/core/**`、`bridge/mod.rs` 未改动 | `git diff` 全文无这些定义 |
| 生产禁用调用 | **通过**：7 个非纯测试文件的新增行 `.unwrap()`/`.expect(`/`panic!`/`todo!`/`unimplemented!`/`unreachable!` 均为 **0**；`pump.rs` 快速测试模块（`mod wave2b_r2_tests`，第 2958 行）之前的 `+` 行亦为 0（仅 1163 行注释含 "panic!)" 字样；2 处 `.expect` 位于 5057 行测试模块内） | `git diff -U0` 逐行过滤 |
| UI 字号 | **通过**：`cards/mod.rs` 仅改结算取工作区逻辑、`commands/mod.rs` 仅改提示文案，无新增字号调用 | diff 核验 |

---

## 二、逐条根因裁决

### 1) `E01` — `Lagged` 恢复成功路径 `RefCell` 双重借用：**闭环**

- `bridge/pump.rs:1166–1172` 已将 `pending_lag_active_reload_ticket` 提取为独立 `let` 语句（临时 `RefMut` 在该语句结束即 drop），随后才进入 `if let Some(lag_ticket) = lag_ticket` 并在块内调用 `reconcile_remote_thread_interactions` / `reconcile_local_threads_interactions`。
- 远端分支的 `let sw = ui.model.borrow()...` 同样在独立语句内释放 `Ref` 后再对账。
- 全局排查 8 个改动文件的新增/相邻代码：`store/mod.rs` 新增的 `reconcile_remote_write_counters_for`、`apply_deferred_wire_reconcile_snapshot_if_settled`、`sync_consume_solicited_hydrate_permit`、`consume_matching_solicited_hydrate_permit`、`clear_absent_local_thread_interactions`、`reconcile_remote_thread_interactions_with_pending` 均在独立块内释放 `RefMut`，调用 `apply_interaction_reconcile_decisions` 前无存活借用；`dispatch.rs`、`reducer.rs` 新增 `borrow_mut` 均无 `if let`/`match`/`while let` 跨块持锁；`reducer.rs:2434`（`current_frame_matched_hydrate_permit.take()`）与 `reducer.rs:3522`（`last_import_outcome_attribution.take()`）均为语句级临时值。
- 单测：`features/cards/tests.rs:3120` `e01_lagged_recovery_active_thread_reload_no_refcell_panic` 用同一真实 `PumpDriver` + `install_driver_recovery_hooks` 覆盖本地（快照已清锁 / 仍待核对两子场景）与远端活动线程全链路，断言回到 `Idle` 且锁精确结算。

### 2) `E02` + `R-213i #1` + `F14` + `F15`：**闭环**

- **键升级（`R-213i #1`）**：新增 `remote_disambiguation_keys: HashSet<(String, String, PageDirection, u64)>`（`store/mod.rs:364`），与 `remote_disambiguating_pending_gens` 同构；`clear_remote_disambiguation_for_req` 同步清理 `remote_disambiguation_retried`（保留兼容字段）。
- **确认读纳入分页槽生命周期（`E02-a`）**：
  - `reducer.rs:4084–4136`：命中在途 `p_req` 且 `(abandoned||twin)>0` 且首次对该 `(h,t,dir,gen)` 消歧时，消费预算、`take_remote_in_flight` 迁回 `remote_pending_dispatch_pages` 队尾并打 `remote_disambiguating_pending_gens` 标记，输出确认读 `DispatchCommand`；
  - 受理：`dispatch.rs:1800` `promote_remote_pending_to_in_flight` 命中 disambig 标记后 `note_remote_duplicate_twin +1`（`store/mod.rs:1419–1436`，上限 16）；
  - 背压耗尽：`dispatch.rs:2100–2117` 走 `take_remote_pending`（`store/mod.rs:1448–1464` 命中 `was_disambig` 时补记 abandoned +1）→ 进 `exhausted_remote_pages` → `notify_failed_pages` 发唯一 `Failed`、释放同游标去重锁并递补 `take_next_remote_queued_for`；
  - `Lagged`/切视图/授权移除：`pump.rs:1577–1586`、`store/mod.rs:889–930` 等排空路径对称清理并按 `was_disambig` 记 abandoned。
- **双成功回包不误吃后继（`E02-b`）**：
  - `reducer.rs:2962–3016`：异向无条件不弹 `p_req`；同向改用**本次到达页自身**是否越过 `p_req.cursor_seq`（`!has_more || earliest_seq < cursor` / `latest_seq_in_page > cursor`），不再引用模型已合并边界；
  - 若未满足且 `abandoned>0 || twin>0 || (applied && after_len==before_len && has_more)`，只消费 1 份 twin/abandoned 预算并置 `last_page_event_isolated = true`，不弹在途后继 `P2`；`P1` 正常弹出时不清 `remote_duplicate_twin_counts`，仅在 `Error` 终态或无在途消歧、切视图/关视图/切主机时清零（`store/mod.rs:879–885, 1009, 1048, 1114`）。
- **早到原错误/成功剪枝**：`reducer.rs:3020–3035`（成功）、`reducer.rs:4160–4198`（错误）均同时检查 `peek_remote_in_flight` 与 `take_remote_disambiguating_pending`，并 `retain` 剪除 `pending_backpressure` 中尚未送出的重复确认读。被抑制的分页错误不弹误导全局 Toast（`suppress_page_error_toast`）。
- **`F15`**：`pump.rs:1533–1556` 改为逐代次 `invalidated_generations.insert((consumer, dir, lost.generation))`，不再推高 `min_valid_gen`；`B'(gen4)` 失效而 `C(gen3)` 的 `is_generation_valid` 仍为真，恢复后正常派发获 `Landed(gen=3)`。
- **`F14`**：`store/mod.rs:655–699` `prune_remote_aux_maps` 在 `note_abandoned_remote_in_flight`/`note_remote_duplicate_twin` 时按 32 键上限淘汰非活动目标旧键；`remove_request_tracking` 已补齐到 `drain_and_invalidate_consumer`、`take_next_queued` 跳过路径、`invalidate_page_consumer_and_pump`、`on_read_track_released`、`refresh_queued_transcript_cursors_from_model`、`fail_fenced_reads_on_recovery_abort` 与本地分页错误结算（`store/mod.rs:492–502, 1604–1608, 1633–1700, 1732–1748`；`dispatch.rs:1005, 1129, 1139`；`pump.rs:1812, 1834, 1990–2017`）。
- 单测：`pump.rs:5059`（E02-a：确认读耗尽恰好 1 次 Failed + 槽位清空 + 同游标重派发 + 成功 Landed）、`pump.rs:5242`（E02-b：`abandoned==0` 重复回包不弹 `P2`，`P2` 待真页才 Landed）、`pump.rs:5434`（F15 C3 不被跳过 + F14 表注释清零与 48 目标下表 ≤ 32）。

### 3) `E04` — 本地水合核对许可绑定目标集合：**闭环**

- 新增 `SolicitedHydratePermit { ticket, remaining_thread_ids }`（`store/mod.rs:2313`）；`dispatch.rs:443–462` 直接受理时 `record_accepted_solicited_hydrate_permit(ticket, local_thread_ids)`，背压受理时 `dispatch.rs:2193–2213` 优先取 `queued_solicited_hydrate_permits`，回退补齐 `thread_ids`。
- `recovery.rs:787–850`（`Idle`）：空结果且许可非空才弹队首；非空结果按 `hydrated_ids ∩ remaining_thread_ids` 求 `covered` 并只扣减 `covered`，无交集时**不弹出、不消耗任何 permit**（落回 `block_unsolicited_idle_hydrate` 规则）。
- `recovery.rs:933–947`（`AwaitingPinnedHydration`）：`threads` 与 `expected_recovery_hydrate_ids` 零交集时返回 `DropStale`（`pump.rs` 在 `reduce()` 前提前 return，不消耗 `pending_lag_hydrate_reconcile_ticket`）；`expected_recovery_hydrate_ids` 在 `advance_to_pinned_hydration` 赋值、`pump.rs:1106` 并入 `missing_uncertain_locals`、`finish_recovery`（`recovery.rs:1525`）清零。
- 票据统一：`pump.rs:1042–1049` 将 `take_last_matched_hydrate_permit()` 写入 `ui.transient.current_frame_matched_hydrate_permit`；`reducer.rs:343–365` 优先消费之并 `sync_consume_solicited_hydrate_permit`，直调 `reduce` 的回退走 `consume_matching_solicited_hydrate_permit`（同样的交集规则），空结果时 `clear_absent_local_thread_interactions`；`Error("HydratePinnedThreads")` 回收队首孤儿许可（`reducer.rs:3815–3819`，`pump.rs:1217–1221`）。
- 单测：`cards/tests.rs:3551` `e04_unsolicited_delegated_child_hydrate_never_steals_reconcile_permit_or_recovery`：冷启动后武装 `{A,B}` → 委派子线程 `[X]` 不消耗许可 → 真 `[A,B]` 放行（B 清锁、A 解锁 Failed）→ 恢复期 `AwaitingPinnedHydration` 穿插 `[X]` 不提前结束阶段。

### 4) `E05` + `E06` + `F09` + `F12` + `F13`：**闭环**

- **`E05`**：
  - `store/mod.rs:3836–3848` `is_currently_viewing_remote_thread` 严格按 `latest_selection.matches_remote`，`None` 时要求 `active_thread_id.is_none()` 且 `active_remote_thread` 匹配；
  - `dispatch.rs:461–466` 自动消歧核对：非当前视图的目标不再发 `OpenRemoteThread`，改写 `deferred_remote_reconcile_tickets[(H,T)]`（`store/mod.rs:3850–3862`，取 `max(ticket)`）；
  - `dispatch.rs:214–216` 已撤销 `has_queued_remote_reconcile_open` 的跨会话放行；`prune_invalid_navigation_backpressure`（`dispatch.rs:282–290`）与 `retry_backpressured_with`（`dispatch.rs:2040–2047`）将剪除的背压 open 票据转入 deferred；用户主动切回 `(H,T)`（`dispatch.rs:3460–3464`）或背压受理时（`dispatch.rs:1789–1800, 2184–2198`）`take_deferred_remote_reconcile_ticket` 以 `skip=0` 激活；
  - 手动刷新（`dispatch.rs:511–552`）：非当前远端目标显式同步 `latest_selection` 后经 `dispatch_solicited_interaction_reconcile` 发 `OpenRemoteThread`。
- **`E06`**：
  - 单飞串行：`TransientPayloads.serialized_remote_interactions` + `handle_intent`（`dispatch.rs:4109–4130, 4173–4194`）在 `has_pending_remote_interaction_for` 为真时入队并 `record_queued_approval_attempt`（卡片可撤回，0 网络发送）；`pump_next_serialized_remote_interaction`（`dispatch.rs:566–645`）在 `RemoteInteractionResolved`（`reducer.rs:3361`）、权威快照/重同步/恢复成功后的对账清锁（`reducer.rs:2761, 2946`、`pump.rs:1204`）、错误结算（`reducer.rs:3842`）、背压耗尽（`dispatch.rs:2527–2529`）、撤回（`dispatch.rs:1513–1515`）时递补下一笔；断连/通道关闭/主机移除清空未送出项并置 `Failed`（`dispatch.rs:1408, 1574`、`store/mod.rs:6061`）。
  - 未决写保护：`mark_interaction_attempt_accepted` 对远端键 `+1`；`remote_unsettled_write_counts` 在 `Error("ResolveRemoteInteraction")`（`store/mod.rs:5072–5081`）、`RemoteInteractionResolved`（`store/mod.rs:4979–4993`）、`apply_interaction_reconcile_decisions` 清零路径按抽屉原理守恒扣减（`reconcile_remote_write_counters_for`，`store/mod.rs:2622–2664`）；
  - 多已受理无快照严格 fail-closed（`store/mod.rs:5104–5154`：`candidates.len()>1` 且无 `deferred_wire_reconcile_snapshots` 时 `unlocked==0`，仅打 uncertain 票据）；有暂缓快照时 `remaining_in_flight > 0` 只清消失项、对仍 pending 的不解锁并 `preserve_remote_reconcile_open_ticket` + 存快照（`store/mod.rs:4674–4745`），待 `in_flight == 0` 由 `apply_deferred_wire_reconcile_snapshot_if_settled`（`store/mod.rs:2669–2738`）按 `snap_ticket >= marked && still_pending && 工作区一致` 精确解锁。
- **`F09`**：`reducer.rs:3274–3325` 在 `apply_remote_interaction_resolved` **之前**从 `accepted_interaction_attempts`（唯一 ws）/ `active_remote_thread` / `host_state.pending_interactions`（唯一同号 ws）提取 `resolved_sw` 并 `record_resolved_remote_interaction_workspace`（有界 32 条 FIFO，`store/mod.rs:4119–4156`），`clear_interaction_submissions_matching` 与 `cards/mod.rs:1097–1103` 观察者均使用之；`reconcile_remote_thread_interactions_with_pending`（`store/mod.rs:4640–4658`）在 `sw == None` 且多合法工作区时 `ambiguous_multi_ws` 拒绝跨空间解锁。
- **`F12`**：`dispatch.rs:590–607` `is_question_interaction_command` 覆盖 `SharedInteractionKind::Question` 与题类命令/动作变体；撤回排队（`dispatch.rs:1490–1498`：「问答提交」/「审批决定」）与背压耗尽（`dispatch.rs:2465–2479` 双去重键双文案）已区分。
- **`F13`**：`dispatch.rs:492–495` 与背压受理（`dispatch.rs:2196–2202`）一律 `skip_prior_opens = 0`。
- 单测：`cards/tests.rs:3807`（E05：背压 open 被剪除并 deferred、直接后台核对 0 发送、`B` 全程不被关闭、回 `A` 后精确结算）、`cards/tests.rs:4052`（E06：A→Q / Q→A 双向单飞、错误只解锁当前并递补、F12 撤回文案、双已受理 + 早到快照不解锁 + `Resolved(Q)` 后 A 精确解锁）。

### 5) `E07` + `F11`：**闭环**

- **`E07`**：
  - `AcceptedImportBatch` + `accepted_import_batches`（`store/mod.rs:2414–2424, 2571–2577`），`mark_import_batch_accepted_with_items`（`store/mod.rs:5229–5262`，有界 16，直接受理 `dispatch.rs:4593` 与背压受理 `dispatch.rs:2145` 均带 `items`）；`record_import_uncertain_outcome`（`store/mod.rs:5486–5510`）改为置 `marked_uncertain = true` 而不删除；
  - `classify_and_consume_imported_outcome`（`store/mod.rs:5269–5420`）按 `outcome_keys → errors 外部 ID → outcome_total` 三级归属：旧 `A` 专属命中返回 `LateUncertainBatch`（**保留 `B` 的 `accepted_in_flight_import_seq`/回执**，`reducer.rs:3527–3529`）；当前 `B` 专属命中返回 `ActiveBatch` 并只移除 `B`；无法区分时 `B` 降级为 `marked_uncertain` 并弹旧 `A`，返回 `AmbiguousWithActiveBatch`（reducer 仅清 `B` 锁，`commands/mod.rs:539–559` 解锁弹窗、清 `import_origin_target`、不自动关闭/跳转、0 写重放）；
  - `LateUncertainBatch` 观察者路径（`commands/mod.rs:520–537`）仅调用 `apply_late_import_outcome_non_settling`（`import_modal.rs:293–319`，不改 `importing`/`import_origin_target`）并弹后台提示，**不清 `B` 的 importing、不关弹窗、不移焦点**；`classify_and_consume_import_error`（`store/mod.rs:5422–5461`）对旧 `A`+活跃 `B` 返回 `AmbiguousWithActiveBatch` 并提示"前序或当前导入返回错误…可安全退出或重扫核对"（`commands/mod.rs:617–630`）。
- **`F11`**：`commands/mod.rs:421–429`（重开弹窗）与 `import_modal.rs:439–452`（手动重扫）统一以 `!event_channel_closed && !transport_disconnected && has_live_transport()` 判定 `can_scan`；不可扫描时不置 `scanning=true`、不派发 `ScanLocalSessions`，写入"事件通道已关闭或核心已断开，无法扫描本地会话"且弹窗仍可查看/关闭。
- 单测：`commands/tests.rs:3254`（E07：A 受理 → Lagged+恢复中止解锁 → 扫描受理 B → 迟到 A 不改 `B.importing`/不关弹窗/不抢焦点/不耗 `B` 来源 → 真 B 恰好结算一次并跳 `thr-e07-b`）、`commands/tests.rs:3448`（F11：关通道后重开弹窗与手动重扫均 `scanning==false` 且 `ScanLocalSessions` 发送 0 次）。

---

## 三、红线与回归覆盖度

| 维度 | 结论 |
| --- | --- |
| 新增禁用调用（生产） | **通过**：0 个（详见 §一） |
| UI 字号 | **通过**：无新增字号调用；最低字号守卫未削弱 |
| RefCell 动态借用 | **通过**：`E01` 修复到位，本单新增路径无跨调用持 `RefMut` |
| 新增回归单测 | **通过**：9 个（pump 3：E02-a、E02-b、F15+F14；cards 4：E01、E04、E05、E06；commands 2：E07、F11），均经真实 `PumpDriver` 驱动，无 `#[ignore]`；总测试 350 → 359 与新增 9 项吻合 |
| 既有测试改动 | 可接受：`cards/tests.rs` 中 `c05` case(3) 与 `c06` 改为直接在 `UiStore` 标记双已受理（因 `E06` 串行化后 `handle_intent` 不再让同会话第二笔直接进 Core），未降低对双受理歧义归因的覆盖 |

---

## 四、非阻塞 P2 观察项（不影响放行，建议后续关注）

1. **`last_page_event_isolated` 暂无生产消费者**：`reducer.rs` 在 9 处置位并由 `drain_all_tracked_requests`/`reduce` 入口复位，但 `pump.rs`/`reducer.rs` 未据此抑制 `NotifyObservers`；已合入的 `213l` 亦未读取该字段（其 E03 自力守卫）。属于为消费端预留的公开标记，当前无害，后续若 207/210 想消除原始事件兜底应接入此字段。
2. **同一批次多条 `LocalSessionsImported`/`ImportLocalSessions` 错误会覆盖帧级归属字段**：`last_import_outcome_attribution`/`last_import_error_attribution` 由 reducer 写入，feature 观察者在批末 effect 阶段才 `take()`；若同一 `process_frames` 批内出现两条导入终态，前者的归属会被后者覆盖（`record_import_uncertain_outcome` 也会把全部非 uncertain 批次一并标为 uncertain）。生产一次仅一笔在途导入，风险极低。
3. **导入归属不可判定时保守解锁**：`outcome_total == 0`（无键/无错误/无计数）或旧 `A` 与新 `B` 的 `session_keys`/`item_count` 完全相同时会落入 `AmbiguousWithActiveBatch`，`B` 被标 uncertain 并解锁弹窗但不自动关闭/跳转；符合"不可判定不取走来源与焦点"的审计要求，仅偶发多一次手工核对。
4. **`prune_remote_aux_maps` 仅淘汰非活动键**：若同时存在 >32 个"活动"远端目标（现实受单活动视图/单飞约束）上界会暂时超出 32；符合派工书"淘汰非当前活动目标的旧键"表述。
5. **`request_manual_interaction_reconcile` 切回远端视图未走 `invalidate_page_consumer_and_pump(Transcript)`**：手动刷新非当前远端卡片时同步改了 `latest_selection` 并清理远端分页，但未清本地 Transcript 分页代次；在途本地页回包仍可能落到本地模型并 `Landed`，属展示层无害边界。
6. **`pump_next_serialized_remote_interaction` 仅在移除自 `pending_backpressure` 时由撤回路径触发**：从 `serialized_remote_interactions` 队首撤回不触发递补；正常流中该情形需"无在途写却有排队项"，仅可能出现在测试直接构造下。
7. **`reconcile_remote_thread_interactions_with_pending` 在 `tracked.is_empty()` 时提前返回**：不会顺手清理上一轮遗留的 `deferred_wire_reconcile_snapshots` 与保留票据（仍由断连/Lagged/主机移除/`clear_lag_reconcile_tickets` 兜底清理），属极端状态下的陈旧残留。
8. **合入主分支后需补一次全量回归**：本单工作树基于 `6451bb20`（不含 `213l` 的 9 个文件）；`213k` 未删除/改签任何 `213l` 依赖的 `PageCoordinatorState`/`UiStore` 公开接口，但 `213k` 改变了远端分页错误/成功隔离与 `hydrate` 许可语义，建议 S 将 `213k` 合到 `feat/nsh-migration`（已含 `c22ca03`）后再串行跑一次 `cargo test -p workbench-app-nsh --locked`，确认 `213l` 的 `transcript`/`message_extras`/`workspace` 测试与本单 359 项同时全绿。

---

## 五、放行结论

- `E01`、`E02`（含 `R-213i #1`）、`E04`、`E05`、`E06`、`E07` 六项 P1 根因与 `F09`、`F11`、`F12`、`F13`、`F14`、`F15` 六项 P2 均已按 `DISPATCH.md` 精确修复并有真实 `PumpDriver` 回归单测；白名单、跨工单签名兼容、生产禁用调用、字号与格式红线全部通过。
- 未发现真实 P0/P1 缺陷；仅有 8 项非阻塞 P2 观察。
- **最终裁决：`approve_with_notes`**（`REVIEW 213k b2e531a3c024d284edc12e9d447d8951217dc497 approve_with_notes`）。
