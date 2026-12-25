# 派工任务书：`211` — Wave 2B 右侧 440 DIP 工作区全量 1:1 迁移（`features/workspace/**`）

- **冻结基线与分支**：切自 `feat/nsh-migration @ 209552c55e367bcc871d5cdb8b0133e024a56af9`（独立 worktree 分支 `wo/211-feature-workspace`）。
- **独占可写白名单**：**仅限** `crates/app-nsh/src/features/workspace/**`（子模块如 `shell.rs`, `review_pending.rs`, `review_diff.rs`, `files_library.rs`, `files_tree.rs`, `session_context.rs`, `session_background.rs`, `diff_preflight.rs`, `tests.rs` 均放该目录下）。**严禁**修改 42 份冻结父文件、`features/mod.rs`、`features/auxiliary/**`、`features/cards/**`、`shell/**`、`store/**`、`bridge/**`、`contracts/**`、`third_party/**`、`Cargo.toml`、`Cargo.lock`！
- **绝对红线**：
  1. **严禁运行任何 `cargo` / `rustc` 命令**（由主监督 S 统一串行编译测试）；允许 `rustfmt --edition 2024 --check` 与 `git` 命令；严禁调用交互提问工具。
  2. **15px 最小字号铁律**：UI 正文、标签、徽章与按钮 `>= px(15.)`，Diff/代码行 `>= px(13.)`。
  3. **单次挂载局部响应 + 端口复用（R2 §四）**：
     - `shell/layout.rs` 只调用 `features::workspace::mount(cx)` 一次，内部必须建细粒度 `dynamic`/`computed` 订阅 `signals.right_panel_route`、`signals.workspace_rev`、`signals.active_thread`、`signals.theme_mode`、`signals.transient_rev`，禁止订阅 per-token 行信号；
     - `RightPanelRoute::Session(SessionSubTab::Btw)` 委托 `cx.ports.aux.render_btw_panel(&cx)`，`RightPanelRoute::Scratchpad` 委托 `cx.ports.aux.render_scratchpad_panel(&cx)`；
     - 跨会话待审批/待问答卡片严格构造对应会话真实 `CardTargetContext` 委托 `cx.ports.cards.render_interaction_card`；
     - 历史分页拉取会话资源库数据时必须使用 `PageConsumer::LibraryInspector`（绝不与 `PageConsumer::Transcript` 抢槽！）。
  4. **独立 Diff 发前复查槽 (`PREFLIGHT_SLOT_DIFF_ANNOTATIONS`，页面关闭亦须可用，R2 §四 必验)**：
     - 在 `install(cx)` 中向 `CompositePreflightReviewPort` 注册 `PREFLIGHT_SLOT_DIFF_ANNOTATIONS`（绝不覆盖 `210` 的 `PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS`！）；
     - 即使右侧面板已关闭，Diff 批注发前复查仍可运行：核验 `root`、`path`、`group`、`old/new` 行号、`base` 与原行内容；异步核验时返回 `PreflightReviewOutcome::Loading { request_id }`，完成后维护请求版本（旧版本结果绝不解锁新草稿！）并发射 `PreflightRevalidateNotice` 给 `208`；失配返回 `StaleLocked`（携带全部失配 `stale_annotation_ids`）。
  5. **安装接线 (`install(cx)`)**：
     - 注册 `ShellFocusRegion::RightPanel` 真实 F6 焦点消费者（卸载失效）；
     - 注册 `PREFLIGHT_SLOT_DIFF_ANNOTATIONS`、`register_intent_handler("workspace-211", ...)`、`register_event_observer("workspace-211", ...)` 与 `palette_commands` 右栏命令。
- **1:1 对照参考基线**：
  - `crates/app/src/right_panel/mod.rs`（4,312 LOC：4 永久标签 Review/Files/Session/Scratchpad、跨会话 Pending Approvals、只读对照互换 Compare View、Session Context 与后台任务列表）
  - `crates/app/src/right_panel/files.rs`（7,955 LOC：Worktree Git Diff 分组与行级批注、大 Diff 折叠保护、会话资源库双列缩略图与 HTML 快照、本地/远端工作区文件树浏览与只读预览）
  - `crates/app/src/layout/files.rs`（725 LOC）
- **单元测试（`features/workspace/tests.rs`）**：覆盖 4 永久标签与子分段路由、`PageConsumer::LibraryInspector` 隔离、跨会话审批精确 `CardTargetContext` 构造、Worktree Diff 行批注解析与大 Diff 折叠、`PREFLIGHT_SLOT_DIFF_ANNOTATIONS` 在右栏关闭时的 `Ready`/`Loading`/`StaleLocked`/`Blocked` 与旧版本不解锁回归、远端文件树浏览投影、以及本域零 `< 15px` UI 字号静态检查。

## 提交与回报
- 运行 `rustfmt --edition 2024 --check` 覆盖 `crates/app-nsh/src/features/workspace/**/*.rs` 确认 `exit=0`；
- 核对 `git status --short` 100% 落在 `crates/app-nsh/src/features/workspace/**`，提交干净 commit 至 `wo/211-feature-workspace` 并回报精确 HEAD SHA。

