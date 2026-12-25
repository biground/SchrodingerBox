REVIEW 206 0dbfa9fd11e9f7899fbca2b9c39e8b652a304f26 request_changes

# R-206 Round 1 独立代码审查报告

| 项目 | 审查结果 |
|---|---|
| 工单 | `206` — Wave 2A 左侧栏全量迁入（`features/sidebar/**`） |
| 被审 Worktree | `D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__206-feature-sidebar`（分支 `wo/206-feature-sidebar`） |
| 被审 HEAD SHA | `0dbfa9fd11e9f7899fbca2b9c39e8b652a304f26` |
| 基线 SHA | `209552c55e367bcc871d5cdb8b0133e024a56af9` |
| 审查员与路由 | `R-206`（Pi 故障回退路由 `agy/gemini-4-hydrogen/xhigh`） |
| 裁决 | **`request_changes`**（发现 4 项 P1 实质性逻辑/交互/隔离缺陷，0 项 P0，4 项 P2 建议） |
| 证据边界 | 严格只读静态审查（未修改任何业务源码，未运行 `cargo` / `rustc`；编译、格式化与 112 项单测结果沿用 `REVIEW_TASK_R1.md` 中的 S 串行核验记录）。 |

---

## 一、白名单、红线与基线核查结论

| 核查项 | 状态 | 实证事实 |
|---|---|---|
| 独占白名单与 42 份冻结父文件 | **通过** | `git diff --name-status 209552c55e367bcc871d5cdb8b0133e024a56af9..0dbfa9fd11e9f7899fbca2b9c39e8b652a304f26` 仅命中 `crates/app-nsh/src/features/sidebar/` 下 9 个文件（`mod.rs` 修改，其余 8 个新建），零触碰冻结父文件。 |
| 15px 最小字号红线 | **通过** | 8 个生产文件全部使用 `px(theme.typo.ui_sm_size.max(15.))`，未发现 `< 15.` 字号字面量、`caption_size`、`meta()`、`micro_label()` 或 `engine_badge()` 调用。 |
| 零原始 token / `RowSlot` 订阅 | **通过** | 全域无 `RowSlot`、`ensure_slot`、`content_rev`、`meta_rev` 引用；仅在 `mount`/`NarrowSidebarOverlayImpl` 内部建立响应式读取。 |
| 无生产 panic 路径 | **通过** | 8 个生产文件均未出现 `unwrap()`、`expect()`、`panic!()`、`todo!()`、`unimplemented!()`。 |
| AC-1 四级树、Needs You、Running、拖拽、窄屏抽屉基础结构 | **主体完整，存在 4 处 P1 缺口** | 见第二节 P1 发现与第三节 P2 建议。 |

---

## 二、Must-Fix 实质性缺陷（P1）

### P1-1 · 右键工作区「在文件管理器中打开 / 在终端中打开」读取全局活动指针而非右键目标（跨工作区串扰）

- **位置**：
  - `crates/app-nsh/src/features/sidebar/menus.rs:380-416`（`render_workspace_context_menu`）
  - 对比宿主分发实现：`crates/app-nsh/src/bridge/dispatch.rs:2922-2941`
  - 对比 GPUI 参考基线：`crates/app/src/sidebar/mod.rs:11005`
- **事实与触发路径**：
  1. `WorkspaceContextMenuState`（`state.rs:30-36`）明确记录了被右键选中的 `workspace_id`、`workspace_name` 与 `workspace_path`。
  2. 但 `render_workspace_context_menu` 中的「在文件管理器中打开」（`sidebar-ws-ctx-open-folder`）与「在终端中打开」（`sidebar-ws-ctx-open-terminal`）丢弃了 `menu.workspace_path`，改为派发不带目标参数的 `UiIntent::OpenWorkspaceInOs { open_terminal }`。
  3. 冻结父文件 `bridge/dispatch.rs:2923-2928` 在处理 `UiIntent::OpenWorkspaceInOs` 时读取的是 `model.active_thread_workspace().or_else(|| model.active_workspace())`（当前活动会话/活动工作区指针）。
  4. 当用户当前激活的会话位于工作区 A（或为远端会话）而右键工作区 B 选择「在文件管理器中打开」/「在终端中打开」时，系统会错误打开工作区 A 的目录，违反 `REVIEW_TASK_R1.md`「严禁读取活动指针代替显式 target 参数（跨 host/workspace/thread 隔离）」红线。
- **白名单内修复方案**：
  - `crates/app-nsh/src/platform_open.rs:211-222` 已公开导出 `pub fn open_workspace_folder(path: &str)` 与 `pub fn open_workspace_terminal(path: &str)`；直接在 `menus.rs` 中针对 `&menu.workspace_path` 调用这两个函数（失败时写入 `store.toast` 并提交 `DirtyFlags { toast: true, .. }`，无需触碰任何冻结父文件），与 GPUI 基线行为对齐。
- **建议回归用例**：
  - 构造双工作区 `ws-a` / `ws-b`，激活 `ws-a` 下会话，针对 `ws-b` 打开 `WorkspaceContextMenuState`，验证动作使用 `ws-b` 路径（或将打开逻辑抽为可注入/可验证路径解析纯函数进行断言）。

---

### P1-2 · `if query_override.is_none()` 使 `sqlite_search_result_ids` 在实时渲染中永久失效，SQLite 正文检索命中被静默丢弃

- **位置**：
  - `crates/app-nsh/src/features/sidebar/mod.rs:304-314`（`render_sidebar_full_content`）
  - `crates/app-nsh/src/features/sidebar/tree.rs:1182-1238`（`sidebar_workspace_groups`）
  - 对比：`crates/core/src/store/search.rs:254-305`、`crates/core/src/model/mod.rs:6238-6345`、`crates/app/src/sidebar/mod.rs:383-392`
- **事实与触发路径**：
  1. `render_sidebar_full_content`（`mod.rs:312-313`）始终传入 `Some(query_str.as_str())` 与 `Some(inbox_only)` 调用 `build_sidebar_projection_with_unread`；因此**在所有真实 UI 渲染中 `query_override` 恒为 `Some(...)`**。
  2. 然而 `tree.rs:1231` 将 SQLite 搜索结果读取分支写为：
     `(Some(matched_ids), Some(set)) if query_override.is_none() => ...`
     导致 `sqlite_search_result_ids` 在 UI 渲染路径上完全成为死代码。
  3. 当用户在侧栏搜索框输入关键词时，`SearchConsumer::Sidebar` -> `UiCommand::SearchThreads` 在 SQLite 中同时检索 `threads.title` 与 `transcript_fts` 正文索引；对于标题不含关键词但消息正文命中的未展开会话，`apply_search_page` 会把摘要（`transcript: Vec::new()`）写入 `model.threads` 并把其 ID 放入 `model.sqlite_search_result_ids`。
  4. 由于 `sidebar_workspace_groups` 跳过了 `sqlite_search_result_ids` 并退回内存过滤 `search_only_filter.matches_thread(t)`（仅检查 `t.title` 与空 `t.transcript`），所有 SQLite 正文命中的会话均被静默过滤掉，同时丢失 SQLite 相关性排序与 `inbox_only` 分页集合。
  5. `tests.rs:500-605` 仅校验了 `ui.model.borrow().sqlite_search_result_ids`，未调用 `build_sidebar_projection_with_unread(..., Some("auth"), ...)` 验证投影结果，导致该缺陷漏网。
- **白名单内修复方案**：
  - 在 `SidebarState` 中记录最近一次由 `CoreEvent::SearchResults`（结合 `InitialStateLoaded`）确认落地的 `(query, inbox_only)`；当当前 `(raw_query, active_only)` 与最近确认的 SQLite 搜索条件一致且 `store.sqlite_search_result_ids.is_some()` 时，直接采用 `matched_ids` 投影；仅在更新中的查询尚未回包或离线模式（`sqlite_search_result_ids.is_none()`）时回退至内存匹配。
- **建议回归用例**：
  - 在 `tests.rs` 补充：构造 `transcript` 为空且标题不含关键词、但经 `CoreEvent::SearchResults` 写入 `sqlite_search_result_ids` 的会话，断言 `build_sidebar_projection_with_unread(..., Some("keyword"), ...)` 能保留并展示该会话。

---

### P1-3 · 重命名模态框未置位 `dangerous_confirm_open` 且无局部 Esc 处理，导致 `Esc` 无法关闭且穿透关闭下层抽屉/Toast/选区

- **位置**：
  - `crates/app-nsh/src/features/sidebar/state.rs:111-155`（`sync_overlay_flags`）
  - `crates/app-nsh/src/features/sidebar/mod.rs:146-162`（`OverlayDismissTarget::DangerousConfirm` 处理）
  - `crates/app-nsh/src/features/sidebar/modals.rs:82-235`（`render_rename_modal`）
  - 对比：`crates/app-nsh/src/store/mod.rs:1116-1143`、`crates/app-nsh/src/shell/mod.rs:812-830`
- **事实与触发路径**：
  1. `OverlayFlags::to_esc_stack_state`（`store/mod.rs:1116-1143`）与 `EscStackState`（`shell/esc_stack.rs:34-58`）中不含 `rename_modal_open`，仅通过 `dangerous_confirm_open` 触发 `MainWindowEscAction::CancelDangerousConfirm` -> `UiIntent::DismissOverlay(OverlayDismissTarget::DangerousConfirm)`。
  2. `mod.rs:146-162` 已在 `OverlayDismissTarget::DangerousConfirm` 分支中同时处理了 `archive_confirm` 与 `rename_modal` 的关闭逻辑。
  3. 但 `state.rs:132-134` 却只写了：
     ```rust
     overlays.rename_modal_open = rename_open;
     overlays.archive_confirm_open = archive_open;
     overlays.dangerous_confirm_open = archive_open;
     ```
     漏掉了 `rename_open`，且 `modals.rs` 中的 `sidebar-rename-input` 未绑定 `"Escape"` 按键处理，也没有右上角关闭按钮。
  4. **后果**：打开重命名模态框后按 `Esc` 无法关闭 `rename_modal`；若下层同时存在 `NarrowSidebarDrawer`、`Toast` 或可清除正文选区，`Esc` 会直接穿透并错误关闭下层 UI，同时把阻塞态 `rename_modal` 留在屏幕上。
- **白名单内修复方案**：
  - 在 `state.rs:134` 将侧栏对 `dangerous_confirm_open` 的同步修正为 `archive_open || rename_open`（同时注意：不要在两者均关闭时盲目清零其他域可能置位的 `dangerous_confirm_open`，建议在 `SidebarState` 记录上一次由侧栏置位状态或按增量更新）；并在 `modals.rs` 的 `sidebar-rename-input` 上补充 `.on_key_press` 处理 `"Escape"`。
- **建议回归用例**：
  - 在 `tests.rs` 补充：打开 `narrow_sidebar_drawer_open` 后打开 `rename_modal`，通过 `overlays.to_esc_stack_state` + `decide_main_window_esc_from_state` + `intent_for_esc_action` 验证第一次 `Esc` 关闭 `rename_modal` 而非先关抽屉。

---

### P1-4 · 默认 `本机 (Local)` 页签下展开 Peer 面板远端主机后触发了拉取却吞掉全部远端会话与待办列表

- **位置**：
  - `crates/app-nsh/src/features/sidebar/state.rs:94`（默认 `host_filter: SidebarHostFilter::Local`）
  - `crates/app-nsh/src/features/sidebar/mod.rs:304-352`（`render_sidebar_full_content`）
  - `crates/app-nsh/src/features/sidebar/tree.rs:1709-1717`（`build_sidebar_projection_with_unread`）
  - `crates/app-nsh/src/features/sidebar/peer_panel.rs:669-900`（`render_peer_panel`）
- **事实与触发路径**：
  1. 启动默认状态下 `state.host_filter` 为 `SidebarHostFilter::Local`。
  2. `render_sidebar_full_content` 将 `&host_filter` 传入 `build_sidebar_projection_with_unread`，后者在 `Local` 模式下跳过所有远端节点（`tree.rs:1710`），因此传递给 `render_peer_panel` 的 `remote_sec_refs`（`mod.rs:338`）为**空切片 `&[]`**。
  3. 但 `render_peer_panel`（`peer_panel.rs:670`）仅在 `active_filter` 为 `Remote(other)` 时跳过节点——在默认 `Local` 模式下它仍完整渲染所有已配对远端主机卡片和折叠箭头，用户点击 `sidebar-peer-host-{id}` 后会将 `peer_host_groups` 置为展开并派发 `UiCommand::LoadRemoteHostThreads`（`peer_panel.rs:703-723`）。
  4. 当远端会话列表加载进 `model.remote_host_states[host_id]` 后，`peer_panel.rs:774` 仍从空的 `remote_sections` 过滤 `sec.host_id == peer.host_id`，命中 `matching_sections.is_empty()` 回退分支（`peer_panel.rs:779`），结果**始终只显示空白共享工作区或「暂无已授权共享工作区或会话」**，把刚拉取回来的远端会话与未加载待办条目全部吞掉。
- **白名单内修复方案**：
  - 在 `mod.rs` 为 `render_peer_panel` 构建远端工作区投影时，对所有在 `peer_host_groups` 中处于展开状态的远端主机（或采用 `SidebarHostFilter::All` 为面板单独投影远端区段，再由 `render_peer_panel` 按 `active_filter` 筛选展示主机），确保默认 `Local` 页签下在 Peer 面板展开主机后立即可见已加载的远端会话树、未加载待办项、`DraggedThreadRef` 拖拽源及 `SelectThread` 点击入口。
- **建议回归用例**：
  - 在 `tests.rs` 补充：保持默认 `SidebarHostFilter::Local`，将远端主机加入 `peer_host_groups` 并注入 `remote_host_states.threads` / `pending_interactions`，断言 Peer 面板可投影并渲染出对应远端工作区及会话列表（而非空态回退）。

---

## 三、P2 改进建议（低频边角与架构打磨）

1. **P2-1 · B4 动效时钟刷新粒度过粗（`mod.rs:584-621`，`narrow_drawer.rs:97`）**
   - `mount(cx)` 中最外层 `dynamic` 读取了每 `83 ms` 跳变一次的 `b4_elapsed_ms.get()`，导致任一会话运行期间以约 12 Hz 频率重算整棵侧栏投影与元素树；建议将 `b4_elapsed_ms.get()` 下沉包裹在 `render_doing_glint` 外层的轻量级局部 `dynamic` 中，使静态树行、搜索框与菜单在运行期零整栏重建。另 `narrow_drawer.rs:97` 传入了 `Duration::ZERO`，若期望窄屏抽屉也呈现 B4 动效可一并复用该局部组件。
2. **P2-2 · 折叠窄条（`compact == true`）状态下快捷键弹层与搜索聚焦衔接（`mod.rs:594-615`，`narrow_drawer.rs:193-201`）**
   - 当 `is_compact_rail` 为 `true`（640–759 DIP 且抽屉未开，或桌面侧栏折叠/自动折叠）时，`mount` 只返回 `render_compact_rail` 而不渲染 `render_active_sidebar_menus`；此时若通过 `Ctrl+Shift+N` / `Ctrl+O` 触发 `OpenNewThreadMenu` / `OpenWorkspacePicker`，`overlays` 标志位会被置 `true` 但屏幕无可见菜单。可在收到这两个 Intent 且当前处于折叠/窄条态时自动展开或直接在窄条内/浮层宿主呈现对应菜单。
   - `narrow_drawer.rs:198-200` 中 `sidebar-rail-search` 连续同步调用 `ToggleSidebar` 与 `focus_sidebar_landmark(true)`，此时 `NarrowSidebarOverlayImpl` 尚未挂载、`narrow_focus_target` 仍为 `None`；可在 `narrow_drawer.rs` 搜索输入框挂载时配合请求焦点标志聚焦。
3. **P2-3 · 右键菜单坐标固定与窄宽度裁剪（`menus.rs:133-136`，`modals.rs:150,277`）**
   - `ThreadContextMenuState` / `WorkspaceContextMenuState` 记录了右键 `x, y`，但 `render_active_sidebar_menus` 忽略了坐标而固定 `.top(px(46.)).left(px(8.))`；且菜单（`228px`）与模态框（`236px`）挂载在带有 `overflow_hidden()` 的 `shell-sidebar-slot` 内，若用户把侧栏拖拽至 `SIDEBAR_MIN_WIDTH`（`220px`），右侧边缘将被裁剪（`x, y` 锚定与超宽弹窗可按需夹紧并在后续壳层整合阶段视需要挂至全局层）。
4. **P2-4 · 事件观察者覆盖面、远端树引导线与分页衔接（`mod.rs:212-235`，`tree.rs:2887,3233`，`peer_panel.rs:677`）**
   - `register_event_observer("sidebar-206")` 建议补充监听 `CoreEvent::PairedPeersLoaded(_)` 与 `CoreEvent::RemoteHostThreadsLoaded(_)` 调用 `reconcile_against_store`，防止重载后残留失效折叠键。
   - `render_remote_node_row`（`tree.rs:2887`）未绘制与 `render_local_node_row`（`tree.rs:2475`）对等的纵向层级引导线；`render_search_bar` 缺少对 `model.search_has_more` 的「加载更多搜索结果」分页入口及防抖；`peer_panel.rs:677` 在 `SidebarHostFilter::Remote(id)` 下失败后缺少显式「重试/刷新」按钮；`tree.rs:3233` 的 `unloaded_sqlite_roots` 暂传 `0`（受限于 Stage 1 `CoreEvent` 尚未暴露 per-workspace SQLite 总数，可待后续扩展对接）。

---

## 四、验收放行条件

请 206 在 `wo/206-feature-sidebar` 分支（仅限 `crates/app-nsh/src/features/sidebar/**`）修复上述 **P1-1 ~ P1-4**，并在 `features/sidebar/tests.rs` 补全对应 4 项回归测试后交由 `S` 重新检查/测试并提起 R2 复审。
