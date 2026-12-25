开始前必须先阅读 `C:\Users\cyt4b\.agents\skills\workorder\references\worker-discipline.md` 并严格遵守全部执行者宪法！

# 工单 201 | Stage 1 大模块 #1：`third_party/nsh` 受控补丁脚手架与 `crates/app-nsh` 纯 Rust 启动壳

## 绝对红线（必读）
1. **严禁自行运行 `cargo build` / `cargo check` / `cargo test` / `cargo metadata`（触发编译/拉包）**！本项目强制由主监督 S 统一串行设置 `CARGO_BUILD_JOBS=2` 执行编译与测试，防止并发 Rust 编译卡死系统。你完成代码编辑后检查语法、路径、依赖版本与模块引用无误，直接 `git add` 指定文件并 `git commit`，向主监督 S 汇报 `HEAD SHA` 与改动清单即可（若主监督编译发现报错会精准回传给你修复）。
2. **严格遵守白名单**：仅允许改动 `Cargo.toml`、`third_party/nsh/**`、`crates/app-nsh/**`。**绝对不要改动 `crates/app/**`、`crates/core/**`、`third_party/gpui-pre/**`**，也不要 `git add .` 误带入无关文件。
3. **保持 `crates/app` 原样可对照**：本单只新增 `crates/app-nsh`（二进制名 `sb-nsh`）与 `third_party/nsh/`，不破坏既有 GPUI 构建。

## 背景与参考源码
- 上游 `longbridge/nsh` v0.11.0（commit `ab16019f626539bd27e533b70adfb9a36e132335`）本地只读镜像路径：
  `C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\nsh-upstream-ref`
- 请参考该镜像中的：
  - `Cargo.toml`（检查 `[workspace.dependencies]` 版本、`nsh-base` / `nsh-platform-windows` / `nsh-core` / `nsh-engine` / `nsh-platform-linux` / `nsh-platform-macos` 的精确依赖与 features）
  - `examples/tasks-rs/Cargo.toml`、`examples/tasks-rs/src/main.rs`、`examples/tasks-rs/src/lib.rs`（纯 Rust NSH 桌面应用标准入口）
- 请同时参考本仓现有：
  - 根 `Cargo.toml` 与 `third_party/gpui-pre/gpui-pre/Cargo.toml`（了解本仓 `[patch.*]` 风格与现有依赖版本）
  - `crates/app/src/main.rs`（复用其 CLI `AutomationConfig` 解析、`default_sqlite_db_path`、`macos_data_dir`、`local_host_label`、`CoreRuntime` 初始化、父进程退出看门狗 `arm_parent_exit_watchdog_from_env`、`ReplayScenario` / `--db-path` / `--codex-path` / `--pi-path` / `--agy-path` 等启动逻辑）

## 具体交付任务

### 1. 受控 Vendor 化 `third_party/nsh/`（参照 `third_party/gpui-pre` 模式）
- 从本地只读镜像 `nsh-upstream-ref/crates/` 复制以下两个待补丁 crate 到工作树：
  - `third_party/nsh/nsh-base`
  - `third_party/nsh/nsh-platform-windows`
  - （注：如果分析依赖后发现 `nsh-base` / `nsh-platform-windows` 必须依赖未在 workspace 定义的本地 lints 或 `workspace = true` 字段，请**把这两个 vendored crate 的 `Cargo.toml` 中的 `*.workspace = true` 全部规范展开为精确版本号/git 引用**，确保它们在 `gpui-harness-workbench` 工作空间下可被 `[patch."https://github.com/longbridge/nsh.git"]` 正确解析且不报 missing workspace package/lint/dep 错误！）
- 注意清理不必要的 `[[test]]` / `dev-dependencies` 中仅 `nsh` 上游根目录才有的相对路径（例如 `nsh-base/Cargo.toml` 中的 `nsh-engine = { path = "../nsh-engine" }` 等相对路径必须改为 `git = "https://github.com/longbridge/nsh.git", rev = "ab16019f626539bd27e533b70adfb9a36e132335"`，否则 Cargo 解析会报错！仔细检查 `nsh-base/Cargo.toml` 和 `nsh-platform-windows/Cargo.toml` 里的每一个 `path = "../..."` 与 `.workspace = true`！）。
- 在 `third_party/nsh/README.md` 简要记录上游 commit (`ab16019f626539bd27e533b70adfb9a36e132335`)、v0.11.0 版本、以及后续补丁追踪表（`202` / `203`）。

### 2. 根 `Cargo.toml` 接入 NSH 依赖与 `[patch]`
- 在根 `Cargo.toml` 的 `[workspace]` `members` 中加入 `"crates/app-nsh"`。
- 在 `[workspace.dependencies]` 中声明纯 Rust NSH 依赖（锁定 `git = "https://github.com/longbridge/nsh.git", rev = "ab16019f626539bd27e533b70adfb9a36e132335"`，且**务必 `default-features = false` 禁用 QuickJS `js` 特性**）：
  - `nsh-core`（含 `svg`, `animation` 等所需特性）
  - `nsh-base`（`default-features = false`, 按需开启 `editor`, `highlight`, `plot`, `rich-editor` 等纯 Rust 特性，不开启任何 JS 依赖）
  - `nsh-platform-windows`（`default-features = false`, 开启 `shader`, `editor`, `highlight`, `plot`, `rich-editor`, `svg`, `webp` 等纯 Rust 特性，**严禁开启 `js` / `dev`**）
  - `nsh-platform-linux`（`default-features = false`, 同上纯 Rust 特性）
  - `nsh-platform-macos`（`default-features = false`, 同上纯 Rust 特性）
- 在根 `Cargo.toml` 添加：
  ```toml
  [patch."https://github.com/longbridge/nsh.git"]
  nsh-base = { path = "third_party/nsh/nsh-base" }
  nsh-platform-windows = { path = "third_party/nsh/nsh-platform-windows" }
  ```
- **依赖冲突自查**：逐项检查根 `Cargo.toml` 与 `nsh-base`/`nsh-platform-windows` 的 `edition`、`resolver`（`resolver = "2"` vs `"3"`，注意 Rust 2024 默认 resolver 3，确保根 `Cargo.toml` 兼容现有 GPUI crates 与 NSH crates）、`windows`、`image`、`syntect`、`rustls` 等依赖是否有版本/feature 冲突。

### 3. 新建 `crates/app-nsh` 纯 Rust 启动壳
- `crates/app-nsh/Cargo.toml`：
  - `name = "workbench-app-nsh"`，`[[bin]] name = "sb-nsh" path = "src/main.rs"`（并暴露 `lib.rs` 便于后续模块并发与集成测试）。
  - 依赖 `workbench-core = { path = "../core" }`、`flume.workspace = true`、`nsh-core.workspace = true`、`nsh-base.workspace = true` 及按目标平台的 `nsh-platform-{windows,linux,macos}`。
  - **绝对零 GPUI 依赖、零 QuickJS 依赖**。
- `crates/app-nsh/src/` 模块目录结构（为 Stage 1 & Stage 2 零冲突并行打好清晰骨架）：
  - `main.rs`：纯 Rust NSH 桌面入口（`platform::run_app(AppSource::Rust(Root::of::<App>()), AppOptions { title: "薛定谔的魔盒 (SB)", ... })`），并在进入事件循环前完成：
    - `AutomationConfig::from_args()` 解析与 `--stress-generate-only` 兼容；
    - `default_sqlite_db_path()` / `macos_data_dir()` / `local_host_label()`；
    - `arm_parent_exit_watchdog_from_env()`；
    - `CoreRuntime::spawn(...)` 与 `CoreHandle` 启动注入到应用全局上下文/桥接器。
  - `config.rs`：完整迁移 `AutomationConfig`、路径解析、CLI 参数解析及对应纯 Rust 单元测试（参考 `crates/app/src/main.rs` 现有逻辑与测试，不丢任何已有 CLI flag）。
  - `runtime.rs`：`CoreRuntime` 启动封装与初始句柄持有器（线程安全单次交接给 NSH 根组件，预留给工单 `205` 接入细粒度 Signal Store）。
  - `lib.rs`：声明 `pub mod config; pub mod runtime;` 及最小可运行根组件 `#[component] pub fn App() -> impl IntoElement`（用 `nsh_core::element::desktop::window()` 渲染含应用标题与核心连接状态指示的真实 NSH 原生窗口骨架，同时在 `#[cfg(test)]` 中覆盖 `AutomationConfig` 解析与路径/回放模式解析单元测试）。

## 验收标准
1. 严格遵循白名单，零修改 `crates/app` / `crates/core` / `third_party/gpui-pre`。
2. `third_party/nsh/nsh-base` 与 `third_party/nsh/nsh-platform-windows` 的 `Cargo.toml` 无悬空 `.workspace = true` 或失效相对 `path = "../..."`。
3. `crates/app-nsh` 零 GPUI 依赖、零 QuickJS（`js` feature）依赖，完整承接 `crates/app/src/main.rs` 全部 CLI 参数与 `CoreRuntime` 启动契约，具备单元测试。
4. 仅在你的 worktree (`wo/201-nsh-scaffold`) 提交干净 commit（不要运行 `cargo`），最终回复清晰报告：`commit SHA`、改动文件清单、依赖展开核查要点及自查发现。
