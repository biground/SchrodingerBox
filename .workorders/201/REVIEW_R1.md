REVIEW 201 9f8c9a80e7571530fb0677dbd25c4eb66a6b2f70 request_changes

## 结论

白名单、`third_party/nsh` 受控 vendor、`[patch]` 接入、零 GPUI/QuickJS 污染、CLI 与路径契约保真均通过核查；存在 **1 项 P1 阻断**：Windows（主目标平台）上 `CoreRuntime` 的关闭契约实际不可达，`shutdown_core()` 是死代码。修复前置条件 1 个，因此按分级边界输出 `request_changes`。

---

## P1（1 项，阻断）

**P1-1 `CoreRuntime` 优雅关闭在 Windows 上永不执行（契约错误 / 功能缺失）**

- `crates/app-nsh/src/main.rs:66` 在 `platform::run_app(...)` 返回后调用 `shutdown_core()`，期望 `run_app` 正常返回。
- 但 `third_party/nsh/nsh-platform-windows/src/app.rs:689` 的 `run_app` 在正常路径末尾 **无条件** `std::process::exit(...)`（`:728`），永不返回；仅 `unregistering` 与 UI 线程创建失败两个早退分支会返回。
- `std::process::exit` 不运行析构，因此 `crates/core/src/command/mod.rs:713` 的 `impl Drop for CoreHandle { shutdown_sync() }` 也不会触发。
- 结果：Windows 上默认 SQLite 持久化模式（`resolved_db_path() == Some(default_sqlite_db_path())`）退出时，`UiCommand::Shutdown` 分支（`crates/core/src/command/driver.rs:1492-1511`）整段不执行：
  - `flush_drafts()` 跳过（背压期 `stash_draft` 暂存的草稿丢失，窗口窄但确定存在）；
  - `stop_peer_server()` / `stop_relay_registration()` / `stop_mcp_bridge_server()` / `close_active_remote_thread_view()` 跳过（relay 注册靠 TTL 过期，控制管道服务端未主动 shutdown）；
  - `shutdown_codex()` / `shutdown_all_pi()` / `shutdown_all_agy()` 跳过（Windows 侧由 Job Object `KILL_ON_JOB_CLOSE` 兜底，Unix 侧不会，只是 Unix 的 `run_app` 正常返回，故不受影响）；
  - `CoreEvent::ShutdownComplete` 不发出，SQLite 未做干净收尾。
- 对照 `crates/app`：`cx.on_app_quit(|cx| shutdown_host_resources(cx))` → `core.shutdown_sync()` 是真正执行的路径，本单未承接这一半契约（REVIEW_DISPATCH 第 3 项明确要求核查“CoreRuntime 启动/关闭”）。
- 修复方向（1 步）：NSH 已有等价钩子 `nsh_core::element::desktop::on_app_quit`（`crates/nsh-core/src/element/desktop.rs:1271`，引擎停止时运行监听器，上限 `QUIT_TIMEOUT=200ms`）。在 `App()` 挂载处注册 `on_app_quit(|| { shutdown_core(); async {} })`（或让 `main.rs` 不再依赖 `run_app` 返回值，并把 `main.rs:66` 的调用迁移过去）。注意 `shutdown_sync` 内含 2s `send_timeout` 与 `join`，如需严守 200ms 预算可先 `request_shutdown()` 再在钩子内同步收尾。

---

## 已核查通过（无问题）

1. **白名单零越界**：`git diff --name-only 45f594a 9f8c9a8` 全量仅 `Cargo.toml`、`Cargo.lock`、`crates/app-nsh/**`、`third_party/nsh/**`；`crates/app`、`crates/core`、`third_party/gpui-pre` 命中 0 条；工作区 `git status` 干净。
2. **vendor 规范性**：与本地镜像 `~/.cargo/git/checkouts/nsh-9218b667fc8c8325/ab16019/crates/` 逐目录 `diff -rq` —— `nsh-base/src`、`nsh-base/tests`、`nsh-platform-windows/**` **源码字节一致**，唯一差异是两份 `Cargo.toml`（受控 manifest 适配，与 README 声明一致）。
3. **manifest 展开**：两份 `Cargo.toml` 无残留 `workspace = true`、无 `path = "../..."`；`[lints.rust]`、`windows`/`image`/`chrono`/`syntect`/`two-face`/`skrifa` 等版本与 feature 与上游根 `Cargo.toml` `[workspace.dependencies]` 逐项对齐；`nsh-engine`/`nsh-testing`/`nsh-dev`/`nsh-gpu`/`nsh-core` 均锁定 `rev = ab16019...`；`nsh-base` dev-deps 相对路径已改 git；唯一有意偏差（`syntect` 去 `regex-onig` 保 `regex-fancy`）已在 README 说明。
4. **`[patch]` 生效**：`Cargo.lock` 中 `nsh-base`、`nsh-platform-windows` 无 `source` 字段（走本地 path），`nsh-core`/`nsh-engine` 等带 `git+https://github.com/longbridge/nsh.git?rev=ab16019...`，符合预期。
5. **零 QuickJS / 零 GPUI**：`Cargo.lock` 全文无 `quickjs`、`rquickjs`、`quickjs-jit`、`nsh-js`、`onig`；`nsh-engine` 依赖列表无 JS 相关项；`workbench-app-nsh` 依赖仅 `flume`、`nsh-base`、`nsh-core`、三个 `nsh-platform-*`、`workbench-core`；`workbench-core` 依赖清单无 `gpui*`。
6. **lock 无回归**：按 `(name, version)` 集合比对基线 → HEAD，**0 个包被移除**，变化全部是新增 nsh 及其传递依赖、以及 `resup 0.48/0.49`、`ropey 1.6/2.0-beta`、`taffy 0.16/0.17`、`foldhash` 等双版本共存，GPUI 侧依赖未被改动。
7. **契约保真**（对照 `crates/app/src/main.rs` 与 `window/mod.rs`）：
   - `AutomationConfig`：字段、`Default`、`parse_args` 全部 flag（含 clamp 区间）、`resolved_db_path` 分支逻辑**逐行等价**；
   - `LaunchConfig`：默认值、`--theme/--width/--height/--native-titlebar/--custom-titlebar/--tab/--sidebar-collapsed/--right-collapsed/--right-open/--lifecycle-mode/--watch-parent-pid`、`WORKBENCH_NATIVE_TITLEBAR` 解析**逐行等价**（仅新增 `backdrop` 字段）；
   - `select_backdrop`/`backdrop_from_env`、`default_sqlite_db_path`、`macos_data_dir`、`shortcut_label`、`local_host_label` 与 `crates/app` 一致；`is_fullscreen_shortcut` 正确映射到 `nsh_core::keymap::Modifiers{ctrl,cmd}` 并额外排除 `alt_graph`（合理补充）；
   - 看门狗：`DesktopCoupled` + `--watch-parent-pid` / `arm_parent_exit_watchdog_from_env(1)`，且调用时机与 app 一致（在 stress 生成之前）；
   - 启动：`CoreRuntimeConfig::default().with_codex_auto/with_pi_auto/with_agy_auto` + `primary_subscription = false`，`CoreRuntime::spawn_file`，句柄注入全局 `BOOTSTRAP` 与一次性 `INITIAL_CORE_HANDOFF`（预留 205），与工单 DISPATCH 第 3 节一致；
   - NSH API 用法正确：`Root::of::<App>()`（`Props: Default` 满足）、`AppSource::Rust`、`AppOptions{title,app_id,size,appearance}`、`app_window().id().title().default_size().content()` 与上游 `examples/gallery-rs/native` 用法一致；未调 `set_ui_sets` 时平台默认回退到 `nsh_base` core registry，可正常运行；三平台 `nsh-platform-{windows,linux,macos}` 导出符号一致。
8. **单测**：9 个（`config.rs` 7 + `lib.rs` 2），覆盖回放/持久化路径分叉、M1 stress flag、窗口与 lifecycle flag、backdrop 平台默认、全屏快捷键与标签、bootstrap 安装/清除/句柄单次交接。

---

## P2 提醒（不阻断）

1. **rustfmt 漂移**：`rustfmt --check --edition 2024 crates/app-nsh/src/*.rs` 报 5 处差异（`config.rs` 的 `matches!` 折行、`lib.rs:136` 的 `AutomationConfig::parse_args(...)` 折行、`runtime.rs` 的 `use` 合并与 `spawn_core_runtime` 签名、`main.rs:14` 的 `use` 合并）。CI 未设 fmt 门禁，但与仓库风格不符。
2. **提交信息规范**：两个 commit 用 `wo(201): ...`（英文），不符合本仓 `fix(scope): 中文说明` 的 Conventional Commits 惯例（全库仅这 2 条为 `wo(` 前缀）；合入前建议 squash 或改写。
3. **弱断言**：`crates/app-nsh/src/config.rs:564` 的 `assert!(resolved.ends_with(...) || resolved.ends_with("workbench.db"))` 近乎恒真，建议改成断言目录前缀（例如 `resolved.starts_with(<LOCALAPPDATA 或 HOME 派生目录>)`）或校验父目录名。
4. **`LaunchConfig.backdrop` 只解析未消费**：`App()` 尚未把 `WindowBackdrop` 应用到窗口材质（`AppOptions.appearance` 已生效，但 Mica/Acrylic 未接）。建议在 204 明确收口，避免字段变成死数据。
5. **`shortcut_label` / `is_fullscreen_shortcut` 目前无生产调用方**（仅单测覆盖），作为 204/205 契约面保留可以，但需在对应工单接线，否则会长期悬空。
6. **启动契约相对 `crates/app` 的两处期外差异**，请显式挂到 204，避免丢失：① 未加载持久化主题（`load_persisted_theme_mode`，当前非显式 `--theme` 时固定 Dark）；② 未按 `UiPreferences` 下发 `with_watchdog_config` + `UiCommand::SetWatchdogConfig` + `initial_remote_access_enabled == false` 时的 `UiCommand::StopPeerServer`。
7. **`flume` 在 `crates/app-nsh/Cargo.toml` 声明但源码未使用**：这是 201 DISPATCH 明文要求的预留依赖（供 205 通道交接），不算缺陷，仅登记以免被误判为死依赖。
8. **`App()` 读取 `bootstrap_snapshot()` 是一次性快照**（非响应式），连接状态不会实时刷新；符合“仅需可运行启动壳”的范围，205 接入 Signal Store 时替换即可。
9. **无 GUI 冒烟证据**：只读审查未启动 `sb-nsh`，窗口实际渲染与退出行为未做运行期验证（S 侧仅验证 `cargo check`/`cargo test`）。

---

## 未验证范围

- 按红线未运行任何 `cargo` 命令，编译/测试结论引用主监督 S 的实测（`cargo check -p workbench-app-nsh --tests`、`cargo test -p workbench-app-nsh` 9/9、`cargo check -p workbench-core`、`cargo tree` 零 gpui/quickjs/nsh-js），本次仅以静态证据复核（lock 集合 diff、上游源码 diff、API 存在性核对）。
- 未修改任何文件；`git status --porcelain` 在审查前后均为空。
