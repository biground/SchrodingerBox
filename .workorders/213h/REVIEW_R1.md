REVIEW 213h 323085cf365e07acf0f69001d6dd7703ef5fc371 approve_with_notes

# R-213h · Round 1 独立代码审查报告

- **工单**：`213h` — `F-Wave2B` R2 工作区右栏分页未送达回收与边界加固闭环（`B02`/`B04` 211 侧 + `N01`/`N04`/`N05`/`N07`/`N08`/`N10`）
- **被审工作树**：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__213h-wave2b-r2-workspace-closure`
- **被审分支**：`wo/213h-wave2b-r2-workspace-closure`
- **基线 SHA**：`24df62078d99b5d7c2c4329abcbb0bdf94a62b2f`（`213f` 合入后父层）
- **被审精确 HEAD SHA**：`323085cf365e07acf0f69001d6dd7703ef5fc371`（`24df6207..323085cf` 共 2 笔提交：`cb66003` + `323085c`）
- **裁决**：**`approve_with_notes`** — P0 = 0，P1 = 0，P2（观察项/建议加固）= 4，P3（可选优化）= 3。八项指定闭环项（`B02`/`B04`/`N01`/`N04`/`N05`/`N07`/`N08`/`N10`）均已在生产代码与回归单测中落地，无阻塞性硬伤。

---

## 1. 审查方法、边界与只读实证

- 严格遵守操作禁令：**未运行任何 `cargo` / `rustc`**，未修改任何业务源码，未调用交互式提问工具；唯一写入为本文件。
- 只读检查手段：`git log` / `git diff` / `git status` / `rg` / `rustfmt --edition 2024 --check` / 逐文件人工阅读（含 `213f` 父层 `contracts/ports.rs`、`store/mod.rs`、`bridge/{dispatch,reducer,pump}.rs` 接口与行为核对）。
- 引用主监督 S 的串行实证（未重跑）：5 份改动 `.rs` 的 `rustfmt --edition 2024 --check` 退出 0；`cargo check -p workbench-app-nsh --bins --tests --locked` 退出 0 且 0 告警；多线程连续 3/3 轮 `cargo test -p workbench-app-nsh --locked` 均为 **325 passed / 0 failed**。
- 本审独立复核的 `rustfmt --edition 2024 --check`：`mod.rs` / `diff_preflight.rs` / `files_library.rs` / `review_pending.rs` / `tests.rs` 5 个文件**全部退出码 0**。
- **期外豁免**：`207 features/transcript/**` 的 `B01`/`B02`/`B06`/`B07`/`N03`/`N04` 发送端/`N06` 由并行工单 `213g` 负责，本审不计缺项（`N04` 只核 `211` 接收侧，`B02` 只核 `211` Library 检视器侧）。

---

## 2. 白名单、干净度与红线（硬门禁）

| 门禁 | 证据 | 结论 |
| --- | --- | --- |
| 改动白名单 | `git diff --name-only 24df6207..323085cf` 仅 5 文件：`crates/app-nsh/src/features/workspace/{mod.rs, diff_preflight.rs, files_library.rs, review_pending.rs, tests.rs}` | **通过**（100% 落在 `features/workspace/**`） |
| 工作树干净 | `git status --short` 输出为空；`git rev-parse HEAD` = `323085cf365e07acf0f69001d6dd7703ef5fc371` | **通过** |
| 空白错误 | `git diff --check 24df6207..323085cf` 无输出 | **通过** |
| 规模 | 5 files changed, +1588 / −84（其中 `tests.rs` +862，生产代码约 +726） | 与任务书范围相符 |
| 六类红线（生产） | 对 4 份非测试文件全部 `+` 行 grep `.unwrap()` / `.expect(` / `panic!` / `todo!` / `unimplemented!` / `unreachable!` | **0 命中，通过** |
| `model.borrow_mut()`（生产） | 同范围 grep `model.borrow_mut()` | **0 命中，通过** |
| 调试残留 | `+` 行 grep `println!`/`dbg!`/`eprintln!`/`TODO`/`FIXME` | **0 命中，通过** |
| 字号红线 | `review_pending.rs:521` `ui_font = px(theme.typo.ui_sm_size.max(15.))`；新增《撤回排队》按钮与说明文案全部使用 `ui_font`（≥15px） | **通过** |

> 说明：`tests.rs` 中出现的 `.expect(...)`（如 `std::fs::create_dir_all(...).expect(...)`）属测试模块，按 `AUDIT_REPORT_R2.md` §7 红线口径不计入生产六类调用。

---

## 3. 逐项对抗核查

### 3.1 `B02` · Library 分页未送达回收

**核查结论：通过。**

1. **同步拒绝即时清 loading**（`files_library.rs:1467–1520`）：
   - `cx.dispatch(UiIntent::LoadOlderTranscript { consumer: LibraryInspector, thread_id, before_seq, limit: 50 })` 之后立即读取 `cx.store.page_coordinator.borrow().is_page_active_for(PageConsumer::LibraryInspector, None, &thread_id, PageDirection::Older, before_seq)`。
   - 核对父层 `store/mod.rs:585–623`：`is_page_active_for` 依次覆盖 `older_in_flight`、`older_pending_dispatch`、`queued_older_inspector`、`extra_queued_older_inspector`，且 `host_id=None` 走本地分支，匹配 `(consumer, thread_id, direction, cursor_seq)`；与 `dispatch.rs:4788–4915` 入队/派发时写入的 `ActivePageRequest{cursor_seq: before_seq}` 完全一致。
   - `active_in_coord == false` 时当场 `ctl.clear_library_history_loading()` 并返回 `false`（覆盖无通道 `dispatch_tracked_read_command` 的 `has_live_command_transport` 失败、`shutdown_closing`、读隔离/去重后被丢弃等同步路径），不残留永久 loading。
   - 正常入队后 `bind_library_history_loading_generation(&target_key, before_seq, dispatched_gen)` 把派发代次写入 `LibraryHistoryLoadingState.generation`（`mod.rs:1385–1397`），供 `N08` 迟到页校验。
2. **异步未送达回收**（`mod.rs:2241–2290`）：
   - `workspace::install` 订阅 `cx.store.page_outcomes`；`notice.consumer == PageConsumer::LibraryInspector` 且 `PageOutcomeKind::Failed{..}` 时，核对 `ctl.library_history_loading`：若当前 loading 匹配 `(thread_id, generation 或 cursor_seq)`，**或**协调器中已无任何 `LibraryInspector` 活跃槽位（含 `extra_queued_older/newer_inspector` 两处补齐），立即 `clear_library_history_loading()`（内部 `bump_local()`）。
   - 已核对父层终态通知覆盖面：背压重试耗尽 → `on_read_track_released(..., "读请求重试次数耗尽…")` → `failed_page_outcome`（`dispatch.rs:1866–1880`、`733`）；异步断连 → `fail_all_reads_on_disconnect` → `notify_failed_pages`（`dispatch.rs:345–390`）；`Lagged` 丢页 → `pump.rs:1533–1538`；被取代/取消 → `dispatch.rs:4900`/`875`；恢复中止 → `dispatch.rs:437`。即「零 CoreEvent 回执」的三类失败均有唯一终态 `Failed` 通知。
   - `RefCell` 安全：监听器内 `library_history_loading.borrow()` 仅存在于内层块并在 `clear_library_history_loading()`（`borrow_mut`）之前释放；`page_coordinator` 为只读借用；父层 `notify_failed_pages` 调用点（`dispatch.rs:389/437/4900`、`pump.rs` 效果队列）均无协调器/`pending_backpressure` 借用跨越通知。

### 3.2 `N08` · 迁根迟到页隔离

**核查结论：通过。**

- `LibraryHistoryLoadingState` 完整保留派发时的 `LibraryTargetKey`（含规范化 `workspace_scope` 工作区根）、`before_seq`、`generation`（`mod.rs:197–201`）。
- 统一消费入口 `consume_pending_library_inspector_page`（`mod.rs:1446–1477`）：
  1. 先 `take()` 走 `ui.transient.library_inspector_page`（迟到页必被取走，不会滞留）；
  2. `library_history_loading` 已空（切目标/迁根/取消）→ **直接丢弃**；
  3. `st.target.is_remote || st.target.thread_id != page.thread_id` → 丢弃；
  4. `landed_generation` 存在且 `st.generation > 0 && st.generation != gen_id` → 丢弃；
  5. `local_library_target_key_for_thread(&ui.model.borrow(), &page.thread_id)` 与 `st.target` 逐字段比较（`LibraryTargetKey` 派生 `PartialEq`，含 `workspace_scope`）；不等即 `clear_library_history_loading()` 并丢弃，**绝不按当前新根重建键写入 `inspector_pages`**。
- 一致性核对：`active_library_target_key` 对本地线程就是调用 `local_library_target_key_for_thread`（`files_library.rs:69–122`），两者口径相同，不会误杀正常页。
- `ingest_inspector_page_for`（`mod.rs:1416–1439`）的旧「线程号相等即清状态」已收窄为 `st.target == target`，避免跨根误清。
- `CoreEvent::OlderTranscriptPageLoaded | NewerTranscriptPageLoaded` 分支（`mod.rs:2642–2650`）改为调用同一入口（`landed_generation = None`，仍强制 target 与权威根相等）；`Landed` 通知走 `Some(notice.generation)` 分支。两条路径均不会再污染新工作区检视器缓存。

### 3.3 `B04` · 211 审批详情常驻《撤回排队》

**核查结论：通过。**

- `render_pending_detail_view`（`review_pending.rs:846–848, 1016–1105`）：
  - `is_queued_unaccepted = cx.store.is_approval_queued_unaccepted(&shared_key)`，语义为 `shared_interaction_submissions[key] == InFlight && !accepted_interaction_attempts.contains(key) && queued_approval_attempts 含 key`（`store/mod.rs:2553–2560`），即「尚未送入 Core 的背压排队项」。
  - 该状态在 `busy`（InFlight）分支内渲染常驻底部操作条 `workspace-pending-decision-bar`，按钮 `test_id = "btn-pending-withdraw-queued-approval"`，文案「撤回排队」，字号 `ui_font`（≥15px），不受 5s Toast 过期影响。
- `withdraw_pending_queued_approval`（`review_pending.rs:188–210`）先复判 `is_approval_queued_unaccepted`，再调用 `213f` 的 `bridge::dispatch::withdraw_queued_approval`（`dispatch.rs:1138–1167`）：**原子**从 `pending_backpressure` 移除该 `ResolveApproval/ResolveRemoteInteraction` 条目 → 取出 `queued_approval_attempt` token → `fail_interaction_submission_if_attempt` 解锁 → `commit_dirty(workspace|transient)`。撤回后队列排空 0 次重放（由 `N05` 单测第 4 步实证）。
- 键一致性核对：`PendingTarget::to_shared_interaction_key()`（`review_pending.rs:101–108`）与 `shared_interaction_key_for_command()`（`dispatch.rs:950–981`）对本地/远端均逐字段一致（远端同含 `host_id` + `shared_workspace_id`），因此远端排队审批同样可撤回。

### 3.4 `N05` · 异步失败保留拒绝理由（不覆盖新编辑、无重入）

**核查结论：通过。**

- 提交侧（`review_pending.rs:221–340`）：
  - `Accepted | QueuedBackpressure` 分支：先 `backup_submitted_pending_reason(key, token, trimmed_note)` 再 `take_pending_reason_note_for(key)`（破坏性取走草稿前已落备份）；token 取自 `interaction_submission_attempt_token`。
  - 兜底（未走真实 dispatch 的 mock 路径）改为先 `begin_interaction_submission_with_token` 再备份 + 取走，消除「先取走再登记」的窗口。
  - `note: note.clone()` 保证提交载荷与备份使用同一份裁剪后文本。
- 恢复侧（`mod.rs:594–750`）：
  - 三条触发路径：① `CoreEvent::Error` 观察器（`mod.rs:2566–2569`）；② `install` 2c 的 `effect` 监听 `transient_rev`/`workspace_rev`（`mod.rs:2306–2318`，与 `features/commands/mod.rs:643` 同构模式）；③ 渲染前与提交前静默同步（`render_pending_subtab` / `try_submit_pending_approval` 调 `*_silent`，不写响应式信号）+ `pending_reason_draft_for` 内的 `store_weak` 按需对账（`mod.rs:594–630`，对应 HEAD 提交 `323085c` 的修复）。
  - 备份恢复仅在 `SharedSubmissionState::Failed(_)`（或 `None` 且 `key.is_live_approval`）时执行；`InFlight` 不恢复。
- **不覆盖用户新编辑**：`set_pending_reason_draft_for` 在任何非空输入时直接删除该 `shared_key` 的备份（`mod.rs:657–663`）；清空输入时若不在 InFlight 亦删除备份（`mod.rs:641–656`）。恢复函数另有 `user_has_newer_edit` 二次护栏（`mod.rs:625–628, 736–742`）。
- **确认解决后彻底清理**：`InteractionResolved` / `RemoteInteractionResolved` 观察器调用 `clear_pending_reason_and_backup_for`（`mod.rs:753–770`, 2492–2521），同时清 `pending_reason_drafts` 与 `submitted_pending_reason_backups`。
- **无 `RefCell` 重入**：`restore_failed_pending_reason_backups_inner` 先以短借用收集 `failed_keys` 并释放，再逐键 `borrow_mut().remove()`（临时量在 `let-else` 语句结束即释放），随后才 `pending_reason_drafts.borrow_mut()`；`store_weak.borrow()` 只用于 `Weak::upgrade()` 得到自有 `Rc`，不跨调用持有；`reconcile_failed_pending_reason_for_key` 内 `ui.model.borrow()` 仅作为实参临时借用。渲染路径 `render_pending_subtab` 在调用 `pending_reason_draft_for` 之前已释放 `model` 借用（`review_pending.rs:537–547`）。

### 3.5 `N01` · 预检取消总线回收水位与过期缓存

**核查结论：通过。**

- `install` 2b（`mod.rs:2293–2304`）订阅 `cx.store.preflight_cancelled` → `DiffPreflightCoordinator::on_preflight_cancelled`（`diff_preflight.rs:1494–1520`）：
  - 清 `in_flight` 中 `entry.request_id == request_id` 的条目；
  - 清 `latest_version_by_draft` 中 `latest_req == request_id` 的水位（保留已被更新请求接管的同轨水位）；
  - 触发 `prune_bounded_state` 并 `bump_local()`。
- 安全性核对：水位被清后，迟到的 `complete_async_verification_for` 在步骤 0 `version_is_latest == false` 直接返回，不会复活缓存或发通知（`diff_preflight.rs:1274–1287`）。
- `prune_bounded_state`（`diff_preflight.rs:1521–1588`）：
  - `cached`：先按 `git_epoch` 与 `READY_CACHE_TTL` 淘汰过期项，再按 `verified_at` 最旧截断到 `MAX_PREFLIGHT_CACHE_ENTRIES = 256`；与缓存查询侧同样按 epoch + TTL 判定（`diff_preflight.rs:1727–1746`），语义一致。
  - `latest_version_by_draft`：超 `MAX_PREFLIGHT_WATERMARKS = 256` 时，先快照释放借用，再查询 `ui.preflight_context(req_id)` 排序（**无上下文的遗留项 + 最小 request_id 优先淘汰**），最后回写 `borrow_mut()` 并在删除前二次校验 `cur == req_id`，避免误删被并发替换的新水位。
  - 已核对 `preflight_cancelled` 的广播点（`store/mod.rs:2458, 2480`）均在 `transient` 借用释放之后 `notify`，监听器内部对 `transient` 的只读访问安全。
  - 挂载点：`complete_async_verification_for`（1343）、`review_before_submit` 水位推进后（1755）、同步模式写缓存后（1776）——三处借用均已释放。

### 3.6 `N04` · 过期 `InspectApprovalPayload(Y)` 彻底置空旧选中 `X`

**核查结论：通过（211 接收侧；发送侧归 `213g`）。**

- `inspect_approval_by_quad` 的过期分支（`mod.rs:787–824`）：
  - `pending_compare.primary = None`（**不自动回退挑选任何其他项**）；
  - 仅当 `pinned_compare` 的 `(thread, interaction, host/local 语义)` 与过期 payload 匹配时才清 `pinned_compare`，不误清无关对照；
  - `pending_expanded_reason = None`，`bump_local()`，弹出 Warning Toast「该审批已处理或已失效」；
  - **不触碰 `pending_reason_drafts`**，`X` 的拒绝理由草稿完好保留。
- 渲染侧确认：`render_pending_subtab` 仅在 `compare_state.primary` 为 `Some` 时进入详情，否则回列表（`review_pending.rs:537–560`），因此不会自动重新绑定 `X`。
- 单测 `r213h_n04_...` 经真实 `handle_intent` 走 `UiIntent::Custom` → `inspect_approval_by_quad`，断言 primary 为 None、渲染后仍为 None、Toast 文案正确、`X` 草稿保留。

### 3.7 `N07` · 磁盘 `canonicalize` 严格 fail-closed + Git 刷新共用权威根校验

**核查结论：通过。**

- `verify_anchor_root_disk_canonical_blocking`（`diff_preflight.rs:716–743`）改为 `let (Ok(canon_anchor), Ok(canon_auth)) = (...) else { return false; };`——任一 `std::fs::canonicalize` 失败即 **严格 `false`**，删除了原先 `true` 退回词法放行的分支；规范化后仍复用 `anchor_root_matches_authoritative_root` 做严格子路径/相等判定（禁止祖先根）。
- 新增 `verify_anchor_for_git_refresh_blocking`（`mod.rs:2190–2206`）：`authoritative_root` 缺失 → `Blocked`（不读盘、不调 verifier）；词法根不匹配 → `Stale{None}`；磁盘 canonicalize 失败 → `Stale{None}`；**只有全部通过才调用 `verifier.verify_anchor`**。`verify_anchor_for_git_refresh_lexical`（`mod.rs:2171–2188`）同构（无盘 I/O，用于同步重检）。
- `refresh_git`（`mod.rs:1049–1160`）：在启动前于同一 `model` 借用内解析 `authoritative_root = resolve_authoritative_worktree_root_from_model(&model, &tid)`；OS 分支把 `authoritative_root` 移入 `blocking(...)` 逐条调用 blocking 校验器（磁盘 I/O 仍在后台线程）；非 OS 分支同样走 blocking 校验器再 `apply_diff_annotation_checks`。原 `recheck_active_diff_annotations(cx)` 的裸 `verifier.verify_anchor` 调用已被替换，**迁根后旧目录仍在磁盘存在时也不会去旧仓库执行 Git 查询**。
- `recheck_diff_annotations_with`（`mod.rs:1235–1275`）同样改为先解析 `authoritative_root` 再走 lexical 校验器。
- 发送侧（`diff_preflight.rs:1003–1027, 1820–1846`）保持既有的 None fail-closed 与磁盘规范化复核，未回退。
- 单测 `r213h_n07_...` 用真实临时目录验证：不存在路径三种组合均 `false`、同路径 `true`；迁根后 `verify_anchor_for_git_refresh_blocking` 与 `recheck_diff_annotations_with` 对 `CountingVerifier` 的调用计数均为 **0**，并断言 `observed_stale` / `MutateDraft{expected_version: Some(_)}` 的实时版本保护写回。

### 3.8 `N10` · `MarkChangesRead` 即时断连回滚同步移除去重标记

**核查结论：通过。**

- `maybe_mark_changes_read`（`mod.rs:838–885`）在派发 `UiCommand::MarkChangesRead{thread_id}` 之后读取 `ui.model.borrow()`，若该线程 `has_unread_changes` 仍为 `true`（即 `bridge/dispatch.rs:3965–3990` 在 `Err(Disconnected)` 且 `changed && prev_unread` 时已回滚），立即 `marked_changes_read_threads.borrow_mut().remove(&tid)`。
- 派发同步性核对：生产路径 `shell/mod.rs:280–284` 的 `emit` 直接调用 `bridge::dispatch::handle_intent`，因此派发返回后即可读取到回滚后的模型状态；背压入队路径（`Err(Backpressure)`）模型保持已读，`still_unread == false`，去重标记正确保留。
- 单测 `r213h_n10_...` 实证：断连 → 模型仍未读且去重集不含 `thr-n10`；重连后**无任何新 `TurnChangesUpdated`** 再次调用即成功提交且只发 1 次 `MarkChangesRead`；第三次调用不再重复发送。

---

## 4. 新增回归测试审查（`features/workspace/tests.rs` +862）

| 测试 | 覆盖 | 真实性评估 |
| --- | --- | --- |
| `r213h_b02_library_pagination_recovers_on_sync_disconnect_backpressure_exhaustion_and_async_disconnect` | 无通道同步拒绝 / `shutdown_closing` / 背压 5 次重试耗尽 / 异步断连 / 重连可再发 | **通过**。走真实 `handle_intent` + `command_sink`，耗尽与断连均**不产生任何 `CoreEvent`**，逐段断言 `library_history_loading` 清零；重连后重新 `request_library_older_history` 返回 `true` |
| `r213h_n08_library_late_page_after_local_root_migration_is_strictly_dropped` | 迁根（`set_thread_worktree`）前后两种路径的迟到旧页 | **通过**。经 `bridge::reducer::reduce` + `apply_ui_effect_immediate` 真实落地 `library_inspector_page` 与 `Landed` 通知；断言旧根/新根/第三根缓存均空且 loading 被清 |
| `r213h_b04_pending_detail_withdraw_queued_approval_unlocks_and_never_replays` | 前序 `MarkChangesRead` 耗尽阻塞 → 审批排队 → Toast 过期 → 渲染 + 撤回 → 排空队列 0 重放 | **通过**。真实 `try_submit_pending_approval` + 真实 `render_pending_subtab` 渲染路径；断言撤回后拒绝理由恢复、锁解除、`ResolveApproval` 投递计数为 0 |
| `r213h_n05_rejection_reason_restores_on_async_failure_and_preserves_newer_user_edits` | 背压耗尽恢复 / 已受理后 `CoreEvent::Error` 恢复 / 清空与新编辑不被覆盖 / `InteractionResolved` 彻底清理 | **通过**。四段均断言草稿内容与备份表状态；捕获实际发出的 `ResolveApproval{note: Some("表内仍有未归档审计记录")}` 载荷 |
| `r213h_n01_preflight_cancel_bus_reclaims_in_flight_watermarks_and_bounds_entries` | `remove_preflight_context` → 回收 in_flight + 水位；280+ 项超界后 `watermark_count/cached_count <= 256` 且保留活跃项 | **通过**。走真实 `DiffPreflightReviewer` + 真实 `preflight_cancelled` 广播；容量与优先级（活跃优先保留）均有断言 |
| `r213h_n04_expired_watch_inspect_clears_selected_x_without_fallback_and_keeps_x_draft` | 先选 `X` + 草稿 → 过期 `Y` 的 `InspectApprovalPayload` | **通过**。经 `handle_intent(UiIntent::Custom)` 真实解码链路；断言 primary 为空、渲染不回退、Toast 文案、`X` 草稿保留 |
| `r213h_n07_disk_canonicalize_fails_closed_and_git_refresh_never_reads_migrated_old_root` | 真实临时目录 canonicalize 失败 fail-closed；迁根后旧目录仍存在 | **通过**。`CountingVerifier` 计数为 0 是强断言，直接排除「去旧目录执行校验」 |
| `r213h_n10_mark_changes_read_clears_dedup_on_disconnect_rollback_and_succeeds_after_reconnect` | 断连回滚 → 去重集移除 → 重连无新事件可再次提交 → 不重复发 | **通过**。真实 `handle_intent` 路径，断言发送计数为 1 |

**存量测试改动复核**（3 处）：`library_inspector_pagination_uses_isolated_consumer...`、`controller_registry_evicts_on_owner_dispose...`、`p1_10_and_p2_03_library_isolates...` 均改为让 `emit` 真正路由到 `bridge::dispatch::handle_intent`（此前是纯记录型 mock，无法覆盖新 `is_page_active_for` 判据），并在 `controller_registry_...` 中补 `older_in_flight = None` 以模拟 reducer 释放槽位；`stale_diff_annotation_recheck_latches_mark_stale...` 补 `workspaces.push("D:/repo")` 以匹配 `make_diff_anchor` 的 `root: "D:/repo"`（否则新 fail-closed 会把锚点判为无权威根 `Blocked`）。**均为合理化加固，未削弱既有断言**。

---

## 5. 发现项（均非 P0/P1）

### P2-1 · `submitted_pending_reason_backups` 在「锁被清为 None 且交互不再活跃」时不会回收
- 位置：`mod.rs:594–630`（`reconcile_failed_pending_reason_for_key`）、`mod.rs:707–750`（`restore_failed_pending_reason_backups_inner`）。
- 现象：备份只在三种时机删除——① 状态转为 `Failed` 被消费；② 用户编辑/清空草稿；③ `InteractionResolved`/`RemoteInteractionResolved` 观察器。若某条交互的共享锁被其它域直接清成 `None`（如 `features/cards/mod.rs:669/671` 的 `clear_interaction_submission(s)` 走的是卡片侧结算），而 workspace 观察器未收到对应的 resolved 事件，或快照重载后该交互直接消失，`HashMap` 条目会长期驻留（无容量上限）。
- 影响：内存级轻微泄漏（每条仅一个 `String`），且 `None` 分支只在 `is_live_approval` 为真时才恢复，不会错误回填。不构成功能阻塞。
- 建议：在 `None` 且 `!key.is_live_approval` 时也顺手 `remove` 该备份，或给该表加有界容量淘汰（与 `N01` 同风格）。

### P2-2 · `Failed` 监听器 `st.before_seq == notice.cursor_seq` 为宽松匹配
- 位置：`mod.rs:2255–2260`。
- 现象：只要 `thread_id` 与游标相等即视为「本请求失败」，未要求 `generation` 相等（`st.generation == 0` 时无法比对）。
- 影响：静态推演下无现实可达路径会误清（`library_history_loading` 单飞 + 每个请求有且仅有一个终态通知），但一旦未来出现「同线程同游标的两笔在途请求」，旧请求的迟到 `Failed` 可能提前清掉新请求的 loading，进而让新请求的正常落地页被 `N08` 判为「无 loading」而丢弃。
- 建议：`st.generation > 0` 时收紧为 `st.generation == notice.generation`；`st.before_seq == notice.cursor_seq` 仅作为 `st.generation == 0` 的回退判据。

### P2-3 · `clear_pending_reason_and_backup_for` 的远端分支未比对 `shared_workspace_id`
- 位置：`mod.rs:753–770`。
- 现象：远端清理条件为 `k.host_id == Some(host) && k.thread_id == thread && k.interaction_id == interaction`，未校验 `k.shared_workspace_id`（而 `to_shared_interaction_key()` 会带上该字段）。
- 影响：同一 host 下若存在跨共享工作区复用的 `thread_id + interaction_id` 组合，会误清另一工作区的草稿/备份。`interaction_id` 通常线程内唯一，风险极低。
- 建议：把 `shared_workspace_id` 一并纳入清理条件（或按 `PendingTarget` 的完整四元组做键）。

### P2-4 · `refresh_git` 端到端路径缺少直接回归
- 位置：`mod.rs:1049–1160`。
- 现象：`N07` 单测覆盖了 `verify_anchor_root_disk_canonical_blocking`、`verify_anchor_for_git_refresh_blocking` 与 `recheck_diff_annotations_with`，但 `refresh_git` 自身（含非 OS 同步分支的 `apply_diff_annotation_checks` 写回）无测试调用点（仓库存量亦无 `refresh_git` 测试）。
- 影响：仅覆盖度问题；两个分支调用的都是被测 helper，逻辑等价。
- 建议：补一条 headless 下 `refresh_git` + 迁根锚点的断言（verifier 计数 0 且 `mark_stale` 落盘）。

### P3-1 · 备份中的 `attempt_token` 为死字段
- `backup_submitted_pending_reason` 存入的 `Option<u64>` token 在三条恢复路径中均以 `_token` 忽略。静态推演下不会造成错误恢复（新尝试若有 note 会覆盖同键备份；无 note 的批准不取走草稿，`user_has_newer_edit` 护栏生效），但字段语义未兑现。建议要么用 token 做恢复前校验，要么删除该字段以免误导。

### P3-2 · 跨线程迟到页由「缓存到原键」变为「直接丢弃」
- `consume_pending_library_inspector_page` 在 `st.target.thread_id != page.thread_id` 时把页面 `take()` 后丢弃（此前会按页面自身线程键入缓存）。这符合 `N08` 的严格口径，属可接受的保守取舍，仅轻微降低多线程切换场景的缓存命中率。

### P3-3 · 反应式 `effect` 内 `bump_local()` 可能触发一次 debug `warn_write`
- `install` 2c（`mod.rs:2306–2318`）在 `effect` 内调用 `restore_failed_pending_reason_backups` → `bump_local()`（`local_rev.set`）。`nsh-core` 的 `warn_write`（`third_party/nsh/nsh-core/src/reactive.rs:2248–2273`）仅在 debug 下记录警告、不 panic，且 `features/commands/mod.rs:643` 等既有代码采用同一模式。可忽略。

---

## 6. 结论

- 8 项指定闭环（`B02`、`N08`、`B04`、`N05`、`N01`、`N04`、`N07`、`N10`）在生产代码与回归单测中均已实质落地，且经父层接口（`is_page_active_for` / `PageOutcomeBus` / `PreflightCancelBus` / `is_approval_queued_unaccepted` / `withdraw_queued_approval` / `reducer` 真实链路）交叉核对，无悬空等待、无错根污染、无理由丢失、无旧仓库读取、无去重残留。
- 白名单、干净度、格式、六类红线、`model.borrow_mut()` 全部通过。
- 未发现 P0/P1 硬伤；上述 4 条 P2 与 3 条 P3 均为防御性加固/覆盖度建议，可在后续工单或 `213g` 合并后一并处理。

**裁决：`approve_with_notes`**（`213h` / `323085cf365e07acf0f69001d6dd7703ef5fc371` 可放行合入）。
