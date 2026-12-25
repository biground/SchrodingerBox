开始前必须先阅读 `C:\Users\cyt4b\.agents\skills\workorder\references\worker-discipline.md` 并严格遵守全部执行者宪法！

# 工单 204 | Stage 1 大模块 #4：Theme v7.2 令牌、`UiPreferences`、`Toast`/`FocusRing`、Motion、统一平台启动与窗口/托盘基建

## 绝对红线（必读）
1. **严禁自行运行 `cargo build` / `cargo check` / `cargo test` / `cargo metadata`**！由主监督 S 统一串行设置 `CARGO_BUILD_JOBS=2` 验证并回传结果。
2. **严格遵守白名单**：仅允许修改 `crates/app-nsh/src/theme/**`、`crates/app-nsh/src/window/**`、`crates/app-nsh/src/platform_open.rs`、`crates/app-nsh/src/lib.rs`、`crates/app-nsh/src/main.rs`、`crates/app-nsh/Cargo.toml`。**绝不改动 `crates/app/**`、`crates/core/**`、`third_party/**`**。
3. **绝对零 GPUI 依赖、零 QuickJS 依赖**。如果 `crates/app-nsh/Cargo.toml` 需要引用标准/已有 workspace 依赖（如 `serde`、`serde_json`、`windows` 等），优先复用根 `Cargo.toml` 既有依赖版本，不引入无关重依赖。

## 必须对照 1:1 复刻的参考源码
- `crates/app/src/theme/mod.rs`（v7.2 护眼暖哑光石膏亮色 + `medium` 石墨深色五层材质令牌、`FontConfig`、字号 15px 最小下限、`UiPreferences` 45+ 持久化 `.conf` schema 与 legacy 兼容/clamp、`ToastController` / `ToastItem` / `ToastTone`、`FocusRingRegistry`）
- `crates/app/src/theme/motion.rs`（全部有限时长动效原语、临界阻尼弹簧、B4 阶梯推进、`reduce_motion` 0ms 收敛、`ShellMotionSnapshot`）
- `crates/app/src/window/mod.rs`（`Backdrop::{Acrylic,Mica,Opaque}`、`effective_chrome_mode`、Linux Wayland/GNOME CSD 自绘标题栏与 8 向边角缩放计算、窗口控制区与拖拽逻辑、双窗布局/尺寸规划）
- `crates/app/src/window/tray.rs`（托盘菜单与动态 tooltip `build_tray_tooltip`、`TrayCommand` 通道模型、基于 NSH 原生 `nsh_core::desktop::Tray` 的托盘声明构建器）
- `crates/app/src/main.rs` + `crates/app/src/layout/navigation.rs:3803-3938` + `crates/app/src/layout/mod.rs:3907-3965` + `crates/app/src/right_panel/files.rs:914-1490`（收敛四散的平台终端/文件夹/文件揭示/Pi 登录终端/无头浏览器探测为单一 `platform_open.rs`）
- NSH 上游原生 API 参考：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\nsh-upstream-ref\crates\nsh-core\src\`（重点查 `color.rs`、`desktop.rs`、`element/desktop.rs`、`style.rs`）

## 具体交付任务（面向 Stage 2 全员冻结共享契约）

### 1. `crates/app-nsh/src/theme/`（按职责清晰拆分，避免单文件 5600 行巨石）
- `theme/mod.rs`：公开导出令牌、偏好、Toast、FocusRing、Motion。
- `theme/tokens.rs`：
  - 实现 `NshTheme`（1:1 复刻 `GpuiTheme` 全部语义色与五层材质层次：v7.2 护眼暖哑光石膏亮色 + `medium` 高级石墨深色、基于 `mica_enabled` / `WindowBackdrop` 的 6 处透视材质着色、`FontConfig` 正文/等宽/CJK 跨平台字体栈、密度档位与 150-240/130-220 排版比例、`MIN_FONT_SIZE_PX = 15.0` 硬下限 helper，映射至 `nsh_core::Color` / `Hsla`）。
  - 提供全局/信号驱动的 `current_theme_mode()`、`apply_theme_mode()`、`apply_theme_mode_ephemeral()`（支持 `--theme` 覆盖不落盘）、`theme_preference_path_for_db()`、`load_persisted_theme_mode()`。
- `theme/preferences.rs`：
  - **冻结完整的 `UiPreferences` 45+ 持久化 `.conf` schema**（完整对照 `crates/app/src/theme/mod.rs:720-771` 及 `UiPreferencesState` 读/写/clamp/legacy 兼容，一个字段都不要漏！涵盖 `pinned_threads`、`detached_threads`、`hidden_workspaces`、`unread_threads`、`session_tabs`、`session_nav_mode`、`remote_access_enabled`、`peer_share_channel`、`custom_public_addr`、`humorous_process_copy`、`prompt_prediction_enabled`、`watchdog_*`、`default_approval_mode`、`new_session_model_policy`、`manual_default_models`、`last_used_models`、`default_thinking_levels`、`last_new_session_modes`、`main_content_width`、`sidebar_width`、`reduce_motion`、`density`、`body_font_scale`、`code_font_scale`、`auto_update_enabled`、`lifecycle_mode` 等全部字段），确保存取与原 GPUI `ui_preferences.conf` 双向兼容！
- `theme/toast.rs`：
  - 1:1 迁移 `ToastController`、`ToastItem`、`ToastTone`、`ToastAction`（含 `show_with_action` 撤销关闭标签、`active_key` / `active_seq` 去重防刷屏、自动超时清理）。
- `theme/focus.rs`：
  - 1:1 迁移 `FocusRingRegistry` 键盘焦点环状态追踪，便于 NSH 组件按需呈现无干扰键盘聚焦轮廓。
- `theme/motion.rs`：
  - 1:1 迁移 `crates/app/src/theme/motion.rs` 全部有限时长动效曲线（冷启动点火、按钮扫光、临界阻尼弹簧、popover 脉冲、回合起始扫光、peer 锁定反馈、B4 阶梯运行态进度与 `reduce_motion` 0ms 瞬时收敛）。

### 2. `crates/app-nsh/src/platform_open.rs`（收敛统一平台启动与探测模块）
- 统一整合原 GPUI 中分散在 6 处的平台进程启动/探测逻辑（全程防 shell 注入，绝不向 shell 拼接路径字符串）：
  - `open_workspace_folder(path)` & `open_workspace_terminal(path)`（Windows 优先 `wt.exe` 回退 `powershell.exe` / `cmd.exe` + `CREATE_NEW_CONSOLE`、macOS 探测 iTerm/Ghostty/Terminal + `osascript`、Linux `x-terminal-emulator` / `xdg-open`）
  - `open_file_in_os(path)` & `reveal_file_in_os(path)`（含 `strip_windows_verbatim_prefix` `\\?\` 剥离）
  - `launch_pi_login_terminal(pi_bin, cwd)`（各平台安全拉起交互登录终端）
  - `detect_headless_browser()` & `build_headless_screenshot_args(...)`（服务后续 `211` Library HTML 快照）

### 3. `crates/app-nsh/src/window/`（窗口材质、标题栏、双窗生命周期与 NSH 托盘）
- `window/mod.rs`：
  - `effective_chrome_mode`（含 Linux Wayland/GNOME CSD 强制自绘标题栏判定）、`secondary_window_needs_custom_titlebar`、主窗与独立设置窗初始尺寸/约束配置、双窗关闭与打开决策状态机（`DualWindowCloseTarget` / `SettingsOpenAction` / `plan_settings_open` / `plan_dual_window_close`，对应 `crates/app/src/settings/state.rs:1391-1500`）
  - 跨平台渲染管线标签 `render_pipeline_label()`（反映当前 NSH 原生渲染后端：Windows Direct2D/DWrite + Composition Backdrop / macOS AppKit / Linux GTK4）
  - 窗口标题栏与 8 向 CSD 缩放边组件辅助（在 NSH `window()` 中声明原生无边框/标题栏与 Windows/macOS/Linux 控制区）
- `window/tray.rs`：
  - 1:1 迁移 `TrayCommand`、`TRAY_COMMAND_CHANNEL_CAPACITY`、`build_tray_tooltip(lifecycle_mode, hidden_to_tray)` 与 3 项标准托盘菜单（显示/隐藏主窗、打开设置、退出薛定谔的魔盒），并提供直接生成 NSH 原生 `nsh_core::desktop::Tray` 描述符的纯函数（与 NSH `window().tray(...)` 无缝对接，避免重复写裸 Win32 隐藏消息循环，同时保留全部菜单 ID、状态同步与双击还原语义）。

### 4. `crates/app-nsh/src/lib.rs` & `main.rs` 轻量接线
- 导出 `pub mod platform_open; pub mod theme; pub mod window;`。
- 在启动流程中加载持久化主题偏好（`--theme` 显式传参时走 `apply_theme_mode_ephemeral` 不覆盖落盘）与 `UiPreferences`；将 `NshTheme` 与 `window::tray::build_nsh_tray(...)` 接入 `App()` 骨架窗口（等待 `205` 接管三栏主体）。

### 5. 充分的纯 Rust 单元测试
- 覆盖：`NshTheme` 亮/暗 5 层色板与 `MIN_FONT_SIZE_PX >= 15.0` 守护、`UiPreferences` 45+ 字段完整 `.conf` 序列化/反序列化/legacy 兼容/clamp、`ToastController` 去重与 action 撤销、`FocusRingRegistry`、`motion.rs` `reduce_motion` 瞬时收敛、`platform_open` 命令候选与 Windows verbatim 路径剥离、`window` chrome/CSD/双窗关闭策略与 `build_tray_tooltip`。

## 验收标准
1. 严格遵守白名单，零 GPUI 依赖、零 QuickJS 依赖。
2. `UiPreferences` 与原 GPUI `.conf` 格式 100% 兼容，字段零遗漏。
3. 所有 NSH API 调用（`nsh_core::Color`、`nsh_core::desktop::Tray`、`nsh_core::element::desktop::window` 等）均核对 `.workorders/nsh-upstream-ref` 真实签名，不凭空臆造 API。
4. 在当前 worktree (`wo/204-theme-window-tray`) 提交干净 commit（**严禁运行 cargo**），回报 `HEAD SHA`、改动清单与单测覆盖点。
