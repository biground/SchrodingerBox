# 派工任务书：`214` — Wave 2C 独立设置窗口主壳与 5 核心设置页 1:1 迁移（`features/settings_shell/**`）

- **冻结基线与分支**：切自 `feat/nsh-migration @ 209552c55e367bcc871d5cdb8b0133e024a56af9`（独立 worktree 分支 `wo/214-feature-settings-shell`）。
- **独占可写白名单**：**仅限** `crates/app-nsh/src/features/settings_shell/**`（子模块如 `shell.rs`, `appearance.rs`, `engines.rs`, `workspaces.rs`, `archived.rs`, `background.rs`, `updater.rs`, `tests.rs` 均放该目录下）。**严禁**修改 42 份冻结父文件、`features/mod.rs`、`features/settings_extra/**`、`shell/**`、`store/**`、`bridge/**`、`contracts/**`、`third_party/**`、`Cargo.toml`、`Cargo.lock`！
- **绝对红线**：
  1. **严禁运行任何 `cargo` / `rustc` 命令**（由主监督 S 统一串行编译测试）；允许 `rustfmt --edition 2024 --check` 与 `git` 命令；严禁调用交互提问工具。
  2. **15px 最小字号铁律**：所有导航项、表单标签、说明、开关、按钮一律 `>= px(15.)`（路径/代码等宽文本 `>= px(13.)`）。
  3. **独立 Settings 窗口范围与按字段补丁（R2 §四 必验）**：
     - 严格使用 `WindowScope::Settings` 与实际设置窗状态；3 分组 / 8 分段导航中，Peers / Usage / Monitor 严格委托 `cx.ports.settings_extra.render_extra_section(&cx, extra)`；
     - **严禁调用旧整份覆盖偏好入口**——所有偏好变更一律按字段派发 `UiIntent::UpdatePreferencePatch(UiPreferencePatch::...)`，主题切换一律走 `UiIntent::SetThemeMode`；
     - 在 `install(cx)` 中向 `cx.ports.settings_close_interceptors` 注册关闭拦截器（`Esc` / `mod+w` 先收起设置窗内子弹层/确认未保存脏表单/清理设置窗 Toast，再允许关窗）；
     - 版本号统一读取 `SB_APP_VERSION`（绝不硬编码旧版本号！）。
- **1:1 对照参考基线**：
  - `crates/app/src/settings/{mod,state,updater}.rs`
  - `crates/app/src/settings/pages/{mod,appearance,engines,workspaces,archived,background}.rs`
  - 覆盖：外观（深/浅/跟随系统、字号 15px 下限、密度、透明度/降噪动效、幽默过程文案开关、Prompt 预测开关）、引擎（各 Harness 默认模型、默认思考档位、默认执行/权限模式、提示词模板与 `208` 通过 `SlashTemplatesUpdated` 双向同步）、工作区（列表/排序/隐藏/移除/默认工作区/Worktree 策略）、已归档（搜索/恢复/永久删除二次确认）、后台与更新（开机/后台保活/托盘关闭行为/自动更新检查与下载安装状态机）。
- **单元测试（`features/settings_shell/tests.rs`）**：覆盖 3 分组 8 分段导航与 `settings_extra` 委托、全部偏好修改严格走 `UiPreferencePatch`/`SetThemeMode`（绝不整份覆盖）、`settings_close_interceptors` 在有子弹层/脏表单时拦截 `Esc`/`mod+w` 并清空后放行、版本取 `SB_APP_VERSION`、归档恢复与删除确认状态机、以及本域零 `< 15px` UI 字号静态检查。

## 提交与回报
- 运行 `rustfmt --edition 2024 --check` 覆盖 `crates/app-nsh/src/features/settings_shell/**/*.rs` 确认 `exit=0`；
- 核对 `git status --short` 100% 落在 `crates/app-nsh/src/features/settings_shell/**`，提交干净 commit 至 `wo/214-feature-settings-shell` 并回报精确 HEAD SHA。

