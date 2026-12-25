REVIEW 206 8f489897290674ba2f47aeb14cde26e9dcab3436 approve_with_notes

# WO-206 独立对抗代码审查报告（Round 2 增量复审）

- **工单**：`206`（Wave 2A 侧栏全量迁入 `features/sidebar/**`）
- **审查对象**：worktree [wo__206-feature-sidebar](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar)
- **复审 HEAD**：`8f489897290674ba2f47aeb14cde26e9dcab3436`（前序 R1 HEAD：`0dbfa9fd11e9f7899fbca2b9c39e8b652a304f26`；Stage 1 基线：`209552c55e367bcc871d5cdb8b0133e024a56af9`）
- **增量补丁**：[REVIEW_DIFF_R2_INCR.patch](file:///D:/WorkSpace/Everything/gpui-harness-workbench/.workorders/206/REVIEW_DIFF_R2_INCR.patch)（`9 files changed, 761 insertions(+), 103 deletions(-)`）
- **审查结论**：**`approve_with_notes`** —— Round 1 提出的所有阻断性 `P1-1 ~ P1-4` 缺陷及 `P2-1`、`P2-4` 均已实质闭环，增量未引入 `unwrap()/expect()/panic!()` 或 `<15px` 字号红线回归，9 文件改动严格落在白名单内（0 触碰 42 份冻结父文件）；保留部分低频交互/随路边缘问题作为非阻断 `P2` 备忘。

---

## 1. 核验范围、白名单与构建测试证据

1. **Git 范围与干净度（本审查只读实测）**：
   - `git rev-parse HEAD` 确认为 `8f489897290674ba2f47aeb14cde26e9dcab3436`，工作区干净（`git status --short` 为空）。
   - `git diff --name-status 209552c55e367bcc871d5cdb8b0133e024a56af9..8f489897290674ba2f47aeb14cde26e9dcab3436` 严格命中以下 9 个 `features/sidebar/**` 文件，**0 触碰 42 份冻结父文件**：
     - `A` [menus.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/menus.rs)
     - `M` [mod.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/mod.rs)
     - `A` [modals.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/modals.rs)
     - `A` [narrow_drawer.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/narrow_drawer.rs)
     - `A` [needs_you.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/needs_you.rs)
     - `A` [peer_panel.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/peer_panel.rs)
     - `A` [state.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/state.rs)
     - `A` [tests.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/tests.rs)
     - `A` [tree.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/tree.rs)
2. **静态红线扫描（本审查只读实测）**：
   - 对除 [tests.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/tests.rs) 外的全部 8 个生产文件扫描 `unwrap\(|expect\(|panic!\(|todo!\(|unimplemented!\(|font::caption|font::micro_label|font::meta|engine_badge`：**0 命中**。
3. **主监督 S 串行构建与测试门禁（引自 S 实测汇报，本审查遵守禁令未运行 `cargo`/`rustc`）**：
   - `rustfmt --edition 2024 --check` 全部 9 文件：`exit=0`。
   - `cargo check -p workbench-app-nsh --bins --tests --locked`：`exit=0`，0 warnings。
   - 连续 3 次多线程 `cargo test -p workbench-app-nsh --locked`：`3/3` 通过（`116 passed; 0 failed`，较 R1 新增 4 项定向回归测试）。

---

## 2. Round 1 缺陷闭环复核（逐项实证）

### [FIXED] P1-1 — 右键工作区 OS 打开显式路径不再受全局焦点/激活工作区指针影响
- **实现位置**：[menus.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/menus.rs#L28-L44)、[menus.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/menus.rs#L406-L434)
- **实证核验**：
  - `render_workspace_context_menu` 中的 `sidebar-ws-ctx-open-folder` 与 `sidebar-ws-ctx-open-terminal` 不再派发读取全局活动指针的 `UiIntent::OpenWorkspaceInOs`，而是直接调用 `open_workspace_menu_target_with(&store_*, &ws_path, open_workspace_folder | open_workspace_terminal)` 传入右键目标的显式 `menu.workspace_path`。
  - 打开失败时通过 `store.toast.borrow_mut().show(ToastTone::Error, ...)`、清理 `toast_action`、调用 `schedule_toast_expiry` 并置位 `DirtyFlags { toast: true, .. }` 正确向用户报错，点击后通过 `close_all_menus` 收起菜单。
- **回归测试**：[tests.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/tests.rs#L1051-L1109)（`workspace_context_menu_opens_clicked_workspace_path_not_active_pointer`）覆盖“激活 A 时右键打开 B 路径”及错误 Toast 通知路径。

### [FIXED] P1-2 — SQLite `sqlite_search_result_ids` 在真实渲染与直调投影路径均生效且与 Palette 隔离
- **实现位置**：[mod.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/mod.rs#L219-L260)、[mod.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/mod.rs#L343-L374)、[state.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/state.rs#L80-L147)、[tree.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/tree.rs#L1173-L1250)、[tree.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/tree.rs#L1695-L1755)
- **实证核验**：
  - `CoreEvent::SearchResults(page)` 观察者先校验结果已落入 Sidebar 模型槽位（`ids_match && meta_matches && (is_sidebar_page_size || !matches_palette_slot)`），确认后再调用 `record_confirmed_sqlite_search(&page.query, page.inbox_only)`；`CoreEvent::InitialStateLoaded(_)` 会清空 `confirmed_sqlite_search`。
  - `render_sidebar_full_content` 通过 `state.sqlite_search_matches(&query_str, inbox_only)` 传入 `build_sidebar_projection_with_sqlite_search` -> `sidebar_workspace_groups_with_sqlite_mode`：
    - 已确认查询匹配时使用 `sqlite_search_result_ids`，保留正文 FTS 命中；
    - 较新键入查询尚未返回时 `sqlite_search_matches` 为 `false`，平稳回退至内存匹配，不误用上一轮查询 ID；
    - 兼容直调入口 `build_sidebar_projection_with_unread` 与 `sidebar_workspace_groups` 也已默认按 `store.sqlite_search_result_ids.is_some()` 激活（解决 R1 中 `query_override: Some(...)` 屏蔽 `sqlite_search_result_ids` 的问题）。
- **回归测试**：[tests.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/tests.rs#L1111-L1287)（`sqlite_search_result_ids_preserves_body_hit_in_live_sidebar_projection`）覆盖了正文命中保留、飞行中查询回退与 Palette 结果隔离。

### [FIXED] P1-3 — 重命名弹窗同步 `dangerous_confirm_open` 且不误清外部领域确认框
- **实现位置**：[state.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/state.rs#L85-L202)、[modals.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/modals.rs#L112-L137)、[mod.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/mod.rs#L172-L186)
- **实证核验**：
  - `sync_overlay_flags` 按 `sidebar_dangerous = archive_open || rename_open` 同步 `store.overlays.dangerous_confirm_open`，并通过 `sidebar_owns_dangerous_confirm: Cell<bool>` 仅在侧栏自身持有该标志时才负责清除；当外部领域已打开危险确认框而侧栏随后开关菜单时，不会误清 `dangerous_confirm_open`。
  - `OverlayDismissTarget::DangerousConfirm` 同时关闭 `archive_confirm` 与 `rename_modal`；同时 [modals.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/modals.rs#L131-L135) 的 `sidebar-rename-input` 额外绑定了 `.on_key_press("Escape")` 调用 `close_rename_modal`。
  - 结合冻结 Windows 输入分发（`nsh-platform-windows/src/input.rs` 中先 `crate::keymap::key` 再 `crate::text_input::key` 且 `found.consumed()` 吞掉按键）核对：`Esc` 无论先由全局 `keymap` 消费派发 `CancelDangerousConfirm`，还是在输入框聚焦时走 `text_input::on_key_press`，均只关闭最顶层重命名弹窗并将焦点/状态归零，不会穿透关闭底层窄屏抽屉。
- **回归测试**：[tests.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/tests.rs#L1289-L1357)（`rename_modal_over_narrow_drawer_closes_rename_first_on_esc_without_clobbering_external_confirm`）。

### [FIXED] P1-4 — 默认「本机」Tab 下展开 Peer 卡片可显示已加载远端会话与未加载待办
- **实现位置**：[peer_panel.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/peer_panel.rs#L491-L529)、[mod.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/mod.rs#L416-L445)
- **实证核验**：
  - 新增 `project_peer_panel_remote_sections`：当有效过滤为 `SidebarHostFilter::Local` 时，独立以 `SidebarHostFilter::All` 与空 `pinned` 集合投影远端工作区与会话并筛选 `SidebarWorkspaceSection::Remote(remote)`。既保证「本机」Tab 顶部「置顶」分区不混入远端会话，又确保在下方 Peer 面板展开任意设备卡时可完整渲染常规/置顶远端会话、子孙树及 `pending_unloaded` 交互项。
- **回归测试**：[tests.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/tests.rs#L1359-L1469)（`default_local_tab_peer_panel_projects_remote_sessions_and_reconciles_on_peers_loaded`）。

### [FIXED] P2-1 与 P2-4 观察者闭环
- **P2-1（B4 12 Hz 时钟隔离）**：`b4_elapsed_ms: Signal<u64>` 移入 [state.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/state.rs#L82)，仅在叶子组件 `render_reactive_doing_glint`（[needs_you.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/needs_you.rs#L670-L687)）内订阅；`mod.rs` 外层 `dynamic` 及树渲染函数签名已全部剥离 `b4_elapsed: Duration` 参数，且 [tests.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/tests.rs#L1045-L1048) 加入了静态防回退断言。
- **P2-4（Peer 状态对账补充）**：[mod.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/mod.rs#L223-L229) 已将 `CoreEvent::PairedPeersLoaded(_)` 与 `CoreEvent::RemoteHostThreadsLoaded(_)` 纳入 `reconcile_against_store(ui)`。

---

## 3. 遗留非阻断项（P2 Notes，建议后续收口）

以下问题**不构成阻断**，已在 R1 记录或属本次修复的微调余量，维持 `approve_with_notes` 供后续排期消化：

1. **R1 `P2-2` 折叠态/窄轨快捷操作残余**：
   - 在 `is_compact_rail == true` 且非窄屏抽屉时，快捷键派发 `OpenNewThreadMenu` / `OpenWorkspacePicker` 会置位状态与 `overlay_rev`，但 `render_compact_rail` 未挂载 `render_active_sidebar_menus`，导致菜单处于“逻辑打开但不可见”的态；
   - [narrow_drawer.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/narrow_drawer.rs#L180-L191) 点击 `sidebar-rail-search` 后同步调用 `state_search.focus_sidebar_landmark(true)`，在抽屉尚未完成挂载前目标句柄为空，聚焦不会自动延迟落入输入框。
2. **R1 `P2-3` 菜单坐标与最小栏宽裁剪**：
   - `ThreadContextMenuState` / `WorkspaceContextMenuState` 已记录 `(x, y)`，但 [menus.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/menus.rs#L156-L161) 仍将浮层固定在 `.top(px(46.)).left(px(8.))`，且 `menu_card` 宽 `228px`（含左偏移占 `236px`，见 [menus.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/menus.rs#L88-L102)）在 `SIDEBAR_MIN_WIDTH = 220px` 窄侧栏且容器 `overflow_hidden()` 时右缘会被裁剪约 `16px`。
3. **R2 实现两处可进一步精简的轻微细节**：
   - **SQLite 空命中与 `page_size` 碰撞假设（[mod.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/mod.rs#L230-L258)）**：`CoreEvent::SearchResults` 观察者依赖 `page_size == DEFAULT_THREAD_SEARCH_PAGE_SIZE (50)` 作为“Sidebar 搜索来源”的旁路判据；若未来 Palette 也使用 `page_size = 50` 且某次返回 0 条（`page == 0 && total_matches == 0 && !has_more`），恰逢 Sidebar 的 `sqlite_search_result_ids` 为 `Some([])`，`ids.all(...)` 对空切片为真可能会短暂误记 `confirmed_sqlite_search`（仅当 Sidebar 随后恰好输入完全相同 query 时才触发）。后续 Stage 若由 Core 在 `SearchResults` 携带 `consumer` 或让 `ids_match` 比对精确集合与 `model.search_query`，可彻底消除此隐式假设。
   - **默认「本机」Tab 下 `project_peer_panel_remote_sections` 重复投影本机（[peer_panel.rs](file:///D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__206-feature-sidebar/crates/app-nsh/src/features/sidebar/peer_panel.rs#L502-L529)）**：传入 `SidebarHostFilter::All` 会额外构建一遍本机工作区投影后再被 `.filter_map` 丢弃；存在已配对设备时每次本机侧栏渲染略增重复计算，后续可按需拆出纯远端投影函数。
4. **其余既定后续对齐项（R1 `P2-4` 余项）**：远端节点树连线/缩进对齐、大结果集搜索分页与输入防抖、远端节点故障手动重试按钮，以及 `unloaded_sqlite_roots` 待 Stage 1 Core 补齐精确计数后回填。

---

## 4. 最终裁决

`REVIEW 206 8f489897290674ba2f47aeb14cde26e9dcab3436 approve_with_notes`
