# 派工任务书：`213h` — `F-Wave2B` R2 工作区右栏分页未送达回收与边界加固闭环（`B02`/`B04` 211 侧 + `N01`/`N04`/`N05`/`N07`/`N08`/`N10`）

- **基线与工作树**：切自 `213f` 合入后的 `feat/nsh-migration` HEAD；专属隔离工作树 `D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__213h-wave2b-r2-workspace-closure`（分支 `wo/213h-wave2b-r2-workspace-closure`）。
- **参考审计报告**：精读 `.workorders/F-Wave2B/AUDIT_REPORT_R2.md` §2（`B02`、`B04`）与 §5（`N01`、`N04`、`N05`、`N07`、`N08`、`N10`），并先查看 `213f` 已合入的 `crates/app-nsh/src/contracts/ports.rs`、`crates/app-nsh/src/store/mod.rs`、`crates/app-nsh/src/bridge/dispatch.rs` 中的 `PageOutcomeNotice` / `ui.page_outcomes` / `ui.preflight_cancelled` / `PageCoordinatorState::is_page_active_for` / `ui.is_approval_queued_unaccepted` / `withdraw_queued_approval`。
- **严格可写白名单（与并行工单 `213g` 100% 零文件重叠）**：
  1. `crates/app-nsh/src/features/workspace/**`
  - **严禁**修改其他任何目录（包括 `contracts/`、`store/`、`bridge/`、`shell/`、`platform_open.rs`、`features/{sidebar,transcript,composer,cards,message_extras,auxiliary,commands}/**`）！
- **绝对红线**：
  - **严禁运行任何 `cargo` / `rustc` 命令**；允许 `rustfmt --edition 2024 --check`、`rg` 与 `git`；严禁调用交互提问工具；
  - 生产代码严禁新增 `.unwrap()` / `.expect(...)` / `panic!` / `todo!` / `unimplemented!` / `unreachable!()`；UI 字号 `>= 15px`。

---

## 必须 100% 闭环的阻断项与加固项

### 1. `B02` & `N08`（`features/workspace/{files_library.rs, mod.rs}`）：Library 检视器分页未送达/断连/耗尽可靠回收 + 迟到页严格校验原根与绑定代次
- **B02 回收修复**：
  - 在 `workspace::install(cx)` 中订阅 `cx.store.page_outcomes.subscribe(...)`：
    - 当收到 `notice.consumer == PageConsumer::LibraryInspector` 且 `matches!(notice.outcome, PageOutcomeKind::Failed { .. })` 时：立即核对 `ctl.library_history_loading`（若匹配该 `thread_id` / `generation` 或当前协调器已无 `LibraryInspector` 活跃请求），立即调用 `ctl.clear_library_history_loading()` 并 `ctl.bump_local()`！
  - 在 `files_library.rs::request_library_older_history` 派发 `UiIntent::LoadOlderTranscript` 之后：
    - 立即检查 `cx.store.page_coordinator.borrow().is_page_active_for(PageConsumer::LibraryInspector, None, &thread_id, PageDirection::Older, before_seq)`：若因同步无通道 / 立即 `Disconnected` / 退出拒绝而未进入协调器（为 `false`），**当场调用 `ctl.clear_library_history_loading()` 并返回 `false`**，绝不残留永久 loading！
- **N08 迁根迟到页隔离**：
  - 在 `LibraryHistoryLoadingState` 中完整保留派发时的 `LibraryTargetKey`（含当时的规范化工作区根/scope）、`before_seq` 与 `dispatched_generation`；
  - 在 `workspace/mod.rs:2235–2253` 消费 `ui.transient.library_inspector_page.take()`（或收到 `PageOutcomeKind::Landed`）时：**必须要求当前 `library_history_loading` 仍存在、且 `st.target.thread_id == page.thread_id`、且 `st.target` 与当前该线程的权威 `local_library_target_key_for_thread(&ui.model.borrow(), &page.thread_id)` 完全相等（即同一线程未在等待期间迁移到新工作区根！）**！若 `library_history_loading` 已因切目标/迁根被清空，或当前权威根与派发时 `st.target` 不一致，**直接丢弃该迟到旧页**，绝不按当前新根重建键塞入新工作区的检视器缓存！

### 2. `B04` & `N05`（`features/workspace/{review_pending.rs, mod.rs}`）：211 审批详情持久撤回排队入口 + 异步失败保留拒绝理由
- **B04（211 详情侧配套入口）**：
  - 当 211 审批详情中当前选中的审批项处于 `ui.is_approval_queued_unaccepted(&shared_key)`（即排在前序阻塞写命令或背压队列后尚未送入 Core，哪怕 5s Toast 已消失！）时：在详情操作栏渲染常驻可见的 `撤回排队` 按钮（test_id `"btn-pending-withdraw-queued-approval"`，字号 `>= 15px`），点击即调用 `213f` 暴露的 `withdraw_queued_approval` 原子撤回未送出审批并解锁，允许用户立即改选或重试！
- **N05（异步失败不丢失拒绝理由）**：
  - 在 `review_pending.rs:204–243` 提交审批（特别是 `QueuedBackpressure` / `Accepted`）时：**不要在收到 `Accepted | QueuedBackpressure` 的瞬间就破坏性删掉草稿**，或者将当次提交使用的 `(attempt_token, trimmed_note)` 保存在 `ctl.submitted_pending_reason_backups: HashMap<SharedInteractionKey, String>` 中：
    - 仅当 `CoreEvent::InteractionResolved` / `RemoteInteractionResolved` 确认该交互真正解决时彻底清理草稿与备份；
    - 若提交期间已清空输入框，而后续发生背压耗尽、异步断连、排队撤回或 `CoreEvent::Error` 导致 `ui.interaction_submission_state(&shared_key)` 变为 `Some(SharedSubmissionState::Failed(_))`：若用户在等待期间**未重新编辑**该交互的新拒绝理由（当前草稿为空），自动将备份的原拒绝理由回填恢复（绝不覆盖用户已手敲的新编辑）！

### 3. `N01`（`features/workspace/{diff_preflight.rs, mod.rs}`）：响应预检取消总线回收队列项水位与过期缓存
- 在 `workspace::install(cx)` 中订阅 `cx.store.preflight_cancelled.subscribe(...)`：
  - 当某个 `request_id` 被取消/结束时，清理 `DiffPreflightCoordinator` 中关联该已取消请求/队列项的 in-flight 追踪或过期水位记录（如给队列项水位/缓存增加有界容量淘汰，优先清理已无活跃 `preflight_context` 的旧条目），避免长期运行累积遗留水位。

### 4. `N04`（`features/workspace/{mod.rs, review_pending.rs}`）：确认过期 Watch `InspectApprovalPayload` 100% 清除已展示的另一项审批 `X`
- 核对 `workspace/mod.rs:608–634, 1935–1959` 与 `review_pending.rs`：当先选中了仍有效的审批 `X`，随后收到 `InspectApprovalPayload(Y)` 而 `Y` 已不在当前待处理审批列表中时，确保 `pending_compare.primary`（以及任何回退展示快照）被**彻底置空（不自动回退自动挑第一条 `X`！）**，直到用户主动在列表重新点选其他项，同时弹出清晰过期提示，保留 `X` 原有的拒绝理由草稿不丢失。

### 5. `N07`（`features/workspace/{diff_preflight.rs, mod.rs}`）：磁盘 `canonicalize` 失败严格 fail-closed + Git 刷新共用权威根校验
- 修改 `diff_preflight.rs:706–724` `verify_anchor_root_disk_canonical_blocking`：当权威根或锚点根在磁盘上 `std::fs::canonicalize` 返回 `Err` 时，**严格返回 `false`（fail-closed 拒绝，绝不再返回 `true` 退回词法放行！）**；
- 修改 `workspace/mod.rs:848–908` Worktree Git 刷新中的 Diff 批注检查：
  - 在启动后台 `verify_anchor` 前先解析当前会话的 `authoritative_root = resolve_authoritative_worktree_root(&ui.model.borrow(), &tid)`；
  - 对每条草稿 Diff 批注：若 `authoritative_root` 缺失、词法根不匹配（`!anchor_root_matches_authoritative_root(&anchor.root, authoritative_root.as_deref())`）或后台磁盘 `canonicalize` 根校验失败，**严禁去旧 `anchor.root` 目录执行 Git 命令读取旧仓库**！直接将该锚点判为根已失配/过期（按实时版本保护标注 stale 或跳过旧目录读取）。

### 6. `N10`（`features/workspace/mod.rs`）：`MarkChangesRead` 即时断连回滚时同步移除功能域去重标记
- 修改 `workspace/mod.rs:639–679` `maybe_mark_changes_read`：
  - 在派发 `UiIntent::DispatchCore(Box::new(UiCommand::MarkChangesRead { thread_id }))` **之后**，读取 `ui.model.borrow()` 检查该线程的 `has_unread_changes`：仅当父层确实将其置为已读（`has_unread_changes == false` 且未因同步 `Disconnected` 被 `dispatch.rs` 回滚为 `true`）时才保留在 `marked_changes_read_threads` 集合中；若仍为 `has_unread_changes == true`（即时断连回滚），立即从 `marked_changes_read_threads` 移除该 `thread_id`，保证重连后无新变化直接重新进入同一 Diff 页仍能正常提交已读！

---

## 必须新增的回归单元测试（写入 `features/workspace/tests.rs`）
1. **`B02` & `N08`**：
   - `request_library_older_history` 在无通道同步断连、背压 5 次重试耗尽、异步断连（均不产生任何 `CoreEvent` 页回执）时，`library_history_loading` 均自动清零，重连后可重新发起；
   - 本地线程 `T` 发起 `LibraryInspector` 分页后，在回包前将 `T` 的工作区根迁移到新目录，随后返回旧根的迟到页：断言该旧页被丢弃、**不进入新根的检视器页缓存**。
2. **`B04` & `N05`**：
   - 前序写命令耗尽阻塞时，211 审批详情提交进入排队未送达，通过 `withdraw_queued_approval` 撤回后立即解锁且后续排空队列 0 次重放；
   - 填写拒绝理由后提交进入 `QueuedBackpressure`，随后触发背压耗尽或异步 `CoreEvent::Error` 失败：断言原拒绝理由自动恢复可继续重试；若等待期间用户未覆盖则保留，若用户解锁后输入了新理由则不覆盖新理由。
3. **`N04`、`N07`、`N10`**：
   - 先选中有效审批 `X`（并填写草稿备注），再派发已过期 `Y` 的 `InspectApprovalPayload`：断言当前详情不再显示 `X`（不自动回退绑 `X`），且 `X` 的草稿备注仍完好保留；
   - `verify_anchor_root_disk_canonical_blocking` 对不存在路径（`canonicalize` 失败）返回 `false`；线程迁根后旧目录仍在磁盘存在时，Git 刷新绝不去旧目录执行校验放行；
   - 断连状态下调用 `maybe_mark_changes_read`，模型保持未读且 `marked_changes_read_threads` 不残留该线程，恢复连接后不需新 `TurnChangesUpdated` 即可再次成功标记已读。

## 交付检查清单
1. 对本单修改的全部 `.rs` 文件运行 `rustfmt --edition 2024 --check` 确认退出码 `0`；
2. 检查 `git diff --name-only <base>..HEAD` 严格仅含 `crates/app-nsh/src/features/workspace/**`，`git diff --check` 无输出，`git status --short` 干净；
3. **严禁运行任何 `cargo` / `rustc` 命令**；
4. `git commit` 提交至 `wo/213h-wave2b-r2-workspace-closure` 并回报精确 `HEAD SHA`、改动文件列表与逐项闭环证据。
