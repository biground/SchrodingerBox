# 派工任务书：`213` — Wave 2B `Ctrl+K` 五域命令面板与本地会话导入 1:1 迁移（`features/commands/**`）

- **冻结基线与分支**：切自 `feat/nsh-migration @ 209552c55e367bcc871d5cdb8b0133e024a56af9`（独立 worktree 分支 `wo/213-feature-commands`）。
- **独占可写白名单**：**仅限** `crates/app-nsh/src/features/commands/**`（子模块如 `palette.rs`, `import_modal.rs`, `tests.rs` 均放该目录下）。**严禁**修改 42 份冻结父文件、`features/mod.rs`、`shell/**`、`store/**`、`bridge/**`、`contracts/**`、`third_party/**`、`Cargo.toml`、`Cargo.lock`！
- **绝对红线**：
  1. **严禁运行任何 `cargo` / `rustc` 命令**（由主监督 S 统一串行编译测试）；允许 `rustfmt --edition 2024 --check` 与 `git` 命令；严禁调用交互提问工具。
  2. **15px 最小字号铁律**：搜索框、候选项、分类标题、快捷键提示与导入列表一律 `>= px(15.)`（路径/ID 代码片段 `>= px(13.)`）。
  3. **消费域隔离与复用父壳快捷键（R2 §四 必验）**：
     - 命令面板搜索严格使用 `UiIntent::SearchThreads { consumer: SearchConsumer::Palette, ... }`（绝不与 `SearchConsumer::Sidebar` 冲突！），关闭、换词、重开自动作废旧代；
     - **严禁**重复注册根快捷键 `Ctrl+K` / `Esc`——复用父壳既有 `OpenPalette` / `ClosePalette` / `OpenImportModal` / `CloseImportModal` 与 `Esc` 层级顺序；
     - 保持“同级 scrim 遮罩 + 居中前景卡片”双兄弟节点结构（点击卡片内部绝不冒泡关闭弹层）；开关弹层同步更新 `store.overlays` 并 bump `signals.overlay_rev`。
- **1:1 对照参考基线**：
  - `crates/app/src/layout/palette.rs`（1,234 LOC：五域命令面板——会话跳转、全局快捷动作、工作区切换、设置分段直达、已注册 `PaletteCommandRegistry` 域命令；模糊匹配高亮、键盘 Up/Down/Enter/Esc 导航、分页加载）
  - `crates/app/src/layout/import_sessions.rs`（1,577 LOC：本地历史会话扫描与导入弹窗——来源 Harness 筛选、搜索过滤、多选/全选、导入进度与错误回执、重复导入去重保护）
- **单元测试（`features/commands/tests.rs`）**：覆盖五域命令聚合与 `PaletteCommandRegistry` 消费、`SearchConsumer::Palette` 换词/关闭/重开旧代作废与 Sidebar 隔离、模糊匹配排序与键盘上下导航、导入弹窗筛选/多选/去重/状态转换、`overlay_rev` 联动与本域零 `< 15px` UI 字号静态检查。

## 提交与回报
- 运行 `rustfmt --edition 2024 --check` 覆盖 `crates/app-nsh/src/features/commands/**/*.rs` 确认 `exit=0`；
- 核对 `git status --short` 100% 落在 `crates/app-nsh/src/features/commands/**`，提交干净 commit 至 `wo/213-feature-commands` 并回报精确 HEAD SHA。

