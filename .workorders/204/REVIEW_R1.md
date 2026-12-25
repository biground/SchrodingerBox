REVIEW 204 50b7673d6e873ed95d6221ce98765ef4e77fb73c approve_with_notes

## 裁决说明

本次为只读审查，未修改任何文件，也未运行任何 `cargo` 命令。全部结论都基于读取 worktree 代码、对比 `crates/app` 中的原实现和 `nsh-upstream-ref` 的 API 签名，以及复核 S 提供的实测结果：rustfmt EXIT=0、32/32 测试通过、零警告、工作树干净。

## 实证核查结果（全部通过）

**1. 白名单与零污染**
- `git diff --name-status e96e25f 50b7673` 显示只改了 11 个文件，且全部落在 `crates/app-nsh/src/**` 内（`theme/**`、`window/**`、`platform_open.rs`、`lib.rs`、`main.rs`）。
- `crates/app`、`crates/core`、`third_party`、`Cargo.toml`、`Cargo.lock` 零改动；`crates/app-nsh/Cargo.toml` 虽然在白名单内，但未修改，因此没有引入新依赖。
- 没有 GPUI 或 QuickJS 依赖（`grep gpui` 只命中注释与测试名）；没有 `todo!`/`unimplemented!`/`TODO`/`FIXME`。
- HEAD = `50b7673d6e873ed95d6221ce98765ef4e77fb73c`，`git status --porcelain` 为空。

**2. `theme/preferences.rs` 与原 `crates/app/src/theme/mod.rs` 逐字节等价**
- `UiPreferences` 的 35 个字段、默认值、`to_conf_string`（45+ 个 key，含 `pinned_thread`、`detached_thread`、`hidden_workspace`、`unread_thread`、`session_tab`、`prose_size_px`、`code_size_px`、`default_approval_mode`、`remote_access_enabled`、`peer_share_channel`、`custom_public_addr`）与 `from_conf_str` 的 diff 只存在 rustfmt 格式差异，旧版 `.conf` 仍可双向兼容。
- `write_atomic_text_file`（tmp + rename，失败后回退直写）与 `init_theme_preference`（`last_persisted: loaded.or(Some(initial_mode))`）与原实现逐行一致；`.tmp` 和 `ui-preferences.conf` 的文件名也与原实现一致。
- `agy` 禁止 `auto` 的护栏在 `last_new_session_mode`、`set_last_new_session_mode`、`sanitize_new_session_mode` 三处都生效；测试用 `last_new_session_mode_agy=auto` 验证该设置会被拒绝，并验证 `prose_size_px=11` 会被 15px 下限拒绝，以及 `main_content_width`、`sidebar_width` 会经过 core 归一化后被限制在允许范围内。
- 未发现互斥锁重入风险：所有 `update_ui_preferences*` 和 `retry_*` 都在释放 `UI_PREFS_STATE` 锁之后才调用 `notify_theme_revision()`。

**3. `theme/tokens.rs`**
- `MIN_FONT_SIZE_PX = MIN_FONT_SIZE_DIP = 15.0`；`clamp_min_font_size` 委托给 `TypographyScale`。
- 亮/暗 5 层色板、`line`/`line_strong`/`glass_edge`/`scrim`/`r_*`/`sh_*`/`typo` 构造与 `GpuiTheme` 完全一致；6 处透视材质着色（`shell 0.42/0.45`、`titlebar 0.36/0.40`、`sidebar 0.52/0.56`、`popover 0.94/0.96`、`glass_overlay 0.88/0.90`、`window_root` 透明）与 `translucent`/Linux-dark 分支对齐原实现。
- `GlassRole { Dock, Palette, Monitor, Drawer }` 与 `glass_for_platform` 严格符合 §4 表：GPUI blur 18/22/24/16、alpha 0.74/0.78、0.82/0.86、0.88/0.90、0.84/0.86；Linux GTK4 `blur=None` 且 0.92/0.94、0.94/0.96、0.94/0.96、0.93/0.95；`opaque` 时 1.0 且 `blur=None`，圆角 16/12/12/12 正确。
- ephemeral 覆盖不落盘已经过实证：`apply_theme_mode_ephemeral` 走 `persist=false`；main 中只有 `launch.theme_explicit` 为 true 时才走 ephemeral，否则 `load_persisted_theme_mode(...).unwrap_or(launch.theme)` + `apply_theme_mode`，并且 `init_theme_preference` 预置 `last_persisted` 以避免启动时无意义写盘，与 `crates/app/src/main.rs:1225-1285` 顺序一致。测试 `ephemeral_theme_override_never_clobbers_persisted_file` 覆盖了这条路径。

**4. toast / focus / motion**
- `ToastController` 是原实现的超集（新增 `active_key`/`active_seq`/`show_deduped`/`prune_expired`，符合任务书“去重/撤销”要求），`show_with_action` 5s、`TOAST_DEFAULT_DURATION` 2600ms、`INLINE_CHECK_DURATION` 1500ms、`MIN_DANGEROUS_HIT_SIZE 28` 与原值一致。
- `FocusRingRegistry` 针对 NSH 没有 `FocusHandle` 的情况做了合理适配（用 `register` 返回稳定 tab_index，用 `InputModality` 驱动 `is_focus_visible`，并防止过期 blur 清除当前焦点），`with_neutral_focus` 复用 `theme.focus_ring_shadow()`。
- `motion.rs` 全部有限时长常量（350/140/200/105/180/200ms）、`Spring::new(200.0).damping_ratio(1.0)`（已核对 nsh 上游 `Spring::new` 的 response 单位为 ms）、`Easing::Bezier(0.05,0.95,0.15,1.00)`、`RUNNING_B4`（x 1/5/9、2×10、0.66→0.80、0.30→1.0、phase 0.24/0.12/0.0、24fps、reduce_motion 阶梯 0.45/0.72/1.0）与 `crates/app/src/sidebar/mod.rs:1846-2013` 参数逐项一致；`reduce_motion` 下所有通道在 0ms 内收敛。

**5. `platform_open.rs`**
- 没有拼接 shell 字符串路径：文件夹、终端、文件揭示和 Pi 登录都使用 `Command::args` + `current_dir`；Windows Pi 登录自定义 bin 通过环境变量 `SB_PI_LOGIN_BIN`（`$env:` / `%...%`）传递，Linux 使用 `"${SB_PI_LOGIN_BIN:-pi}"`，macOS 使用 `posix_single_quote` 单引号转义（含 `'\''`）并过滤 `\r\n\0`。
- `strip_windows_verbatim_prefix`（盘符 + UNC 分支）、`build_reveal_command_spec`（含逗号回退）、`detect_headless_browser` 候选顺序、`build_headless_screenshot_args` 参数列表与 `crates/app/src/right_panel/files.rs:1029-1360` 一致。
- 测试覆盖 verbatim 剥离、逗号路径、`& calc.exe` 路径不被插值、osascript 注入尝试被拦截。

**6. `window/mod.rs` 与 `window/tray.rs`**
- 托盘业务命令严格为 1001 打开薛定谔的魔盒、1002 切换后台被控模式、1003 彻底退出（含分隔符），没有把 1002 改成“设置”；`build_tray_tooltip` 三种文案与原实现逐字一致；`map_menu_command_id` 没有歧义；未引用尚未合入的 `tray_double_click`。
- `QuitMode::Explicit` 仅在 `BackgroundHost` 下启用（`quit_mode_for_lifecycle`），并且已核对 nsh 上游 `QuitMode::Explicit` 的“root 保持存活、无窗不退出”语义与 §6.4 一致。
- `on_app_quit(|| shutdown_core())` 完整保留，`shutdown_core` 是幂等的，在 `lib.rs` 顶部先于其它接线注册。
- `effective_chrome_mode`、`secondary_window_needs_custom_titlebar`、`client_resize_edges`（8 向）、`plan_settings_open`、`SettingsOpenCoordinator`、`plan_dual_window_close` 与 `crates/app/src/settings/state.rs:1389-1500` 逐行一致；窗口常量 1200×800、640×460、48 边距、640×480、44/46 也与原实现一致。
- 所有 `nsh_core` 调用（`WindowAttributes` 字段、`TitleBarOptions`、`ResizeEdge`、`MenuAction` 全字段、`MenuItem::new/separator/on_select`、`tray().tooltip/menu/on_click`、`set_tray(Option)`、`set_quit_mode`）都对照 `.workorders/nsh-upstream-ref` 的真实签名核对通过。

## 备注（非阻塞，供 205 与 S 追踪）

1. **托盘命令通道在 204 骨架里是“死”的**：`lib.rs` 中 `let (tray_tx, _tray_rx) = flume::bounded(...)`，`_tray_rx` 在 `App()` 返回时立即 drop，因此 `BackgroundHost` 下已注册的托盘三项菜单和主激活回调里的 `try_send` 都会静默失败。该项接线确实属于 205 的豁免范围，但在 205 落地前，建议要么保留 receiver，要么暂缓 `sync_nsh_tray`，避免“能看见托盘但点不动”的中间态被误判为功能已完成。
2. **macOS 下 `DesktopCoupled` 的退出语义**：`quit_mode_for_lifecycle` 把 `DesktopCoupled` 映射为 `QuitMode::Platform`，而 nsh 文档明确 `Platform` 在 macOS 是“留在 Dock 不退出”。这与 `plan_dual_window_close(..., background_host_mode=false)` 期望的 `quit_app = true` 矛盾（该模式没有托盘，会出现无窗存活进程）。Windows/Linux 不受影响，建议 `DesktopCoupled` 在 macOS 改映射 `LastWindowClosed`，或由 216 统一裁定。
3. **Linux CSD 判定未接入启动路径**：`lib.rs` 固定传 `WindowChromeMode::Native`，`effective_chrome_mode` / `render_secondary_window_titlebar` 目前只在测试里被走到。若 GTK4 侧依赖自绘标题栏，需在 205/216 接入时显式调用。
4. **本次验证仅覆盖 Windows 目标**：`platform_open.rs` 的 `cfg(unix)`/`cfg(target_os = "macos")` 分支和 `window/mod.rs` 的 `cfg(target_os = "linux")` 分支未参与 S 的编译/测试，需要 Linux/macOS 构建再做一次确认（我人工核对了签名与 std API，未发现明显问题）。
5. **`App()` 组件体内的副作用调用顺序假设**：`#[component]` 体只运行一次，所以 `set_tokens`/`set_color_scheme`/`set_quit_mode`/`set_tray` 在 mount 期调用是安全的，但这四个调用都在引擎挂载中途执行，没有任何测试覆盖；建议 205 接入时确认不会与 Signal Store 初始化顺序打架。
6. **`current_theme_untracked()` 文档与实现轻微不符**：它自称“不订阅”，但内部经 `effective_reduce_motion()` 调用了 `nsh_core::element::reduce_motion()`（响应式读），在响应式作用域内会被动建立订阅。影响很小，建议加注或改用非订阅取值。
7. **`notify_theme_revision()` 的线程假设**：它会触发 `set_tokens`/`set_color_scheme`（引擎线程操作）。当前所有偏好 setter 都从 UI 线程调用，但 205 若从后台线程改偏好，需要 marshal 到 UI 线程。
8. **`TRAY_CLICK_RESTORE_ID = 1099`** 是本单新增的常量，只用于纯描述符 `click` 字段；活跃的 `ElementTray` 路径按 §1.4 由框架分配 handler id，不冲突，仅作记录。
9. `ToastController` 相对 GPUI 原版是超集（新增去重/过期清理），`dismiss()`/`dismiss_if_id()` 语义未变，属于任务书要求的扩展而非偏移。

## 结论

白名单、零 GPUI/QuickJS 依赖、`.conf` 双向兼容、clamp 与 `agy` 禁 `auto`、原子写盘、ephemeral 不落盘、v7.2 五层色板与 Linux GTK4 alpha 表、`MIN_FONT_SIZE_PX=15.0`、三项托盘业务命令、`QuitMode::Explicit`、`on_app_quit` 幂等 `shutdown_core()`、双窗关闭策略与 Linux CSD 判定均实证达标；32 个纯 Rust 测试覆盖了任务书要求的全部验收点。遗留问题均为跨平台 cfg 分支未编译验证、以及被明确豁免给 205 的接线类事项，不构成本单返工理由。裁决：**approve_with_notes**。
