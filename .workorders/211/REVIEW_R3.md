REVIEW 211 b6eb99571e2803a3543a2d30e45b6c2db5372a31 approve_with_notes

# WO-211 Round 3 轻量增量只读复审报告

- **被审 HEAD**：`b6eb99571e2803a3543a2d30e45b6c2db5372a31`（前序 `6272487a87be9627d13507aa35783477dd58e306`）
- **分支 / Worktree**：`wo/211-feature-workspace` / `D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__211-feature-workspace`
- **冻结基线**：`209552c55e367bcc871d5cdb8b0133e024a56af9`
- **增量补丁**：`REVIEW_DIFF_R3_INCR.patch`（5 文件，+268 / -10：`diff_preflight.rs`、`mod.rs`、`review_pending.rs`、`shell.rs`、`tests.rs`）
- **只读约束**：本轮只读核查，**未运行 `cargo` / `rustc`，未修改任何业务源码**。主监督 S 串行事实：全量 `git diff 209552c5..b6eb9957` 严格 10 个 `crates/app-nsh/src/features/workspace/**` 白名单文件、0 触碰 42 份冻结父文件；`rustfmt --edition 2024 --check` 10 文件 exit=0；`cargo check -p workbench-app-nsh --bins --tests --locked` exit=0（0 warning）；连续 3 次多线程 `cargo test -p workbench-app-nsh --locked` 全通过（`122 passed; 0 failed`，较 R2 的 121 净增 1 组测试 + 既有断言增强）。本次独立核对：`git status --short` 为空、HEAD `b6eb9957`、`git diff --name-status` 10 文件白名单一致。

## 0. 裁决

**Verdict: approve_with_notes**

R2 遗留的两项阻断性 P1 在正常生产路径上均已闭环，3 项小 P2 也已按约修复并补回归断言；未发现新的 P0/P1。剩余为不影响合入的 P2 观察项与上一轮已记录、本轮未要求处理的 P2 债务（见 §3）。

---

## 1. 2 项残留 P1 闭环核验

### 1.1 P1-3 残留：`DraftSaved` 保留 stale/rebind 候选 —— ✅ 已闭环

- **核心修复**
  - `diff_preflight.rs:641-658`：`invalidate_draft` 现在只清 `in_flight` 与 `cached`；原先删除 `observed_stale_ids` / `rebind_candidates` 的逻辑拆到独立 `clear_thread_observations(thread_id)`。
  - `mod.rs:1750-1752`：`CoreEvent::DraftSaved` 仍只调用 `invalidate_draft(draft_key)`，不再抹掉可视 stale 与候选。
  - 显式批注重绑/移除仍经 `review_diff.rs:953-955, 978-980` 的 `clear_annotation_state` + `invalidate_draft` 清理单条状态；`mod.rs:697-733` 锁存 stale 时先 `record_observed_stale` 再 `MutateDraft`，保存确认后候选仍在。
- **回归证据**
  - `tests.rs:1476-1491`：在锁存 `mark_stale` 后主动 `event_observers.notify(CoreEvent::DraftSaved { draft_key: "thr-a", applied: true, .. })`，随后断言 `is_observed_stale("thr-a","diff-1")` 为 true、`rebind_candidate("thr-a","diff-1")` 仍为 `Some`，且不污染 `"thr-b"`。
  - 既有 `stale_diff_annotation_recheck...` 仍验证 latched stale 不短路 `Blocked` 优先级及 `evaluate_anchors` 候选。
- **结论**：`DraftSaved`（含 `mark_stale` 触发的保存往返及 composer 自动保存）不再导致 `btn-rebind-diff-ann-*` 消失；R2-① 闭环。

### 1.2 P1-5 残留：`WorktreeGit` 切线程/工作区自动 `refresh_git` —— ✅ 已闭环

- **核心修复**
  - `mod.rs:641-660` 新增 `ensure_worktree_git_loaded_if_needed`：仅当右栏打开、路由为 `Review(Diff)`、模式为 `WorktreeGit`、当前本地 scope 存在、且当前 scope 未加载（`git_snapshot_scope == scope && git_snapshot.is_some()` 为 false）且无同 scope 在途（`git_refreshing_scope`）时，调用 `refresh_git`。
  - `mod.rs:623-636` `sync_git_scope` 切换 scope 时同时清理 `git_refreshing_scope`、旧快照、选中行并 bump `git_request_gen` + preflight epoch。
  - `mod.rs:674-755` `refresh_git` 在启动/同步/拒绝路径维护 `git_refreshing_scope`，异步完成按 `req_gen` 清除并校验 scope/generation；`ensure_*` 防重入，避免 effect 循环。
  - `shell.rs:51-76` effect：`WorktreeGit` 且本地非远端时调 `ensure_worktree_git_loaded_if_needed`；离开 `Review(Diff)`/关闭面板走 else 分支清理远端访问键。
  - `mod.rs:1730-1749` `CoreEvent::TurnChangesUpdated`：bump preflight epoch 后，若当前 Git scope 命中该线程则清空快照/在途标记，并尝试 `ensure_worktree_git_loaded_if_needed`；未触发刷新时 `bump_local`。
- **回归证据**
  - `tests.rs:2053-2176` 新测试挂载真实 shell effect：初始 WorktreeGit 模式自动加载 A 的快照与 scope；切到线程 B 后 `git_request_gen` 递增、`git_snapshot_scope == (thr-b, dir_b)`、`git_snapshot.is_some()`、`git_refreshing_scope` 归零；随后验证远端 Diff 离开/重入会重新派发 `LoadRemoteThreadChanges`（计数 1 → 2）。
- **结论**：切线程/工作区不再停在“正在读取工作区 Git 状态…”，且保留 `(thread_id, dir)` scope 隔离与 generation 防过期结果；R2-② 闭环。

---

## 2. 3 项小 P2 修复核验

1. **§3-3 远端变更刷新去重键（已修）**
   - `shell.rs:71-75` 离开 `Review(Diff)`/关闭面板时 `clear_remote_changes_visit_key()`（`mod.rs:524-526`）。
   - `mod.rs:1582-1600` `RemoteThreadChangesLoaded` 在非 Diff 视图时清理匹配的 `requested_remote_changes_key`，并保留 `remote_changes_denied` 清理不变；避免 Viewing Diff 时 `workspace_rev` 触发重复请求。
   - 新测试 `tests.rs:2162-2174` 断言离开 Files 再进入 Diff 后派发计数由 1 变 2。
2. **§3-4 `maybe_mark_changes_read` 信号发布（已修）**
   - `mod.rs:474-522`：在清模型 `has_unread_changes` 后手动 bump `workspace_rev`、`sidebar_rev` 并 `bump_local`，再派发 `MarkChangesRead`。
   - `tests.rs:2031-2046` 断言三点：模型未读清零、`workspace_rev` 与 `sidebar_rev` 均递增。
3. **§3-6 审批单飞锁（已修）**
   - `mod.rs:384-388` `clear_selected_pending` 不再清 `pending_submitting`；`mod.rs:444-462` `begin_pending_submit` 对任何已有在途锁（`slot.is_some()`）一律拒绝，新增 `finish_local_pending_submit` 仅清理本地同 key 锁。
   - `review_pending.rs:1153-1155, 1216-1218` 本地拒绝/批准在 `clear_selected_pending` 前显式 `finish_local_pending_submit`；远端保持锁直至 `RemoteInteractionResolved`/Error 观测器清理。
   - `tests.rs:1801-1809` 断言同 key/异 key 均拒绝、`clear_selected_pending` 不释放远端样式锁、`finish_local_pending_submit` 后可重新提交。

---

## 3. 非阻断 P2 备注（notes）

1. **`clear_thread_observations` 目前无调用方**：`diff_preflight.rs:650-658` 新方法为 `pub`（不会触发 dead_code 警告），但全工作区 grep 仅定义处；跨线程/归档/删除时 `observed_stale_ids` 与 `rebind_candidates` 旧键会一直留存（按 `(tid,id)` 有界、UI 按现存批注过滤，不产生错误显示）。建议在 `sync_on_active_thread_change` 线程切换或批注清理路径调用，或删除死方法。
2. **面板卸载取消在途任务时的状态残留（建议关注）**：`mod.rs:704-740` 的 Git 刷新 `spawn` 与 `mod.rs:985-1045` 的 HTML 快照 `spawn` 均在 owner 树内创建；若用户在请求完成前关闭右栏导致子树 owner 被销毁、任务被取消，`git_refreshing_scope`（`mod.rs:695`）或 `html_detail_state.loading`（`mod.rs:943-952`）可能保持“进行中”。重开时 `ensure_worktree_git_loaded_if_needed` 会因 `already_refreshing` 为真跳过自动刷新（可手动点刷新/重切模式恢复），HTML 详情可能停留加载态（可返回后重进恢复）。建议在 effect cleanup/mount 初始化时清理 `git_refreshing_scope`/将未完成 HTML 加载复位或 bump `html_detail_gen`。
3. **`maybe_mark_changes_read` 在 effect 内直接写 `workspace_rev`**：`shell.rs:56` effect 自身读取 `workspace_rev`，`mod.rs:503-517` 又写入 `workspace_rev`；可能多触发一轮 effect（第二次因未读已清而快速返回，无循环）。属轻微性能/调度冗余，可接受；若后续要消除可在 205 提供统一 mark-read effect。
4. **`begin_pending_submit`/远端等待期间返回键**：`review_pending.rs:623` 详情头“‹ 待处理列表”在远端 `pending_submitting` 期间仍可点击；`clear_selected_pending` 已保留锁，因此其它请求仍不可提交（`can_submit = submitting_target.is_none()` 为 false），但当原等待中的远端请求回执到达前，切到其它请求详情只显示禁用按钮而无“等待旧回执”的明确提示，属轻微 UX 细节。
5. **R2 已记录但本轮未要求处理的 P2 债务仍存在**（不阻断）：`READY_CACHE_TTL=2s` 内快速改盘再发送的窗口（`diff_preflight.rs:39,1061-1083`）；异步预检 epoch 失效静默丢通知（`diff_preflight.rs:907-911`）；`TurnChangesUpdated` 仅刷新匹配 scope 的 Git 快照、不刷新 observed/非当前 scope（`mod.rs:1730-1749`）；渲染期远端目录 `sync_scope/load_remote_dir` 副作用（`files_tree.rs:653-700`）；普通文件 `打开/位置` 对越界 `resolved_path` 未校验（`files_library.rs:1951-1990`）；无 `LibraryLightbox`（媒体卡片直接 OS 打开，`files_library.rs:1660-1735`）；资源库每帧聚合/`inspector_pages` 无上界（R2 §3-13）；跨域 `Custom` 裸 intent 名未冻结（R2 §3-14）；旧 intent handler 死分支（`mod.rs:1400-1451`）。
6. **测试说明**：新增 `worktree_git_auto_refreshes_on_active_thread_switch_and_remote_diff_reentry_refreshes`（`tests.rs:2053-2176`）在无 OS executor 下走 `refresh_git` 同步分支，但已覆盖 effect 信号驱动的 scope 切换、`ensure_worktree_git_loaded_if_needed` 防重入与远端重入派发；生产 `try_os Some` 异步 `spawn` 路径仍无专门单测。`DraftSaved` 保留回归（`tests.rs:1476-1491`）直接走 observer `notify`，与生产 `NotifyObservers` 路径一致。合计 19 组单测（122 passed）。

---

## 4. 结论

- R2 两项残留 P1（`DraftSaved` 丢失 rebind 候选、`WorktreeGit` 切线程不自动刷新）均已通过代码链路 + 回归测试验证闭环；3 项小 P2（远端重入刷新键、`MarkChangesRead` 信号发布、审批单飞锁）亦已闭环。
- 本轮无新增 P0/P1；结合主监督 S 的 `rustfmt` / `cargo check`（0 warning）/ 3×`cargo test`（122 passed）事实与本次只读 diff 核查，**建议裁决：`approve_with_notes`**，可进入集成/验收；§3 的 P2 建议记入后续技术债清单。

---

*报告生成：R-211 Round 3 轻量增量只读复审。未运行 `cargo` / `rustc`，未修改任何业务源码。*
