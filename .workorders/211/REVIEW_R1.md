# WO-211 Wave 2B 右侧 440 DIP 工作区面板独立代码审查（Round 1）

**Verdict: request_changes**

- 审查对象：`crates/app-nsh/src/features/workspace/**`（10 文件，+11,541 / -64）
- Worktree：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__211-feature-workspace`
- 分支 / 提交：`wo/211-feature-workspace` / `9da2174f11b0b74995eba9fbc5ffa027c529c530`
- 冻结基线：`209552c55e367bcc871d5cdb8b0133e024a56af9`
- 审查方式：只读核查源码与 diff；**未运行 `cargo` / `rustc`，未修改任何业务源码**。编译/测试事实依据主监督 S 提供：`git diff` 仅 10 个白名单文件、`rustfmt --edition 2024 --check` 全部 exit=0、`cargo check -p workbench-app-nsh --bins --tests --locked` exit=0（0 告警）、`cargo test -p workbench-app-nsh --locked` 连续 3 次 `111 passed; 0 failed`（净增 8 组单测）。本次独立只读复核确认 `git status --short` 为空、HEAD 为 `9da2174f`、`209552c5..HEAD` 仅上述 10 文件。

## 0. 总览与裁决

| 级别 | 数量 | 结论 |
| --- | --- | --- |
| P0 | 0 | 无直接数据丢失/崩溃级缺陷 |
| P1 | 10 | 多项核心契约/用户路径功能性缺陷，必须修复后再审 |
| P2 | 14 | 兼容性、状态隔离、健壮性、性能、1:1 对齐与单测有效性缺口 |

**裁决理由摘要**：整体架构符合“单次挂载 + 细粒度 signal + 无 per-token 行订阅 + 端口委派 + 15px/13px 字号 + `LibraryInspector` 隔离 + 独立预检 slot”的方向，但存在若干实质性问题：
1. Toast 复用只写 `toast.borrow_mut().show(...)`，漏掉 `toast_rev` 发布和过期定时，全局 Toast 层基本无法显示/自动消失；
2. Diff 发前复查缓存不随磁盘/Git 变化失效，一旦 `Ready` 缓存后可永久绕过复查；
3. 过期锚点的 `mark_stale` 在生产路径中从未调用，rebind 按钮与“已过期”状态不可达，且异步完成不触发 UI 刷新；
4. 远端线程的 `LoadRemoteThreadChanges` 在整个 `app-nsh` 中无人派发，远端 `审阅 -> 改动` 永远为空；
5. `git_snapshot`/`selected_git_row` 不随工作区/线程切换清理或校验，跨工作区展示旧仓库状态并生成“新线程 + 旧 root/base”的混合锚点（预检还会按旧 root 通过）；
6. `diff_editor` 未按线程隔离，在别的线程/远端/归档视图可继续显示并保存到旧线程草稿；
7. 待审批拒绝理由草稿是全局单字符串，不按 4 元组目标隔离，切换待处理请求会把上一请求的备注发给另一会话/主机；
8. HTML 快照在点击回调里同步启动 headless 浏览器阻塞 UI 线程；渲染时每次无上限同步读 HTML；失败快照永久缓存不重试；
9. 远端根目录非 403 错误会在每次 render 自动重新派发并无条件清除错误，形成无限重试且错误永不展示；
10. `ensure_local_tree_root_loaded` 在首次进入或切换工作区时会清掉刚打开的本地只读预览，导致资源库/接口 `preview_artifact` 的预览首次必然被抹掉。

---

## 1. P1 缺陷（带行号证据）

### P1-1 Toast 复用绕过了 `toast_rev` 发布与自动过期契约

- **证据位置**
  - `crates/app-nsh/src/features/workspace/mod.rs:692-708`（`copy_text_with_toast` 只 `show`，随后 `bump_local`）
  - `crates/app-nsh/src/features/workspace/review_pending.rs:1119-1124`（批准成功 Toast）
  - `crates/app-nsh/src/features/workspace/files_library.rs:1578-1582, 1735-1740, 1752-1757, 1910-1916, 1934-1938`
  - `crates/app-nsh/src/features/workspace/files_tree.rs:1031-1036, 1048-1052`
  - `crates/app-nsh/src/features/workspace/session_context.rs:1063-1068`
  - 对照：`crates/app-nsh/src/shell/overlays.rs:166-214` 的 Toast host 仅订阅 `signals.toast_rev` / `theme_mode` / `preferences` / `toast_action`；`crates/app-nsh/src/bridge/reducer.rs:4222-4227` 的 `ShowToast` 分支会 `schedule_toast_expiry` + bump `toast_rev`；`crates/app-nsh/src/bridge/pump.rs:2212-2249` 过期回调也需先登记。
- **问题**：工作区所有 Toast 只改了 `ToastController` 内部状态，既没有 bump `signals.toast_rev`，也没有调用 `store.schedule_toast_expiry(id, ...)`。因为工作区的 `local_rev` 不属于全局 overlay 依赖，Toast host 不会因这些操作重绘；即使因其它事件偶然重绘，也没有为该 Toast 登记自动过期定时器，可能长期滞留。
- **影响**：复制成功、批准成功、脚本打开/定位失败、隐藏历史提示等所有工作区反馈 Toast 不可见或永不过期，直接违背派工书“复用 `cx.store.toast`”的落地语义（只复用了数据结构，没复用发布/生命周期）。
- **建议**：在 `WorkspaceController` 抽出统一 helper（或通过 205 提供的能力）封装 `show -> schedule_toast_expiry -> bump toast_rev / dirty.toast`，全工作区 10 处调用统一替换。

### P1-2 预检 `cached Ready` 不随磁盘/Git 变更失效，可永久绕过发前复查

- **证据位置**
  - `crates/app-nsh/src/features/workspace/diff_preflight.rs:503-509, 531-539`（缓存仅含 `request_id/draft_version/fingerprint/result`）
  - `crates/app-nsh/src/features/workspace/diff_preflight.rs:870-891`（`review_before_submit` 只按 `draft_version + fingerprint` 命中缓存直接返回旧结果）
  - `crates/app-nsh/src/features/workspace/diff_preflight.rs:591-600`（`invalidate_draft` / `clear_all`；`clear_all` 全文无调用）
  - `crates/app-nsh/src/features/workspace/mod.rs:968-977`（`TurnChangesUpdated` 只清标记集合，不清预检缓存；`DraftSaved` 才 invalidate）
- **问题**：缓存命中条件只有草稿版本与批注指纹，没有磁盘/Git 版本、没有时间窗、没有 watcher 失效。用户在 `Ready` 之后不改草稿、只在工作区/外部修改文件（或 `git` 状态变化），再次发送同一草稿仍直接得到旧的 `Ready`，不会重新核验 `root/path/group/old/new/base/original`。同时异步完成（`complete_async_verification`）只写缓存/候选，不触发任何 UI/缓存失效信号。
- **影响**：违反派工书“即使右侧面板关闭，Diff 批注发前复查仍可运行……核验 base 与原行内容”的核心安全门禁；`Ready` 结果实际是永久缓存。
- **建议**：缓存条目绑定可观测的 Git/工作区代际（例如在 `git_snapshot`/`TurnChangesUpdated`/工作区切换时 `clear_all` 或递增 `git_generation`），或对 `Ready` 缓存设定短 TTL/每次提交强制复核；预检完成后 `bump_local` 以便 UI 更新候选。

### P1-3 过期批注监视器缺失，`mark_stale` 生产路径从未调用，rebind 流程不可达

- **证据位置**
  - `crates/app-nsh/src/features/workspace/diff_preflight.rs:400-406`（`mark_stale` 定义；全仓 grep 仅 `tests.rs:621` 调用）
  - `crates/app-nsh/src/features/workspace/review_diff.rs:905-908, 1008-1016`（UI 过期态依赖解码出的 `anchor.stale`）
  - `crates/app-nsh/src/features/workspace/review_diff.rs:925-949`（`重新绑定` 按钮要求 `is_stale && let Some(next_anchor) = rebind_target`）
  - `crates/app-nsh/src/features/workspace/diff_preflight.rs:628-670`（`validate_structural` 遇到 latched stale 直接 `StaleLocked` 返回，不进入 `evaluate_anchors`，因此也不会填 `rebind_candidates`）
  - 对照基线：`crates/app/src/layout/navigation.rs:647-760`（`watch_diff_annotations` 后台每 2s 校验、`mark_stale` 锁存并记录 `current_lines`，供 rebind）
- **问题**：生产代码没有任何后台/刷新路径调用 `mark_stale`，因此 `anchor.stale` 永远为 `false`，UI 永远不会显示“已过期”，`btn-rebind-diff-ann-*` 永远不渲染。即使外部把锚点锁存为 stale，`validate_structural` 短路返回 `StaleLocked` 也不会重新计算 rebind 候选；`complete_async_verification` 更新 `rebind_candidates` 后也没有 `local_rev` 刷新。`rebind` 相关代码整体成为不可达死路径。
- **影响**：基线 1:1 要求的 stale 提示与重新绑定控制失效；用户只能手动删除批注。
- **建议**：补回活跃本地线程的 Diff 批注后台/按需监视（或把预检得到的 `rebind_candidates` 持久化/锁存为 UI 可见过期态），并在 anchor 变化时 `bump_local`；`validate_structural` 对 latched stale 与待验证锚点合并评估。

### P1-4 远端线程 Diff 改动从未请求，`远程/本地隔离` 的远端 Diff 实际恒为空

- **证据位置**
  - `crates/app-nsh/src/features/workspace/review_diff.rs:286-305`（远端 `confirmed_files` 读取 `thread.confirmed_file_changes()`）
  - `crates/app-nsh/src/features/workspace/mod.rs:907-919`（仅响应 `CoreEvent::RemoteThreadChangesLoaded` 清 denied，不发起请求）
  - 全仓搜索 `LoadRemoteThreadChanges`：`crates/app-nsh/src/bridge/dispatch.rs:85` 仅命令白名单/恢复判断，`crates/app-nsh/src/features/workspace/mod.rs:949` 仅错误分支；**没有任何 `UiIntent::DispatchCore(LoadRemoteThreadChanges)` 调用**
  - 模型：`crates/core/src/model/mod.rs:5932-5940` 仅由该事件填 `turn_changes`；`from_opened_with_pending` (`crates/core/src/model/mod.rs:2079`) 初始化为空
  - 对照基线：`crates/app/src/layout/files.rs:236-256` 的 `request_remote_thread_changes_if_eligible`（打开远端会话/切到 Diff 时派发或按能力拒绝）
- **问题**：远端 `RemoteThreadOpened` 快照不带 `turn_changes`，而 211 未在远端线程切换/进入 `Review(Diff)` 时检查 `allow_read_diff` 并派发 `LoadRemoteThreadChanges`；核心事件因此永远不会到来。`remote_changes_denied` 的 `LoadRemoteThreadChanges` 错误分支还被包在 `if let Some((h, sw)) = remote_files.scope` 内（`mod.rs:930-957`），用户未先打开远端目录树时连拒绝标记都不会设置。
- **影响**：远端会话的 `审阅 -> 改动` 永远显示“当前会话暂无已确认改动”（除非其它模块额外代为请求，但当前没有）；`remote_changes_denied` 基本失效。
- **建议**：在远端 `active_thread` 变化/打开 `Review(Diff)` 或 `open_review_diff` 动作时执行基线等价逻辑：按 `remote_capabilities_for` 判 `!allow_read_diff` 置 denied，否则派发 `UiCommand::LoadRemoteThreadChanges`；错误分支独立于 `remote_files.scope` 并解析 operation 中的 `(host_id, thread_id)`。

### P1-5 `git_snapshot` / `selected_git_row` 跨工作区污染，并生成“新线程 + 旧仓库根”混合锚点

- **证据位置**
  - `crates/app-nsh/src/features/workspace/mod.rs:122-123, 336-390`（`git_snapshot` / `selected_git_row` 为全局单槽；`refresh_git` 无目标根校验、无请求代际/取消）
  - `crates/app-nsh/src/features/workspace/review_diff.rs:286-305, 335-341, 686-800`（渲染时用当前线程 `resolve_local_git_dir` 只做标题展示，却直接使用旧 `git_snapshot` 的 `root/base/rows/patch`）
  - `crates/app-nsh/src/features/workspace/review_diff.rs:1247-1260`（点击行创建 `DiffAnchor { thread: 当前 active_tid, root: old snapshot.root, base: old snapshot.base, path: old patch.path, group: selected_row.group }`）
- **问题**：
  1. 线程/工作区切换时不会清空或重新校验 `git_snapshot`；在 A 工作区刷新后切到 B 工作区线程，仍展示 A 的 Git 状态（标题路径却是 B），没有“正在读取”状态；
  2. 此时点击 A 列表中的行会生成线程归属 B、root/base/path 属于 A 的混合锚点；预检只校验 `anchor.thread == request thread` 后按 `anchor.root` 读 A 仓库，只要 A 仓库该行匹配就返回 `Ready`；
  3. `refresh_git` 异步 `spawn` 没有 generation/token，快速点击 A 行再点 B 行时先发起但后返回的结果会覆盖；`selected_git_row` 已是 B，`snapshot.patch` 可能是 A 的，渲染时 `selected_group`（B 的 group）与 patch（A 的 path）错配，甚至生成错误 group 的锚点。
- **影响**：跨工作区状态泄漏、错误文件/错误 diff 批注、预检对错误仓库放行。
- **建议**：controller 记录 `git_snapshot_scope: Option<(thread_id, dir)>` 与请求 generation；渲染前若 scope 不匹配立即丢弃并触发刷新；异步完成时校验 generation 与当前线程/工作区；切线程/工作区清空 `selected_git_row` 与 `diff_editor`；`DiffAnchor` 根应来自当前线程解析出的目录而非旧快照。

### P1-6 `diff_editor` 不按线程隔离，跨线程/远端/归档视图编辑并写入旧线程草稿

- **证据位置**
  - `crates/app-nsh/src/features/workspace/mod.rs:124, 392-441`（单个全局 `diff_editor`；`save_diff_editor` 用 `anchor.thread` 作为 `target_owner` 写草稿，不校验当前 active thread / remote / archived）
  - `crates/app-nsh/src/features/workspace/review_diff.rs:874-877`（`active_editor` 只过滤 `anchor.root == root && anchor.path == file.path`，未过滤 `anchor.thread == active_tid`，也未检查 `can_annotate`）
  - 对照基线：`crates/app/src/right_panel/mod.rs:2435-2440` 按 `active_tid` 取 `editors.get(tid)`；`navigation.rs:633-685` 保存/重绑均校验 active thread 与 remote/archived
- **问题**：在 A 线程打开批注编辑器后切换到同工作区 B 线程（或远端/归档线程，只要快照仍为同 root/path），编辑器仍然渲染；点击保存会按 `anchor.thread = A` 写入 A 的草稿（并可能选 A 的草稿版本/ID），用户以为在给 B 批注。远端/归档上 `can_annotate=false` 但编辑器不隐藏。
- **影响**：跨会话草稿错写/隐藏写入；与 P1-5 叠加时还会出现混合锚点。
- **建议**：编辑器状态按 `thread_id` 存储（或渲染与保存时强制校验 `anchor.thread == active_tid && !is_remote && !is_archived`，不匹配则丢弃/隐藏），保存前二次校验 active thread。

### P1-7 待审批拒绝理由草稿为全局单值，跨请求切换会把上一会话备注发给另一会话/主机

- **证据位置**
  - `crates/app-nsh/src/features/workspace/mod.rs:112-115, 269-279, 309-317`（`pending_reason_draft: RefCell<String>` 全局唯一；`select_pending_request` 只换 primary，不清 `pending_expanded_reason`/草稿；`clear_selected_pending` 才清）
  - `crates/app-nsh/src/features/workspace/review_pending.rs:1026-1036`（输入框写全局草稿）
  - `crates/app-nsh/src/features/workspace/review_pending.rs:929-961`（“选为当前”/其它请求切换）
  - `crates/app-nsh/src/features/workspace/review_pending.rs:1055-1068, 1106-1124`（拒绝/批准都调用 `take_pending_reason_note()` 取全局草稿，且批准也携带 note）
  - 对照基线：`crates/app/src/right_panel/files.rs:279` `reasons: BTreeMap<Target, Entity<TextareaState>>` 按目标键隔离；`navigation.rs:293-350` 按 key 取输入且仅 `!approved` 时取 note
- **问题**：用户在请求 A 展开理由并输入文本，点“选为当前”打开请求 B（或列表点击 B），`pending_reason_draft` 并未清空；在 B 上直接点“拒绝”，会把 A 的备注作为 B 的 `ApprovalDecision.note` 派发（甚至 B 在另一远端主机/另一会话）。`select_pending_request` 也不重置 `pending_expanded_reason`，只是键不匹配导致输入框隐藏，文本仍在。
- **影响**：跨会话/跨主机的审批备注错配与信息泄漏，且可能误提交用户给别的请求写的敏感说明。
- **建议**：备注按 `PendingTarget` 存 `BTreeMap<PendingTarget, String>`；切换/关闭时只读当前 key；`decide` 仅对当前 key 取 note（并保留基线“仅拒绝带 note”语义），或至少在 `select_pending_request` 清空草稿/展开态（更推荐按 key 隔离）。

### P1-8 HTML 快照在 UI 线程同步启动 headless 浏览器；渲染无上限同步读文件；缓存会永久缓存失败/过期路径

- **证据位置**
  - `crates/app-nsh/src/features/workspace/mod.rs:473-481`（点击回调 `open_html_detail` 内直接调用 `load_or_capture_html_snapshot_blocking`）
  - `crates/app-nsh/src/features/workspace/files_library.rs:517-553`（`cmd.status()` 同步等待 headless 浏览器，无超时；注释却写“off the UI thread”）
  - `crates/app-nsh/src/features/workspace/files_library.rs:1825-1838`（`render_html_detail_view` 每次 render 都 `std::fs::read_to_string` 整份 HTML，无大小上限，即使已有快照也读；对照基线 `crates/app/src/right_panel/files.rs:1183-1195` 将读取限制为 `MAX_SNIPPET_READ_BYTES * 4` 并异步）
  - `crates/app-nsh/src/features/workspace/mod.rs:476`（`contains_key` 命中即不再尝试：首次失败 `None` 永久缓存，无“重新生成快照”）
  - `crates/app-nsh/src/features/workspace/files_library.rs:1825`（快照缓存按 `asset.key` 而非 mtime/指纹，文件变更后仍展示旧图）
  - `crates/app-nsh/src/features/workspace/files_library.rs:1644-1661`（HTML 预览按钮条件是 `is_html && !is_remote`，不检查 `allows_inline_preview`/路径约束）
- **问题**：点击“快照预览”会在引擎/UI 线程同步启动并等待外部浏览器进程，可能冻结界面数秒甚至永久挂起；详情页每次重绘都会整文件同步读取并解析 HTML（大文件卡顿/OOM）；浏览器不存在或失败后永远不能重试；同一路径文件更新后仍用旧快照；`../` 或绝对路径的 HTML 资产也可触发本机任意 HTML 文件的 headless 渲染。
- **影响**：明显违背“单次挂载局部响应”，并引入高开销阻塞与任意本地 HTML 启动浏览器风险。
- **建议**：恢复到基线风格后台异步任务（带并发上限/缓存 hit 标记/force refresh 按钮），骨架解析放在后台并限制读取字节；缓存按 `(canonical_path, mtime, len)` 或每次校验指纹；失败/重试不入永久缓存；HTML 预览入口增加工作区/可信路径约束。

### P1-9 远端根目录非权限错误形成无限重试循环且错误信息永不展示

- **证据位置**
  - `crates/app-nsh/src/features/workspace/files_tree.rs:638-661`（渲染期间 `sync_scope`、mutate、并因 `need_root_load` 直接调用 `ctl.load_remote_dir`）
  - `crates/app-nsh/src/features/workspace/files_tree.rs:650-653`（判定 `!permission_denied && !loaded_dirs.contains_key("") && loading_dir.is_none()`）
  - `crates/app-nsh/src/features/workspace/mod.rs:602-622`（`load_remote_dir` 先清 `dir_error = None` 再设 `loading_dir` 并派发）
  - `crates/app-nsh/src/features/workspace/mod.rs:930-948`（非权限错误仅写入 `dir_error`，`permission_denied` 保持 `false`、`loading_dir=None`，随后 `bump_local`）
- **问题**：远端根目录加载失败（超时、主机离线、RPC 错误等非 403）→ observer 写入 `dir_error` 并 bump → 重新 render → `need_root_load` 再次为真 → `load_remote_dir` 清掉 `dir_error`、置 loading 并再次派发命令 → 循环。每次 render 都重复请求远端，且用户永远只看到“正在从远端主机加载只读目录…”。403 之外的所有错误路径都会触发（403 因 `permission_denied=true` 停止）。
- **影响**：RPC 风暴/主机压力、错误不可见、远端目录浏览在异常网络下不可用。
- **建议**：错误态纳入 `need_root_load` 停止条件（如 `dir_error.is_none()` 或显式 `root_attempted`），错误仅在用户点击“刷新”时清除重试；避免在 render 中直接派发与修改状态（改为 route/active_thread 变化驱动或 `render_effect`/事件处理）。

### P1-10 首次/切换工作区时 `ensure_local_tree_root_loaded` 会抹掉刚打开的本地预览

- **证据位置**
  - `crates/app-nsh/src/features/workspace/mod.rs:492-507`（`changed_root` 时清空 `local_preview` / `local_preview_error` / `selected_tree_path` / 加载缓存）
  - `crates/app-nsh/src/features/workspace/mod.rs:559-590`（`open_local_file_preview` 先读文件写入 `local_preview`，不初始化/更新 `local_workspace_root`）
  - `crates/app-nsh/src/features/workspace/files_library.rs:1678-1682`（“只读预览”先 `open_local_file_preview` 再 `OpenRightRoute(Files(WorkspaceTree))`）
  - `crates/app-nsh/src/features/workspace/mod.rs:815-822`（`preview_artifact` 同样先预览再切路由）
  - `crates/app-nsh/src/features/workspace/files_tree.rs:358`（进入 WorkspaceTree 的渲染立即调用 `ensure_local_tree_root_loaded`）
- **问题**：当 `local_workspace_root` 尚未绑定当前工作区（首次进入、从别的线程/工作区切换回来、从远端切回本地）时，预览先写入，随后 WorkspaceTree 首帧 `ensure_local_tree_root_loaded` 发现 root 改变，直接清空 `local_preview` 与 `selected_tree_path`，用户看到的是普通目录树而不是预览；需要再点第二次才生效。
- **影响**：资源库“只读预览”和外部 `preview_artifact` 动作在每个工作区首次调用时失效（弹出型路径跳转功能不可靠）。
- **建议**：先完成 root/tree 初始化（或让 `open_local_file_preview` 负责同步 `/重置 root` 并保留刚构造的 preview），或者在 `ensure_local_tree_root_loaded` 切根时避免清理由“刚打开预览”持有的状态（拆分“重置 tree 缓存”与“清 preview”）。

---

## 2. P2 缺陷与缺口（带行号）

### P2-1 `validate_structural` 提前 `StaleLocked` 会丢失 `Blocked` 优先级且省略其它失配 ID
- `crates/app-nsh/src/features/workspace/diff_preflight.rs:628-670`：遍历遇到 latched stale 收集后，一旦 `latched_stale_ids` 非空立即返回 `StaleLocked`，不再对其余 fresh 锚点跑 verifier（即使磁盘不可读应 `Blocked`），也不包含它们可能同样 stale 的 ID；违反契约合并优先级 `Blocked > StaleLocked`。建议先收集所有解码，按 `evaluate_anchors`/合并规则统一 `merge_preflight_outcomes`，并合并全部 stale IDs。

### P2-2 `install` 中 `OpenRightRoute` / `MutateDraft` 两个 handler 分支在 205 调度器下不可达
- `crates/app-nsh/src/features/workspace/mod.rs:844-862` 注册了记忆子页签与草稿变更失效逻辑；
- 但 `crates/app-nsh/src/bridge/dispatch.rs:2378-2390`（`MutateDraft` 分支）与 `2431-2456`（`OpenRightRoute` 分支）均未调用 `ui.intent_handlers.dispatch`（仅 Custom/菜单/Queue/Steer/DismissOverlay/ClearSelection/StepF6/TriggerSelection/RevealAnnotation 等调用，见 grep 命中行 2155/2367/2376/2400/2411/2636/2641/2706/2709/2760）。
- 后果：`topbar.rs:306` 直接 `OpenRightRoute(Review(Pending))` 时不会更新 `last_review_sub`，用户点过 Diff 后再点顶栏审阅/再切回 Review 会回到旧子页；`MutateDraft` 的提前 `invalidate_draft` 不生效（目前靠版本/指纹校验兜底，但削弱了缓存及时失效）。建议改由挂载后对 `signals.right_panel_route`/草稿变更可观测（或明确依赖 205 的调用面）来同步。

### P2-3 `CoreEvent::Error` 归属按当前 scope/active thread 猜测，缺少按 operation 解析
- `crates/app-nsh/src/features/workspace/mod.rs:930-957`：直接用当前 `remote_files.scope` 应用 `LoadRemoteWorkspaceDir/ReadRemoteWorkspaceFile` 错误，用当前 `active_remote_thread` 标记 `LoadRemoteThreadChanges` denied，且后者只有在 `remote_files.scope` 为 `Some` 时才进入。
- 对照基线 `crates/app/src/layout/events.rs:2363-2385` 明确从 `operation` 解析 `(host_id, shared_workspace_id)` / `(host_id, thread_id)`。
- 后果：用户切换主机/工作区/线程后迟到的错误会清空/污染当前 scope 的缓存与预览，或把旧线程拒绝标记记到新线程；未打开远端目录时 Diff 拒绝标记永远不触发。建议解析 operation 内嵌标识并按 `matches_scope`/`(host, thread)` 精确匹配。

### P2-4 `rebind_candidates` 仅按 annotation id 全局键控，且不随失效清理
- `crates/app-nsh/src/features/workspace/diff_preflight.rs:500, 539, 775-784, 591-600`；`review_diff.rs:848-857, 951-954, 976-980`。
- 同一 `annotation_id` 可在不同线程草稿中出现（生成规则按线程查重、序列号跨重启重置或持久化导入场景），候选 map 不分 `(thread, id)`；`invalidate_draft`/`clear_all` 也不清 `rebind_candidates`，异步完成不触发重绘。建议键包含 `(thread_id, annotation_id)` 并在草稿/线程/清空时一并清理。

### P2-5 `MarkChangesRead` gate 只置本地防重集合，不清模型 `has_unread_changes`
- `crates/app-nsh/src/features/workspace/review_diff.rs:316-333` 与 `crates/app-nsh/src/features/workspace/mod.rs:321-325, 968-974`。
- Core 侧 `crates/core/src/command/dispatch.rs:1196-1203` 只写 DB，不发射清模型标志的事件；基线在派发前调用 `store.mark_thread_changes_read(&tid)`（`crates/app/src/layout/view.rs:611`），而工作区代码从未调用 `WorkbenchStore::mark_thread_changes_read`（`crates/core/src/model/mod.rs:7347`）。
- 后果：内存 `has_unread_changes` 保持 true（未来 206 侧栏未读点/任何读该字段的 UI 会持续显示未读），而 `marked_changes_read_threads` 又会阻止再次派发；此外归档线程也会被派发持久化读取。另该 gate 在 `dynamic` render 中同步 `dispatch`，属于渲染期副作用（见 P2-10）。建议在 gate 内同步清模型标志并 bump，再加 `!model.is_viewing_archived_thread()` 条件。

### P2-6 资源库与基线 1:1 存在功能缺口（Lightbox / 远端文件预览 / 复制路径）
- `crates/app-nsh/src/features/workspace/files_library.rs:1515-1615`：媒体卡片点击直接 `open_file_in_os`（`1578-1582`），无基线 `LibraryLightbox`（`crates/app/src/right_panel/files.rs:2156-2745`）的界面内暗房/缩放/打开/定位/复制；远端媒体点击无任何反馈（`resolved_path=None` 时 `on_press` 直接无操作）。
- `files_library.rs:1633`：`can_preview = !is_remote && ...`，阻断了远端 workspace-relative 文本/代码/文档在资源库中的只读预览（基线 `crates/app/src/right_panel/files.rs:5360-5372` 对远端非媒体相对路径调用 `open_remote_workspace_file_preview`，走 `ReadRemoteWorkspaceFile` 只读 RPC）；远端 HTML 也被 `is_html && !is_remote` 排除。
- 基线文件列表的“复制完整路径”动作缺失。建议至少补齐远端只读预览入口与媒体点击的明确 Toast/预览反馈，并评估 Lightbox/复制路径是否在本轮 1:1 范围。

### P2-7 资产路径未收敛，`..`/绝对路径提及可从资源库触发工作区外文件操作
- `files_library.rs:250-292`（`normalize_asset_path_and_resolve` 直接 `root.join(trimmed)`，不 canonicalize/不拒绝 `..`；`display_path` 兜底为绝对路径）
- `files_library.rs:1644-1661, 1728-1760`（HTML 预览/“打开/位置”只判断 `!is_remote` 与 `resolved_path.is_some()`，不检查是否位于工作区/附件/可信 artifact）
- 与基线同样存在该归一化逻辑，但新增的 HTML 快照会把任意 `../x.html` 或聊天中绝对 `.html` 路径交给 headless 浏览器，风险高于普通打开。建议统一在入资源库或执行动作前做 `resolve_workspace_path`/可信 artifact/附件根校验，拒绝越界路径并显式提示。

### P2-8 本地/远端预览与目录树的截断/状态反馈不诚实
- `files_tree.rs:1141` 代码/纯文本预览 `raw_code.lines().take(600)` 静默隐藏第 600 行之后内容（`doc.truncated` 只反映 512KiB 字节上限，没有行截断提示）；基线用 TextView/受控状态呈现完整预览。
- `files_tree.rs:240-275` / `mod.rs:509-524` 忽略 `WorkspaceDirListing.truncated` 与 `skipped_ignored_dirs`；`loading_dirs` 从未插入任何元素（恒空），本地加载错误（根目录 `load_local_dir_sync`）因未记录失败态会在每次 render 重复同步扫盘。
- 建议补充“已截断/已忽略 N 项”提示与行截断提示，避免每次 render 重试失败目录。

### P2-9 审批决策生命周期简化过度：无单飞/回执/超时，批准也附带理由
- `review_pending.rs:1055-1068, 1106-1124`：点击后立刻 `dispatch` +（批准）Toast 成功 + `clear_selected_pending`，没有基线的 `submitting` 单飞、`receipts` 等待 `RemoteInteractionResolved` 回执、`decision_timeout` 与 `is_composing` 检查（对照 `crates/app/src/layout/navigation.rs:131-147, 317-350, 430-450`）。
- `ApprovalDecision { note }` 在批准路径也带 `take_pending_reason_note()`，基线仅拒绝带 note（`navigation.rs:335-340`）。
- 另 `PendingCompareState::pin_compare` 在 `primary=None` 时无任何列表反馈，且可先 pin A 再把 A 选为 primary，导致 primary 与 pinned_compare 同键重复/互换无效；`pending_compare` 存的是请求快照，标题/摘要变更后 detail 顶部仍显示旧值。
- 建议恢复基线状态机（至少 disabled/submitting 防双击与批准不带 note），并处理重复 pin。

### P2-10 渲染期副作用与异步完成不发布
- 渲染/`dynamic` 内直接执行外部动作：`review_diff.rs:316-333`（render 中派发 `MarkChangesRead`）、`files_tree.rs:358`（render 中同步目录 IO 并改 controller 状态）、`files_tree.rs:638-661`（render 中 `sync_scope`/清缓存/派发远端命令并 `bump_local`，与 P1-9 循环相关）；`diff_preflight.rs:735-805` 异步完成后不改任何 signal，UI 可能停留在旧候选/旧状态。
- 建议把加载/标记动作移到 route/active_thread 变化处理、effect 或事件 observer 内；异步完成仅在 UI 仍相关时 `bump_local`。

### P2-11 `DEFAULT_DIFF_MAX_RENDER_LINES` 与基线不一致，注释引用错误
- `crates/app-nsh/src/features/workspace/diff_preflight.rs:27-28` 设为 `240` 并注释“matching `crates/app/src/right_panel/files.rs`”，但基线实际常量在 `crates/app/src/cards/mod.rs:167`，值为 `400`。建议与 209/210 统一阈值（或由契约/共享常量导出），避免同类 Diff 在不同面板折叠行为不一致。

### P2-12 非 Diff 元数据行误用 13px `code_font`；静态字号测试覆盖有限
- `crates/app-nsh/src/features/workspace/review_pending.rs:912-921` 的“四元组绑定校验”主机/工作区/会话/请求信息使用 `code_font`（`code_size.max(13.)`，见 `review_pending.rs:255`），按派工书字面属于“UI 标签/正文”，应 `>=15px`；若视为代码样式标识至少需在规范中明确豁免。
- `tests.rs:1117-1176` 的静态守卫只扫描 9 个文件（不含自身）且只匹配字面 `.text_size(px(N))`；当前生产代码全部走 `ui_font/code_font` 变量，因此该断言对实际字号下限基本是空转（无法捕获 `review_pending.rs:918` 这类问题）。建议扫描 `code_font`/`ui_font` 赋值来源及所有 `text_size` 调用上下文。

### P2-13 跨域自定义 intent 未落入冻结契约，存在 207/208 对接死链风险
- `session_background.rs:138-144, 218-224, 294-300` 使用 `domain: "transcript", action: "jump_tool_item", payload: "tid|tool_id"`；`session_context.rs:1056-1061` 使用 `domain: "composer", action: "focus_locate", payload: needle`。
- 这些字符串与 payload 编码未出现在 `contracts/` 冻结类型中，当前 207/208 均为占位 `install`（无 handler），若并行工单采用不同 action/编码，按钮将静默无效。建议提早在契约或工单协作记录中冻结 action 名/载荷格式，并加集成测试。
- 相关小项：`session_context.rs` 中 `project_label` 仅在导出 Markdown 使用（UI 环境卡无“项目”行，与基线一致）；`SessionSubTab::Background` 角标在 `shell.rs` 用的是 `select_right_panel_badges`（只计 Agy 后台状态），未计 `running_tools` 与远端运行中工具（基线 `render_session_section_tab` 用 `ctx_snap.running_tools.len() + agy_background`），角标会少报。

### P2-14 每次 render 重算资源库、Controller 注册表泄漏/指针复用、分页重复派发
- `files_library.rs:1253-1359` 每次 render 都调用 `collect_session_assets` 全量扫描 transcript/archived/inspector pages 并做字符串解析，在流式/主题/信号变化时有明显 O(transcript) 开销；基线把资源缓存放在 `LibraryPanelState` 中。
- `mod.rs:65-88`：`CONTROLLERS` `thread_local` 按 `UiStore` 裸指针键控且永不删除条目；`UiStore` 销毁后 controller 及其缓存（inspector pages、html cache、git snapshot、dismissed 等）泄漏，测试中若分配器复用地址可能继承旧 controller 状态（污染隔离单测）。建议使用弱引用/显式卸载或在 `UiStore` 生命周期内附挂 owner。
- `files_library.rs:1226-1250` 请求更早历史没有单飞/loading 状态：连续点击会重复派发同一 `before_seq`；当 `has_older_history=true` 但 `earliest_loaded_seq=None` 时按钮可见但点击返回 `false` 无反馈。
- `render_html_detail_view` 缓存与 `html_detail_key` 未按线程清理：切换会话后若同名资源 key 相同，会自动重新打开旧详情并复用旧会话快照（`mod.rs:130-131, 473-480`）。
- `selected_asset_key` 只写不读（`mod.rs:129`，`files_library.rs:1576`）；`copied_key` 永久粘滞（`mod.rs:702`）。
- `open_remote_dir` 语法允许未知 capabilities 默认放行（`files_tree.rs:632-636` 的 `is_none_or`），依赖服务端兜底拒绝；建议 capabilities 未加载时显式触发加载/显示等待态而非直接发请求。
- `mount` 时 F6 聚焦目标绑定在 Review tab 按钮上（`shell.rs:225-231`），若后续外部把 `element_ref` 改绑其它节点需保持 `detach_panel_mount` 逻辑同步。

---

## 3. 对派工书四项对抗性审查重点的逐项核对

1. **常驻四页签与 `AuxSlotPort` 委派**
   - `shell.rs:61-87` 按 route 分发 Review/Files/Session，`Scratchpad` 与 `Session(Btw)` 分别调用 `render_scratchpad_panel` / `render_btw_panel`；`ReviewSubTab`/`FilesSubTab`/`SessionSubTab` 子页签与记忆路由已实现（`mod.rs:219-240`, `shell.rs:278-399, 401-478, 486-592`）。✅ 结构符合。
   - Review Pending：`collect_pending_requests` 聚合本地/远端未撤销 peer，`PendingTarget::to_card_target_context()` 精确构造 local/remote `CardTargetContext` 并委托 `CardRenderPort`（`review_pending.rs:72-130, 175-204, 330-390, 730-770`）；4 元组绑定校验有测试。✅ 主体正确，但受 P1-7/P2-9 影响。
   - Files Library：`PageConsumer::LibraryInspector` 隔离分页（`files_library.rs:1226-1250`；observer `mod.rs:959-967`）✅；远端/本地隔离使用 `is_remote` 禁本机路径解析 ✅；但 P1-8/P2-6/P2-7 尚未达标。
   - Session：`compute_context_token_breakdown` 对 Unknown 窗口返回 `0` 不伪造 128K（`session_context.rs:669-760`），隐藏历史不改 Token 计数（`_dismissed` 忽略，符合基线）；远端隐藏本地 worktree/分支/子会话（`session_context.rs:64-330`）并有测试；Background 页列出 Agy 任务/子代理/运行中工具 ✅。但角标不完整（P2-13）。
2. **大 Diff 预检保护 & Toast 复用**
   - `install` 使用 `PREFLIGHT_SLOT_DIFF_ANNOTATIONS` 独立注册，不覆盖 210 slot（`mod.rs:735-741`；`ports.rs` 的 composite 支持）✅；面板关闭时仍注册 ✅；Async `Loading`、`PreflightRevalidateNotice` 发射、版本/指纹拒绝旧完成有单测 ✅。
   - 但缓存旁路（P1-2）、stale/rebind 不可达（P1-3）、混合 stale 短路（P2-1）、候选键控（P2-4）未达“发前复查”完整要求。
   - Toast 复用数据结构但漏发布/过期（P1-1），不达标。
3. **15px 最小字号（Diff 代码 >= 13px）& 单次挂载局部响应 & 零原始 token 订阅**
   - 字号：所有 `text_size` 实际参数只有 `ui_font = ui_sm_size.max(15.)`（168 处）与 `code_font = code_size.max(13.)`（13 处），未发现 `<15px`/`<13px` 硬编码；唯一语义边界问题是 `review_pending.rs:918` 将非代码四元组元数据使用 `code_font`（P2-12）。
   - 挂载：`mount_workspace_shell` 构建 header/body 两个 `dynamic`，订阅 `theme_mode/workspace_rev/active_thread/transient_rev/right_panel_route/right_panel_width/local_rev`，无 `RowSlot`/`.rows.borrow` 订阅（`shell.rs:39-87`；静态扫描确认）✅。
   - 响应性：P1-8（UI 线程浏览器）、P1-9（render 触发循环）、P2-10（render 期副作用/同步 IO）、P2-14（每帧重算资源库）不达标。
4. **8 组单测有效性**
   - 已覆盖：四页签/记忆路由/F6 挂载生命周期/调色板/事件接线（`tests.rs:235-350`）、LibraryInspector 消费隔离与页摄入（`352-449`）、跨会话审批精确 `CardTargetContext` + 双 remote 同名线程消歧 + 4 元组篡改 + Compare swap（`451-582`）、Git porcelain 解析/锚点编码与 rebind/大 Diff 折叠计划（`583-650`）、预检 slot 共存/Ready/Loading->Notice/旧版本不解锁/全 stale IDs/Blocked/混合消息 slot（`651-928`）、远端文件浏览器 scope 隔离/403/peer 撤销（`929-1036`）、会话上下文未知窗口/隐藏不改计数/远端隔离（`1037-1116`）、字号与零行订阅静态守卫（`1117-1176`）。✅ 覆盖面有实质内容。
   - 缺口（P2-12/P2-14 关联）：未真正渲染 `render_diff_subtab`/`render_library_subtab`/`render_workspace_tree_subtab`/`render_background_subtab`/`render_context_subtab` 验证 UI 树与 Toast 发布；Aux 委派测试直接调 port 而未通过挂载后的 route 断言（`tests.rs:335-339`）；静态字号守卫只匹配字面 `px(` 基本空转；未测试预检缓存跨磁盘变化失效、stale 监视器、refusal note 隔离、Git 快照跨工作区、`LoadRemoteThreadChanges` 派发、错误归属、HTML 异步/失败重试、同步 IO 不在渲染路径；真实 `GitDiskDiffVerifier`/`git_snapshot` 无集成测试。

---

## 4. 优点与已确认达标项

- **写入范围纪律**：`git diff --name-only 209552c5..HEAD` 仅 `crates/app-nsh/src/features/workspace/**` 10 文件，42 份冻结父文件零修改（与 S 事实一致）。
- **协议与接线**：`install(cx)` 注册了 `ShellFocusRegion::RightPanel` 真实 F6 consumer（卸载失效）、`PREFLIGHT_SLOT_DIFF_ANNOTATIONS`、`register_intent_handler("workspace-211")`、`register_event_observer("workspace-211")` 与 8 条调色板命令（`mod.rs:723-990`）；`mount_workspace_shell` 使用 cleanup 正确维护挂载计数与 `ElementRef`，OS 不存在时对 `element_ref` 有保护（`shell.rs:26-60`、`mod.rs:245-265`）。
- **跨会话 `CardTargetContext`**：本地/远端双主机同名 thread 可区分；`PendingTarget::is_live_approval` 对 4 元组任一坐标篡改 fail-closed（`review_pending.rs:100-115`；测试覆盖）。
- **Diff 预检核心路径**：`DiffAnchor` 编码与基线 `crates/app/src/thread/annotations.rs:51-180` 格式一致（`workbench-diff-v1|`、`%7C/%25` 转义、quote 偏移），`validate_structural` 对远端/损坏/错线程 fail-closed；异步代际（`latest_version_by_draft` + live draft version + fingerprint）在单测中验证了“旧版本完成不解锁新草稿”。
- **上下文诚实展示**：窗口未知不编造默认 128K；总 Token 实报/估算横幅区分；`segments_estimated` 字段存在；隐藏历史仅视图过滤不影响 Token 计算。
- **大 Diff 折叠计划**：`plan_diff_render_lines` 跨 hunk 限行并输出 `omitted_lines/total_lines`，确认改动/工作区 Diff 均有“显示全部 N 行/收起”切换（`review_diff.rs:95-133, 256-270, 1360-1390`）。

## 5. 建议的修复优先级

1. 先修 P1-1（Toast helper 全局发布/过期）、P1-2（预检缓存失效/Git 代际）、P1-3（stale 监视器与 rebind 候选）、P1-4（远端 Diff 请求）、P1-5/P1-6（Git 快照与编辑器的线程/工作区隔离）。
2. 再修 P1-7（备注按目标隔离）、P1-8（HTML 异步化/限读/重试/路径约束）、P1-9（远端错误重试终止）、P1-10（首次预览被清）。
3. 随后处理 P2 的状态归属（P2-3/P2-5/P2-10）、1:1 缺口（P2-6/P2-11）、规范边界（P2-12/P2-13）与测试补强（尤其渲染路径、Toast、预检失效、跨工作区隔离、错误归属）。

---

*报告生成：R-211 独立代码审查员（Round 1）。全程只读审查，未运行 `cargo`/`rustc`，未改动任何业务源码。*
