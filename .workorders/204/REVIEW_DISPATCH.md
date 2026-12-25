# 独立代码审查任务书：`R-204`（工单 204）

## 审查对象与红线
- **工单编号**：`204`（Stage 1 大模块 #4：Theme v7.2、`UiPreferences` 45+ 字段持久化、`Toast`/`FocusRing`、Motion、统一 `platform_open`、Window/Tray 基建）
- **候选 HEAD SHA**：`50b7673d6e873ed95d6221ce98765ef4e77fb73c`
- **基准提交**：`e96e25fb10bb58456249210c78d93ae5516c30a9` (`feat/nsh-migration`)
- **Worktree 路径**：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench.worktrees\wo__204-theme-window-tray`
- **只读与禁编译红线**：严禁修改任何文件；严禁运行 `cargo build/check/test`（主监督 S 已以 `CARGO_BUILD_JOBS=2` 实测 `rustfmt --check --edition 2024` EXIT=0，`cargo test -p workbench-app-nsh` 32/32 passed，零警告，工作树干净）。

## 重点实证核查项
1. **白名单与零污染**：仅改动 `crates/app-nsh/src/**`（`theme/**`、`window/**`、`platform_open.rs`、`lib.rs`、`main.rs`），未误改 `crates/app`、`crates/core`、`third_party`、`Cargo.toml`。
2. **与 `200/DECISION-MEMO.md`（§1.4、§4、§6.4）及 `crates/app` 原契约对齐**：
   - `theme/preferences.rs`：`UiPreferences` `.conf` 双向兼容、范围 clamp、`agy` 禁 `auto` 护栏、原子写盘；
   - `theme/tokens.rs`：v7.2 亮/暗 5 层色板、`MIN_FONT_SIZE_PX = 15.0`、ephemeral `--theme` 覆盖不落盘、`GlassRole { Dock, Palette, Monitor, Drawer }` 与 Linux GTK4 批准的 alpha 替代表；
   - `theme/toast.rs`、`theme/focus.rs`、`theme/motion.rs`：去重/撤销、`FocusRingRegistry`、`reduce_motion` 0ms 收敛、B4 运行条；
   - `platform_open.rs`：防 shell 注入（不拼接路径）、Windows verbatim 剥离、Pi 登录终端、无头浏览器探测；
   - `window/mod.rs` & `window/tray.rs`：严格三项托盘业务命令（1001 打开工作台、1002 切换后台模式、1003 彻底退出）、`QuitMode::Explicit`（BackgroundHost）、保留 `on_app_quit` 幂等 `shutdown_core()`、Linux CSD 判定与双窗关闭策略。

## 期外豁免与规模边界
- 托盘回调实接线到 `UiStore`、双可见窗（`workbench` + `settings`）完整声明与 60 tok/s Signal Store 归属工单 `205`；
- Windows 私有 `tray_double_click: true` 选项由工单 `202` 在 `nsh-platform-windows` 落地，集成接线归属 `205`（本单不能提前引用尚未合入的 `tray_double_click` 字段）。

## 三级机读裁决格式（强制）
最终回复**第一行**必须严格为以下三者之一：
- `REVIEW 204 50b7673d6e873ed95d6221ce98765ef4e77fb73c approve`
- `REVIEW 204 50b7673d6e873ed95d6221ce98765ef4e77fb73c approve_with_notes`
- `REVIEW 204 50b7673d6e873ed95d6221ce98765ef4e77fb73c request_changes`
