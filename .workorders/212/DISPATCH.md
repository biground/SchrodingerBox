# 派工任务书：`212` — Wave 2B `/btw` 旁白与 Scratchpad 草稿纸 1:1 迁移（`features/auxiliary/**`）

- **冻结基线与分支**：切自 `feat/nsh-migration @ 209552c55e367bcc871d5cdb8b0133e024a56af9`（独立 worktree 分支 `wo/212-feature-auxiliary`）。
- **独占可写白名单**：**仅限** `crates/app-nsh/src/features/auxiliary/**`（子模块如 `btw.rs`, `scratchpad.rs`, `tests.rs` 均放该目录下）。**严禁**修改 42 份冻结父文件、`features/mod.rs`、`features/workspace/**`、`features/composer/**`、`shell/**`、`store/**`、`bridge/**`、`contracts/**`、`third_party/**`、`Cargo.toml`、`Cargo.lock`！
- **绝对红线**：
  1. **严禁运行任何 `cargo` / `rustc` 命令**（由主监督 S 统一串行编译测试）；允许 `rustfmt --edition 2024 --check` 与 `git` 命令；严禁调用交互提问工具。
  2. **15px 最小字号铁律**：UI 正文、标题与按钮 `>= px(15.)`，行内代码 `>= px(13.)`。
  3. **BTW 归属隔离与原目标回插（R2 §四 必验）**：
     - 完整实现 `AuxSlotPort`（`render_btw_panel`、`render_scratchpad_panel`）供 `211` 消费；
     - `/btw` 旁白请求按 `request_id` 与所属会话 `(host_id, thread_id)` 严格核对回包（跨会话迟到回包不污染当前面板）；
     - 「回插到主输入框」必须使用**原发起目标会话**的显式 `DraftTarget` 派发 `UiIntent::MutateDraft`（切走后绝不误写到新切换的无关会话！）；
     - 监听 `UiIntent::TriggerSelectionAction(SendToBtw)` 与相关 `CoreEvent`（经 `install(cx)` 注册 `register_intent_handler("aux-212", ...)` / `register_event_observer("aux-212", ...)`）。
  4. **Scratchpad 独立持久化与冲突处理**：
     - 实现草稿纸新建/切换/重命名/删除/实时编辑与防抖落盘保存；
     - 支持磁盘外部改动冲突检测与「保留本地 / 重新加载磁盘」显式解决路径；支持一键引用/发送到当前会话草稿（显式目标 `MutateDraft`）。
- **1:1 对照参考基线**：
  - `crates/app/src/right_panel/btw.rs`（1,625 LOC）
  - `crates/app/src/right_panel/scratchpad.rs`（1,500 LOC）
  - `crates/app/src/layout/scratchpad.rs`（603 LOC）
- **单元测试（`features/auxiliary/tests.rs`）**：覆盖 BTW 按 `request_id` 与所属会话核对（迟到/错会话回包丢弃）、切走后回插仅写原目标绝不写新会话、Scratchpad 独立保存/防抖/外部修改冲突检测与双选项解决、以及本域零 `< 15px` UI 字号静态检查。

## 提交与回报
- 运行 `rustfmt --edition 2024 --check` 覆盖 `crates/app-nsh/src/features/auxiliary/**/*.rs` 确认 `exit=0`；
- 核对 `git status --short` 100% 落在 `crates/app-nsh/src/features/auxiliary/**`，提交干净 commit 至 `wo/212-feature-auxiliary` 并回报精确 HEAD SHA。

