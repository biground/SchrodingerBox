# 独立代码审查任务书：`R-201`（工单 201）

## 审查对象与红线
- **工单编号**：`201`（Stage 1 大模块 #1：`third_party/nsh` 受控补丁脚手架与 `crates/app-nsh` 纯 Rust 启动壳）
- **候选 HEAD SHA**：`9f8c9a80e7571530fb0677dbd25c4eb66a6b2f70`
- **基准提交**：`45f594ac96f737bbb965667ce470257e9b14620e` (`feat/nsh-migration`)
- **Worktree 路径**：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench.worktrees\wo__201-nsh-scaffold`
- **只读与禁编译红线**：严禁修改任何文件；严禁运行 `cargo build/check/test`（主监督 S 已以 `CARGO_BUILD_JOBS=2` 实测 `cargo check -p workbench-app-nsh --tests`、`cargo test -p workbench-app-nsh` 9/9 passed、`cargo check -p workbench-core` 全绿，且 `cargo tree -p workbench-app-nsh` 零 `gpui` / 零 `quickjs` / 零 `nsh-js`）。

## 重点实证核查项
1. **白名单与零污染**：确认仅改动 `Cargo.toml`、`Cargo.lock`、`third_party/nsh/**`、`crates/app-nsh/**`，未误改 `crates/app/**`、`crates/core/**`、`third_party/gpui-pre/**`。
2. **`third_party/nsh/` 与 `[patch]` 规范性**：检查 `Cargo.toml`、`third_party/nsh/nsh-base/Cargo.toml`、`third_party/nsh/nsh-platform-windows/Cargo.toml` 是否零悬空 `workspace = true`、零 QuickJS (`js` feature) 传递、零失效相对路径。
3. **`crates/app-nsh/src/{config,runtime,lib,main}.rs` 契约保真度**：对照 `crates/app/src/main.rs` 与 `crates/app/src/window/mod.rs`，核查 `AutomationConfig`、`LaunchConfig`、`WindowBackdrop`、`default_sqlite_db_path`、`macos_data_dir`、`shortcut_label`、`is_fullscreen_shortcut`、`CoreRuntime` 启动/关闭、父进程看门狗及单测质量。

## 期外豁免与规模边界
- `third_party/nsh/nsh-base` 与 `third_party/nsh/nsh-platform-windows` 的源码为上游 `ab16019` 原样受控复制（功能补丁归属工单 `202` / `203`，不在本单审查业务改动范围，仅查其 `Cargo.toml` 规范与合法接入）。
- 完整主题令牌、`UiPreferences` 持久化、托盘与双窗管理归属 `204`；核心事件 Signal 桥接与三栏主布局归属 `205`，本单 `App()` 仅需是可运行的真实 NSH 窗口启动壳。

## 三级机读裁决格式（强制）
最终回复**第一行**必须严格为以下三者之一：
- `REVIEW 201 9f8c9a80e7571530fb0677dbd25c4eb66a6b2f70 approve`
- `REVIEW 201 9f8c9a80e7571530fb0677dbd25c4eb66a6b2f70 approve_with_notes`
- `REVIEW 201 9f8c9a80e7571530fb0677dbd25c4eb66a6b2f70 request_changes`

分级边界：仅存在前置独立条件数 ≤ 2 的 P0/P1 硬伤（功能缺失/契约错误/确定性崩溃/白名单越界/QuickJS或GPUI泄漏）才输出 `request_changes`；P2 改进提醒与期外衔接项统一输出 `approve_with_notes`。
