# Vendored NSH Crates (`third_party/nsh`)

受控本地补丁目录，参照 `third_party/gpui-pre` 模式通过根 `Cargo.toml` 的 `[patch."https://github.com/longbridge/nsh.git"]` 接管。

## 上游基线

- **仓库**: `https://github.com/longbridge/nsh.git`
- **版本**: `v0.11.0`
- **Commit**: `ab16019f626539bd27e533b70adfb9a36e132335`
- **许可证**: `Apache-2.0`（源自上游仓库根目录 `LICENSE-APACHE`，各 crate `Cargo.toml` 保留 `license = "Apache-2.0"`，内置第三方字体/emoji 许可见 `nsh-base/fonts/katex.LICENSE.txt`、`nsh-base/src/emoji_picker/emoji.LICENSE.txt`）
- **Vendored Crates（全部 5 个同源 crate）**:
  - `third_party/nsh/nsh-core`
  - `third_party/nsh/nsh-base`
  - `third_party/nsh/nsh-platform-windows`
  - `third_party/nsh/nsh-platform-linux`
  - `third_party/nsh/nsh-platform-macos`

## Manifest 适配说明（WO-201 / WO-205a）

1. 将全部 5 个 vendored crate `Cargo.toml` 中的 `*.workspace = true`（含 `[package]`、`[lints]` 与全部依赖）规范展开为精确版本号或锁定 `rev = "ab16019f626539bd27e533b70adfb9a36e132335"` 的 git 依赖，避免在宿主 workspace 下出现悬空 workspace 继承报错，并确保根 `[patch."https://github.com/longbridge/nsh.git"]` 下全图仅解析唯一 `nsh-core` 实例。
2. 将 `nsh-base` `[dev-dependencies]` 中的相对路径 `path = "../nsh-engine"` / `path = "../nsh-testing"` 及所有跨 crate 内部依赖改为锁定上游 commit 的 git 引用并保持 `default-features = false`（`nsh-core` 自引用 dev-dep 保持 `path = "."`）。
3. `nsh-platform-{windows,linux,macos}` 的 `nsh-engine` / `nsh-base` / `nsh-testing` 均显式保持 `default-features = false`，确保纯 Rust 构建零 QuickJS 依赖；同时省略原 crate 目录内不存在的 `readme.workspace = true`，并在各 crate `Cargo.toml` 末尾统一补充空 `[workspace]` 以支持独立隔离与测试（严禁提交本地生成的 `Cargo.lock` 或 `target/`）。
4. `nsh-base` 在非 wasm32 目标上保留纯 Rust `syntect` (`regex-fancy`) 而移除 `regex-onig`，避免拉入 C `onig_sys` 及与同仓 `gpui-component` 统一 `syntect` 特性后使 `ParseState` 丧失 `Send`。

## 补丁追踪表

| 工单 | 目标 Crate | 状态 | 变更摘要 |
| --- | --- | --- | --- |
| `201` | `nsh-base`, `nsh-platform-windows` | 已落地 | 初始 vendor 脚手架与 Cargo manifest 展开、纯 Rust 无 JS/无 Onig 适配 |
| `202` | `nsh-platform-windows` | 已落地（已合入 `feat/nsh-migration`） | Windows 平台壳层精准补丁（`Input::insert_text` 原子插入、最大化标题栏动态材质失效、透明窗恢复快路与诊断、托盘菜单与弹窗，详见 [PATCHES_WINDOWS.md](./PATCHES_WINDOWS.md)） |
| `203` | `nsh-base` | 已落地（已合入 `feat/nsh-migration`） | `TextView` 双向 `SourceMap`、批注高亮与精确几何/滚动钩子补丁（详见 [PATCHES_BASE.md](./PATCHES_BASE.md)） |
| `205a` | `nsh-core`, `nsh-platform-linux`, `nsh-platform-macos` | 已落地 | F-Stage1 F8 同源 vendor 基线接入、manifest 展开与根 `[patch]` 对齐（零业务源码改动，为 `216` 冻结可控基线） |
| `216` | `nsh-core`, `nsh-platform-{windows,linux,macos}` | 待落地 | 跨平台输入/拖动/滚轮适配、Linux GTK4 / macOS 校对及打包 CI 补丁（严格受限于下方冻结白名单） |

## WO-216 冻结独占白名单

除 `crates/app-nsh/src/features/platform/**` 外，工单 `216` 独占的框架与打包/CI 可写路径冻结为：

- 框架核心：`third_party/nsh/nsh-core/src/{input,props,ops,core/props,element/host,drag,core/drag}.rs`
- 平台输入：`third_party/nsh/nsh-platform-{windows,linux,macos}/src/input.rs`
- CI 工作流：`.github/workflows/{ci.yml,release.yml}`
- 打包与安装脚本：`scripts/{build-ubuntu.sh,package-macos.sh,package-windows.ps1,installer-windows.iss}`
