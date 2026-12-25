# 派工任务书：`206` — Wave 2A 左侧栏全量 1:1 迁移（`features/sidebar/**`）

- **冻结基线与分支**：切自 `feat/nsh-migration @ 209552c55e367bcc871d5cdb8b0133e024a56af9`（独立 worktree 分支 `wo/206-feature-sidebar`）。
- **独占可写白名单**：**仅限** `crates/app-nsh/src/features/sidebar/**`（新建子模块如 `tree.rs`, `needs_you.rs`, `peer_panel.rs`, `narrow_drawer.rs`, `menus.rs`, `modals.rs`, `tests.rs` 均放该目录下）。**严禁**修改 42 份冻结父文件（见 `.workorders/F-Stage1/FROZEN_BASELINE_SHA256.json`）、`features/mod.rs`、`shell/**`、`store/**`、`bridge/**`、`contracts/**`、`theme/**`、`third_party/**`、`Cargo.toml`、`Cargo.lock`、`crates/app/**` 或任何其他域文件！若发现缺失共享能力，立刻停手回报主监督 `S`，绝不越界改父文件。
- **绝对红线**：
  1. **严禁运行任何 `cargo` / `rustc` 命令**（编译、测试由主监督 S 统一串行执行并回传）；允许 `rustfmt --edition 2024 --check` 检查本域 `.rs` 文件与 `git status`/`git diff`/`git commit`。
  2. **15px 最小字号铁律**：所有 UI 正文与按钮文字字号必须 `>= px(15.)`（使用 `theme.font_size` / `theme.ui_sm_size.max(15.)`），行内代码按 `>= px(13.)`；绝不直接写 `< 15.` 的 `px(...)`！
  3. **零原始 token 订阅 & 单次挂载局部响应（R2 §四）**：
     - `shell/layout.rs` 只调用 `features::sidebar::mount(cx)` **一次**；必须在内部建立细粒度 `dynamic`/`computed`，绝不能在 `mount()` 顶层一次性静态读信号；
     - 仅读取 `signals.sidebar_rev`、`signals.peers_rev`、`signals.active_thread`、`signals.transient_rev`、`signals.theme_mode`、`signals.viewport_width`、`signals.narrow_sidebar_drawer_open`、`store.preferences` 与 `store.model.borrow()` 只读投影；**绝不**订阅 `RowSlot` 或 per-token 流式信号，确保 60 tok/s 正文输出零重排侧栏。
  4. **先读共享契约**：写代码前必读 `crates/app-nsh/src/contracts/{intent,ports,drag}.rs` 与 `store/{mod,signals}.rs`，精确对齐 `205c` 冻结符号（含 `UiIntent::NewThread { workspace_id, harness, host_id, shared_workspace_id }`、`UiIntent::ToggleNarrowSidebarDrawer`、`NarrowSidebarOverlayPort`、`cx.set_narrow_sidebar_overlay`、`OverlayDismissTarget::NarrowSidebarDrawer`、`SearchConsumer::Sidebar`）。
  5. **无依赖独立验收**：在其他 3 个 Wave 2A 域及 Wave 2B/2C 域仍为占位实现时即可独立替换入口并跑通本域全部单测（跨域落点用本域替身验证）。
- **1:1 对照参考基线**：
  - `crates/app/src/sidebar/mod.rs`（AC-1 四级委派树、Needs You 置顶收件箱、工作区根懒加载分页、进行中多活、B4 运行条、4 类拖拽源、右键/工作区/新增工作区/新建会话菜单、重命名与级联归档确认）
  - `crates/app/src/sidebar/peer_panel.rs`（远端对等节点面板、主机分组、在线/失联状态、共享工作区与远端会话列表、配对入口）
  - `crates/app/src/layout/navigation.rs`（未读/置顶/脱离父子 detach/隐藏工作区语义）
  - `.workorders/200/DECISION-MEMO.md` §5.3（`DraggedThreadRef` 拖拽契约）与 `.workorders/F-Stage1/AUDIT_REPORT_R2.md` §四（206 指导）

## 必达功能清单（目标还原度 95%–97%）
1. **Needs You 置顶收件箱投影 (`needs_you.rs`)**：
   - 聚合本地与远端待审批/待问答/需关注会话（`NEEDS_YOU_PINNED_LIMIT = 3` + 展开更多）；
   - 保留 `UncertainRemoteHost` / 远端主机待确认真值提示标签。
2. **「进行中」多活区域 + B4 运行指示器**：
   - 展示全部 `Running` / `NeedsAttention` 会话（本地 + 远端）；
   - 复用 `theme::motion` 的 B4 细条流动运行指示器（严格响应 `reduce_motion`，离屏/静止零重绘）。
3. **AC-1 四级委派树（父 → 子 → 孙 → 曾孙，`tree.rs`）**：
   - 按工作区分组，支持工作区折叠/展开、隐藏工作区（`UiPreferencePatch::SetHiddenWorkspace`）与排序；
   - 工作区可见根懒加载分页（默认每工作区 5 条 + 「展开更多」），子代理树支持最近子项（`SIDEBAR_RECENT_CHILDREN_LIMIT = 5`）、展开/折叠、后代进度桶统计（读取 `transient.thread_descendant_counts` / `last_remote_delegations_reconciled`）；
   - 支持未读红点/绿点、置顶（`UiPreferencePatch::TogglePinnedThread`）、脱离父子显示（`ToggleDetachedThread`）、选中高亮、单行清晰截断与层级缩进引导线；
   - 顶部侧栏搜索框：严格走 `UiIntent::SearchThreads { consumer: SearchConsumer::Sidebar, ... }`（绝不污染 `SearchConsumer::Palette`）；切会话仅发 `UiIntent::SelectThread`，新建仅发修订后的 `UiIntent::NewThread { workspace_id, harness, host_id, shared_workspace_id }`。
4. **远端对等节点面板 (`peer_panel.rs`)**：
   - 展示已配对主机分组、连接态/延迟/错误、共享工作区列表、远端会话条目（点击走 `UiIntent::SelectThread { host_id: Some(..), shared_workspace_id, thread_id, target_seq: None }`）、快捷进入「设置 → Peers」（`UiIntent::OpenSettings(SettingsSection::Peers)`）及远端新建会话（`UiIntent::NewThread { host_id: Some(..), shared_workspace_id: Some(..), .. }`）。
5. **窄屏 640–759 DIP 完整可达浮层 (`narrow_drawer.rs`，R2 §四 必验)**：
   - 窄屏模式下 `shell/layout.rs` 将左侧栏槽裁剪为 56 DIP 竖条，内部提供紧凑的展开/搜索/新建/Peer 图标按钮；
   - 在 `install(cx)` 中通过 `cx.set_narrow_sidebar_overlay(Some(...))` 注册 `NarrowSidebarOverlayPort` 实现，复用与完整侧栏同源的会话树、侧栏搜索（`SearchConsumer::Sidebar`）与远端 Peer 面板；点击展开触发 `UiIntent::ToggleNarrowSidebarDrawer`，选择会话/Esc（`OverlayDismissTarget::NarrowSidebarDrawer`）/拉宽 `>= 760 DIP` 自动关闭。
6. **跨区 `DraggedThreadRef` 源（4 类来源，R2 §四 必验）**：
   - 严格通过 `crate::contracts::thread_drag_value(reference)` 构造拖拽载荷（配合 `drag_preview`），覆盖 Needs You、进行中、本地工作区树、远端 Peer 会话 4 类来源；
   - 拖拽完成绝不触发点击切会话；支持右键菜单「引用到草稿」走 `UiIntent::AttachReference`。
7. **侧栏菜单、模态弹窗与 `install(cx)` 接线 (`menus.rs`, `modals.rs`)**：
   - 会话右键菜单（重命名、置顶、标记未读/已读、脱离父子、引用到草稿、级联归档）、工作区右键菜单（新建会话、在文件管理器/终端打开 `OpenWorkspaceInOs`、隐藏工作区、移除工作区）、添加工作区菜单、新建会话 Harness 选择菜单（对接 `OpenNewThreadMenu` / `OpenWorkspacePicker`）；
   - 重命名输入模态与二级危险确认（级联归档展示子孙数量 `thread_descendant_counts`，发 `UiCommand::ArchiveThread`）；打开/关闭任何侧栏菜单或模态时同步更新 `store.overlays` 并 bump `signals.overlay_rev`（确保父壳条件 `q/a/b` 快捷键即时重算）；
   - 在 `install(cx)` 中：
     - 注册 `ShellFocusRegion::Sidebar` 的真实 F6 焦点消费者（卸载时失效）；
     - 注册 `NarrowSidebarOverlayPort`；
     - 注册 `register_intent_handler("sidebar-206", ...)` 响应 `DismissOverlay`、`OpenNewThreadMenu`、`OpenWorkspacePicker`；
     - 向 `cx.ports.palette_commands` 注册侧栏域快捷命令。
8. **单元测试（`features/sidebar/tests.rs`）**：
   - 覆盖 AC-1 4 级委派树构建与进度桶聚合、Needs You 置顶上限 3 与远端不确定主机提示、工作区根懒加载分页；
   - 覆盖 `SearchConsumer::Sidebar` 消费域隔离、`UiIntent::NewThread` 本地与远端目标构造；
   - 覆盖 **640/759 DIP 窄屏 `NarrowSidebarOverlayPort` 可达性**（会话、搜索、Peer 全可达且 Esc 关闭）；
   - 覆盖 `DraggedThreadRef` 4 类来源载荷构造及用替身落点验证“拖到空态/底坞、取消、切目标、重复引用不误写”；
   - 覆盖重命名/级联归档状态机、`overlay_rev` 联动与本域源码零 `< 15px` UI 字号静态检查。

## 提交与回报
- 运行 `rustfmt --edition 2024 --check` 覆盖 `crates/app-nsh/src/features/sidebar/**/*.rs` 确认 `exit=0`；
- 核对 `git status --short` 确认 100% 落在 `crates/app-nsh/src/features/sidebar/**` 内（严禁运行 cargo）；
- 提交干净 commit 至 `wo/206-feature-sidebar` 并回报精确 HEAD SHA 与改动摘要。

## Stage 1 终审交接补充约束（AUDIT_REPORT_R4 §4 / R7）
- 冻结基线已更新至 eat/nsh-migration @ 209552c55e367bcc871d5cdb8b0133e024a56af9（42 文件三口径 SHA256 以 .workorders/F-Stage1/FROZEN_BASELINE_SHA256.json 为准）。
- 严格使用 SearchConsumer::Sidebar、正数 page_size 与类型化选择意图（禁止走 DispatchCore 绕过恢复目标跟踪）；换词、关闭、重开走协调器，保留与 Palette 同词同页互不串台的回归测试。
- 已删除但未被剪掉的标签可能触发加载错误，按 R-205d R2 N-04 在权威删除或新快照后同步清理展示状态；严禁修改 42 份冻结父文件。
