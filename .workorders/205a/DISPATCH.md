# 派工任务书：`205a` — F-Stage1 F8 平台同源 Vendor、Patch、直接依赖与 `build.rs`

- **执行分支 / Worktree**：`wo/205a-f8-vendor-platform-prep`（基准 `feat/nsh-migration` @ `491ed1a5d9d7a8d57ed2c6410a588eb5ea6f1b1e`）
- **终审依据**：请先阅读 `C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\F-Stage1\AUDIT_REPORT.md` 中 **F8** 及第五节文档微调部分。
- **绝对红线**：
  1. **严禁运行任何 `cargo` 命令**（`cargo check/build/test/update/metadata` 全部禁止；`Cargo.lock` 将由主监督 S 串行更新与核验）。
  2. **严格白名单（绝不触碰 `crates/app-nsh/src/**`、`crates/app/**`、`crates/core/**`、`third_party/nsh/nsh-base/**`、`third_party/nsh/nsh-platform-windows/**`）**：
     - `third_party/nsh/nsh-core/**`
     - `third_party/nsh/nsh-platform-linux/**`
     - `third_party/nsh/nsh-platform-macos/**`
     - `third_party/nsh/README.md`
     - `Cargo.toml`（仅 `[patch."https://github.com/longbridge/nsh.git"]`）
     - `crates/app-nsh/Cargo.toml`
     - `crates/app-nsh/build.rs`

## 具体任务（严格按 F8 验收标准）
1. **同源 Vendor 接入（严禁篡改上游源码）**：
   - 从本仓上游只读基线目录 `C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\nsh-upstream-ref\crates\`（精确 rev `ab16019f626539bd27e533b70adfb9a36e132335`，v0.11.0）原样复制以下 3 个 crate 到本 worktree：
     - `nsh-core` → `third_party/nsh/nsh-core`
     - `nsh-platform-linux` → `third_party/nsh/nsh-platform-linux`
     - `nsh-platform-macos` → `third_party/nsh/nsh-platform-macos`
   - 核对各自 `Cargo.toml`、源码与许可证文件完整，确认无 `target/` 或多余 `Cargo.lock` 混入，且不修改这 3 个 crate 的任何业务源码（确保本次是纯粹的同源 vendor 基线，216 后续在此基线上按白名单精准打补丁）。
   - 注意：核对 `third_party/nsh/nsh-base/Cargo.toml` 和 `third_party/nsh/nsh-platform-windows/Cargo.toml` 当初 `201` 是如何把 `path = "../..."` 依赖转为 git rev `ab16019f626539bd27e533b70adfb9a36e132335` 以便主仓 `[patch."https://github.com/longbridge/nsh.git"]` 解析唯一 `nsh-core` 实例的！**务必沿用 `201` 的完全一致写法**（读取现有 `third_party/nsh/nsh-base/Cargo.toml` 与 `third_party/nsh/nsh-platform-windows/Cargo.toml` 对照处理 `workspace = true` / `path` 依赖，否则主仓构建会报 `failed to find workspace root` 或产生双 `nsh-core` 实例！）。
2. **根 `Cargo.toml` `[patch."https://github.com/longbridge/nsh.git"]` 补充**：
   - 在根 `Cargo.toml` 的 `[patch."https://github.com/longbridge/nsh.git"]` 下补齐：
     - `nsh-core = { path = "third_party/nsh/nsh-core" }`
     - `nsh-platform-linux = { path = "third_party/nsh/nsh-platform-linux" }`
     - `nsh-platform-macos = { path = "third_party/nsh/nsh-platform-macos" }`
   - 保持 `nsh-base` 与 `nsh-platform-windows` 原样，不触碰 `[workspace.dependencies]` 中已有特性或 GPUI 配置。
3. **`crates/app-nsh/Cargo.toml` 一次性冻结 Stage 2 直接依赖**：
   - 新增：`serde_json.workspace = true`、`base64.workspace = true`（均为已有 workspace 依赖，供 Stage 2 208/211/214/215 使用，确保后续 11 单绝不改 `Cargo.toml`）；
   - 新增 `[target.'cfg(unix)'.dependencies]` 下 `libc = "0.2"`（对齐 `crates/app/Cargo.toml`，供 `platform_open.rs` 跨平台本地时间函数使用，避免 Windows/Unix 隐式传递依赖）；
   - 确认**零 GPUI、零 QuickJS**。
4. **`crates/app-nsh/build.rs`（F8 `SB_APP_VERSION` 版本源）**：
   - 参照 `crates/app/build.rs:5-12` 创建精简纯净的 `crates/app-nsh/build.rs`，仅输出 `SB_APP_VERSION`（优先 `RELEASE_TAG` 非空 trim 值，否则 `CARGO_PKG_VERSION`）与 `cargo:rerun-if-env-changed=RELEASE_TAG` / `cargo:rerun-if-changed=build.rs`（**不**搬运 GPUI Win32 `.ico` 打包逻辑，留到 `218` 切主二进制时统一处理）。
5. **更新 `third_party/nsh/README.md`（同步收口 F-Stage1 30 分钟微调项）**：
   - 修正 `202` / `203` 仍标为“待落地”的过时表述（均已合入 `feat/nsh-migration`，分别链接 `PATCHES_WINDOWS.md` / `PATCHES_BASE.md`）；
   - 登记全部 5 个同源 vendor crate（`nsh-core`、`nsh-base`、`nsh-platform-windows`、`nsh-platform-linux`、`nsh-platform-macos`）、上游 rev `ab16019f626539bd27e533b70adfb9a36e132335` 与许可证来源；
   - 明确冻结 `216` 的独占框架与打包白名单：
     - `third_party/nsh/nsh-core/src/{input,props,ops,core/props,element/host,drag,core/drag}.rs`
     - `third_party/nsh/nsh-platform-{windows,linux,macos}/src/input.rs`
     - `.github/workflows/{ci.yml,release.yml}`、`scripts/{build-ubuntu.sh,package-macos.sh,package-windows.ps1,installer-windows.iss}`。

## 提交与回报
- 对新增的 `crates/app-nsh/build.rs` 运行 `rustfmt --edition 2024 --check`；
- 检查 `git status --short` 确认 100% 落在白名单内、无多余文件；
- 在 `wo/205a-f8-vendor-platform-prep` 提交干净 commit 并回报最新 HEAD SHA 与改动摘要（严禁运行 cargo）。
