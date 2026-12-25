# 派工任务书：`210` — Wave 2B 表格横滚、灯箱、就地批注与 Prompt Anchor Rail 1:1 迁移（`features/message_extras/**`）

- **冻结基线与分支**：切自 `feat/nsh-migration @ 2f8c99258f61aafaed5d3193b1d591379b57ab2a`（独立 worktree 分支 `wo/210-feature-message-extras`）。
- **独占可写白名单**：**仅限** `crates/app-nsh/src/features/message_extras/**`（子模块如 `table_scroll.rs`, `lightbox.rs`, `annotations.rs`, `prompt_rail.rs`, `preflight.rs`, `tests.rs` 均放该目录下）。**严禁**修改 42 份冻结父文件、`features/mod.rs`、`features/transcript/**`、`features/composer/**`、`shell/**`、`store/**`、`bridge/**`、`contracts/**`、`third_party/**`、`Cargo.toml`、`Cargo.lock`！
- **绝对红线**：
  1. **严禁运行任何 `cargo` / `rustc` 命令**（编译与单测由主监督 S 统一串行执行）；允许 `rustfmt --edition 2024 --check` 与 `git` 命令；严禁调用交互提问工具。
  2. **15px 最小字号铁律**：UI 正文、标签、批注浮层与按钮一律 `>= px(15.)`，代码/行号 `>= px(13.)`。
  3. **零修改 `207` 共用同一 `TextViewAnnotations` 与坐标（R2 §四）**：
     - 完整实现 `MessageExtrasPort`（`render_message_extras`、`render_lightbox_overlay`）与 `RailSlotPort`（`render_prompt_rail`）；
     - 复用 `207` 通过 `MessageHostContext` 传入的**同一个** `nsh_base::TextViewAnnotations` 实例、真实 `RowKey`、`content_rev`、`table_viewport_wrap`、`open_lightbox`、`restore_focus`、`reveal_request_id`、`reveal_cancelled`，以及 `features::transcript::coords` 导出的坐标映射；使用 `nsh_base` `SourceMap` 对齐展示 Markdown 与纯文本 UTF-16 偏移。
  4. **独立消息批注发前复查槽 (`PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS`)**：
     - 在 `install(cx)` 中向 `CompositePreflightReviewPort` 注册 `PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS`（绝不覆盖 `211` 的 `PREFLIGHT_SLOT_DIFF_ANNOTATIONS`！）；
     - 复查消息批注：缺页返回 `PreflightReviewOutcome::NeedPage` 并触达加载，加载完成后通过 `notify_preflight_revalidate` 发射 `PreflightRevalidateNotice` 给 `208`；原文失配返回 `StaleLocked`（含 `stale_annotation_ids`），锚点损坏/归属不符返回 `Blocked`。
  5. **Prompt Anchor Rail 远端目标保真（R2 §四 必验）**：
     - `PromptRailHostContext` 远端会话跳转必须补齐真实 `host_id` / `shared_workspace_id` 走类型化跳转路径，严禁把远端线程误用本地同名 `host_id: None`；
     - 跳转先补页、展开折叠过程、挂载行并定位，同时尊重 `reveal_cancelled`；实现 Dock 波浪悬停动效（受 `reduce_motion` 控制，静止零重绘）。
  6. **表格横滚与图片灯箱解耦（`200` 定案 §4）**：
     - 表格横滚使用 `host.table_viewport_wrap` 保留 `TableScrollContext`（仅横向溢出时生效，不拦截垂直流滚动）；
     - 全窗灯箱支持图片缩放/拖拽/复位与表格放大查看，支持 `Shift+Wheel` 缩放与 `Esc` 关闭（同步更新 `store.overlays.lightbox_open` 与 `signals.overlay_rev`，关闭时调用 `restore_focus`）。
- **1:1 对照参考基线**：`crates/app/src/thread/{annotations,table,prompt_rail}.rs`、`.workorders/200/DECISION-MEMO.md` §2/§4/§5.4。
- **单元测试（`features/message_extras/tests.rs`）**：覆盖 `TextViewAnnotations` 多色高亮与 `SourceMap` 双向偏移映射、`PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS`（`Ready`/`NeedPage`/`StaleLocked`/`Blocked` + 续验通知）、灯箱开关与 `overlay_rev` 联动、Prompt Anchor Rail 本地/远端目标跳转与 Dock 悬停权重计算、本域零 `< 15px` UI 字号静态扫描。

## 提交与回报
- 运行 `rustfmt --edition 2024 --check` 覆盖 `crates/app-nsh/src/features/message_extras/**/*.rs` 确认 `exit=0`；
- 核对 `git status --short` 100% 落在 `crates/app-nsh/src/features/message_extras/**`，提交干净 commit 至 `wo/210-feature-message-extras` 并回报精确 HEAD SHA。

