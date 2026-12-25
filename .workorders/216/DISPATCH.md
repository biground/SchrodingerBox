# 派工任务书：`216` — Wave 2C 跨平台适配、滚轮/拖动钩子与打包 CI 预适配（`features/platform/**` + 冻结 16 路径）

- **冻结基线与分支**：切自 `feat/nsh-migration @ 209552c55e367bcc871d5cdb8b0133e024a56af9`（独立 worktree 分支 `wo/216-feature-platform`）。
- **独占可写白名单（严格受限于 `third_party/nsh/README.md` 冻结清单，严禁越界触碰任何其他路径！）**：
  1. `crates/app-nsh/src/features/platform/**`
  2. 框架核心（7 文件）：`third_party/nsh/nsh-core/src/{input,props,ops,core/props,element/host,drag,core/drag}.rs`
  3. 平台输入（3 文件）：`third_party/nsh/nsh-platform-{windows,linux,macos}/src/input.rs`
  4. CI 工作流（2 文件）：`.github/workflows/{ci.yml,release.yml}`
  5. 打包与安装脚本（4 文件）：`scripts/{build-ubuntu.sh,package-macos.sh,package-windows.ps1,installer-windows.iss}`
  - **严禁**修改 42 份冻结父文件、`third_party/nsh/**/Cargo.toml`、绘制文件（若发现必须修改白名单外绘制文件，立刻停手回报主监督 S，绝不越界！）、`Cargo.toml`、`Cargo.lock`、`features/{sidebar,transcript,composer,cards,message_extras,workspace,auxiliary,commands,settings_shell,settings_extra}/**`。
- **绝对红线**：
  1. **严禁运行任何 `cargo` / `rustc` 命令**（编译与单测由主监督 S 统一串行执行）；允许 `rustfmt --edition 2024 --check` 与 `git` 命令；严禁调用交互提问工具。
  2. **精确平台行为约束（R2 §四 / §五 必验）**：
     - 在 `crates/app-nsh/src/features/platform/mod.rs` 的 `install(cx)` 中注册：
       - `crate::contracts::set_table_viewport_hook`：仅对目标 Markdown 表格消费横向滚动 / `Shift+Wheel` 单次换轴（无水平溢出时直接放行外层纵向滚动；有溢出滚动到边界时干净消费，不出现二次换轴！）；
       - `crate::contracts::set_thread_drag_slop_hook`：对会话拖拽源（`DraggedThreadRef`）施加精确 **6 DIP** 拖动启动阈值，其他控件保持框架默认阈值；
     - 跨平台输入原子插入（`Input::insert_text`）在 `nsh-core` 与 `nsh-platform-{windows,linux,macos}/src/input.rs` 对齐统一语义与单次撤销边界（确保 Linux GTK4 / macOS AppKit 与 Windows `202` 语义一致，且不破坏 Windows 既有 8/8 单测）；
     - macOS 快捷键（`Cmd` vs `Ctrl`）、Dock 重开与最后关窗行为适配，以及 Linux GTK4 Wayland/X11 材质回退与缩放在 `features/platform/**` 补齐平台辅助与单测；
     - CI / 打包脚本（`.github/workflows/{ci.yml,release.yml}`、`scripts/{build-ubuntu.sh,package-macos.sh,package-windows.ps1,installer-windows.iss}`）预适配 `sb-nsh` / NSH 依赖检查与构建目标（保留当前 `sb` 主二进制直至 `218` 正式切换，不破坏现有发布流水线！）。
- **1:1 对照参考基线**：`.workorders/200/DECISION-MEMO.md` §1/§4/§5.3、`.workorders/F-Stage1/AUDIT_REPORT_R2.md` §四/§五、`third_party/nsh/PATCHES_WINDOWS.md`、`third_party/nsh/README.md`。
- **单元测试（`features/platform/tests.rs`）**：覆盖表格 `Shift+Wheel` 单次换轴（无溢出放行 / 有溢出到边界消费）、会话拖拽 6 DIP 阈值与其他控件默认阈值隔离、macOS/Linux/Windows 平台键位与回退策略、以及 CI/脚本关键路径与语义静态校验。

## 提交与回报
- 运行 `rustfmt --edition 2024 --check` 覆盖所有改动 `.rs` 文件确认 `exit=0`；
- 核对 `git status --short` 100% 落在上述冻结白名单内（严禁提交任何 `Cargo.lock` 或 `target/`），提交干净 commit 至 `wo/216-feature-platform` 并回报精确 HEAD SHA。

