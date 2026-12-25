REVIEW 211 6272487a87be9627d13507aa35783477dd58e306 request_changes

# WO-211 Round 2 增量只读复审报告

- **被审 HEAD**：`6272487a87be9627d13507aa35783477dd58e306`（前序 `9da2174f11b0b74995eba9fbc5ffa027c529c530`）
- **分支 / Worktree**：`wo/211-feature-workspace` / `D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__211-feature-workspace`
- **冻结基线**：`209552c55e367bcc871d5cdb8b0133e024a56af9`
- **增量补丁**：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\211\REVIEW_DIFF_R2_INCR.patch`（9 文件，+2612 / -422）
- **审查约束**：只读核查；**未运行 `cargo` / `rustc`，未修改任何业务源码**。主监督 S 提供的串行事实：全量 `git diff 209552c5..6272487a` 严格命中 `crates/app-nsh/src/features/workspace/**` 10 个白名单文件、0 改动 42 份冻结父文件；`rustfmt --edition 2024 --check` 10 文件 exit=0；`cargo check -p workbench-app-nsh --bins --tests --locked` exit=0 且 0 warning；连续 3 次多线程 `cargo test -p workbench-app-nsh --locked` 全通过（`121 passed; 0 failed`，较 R1 的 111 净增 10 组测试）。本次独立只读复核：`git status --short` 为空、HEAD 为 `6272487a`、`git diff --name-status 209552c5..6272487a` 为 10 个白名单文件。

## 0. 裁决与总览

**Verdict: request_changes**

- **10 项 P1 中 8 项已真实闭环**（Toast 发布/过期、预检缓存失效、远端 Diff 加载、跨会话编辑器/拒绝理由隔离、HTML 异步化与路径边界、远端根目录报错停止无限重试、首次本地预览不被清空、Git/编辑器快照隔离）。
- **2 项 P1 仅部分闭环，仍存在可复现的正常生产路径缺陷**：
  1. **P1-3（stale/rebind 闭环）**：`CoreEvent::DraftSaved` 观测器仍调用 `invalidate_draft(draft_key)`，会在 Core 保存确认（以及任何 composer 自动保存）时清空 `observed_stale_ids` 与 `rebind_candidates`，导致已锁存 stale 的批注在 `DraftSaved` 之后丢失 `rebind_target`（“重新绑定”按钮消失），需再次手动刷新 Git 才恢复；同时仍无后台周期监视。
  2. **P1-5（Git 快照/工作区隔离）**：跨工作区污染已通过 `(thread_id, dir)` scope 与 generation 修复，但活跃本地线程/工作区切换时 `sync_git_scope` 清空快照后**没有触发 `refresh_git`**；若用户原本停留在 `审阅 -> 改动 -> 工作区 Git`，切换线程后界面会永久停在“正在读取工作区 Git 状态…”，必须手动点“刷新”或重切模式。
- 高价值 P2 多数已补强（`validate_structural` 合并优先级、Error 精确解析、registry 回收、单飞分页、字号、截断提示等）；仍存在若干中低风险残留（2s TTL 窗口、异步 epoch 失效无通知、远端变更刷新去重键不清除、`MarkChangesRead` 清理模型标志未发布信号、渲染期远端目录副作用、审批 back 清提交锁等）。
- **P0**：0 项。

---

## 1. 10 项 P1 逐项核验结果

| R1 P1 | 状态 | 核验结论与关键证据 |
| --- | --- | --- |
| P1-1 Toast 发布/过期 | ✅ 已闭环 | `mod.rs:73-80` 新增 `show_workspace_toast`：写 `toast.show` → 清 `toast_action` → `schedule_toast_expiry` → bump `toast_rev`；全工作区所有 Toast 调用已收敛（grep 仅剩 `mod.rs:74` 的 `.toast...show`）；`tests.rs:1281-1319` 断言 rev/action/expiry；静态守卫规则 5 防回归。 |
| P1-2 预检缓存失效 | ✅ 已闭环（带 2s 窗口说明） | `diff_preflight.rs:39` `READY_CACHE_TTL=2s`；`:604-616` `bump_git_epoch` 清 cached/in_flight；`:897-911` `complete_async_verification_at` 校验 `started_git_epoch`；`:1057-1083` 缓存命中要求 `draft_version + git_epoch + fingerprint + fresh_ttl`。`mod.rs:594-605` scope 变化、`:677/691` Git 刷新完成、`:1654-1656` `TurnChangesUpdated` 均 bump epoch。测试 `tests.rs:1321-1416` 覆盖 epoch/过期/事件。TTL 2s 窗口见 §3-P2-1。 |
| P1-3 stale/rebind 闭环 | ⚠️ **部分闭环（阻断）** | 正向：`mod.rs:697-733` 真实调用 `mark_stale` 并 `UpsertAnnotation`；`:735-777` `recheck_diff_annotations_with`；`diff_preflight.rs:707-754` 不再对 latched stale 提前短路、`:762-849` 以非 stale probe 评估且按 `(thread,id)` 存候选、`Blocked > StaleLocked` 成立（测试 `1419-1526`）；`review_diff.rs:859-862, 929-957` 使用 `anchor.stale || is_observed_stale` 与 `rebind_candidate(tid,id)`。**缺陷**：`mod.rs:1663-1664` 的 `DraftSaved` 观测器调用 `diff_preflight.rs:643-650 invalidate_draft`，后者会 `retain` 删掉该线程全部 `rebind_candidates` 并移除 `observed_stale_ids`；锁存 stale 本身会派发 `MutateDraft` → Core `SaveDraft` → `DraftSaved`，必然清掉刚记录的候选；任何 composer DraftSaved 也会清掉 observed/候选，导致过期徽章/重绑按钮消失。详见 §2-①。 |
| P1-4 远端 Diff 加载 | ✅ 已闭环（初始加载） | `mod.rs:501-550` 按 capability 拒绝或去重派发 `UiCommand::LoadRemoteThreadChanges`；`:1491-1501` `RemoteThreadOpened` 与 `shell.rs:63-65` 打开远端 Diff 均触发；`:1596-1631` 从 `operation` 精确解析 `LoadRemoteThreadChanges(host/tid)`，不再依赖 `remote_files.scope`、不再误记 active thread。测试 `tests.rs:1528-1634` 覆盖派发单次、无 scope 时 403、错主机错误不污染、capability 拒绝。残留刷新键问题见 §3-P2-3。 |
| P1-5 Git 快照跨工作区隔离 | ⚠️ **部分闭环（阻断）** | 正向：`mod.rs:561-606` `current_git_scope`/`sync_git_scope` 按 `(thread_id, dir)` + `git_request_gen` 清理旧快照/选中行并 bump epoch；`:620-695` 异步完成校验 generation + scope；`diff_preflight.rs:79-82,307` `GitSnapshot.selected_row` 防 patch/group 错配；`review_diff.rs:581-595` 渲染前 scope 不匹配不显示旧快照；`session_context`/`shell` 已将 MarkChangesRead/远端请求迁到 `effect`（`shell.rs:43-71`）。**缺陷**：`shell.rs:51-70` 的 effect 只调 `sync_on_active_thread_change`（`mod.rs:299-335` 只清 snapshot/scope），没有在 `WorktreeGit` 模式且新 scope 无快照时调用 `refresh_git`；`review_diff.rs:573-658` 在 `snapshot_opt=None` 只显示“正在读取工作区 Git 状态…”。切换本地线程/工作区后永久卡加载，直到手动刷新。详见 §2-②。 |
| P1-6 `diff_editor` 隔离 | ✅ 已闭环 | `mod.rs:781-855` 改为 `diff_editors: BTreeMap<thread_id, ...>`；`save_diff_editor(&cx, thread_id)` 校验非远端、非归档、`active_thread_id == thread_id` 且 `anchor.thread == thread_id`；`review_diff.rs:873-883, 1030-1115` 仅 `can_annotate` 且按 active tid 取编辑器；`is_archived_view_active` 同时覆盖 `viewing_archived_thread.is_some()`。测试 `tests.rs:1636-1733` 覆盖跨线程/远端/归档拒绝保存。 |
| P1-7 拒绝理由跨目标隔离 | ✅ 已闭环 | `mod.rs:156-161, 417-441` 改为 `pending_reason_drafts: BTreeMap<PendingTarget, String>`；`select_pending_request` 清 `expanded_reason`；`review_pending.rs:1056-1110, 1133-1154, 1195-1216` 严格按当前 key 读写/仅拒绝取 note；`PendingCompareState::select_primary` 去重 pinned（`review_pending.rs:228-237`）。测试 `tests.rs:1735-1798` 覆盖 A/B 隔离、批准无 note、单飞与 pin 去重。 |
| P1-8 HTML 异步/路径/缓存 | ✅ 已闭环 | `files_library.rs:36-38` 24KiB 骨架上限 + 8s 超时；`:422-460` `validate_html_preview_path` 严格限制工作区/可信 artifact，拒绝 `..` 与任意外部绝对路径；`:596-670` `spawn` 子进程 + `try_wait` 轮询超时 kill，返回 `Result` 不缓存失败；`mod.rs:908-1055` `HtmlDetailState` + `html_detail_gen` + `spawn`/`blocking` 异步，thread scope 切换清空，失败可 `retry_html_snapshot`；`:1072-1084` 本地树 root 切换不再清空 preview；`tests.rs:1800-1875, 1919-1969` 覆盖越界拒绝、有界读取、失败不缓存、首次预览保留。 |
| P1-9 远端根目录错误无限重试 | ✅ 已闭环 | `files_tree.rs:686-697` `need_root_load` 增加 `rb.dir_error.is_none()`；非 403 错误写 `dir_error` 后循环停止并展示；`refresh_remote_dir`（`mod.rs:1212-1229`）显式清错重试；测试 `tests.rs:1877-1917` 断言首次 1 次派发、错误后两次渲染仍 1 次、手动刷新变 2 次。 |
| P1-10 首次本地预览被清空 | ✅ 已闭环 | `mod.rs:1138-1179` `open_local_file_preview` 先 `sync_local_tree_root_preserving_preview(root)` 再写 `local_preview`；`ensure_local_tree_root_loaded`（`:1072-1086`）仅当 root 真正变化才清 preview 并保留新 preview；`tests.rs:1919-1969` 从 `local_workspace_root=None` 打开预览再渲染目录树断言 preview 保留。 |

---

## 2. P1 残留缺陷（阻断项，带行号证据）

### ① P1-3 残留：`DraftSaved` 的 `invalidate_draft` 会清掉刚锁存的 stale/rebind 候选，重新绑定按钮在正常持久化路径消失

- **证据链**
  1. `mod.rs:697-733` `apply_diff_annotation_checks`：对 `Stale` 先 `record_observed_stale(tid, id, current)`，再对未锁存锚点 `mark_stale` 并派发 `UiIntent::MutateDraft { UpsertAnnotation(updated) }`。
  2. `diff_preflight.rs:685-699` `record_observed_stale` 写入 `observed_stale_ids[thread]` 与 `rebind_candidates[(thread,id)] = current`。
  3. `diff_preflight.rs:851-870` `apply_batch_observations`（预检路径）同样把 `observed_stale_ids` + `rebind_candidates` 写入；`:669-675` `rebind_candidate()` 是 UI 唯一候选来源。
  4. `mod.rs:1663-1665`：`CoreEvent::DraftSaved { draft_key, .. } => ctl_obs.preflight.invalidate_draft(draft_key)`。
  5. `diff_preflight.rs:642-650` `invalidate_draft`：
     - `self.rebind_candidates.borrow_mut().retain(|(tid, _), _| tid != draft_key);`
     - `self.observed_stale_ids.borrow_mut().remove(draft_key);`
  6. `review_diff.rs:859-862` 渲染时 `is_stale = anchor.stale || is_observed_stale(...)`；`:929-957` “重新绑定”按钮要求 `is_stale && let Some(next_anchor) = rebind_target`（`rebind_target = rebind_candidate(tid, id)`）。
- **触发路径（生产必然发生）**
  - Git 刷新发现行内容变化 → `record_observed_stale` 写入候选 → `mark_stale` 派发 `MutateDraft` → 205 `apply_draft_mutation_target` 更新模型并派发 `UiCommand::SaveDraft`（`bridge/dispatch.rs:2064-2065`）；本地线程 `DraftPayload.draft_key == thread_id`（`core/src/model/composer.rs:581-583`）→ Core 保存后发射 `CoreEvent::DraftSaved { draft_key: tid, .. }`（`core/src/command/dispatch.rs:1794-1807`）→ 211 observer 调 `invalidate_draft(tid)` → **刚记录的 `rebind_candidates` / `observed_stale_ids` 立即被删空**。此时模型里锚点 target 仍是 `stale=true`，UI 的 `is_stale` 仍为 true，但 `rebind_target=None`，`btn-rebind-diff-ann-*` 不渲染；直到下次手动刷新 Git 重新探测（且因锚点已 stale，不再派发 `MutateDraft`，才不会再触发 `DraftSaved`）。
  - 另外任何 composer 文本/附件保存确认（同一线程 `draft_key`）都会触发同一个 `DraftSaved`，顺带清掉**全部** `observed_stale_ids`/rebind 候选（即使批注未变更）。
- **影响**：R1 P1-3 要求的“stale 提示 + 显式重新绑定”闭环在生产持久化路径下仍不可靠；测试 `tests.rs:1419-1526` 只走内存 stub `emit` 收集 `MutateDraft`，未模拟 `DraftSaved` 回执，因此未捕获。
- **建议**：拆分失效语义：`invalidate_draft`（由 `DraftSaved` 使用）只清 `cached`/`in_flight`；只有显式批注编辑/重绑/删除/线程切换时才清 `observed_stale_ids` 与 `rebind_candidates`（或新增 `invalidate_annotation_state(thread_id)` 并在保存确认后保留 stale 候选）。同时 `DraftSaved` 清理后如需 UI 立即更新应 `bump_local`。

### ② P1-5 残留：`WorktreeGit` 模式下切换本地线程/工作区后不再自动加载新 scope 的 Git 状态

- **证据链**
  1. `shell.rs:43-71`（唯一副作用协调 `effect`）只调用：
     - `sync_remembered_subtab_from_route(route)`
     - `sync_on_active_thread_change(&cx_eff)`
     - 远端分支 `request_remote_thread_changes_if_eligible`
     - 本地 ConfirmedChanges 分支 `maybe_mark_changes_read`
     - **没有任何 `refresh_git` / Git 加载触发**
  2. `mod.rs:299-335` `sync_on_active_thread_change` 调 `sync_git_scope` 后只处理 html detail/library loading，不触发 Git 刷新。
  3. `mod.rs:594-606` `sync_git_scope`：scope 变化时 `git_snapshot_scope = next_scope`、`git_snapshot = None`、`selected_git_row = None`、`preflight.bump_git_epoch()`。
  4. `mod.rs:608-618` 只有 `set_diff_section_mode` 在模式被显式切换为 `WorktreeGit` 且 `scope_changed || snapshot.is_none()` 时才 `refresh_git`；切线程不会调用它。
  5. `review_diff.rs:573-658`：`snapshot_opt` 在 `git_snapshot_scope == current_scope && current_scope.is_some()` 时取 `git_snapshot`（已被 `sync_git_scope` 清为 `None`），于是命中 `None` 分支显示“正在读取工作区 Git 状态…”，但没有任何在途请求；`btn-git-refresh` 仍需用户手动点击（`:629-643`）。
- **复现**：本地线程 A 打开 `审阅 -> 改动 -> 工作区 Git`（已加载）→ 侧栏切到本地线程 B（或切换工作区/workspace path）→ `active_thread` 信号使 effect 运行 → `sync_git_scope` 清空快照并换 scope → `render_worktree_git_body` 永久显示“正在读取工作区 Git 状态…”，直到用户点“刷新”或切到“会话改动”再切回“工作区 Git”。若右栏关闭时切线程再打开同模式，同样停在该文案。
- **影响**：R1 P1-5 的跨工作区错误展示已修，但核心 Git Diff 视图在常见切线程路径下进入假加载死状态，属未闭环的 P1 功能缺陷。
- **建议**：在 `shell.rs:effect`（或 `sync_on_active_thread_change` 返回 scope 变化信息）中，当 `open && route == Review(Diff) && diff_mode == WorktreeGit && 本地非归档 && current_git_scope().is_some()` 且 `(git_snapshot_scope != current_scope || git_snapshot.is_none())` 且有 scope 与在途标志不重复时调用 `refresh_git(&cx_eff, None)`；为避免 effect 重入重复派发，增加 `git_refreshing_scope: Option<(String,String)>`（完成/失败/scope 变更时清理）。并补一条“切线程后自动发起一次 git_snapshot 并显示结果”的单测（当前 `tests.rs:1636-1733` 仅测清空与保存拒绝，未测自动加载）。

---

## 3. P2 残留 / 新观察（带行号）

1. **预检 2 秒 TTL 窗口仍可被“秒改+秒发”绕过** — `diff_preflight.rs:39, 1061-1083`：`Ready` 缓存在 `verified_at.elapsed() <= 2s` 内、`draft_version/git_epoch/fingerprint` 未变时直接返回旧 `Ready`，不会重新探测磁盘。与基线 `has_stale_annotations`（每次发送同步重验，`crates/app/src/thread/annotations.rs:186-191`）相比存在最多 2 秒窗口；当前无 watcher 外的文件变更事件，仅靠 TTL + Git 刷新/TurnChangesUpdated epoch。作为异步重校验与 208 立即复评的折中可接受，但建议在契约注释/测试中明确该窗口，或对 `Ready` 命中时在后台预探测并在命中 stale 时降级为 `Loading`/`StaleLocked`。
2. **异步预检被 epoch 失效时静默丢弃，未通知 208 也未清理 205 的 `pending_preflight_review`** — `diff_preflight.rs:907-911` 在 `git_epoch` 前进时直接 `remove(in_flight)` 返回 `false`，不发射 `PreflightRevalidateNotice`、不清理 205 transient 中已存的 `Loading` pending 快照（`bridge/dispatch.rs:3074`）。若发送等待期间发生 `refresh_git` 完成（`mod.rs:677`）、`TurnChangesUpdated`（`:1656`）或线程切换，208 监听方可能一直等不到通知，只能由用户再次点击发送；建议 epoch 变更时也发一次重验/失败通知，或确保 205 清理 pending review。
3. **远端变更去重键成功后不清除，重入 Diff 不刷新** — `mod.rs:537-540` 一旦派发就保留 `requested_remote_changes_key`；`RemoteThreadChangesLoaded` 观测器（`:1522-1536`）只清 `remote_changes_denied`，不清 `requested_remote_changes_key`；仅 `RemoteThreadClosed`/Error/`PairedPeerRemoved` 清键。同一打开中的远端线程离开再进入 `审阅 -> 改动` 不会重新派发 `LoadRemoteThreadChanges`（基线 `navigation.rs` 每次进入远端 Diff 会请求），远端侧后续改动可能不更新。建议在成功加载后清键，并按“路由/可见性变化”而非仅 `pair` 做去重，或在成功事件中更新 loaded marker。
4. **`maybe_mark_changes_read` 清模型未读后不发布任何信号** — `mod.rs:464-493`：直接 `model.mark_thread_changes_read(&tid)` 后只 `dispatch(DispatchCore(MarkChangesRead))`，未 bump `workspace_rev` / `sidebar_rev` / `local_rev`；若侧栏/顶栏读 `has_unread_changes` 依赖 `sidebar_rev`，未读点可能要到下一次无关事件才消失。建议在清除后发布对应域 revision（或由 205 提供统一 mark-read effect）。
5. **远端目录树仍在渲染期改状态/派发命令** — `files_tree.rs:653-700` `render_remote_workspace_tree` 在渲染中 `sync_scope`、写 `permission_denied/dir_error/loaded_dirs`、调用 `ctl.load_remote_dir`（内部 `bump_local` + `dispatch_load_remote_dir`）；`render_local_workspace_tree`（`:358`）仍在渲染中同步扫描本地目录（`mod.rs:1088-1104`）。R1 P2-10 只把 MarkChangesRead/远端变更请求迁到 `effect`，渲染期 I/O 与副作用仍可能造成重入/卡顿；建议改由 `effect`/路由变化触发并保留纯渲染投影。
6. **审批单飞锁可被“返回”/不同键绕过** — `mod.rs:382-387 clear_selected_pending` 无条件 `pending_submitting = None`；`review_pending.rs` 头部返回按钮在远端提交等待期间仍可点击（`:623`），可清掉单飞锁并选择另一项；`mod.rs:443-452 begin_pending_submit` 只在 `slot == Some(&same key)` 时拒绝，不同 key 会覆盖旧值并返回 true。建议等待回执期间 `clear_selected_pending` 不清 `pending_submitting`（或独立 `cancel_submitting`），`begin_pending_submit` 在 `slot.is_some()` 时一律拒绝。
7. **非 HTML 资产路径边界仍可越界打开/定位** — `files_library.rs` `normalize_asset_path_and_resolve`（约 `:250-292`）仍直接 `root.join(trimmed)`，可产生含 `../` 的 `resolved_path`；`files_library.rs:1951-1990` 对本地资源无条件渲染“打开/位置”并调用 `open_file_in_os/reveal_file_in_os(resolved)`，不校验位于工作区/附件/可信 artifact。HTML 快照已加 `validate_html_preview_path`（`:422-460`），但普通文件动作仍可操作工作区外路径（R1 P2-7 仅部分修复）。建议统一对 `resolved_path` 做 `starts_with(canon_workspace_root)` / 附件根 / 可信 artifact 校验后再展示动作。
8. **资源库 1:1 缺口残留** — `files_library.rs:1660-1735` 媒体卡片仍直接 `open_file_in_os`（远程仅 Toast），未实现基线 `LibraryLightbox` 暗房缩放/打开/定位（`crates/app/src/right_panel/files.rs:2156-2745`）；远端文本/代码相对资源预览已补（`:1851-1885`）、复制路径已补（`:1887-1916`）。属功能 parity 残留，建议在后续验收明确是否接受简化。
9. **HTML 快照缓存指纹在截图完成后才取** — `mod.rs:985-1025`：`launch_html_detail_load` 在 `blocking` 内先 `load_or_capture_html_snapshot_blocking(&canon_bg)` 后 `file_cache_fingerprint(&canon_bg)` 并据此写 `html_snapshot_cache`；若文件在截图期间变更，会把旧图缓存到新指纹键下。建议截图前取指纹并校验事后未变。`cached_snap` 命中后也未校验 PNG 文件仍存在（低概率）。
10. **Git 刷新异步锁存使用启动时批注快照** — `mod.rs:636-665` 在 `refresh_git` 启动时克隆 `active_anns`，完成后 `apply_diff_annotation_checks`（`:718-725`）用该旧 `ann` 生成 `updated` 覆盖保存；若期间用户更新了同一批注 note（208/其它入口），会被旧 note 覆盖。建议应用锁存前按 id 重新读取当前 `DraftAnnotation` 且只改 `target_item_id`。
11. **`TurnChangesUpdated` 只失效预检 epoch，不做 Git 快照刷新/批注复查** — `mod.rs:1654-1662` 清 `marked_changes_read_threads` 并 bump epoch，但 `git_snapshot` 仍保留旧 Git 状态、`observed_stale_ids` 不刷新（与 §2-② 一起修更完整：收到 TurnChangesUpdated 且处于 WorktreeGit 时触发 `refresh_git`）。
12. **`files_library` 请求更早历史按钮条件改动** — `files_library.rs:1400-1425` `has_older` 仅看 `earliest.is_some_and(|s| s > 1)`，不再使用 `t.has_older_history`；对“摘要标记有更早历史但尚未加载出 earliest_loaded_seq”的线程可能隐藏按钮。此前 R1 指出的“按钮显示但 cursor None 点击无反应”已消除；建议确认该边界是否符合预期（可仅在 cursor 可得时显示按钮，但保留 has_older_history 供其它提示）。
13. **资源库每次 render 全量聚合 + `inspector_pages` 无上界** — `files_library.rs:1374-1425` 每次渲染调用 `collect_session_assets` 全量扫描 transcript/archived/inspector 页；`mod.rs:877-899` `inspector_pages` 只增不淘汰；`copied_key` 仍永久粘滞；`loading_dirs` 字段仍未使用（`files_tree.rs:240-275`）。属性能/内存 P2 残留。
14. **`P2-13` 跨域自定义 intent 未冻结** — `session_background.rs:138-144, 218-224, 294-300`（`domain:"transcript", action:"jump_tool_item", payload:"tid|tool_id"`）与 `session_context.rs:1056-1061`（`domain:"composer", action:"focus_locate"`）仍为裸字符串约定，未写入 `contracts/`，当前 207/208 仍占位，集成时存在 action 名/载荷不匹配即静默无效风险；建议补充契约或协作测试。
15. **`P2-2` 遗留死代码** — `mod.rs:1399-1450` 注册的 `UiIntent::OpenRightRoute`/`UiIntent::MutateDraft` handler 分支在 205 `handle_intent` 中仍不会收到（`bridge/dispatch.rs:2378-2390, 2431-2456` 不调用 `intent_handlers.dispatch`）；功能已由 `shell.rs:60` effect 与 DraftSaved/TTL 兜底，但死分支建议删除或注释，避免误以为可拦截所有路由/草稿变更。
16. **供应商/能力未知时默认放行** — `mod.rs:525-530` 与 `files_tree.rs:666-672` 仍用 `is_none_or(... allow)`；capabilities 未加载时先发命令等 host 403 再置 denied。与基线行为一致且 fail-closed 最终由 host 拒绝；如果要求本地预判可在能力缺失时先派发 `LoadRemoteCapabilities`。

---

## 4. 高价值 P2 R1 条目闭环核对

- ✅ **P2-1** `validate_structural` 不再短路 latched stale；`evaluate_anchors` probe 保留 `Blocked > StaleLocked` 并收集全部 stale IDs/候选；`tests.rs:1419-1526` 覆盖。
- ✅ **P2-3** `parse_remote_op_pair` 精确归属（`mod.rs:88-96, 1596-1631`）；测试覆盖错主机与无 scope。
- ✅ **P2-4** rebind 候选按 `(thread_id, annotation_id)` 键控（`diff_preflight.rs:669-699, 851-870`）；受 §2-① `DraftSaved` 清理影响，需按 §2-① 修复。
- ✅ **P2-5** `maybe_mark_changes_read` 同步清内存未读并派发持久化（`mod.rs:464-493`）；残留信号发布见 §3-4。
- ⚠️ **P2-6 / P2-7** 远端相对资源只读预览、复制路径、媒体无路径 Toast、HTML 严格路径校验已补；Lightbox 与非 HTML open/reveal 边界仍残留（§3-7/8）。
- ✅ **P2-8** 目录截断/忽略提示、代码预览 600 行截断提示已补（`files_tree.rs:479-510, 1167-1190`）；`loading_dirs` 未使用仍残留。
- ✅ **P2-9** 删除 note 仅随拒绝、批准 `note: None`、4 元组改 `ui_font`、`pending_submitting` 单飞、pin 去重/列表横幅已实现；返回键/异键单飞残留见 §3-6。
- ✅ **P2-11** `DEFAULT_DIFF_MAX_RENDER_LINES = 400` 与基线一致（`diff_preflight.rs:34`）。
- ✅ **P2-12** 4 元组元数据改 `ui_font`（`review_pending.rs:990` 附近；`code_font` 仅保留命令块/行级 Diff），静态守卫扩展规则 5/6/7。
- ✅ **P2-14** `CONTROLLERS` 在 `store.app_owner` 上注册 cleanup 自动回收（`mod.rs:77-131`；测试 `tests.rs:1971-2022`）；历史分页单飞（`files_library.rs:1343-1365`, `mod.rs:856-875`；测试同）；资源库每帧聚合残留见 §3-13。

---

## 5. 单测复核（18 组，S 报告 121 passed）

- R1 原有 8 组保留；R2 新增 10 组（`tests.rs` 行号）：`toast_helper_publishes...` (`1281`)、`preflight_ready_cache_invalidates...` (`1321`)、`stale_diff_annotation_recheck_latches...` (`1419`)、`remote_diff_loading_dispatches_command...` (`1528`)、`git_snapshot_and_diff_editor_isolate...` (`1636`)、`pending_rejection_note_isolates...` (`1735`)、`html_preview_validates...` (`1800`)、`remote_root_non_403_error_stops...` (`1877`)、`first_time_local_file_preview...` (`1919`)、`controller_registry_evicts...` (`1971`)。覆盖面与断言质量较 R1 显著提升，覆盖了绝大多数修复点。
- **仍未覆盖/会漏掉本轮残留的测试缺口**：
  1. 无 `DraftSaved` 回执路径测试（不会发现 §2-① 候选被清空）；`stale_diff_annotation_recheck...` 用 stub `emit` 不触发 reducer/Core；
  2. 无“`WorktreeGit` 模式切线程后 effect 自动拉取/渲染”的集成/单元测试（不会发现 §2-②）；
  3. HTML 异步分支只测了无 OS 的 headless 同步骨架路径（`tests.rs:1800-1875`），未覆盖 `spawn`/`blocking` 超时/重试/代际取消；
  4. 预检缓存测试用 `Sync` 模式+手动 `expire_cached_ttl_for_test`，未覆盖 Async `git_epoch` 失效静默丢通知（§3-2）；
  5. 未直接断言 `shell.rs` effect 的 `sync_remembered_subtab_from_route`/`maybe_mark_changes_read` 挂载联动，以及 `maybe_mark_changes_read` 对 UI 信号的发布；静态守卫规则已强化但仍不扫描 `tests.rs`、不解析 `code_font` 语义豁免面。

---

## 6. 结论与最小修复建议

- 本轮修复质量高：R1 的 10 项 P1 中 8 项及绝大多数高价值 P2 已真实落地，新增 10 组单测与静态守卫显著增强回归保护；S 的编译/测试/格式化事实与本次只读核对一致。
- **仍需阻断的两点**：
  1. 将 `DraftSaved` 的 `invalidate_draft` 对 `observed_stale_ids`/`rebind_candidates` 的清除拆开（只清 cache/in-flight），保证锁存 stale 后 `DraftSaved` 不会让 rebind 按钮消失，并补一条模拟 `DraftSaved` 的回归测试；
  2. 在 `shell.rs` effect / `sync_on_active_thread_change` 中为 `WorktreeGit` 模式的 scope 变化或 snapshot=空补上自动 `refresh_git`（带在途 scope 防重入），消除切线程后永久“正在读取…”的假加载，并补回归测试。
- 修复上述两项并跑通既有验证后，可进入下一轮（预计 `approve` / `approve_with_notes`）；§3 的 P2 可按优先级择机处理（优先：异步 epoch 失效通知、远端刷新键、`maybe_mark_changes_read` 信号发布、非 HTML 路径边界、审批返回清单飞锁）。

---

*报告生成：R-211 Round 2 独立只读复审。未运行 `cargo` / `rustc`，未修改任何业务源码。*
