# Vendored NSH Crates (`third_party/nsh`)

受控本地补丁目录，参照 `third_party/gpui-pre` 模式通过根 `Cargo.toml` 的 `[patch."https://github.com/longbridge/nsh.git"]` 接管。

## 上游基线

- **仓库**: `https://github.com/longbridge/nsh.git`
- **版本**: `v0.11.0`
- **Commit**: `ab16019f626539bd27e533b70adfb9a36e132335`
- **Vendored Crates**:
  - `third_party/nsh/nsh-base`
  - `third_party/nsh/nsh-platform-windows`

## Manifest 适配说明（WO-201）

1. 将两个 crate `Cargo.toml` 中的 `*.workspace = true`（含 `[package]`、`[lints]` 与全部依赖）规范展开为精确版本号或锁定 `rev = "ab16019f626539bd27e533b70adfb9a36e132335"` 的 git 依赖，避免在宿主 workspace 下出现悬空 workspace 继承报错。
2. 将 `nsh-base` `[dev-dependencies]` 中的相对路径 `path = "../nsh-engine"` / `path = "../nsh-testing"` 改为锁定上游 commit 的 git 引用并保持 `default-features = false`。
3. `nsh-platform-windows` 的 `nsh-engine` / `nsh-base` / `nsh-testing` 均显式保持 `default-features = false`，确保纯 Rust 构建零 QuickJS 依赖；同时省略原 crate 目录内不存在的 `readme.workspace = true`。
4. `nsh-base` 在非 wasm32 目标上保留纯 Rust `syntect` (`regex-fancy`) 而移除 `regex-onig`，避免拉入 C `onig_sys` 及与同仓 `gpui-component` 统一 `syntect` 特性后使 `ParseState` 丧失 `Send`。

## 补丁追踪表

| 工单 | 目标 Crate | 状态 | 变更摘要 |
| --- | --- | --- | --- |
| `201` | `nsh-base`, `nsh-platform-windows` | 已落地 | 初始 vendor 脚手架与 Cargo manifest 展开、纯 Rust 无 JS/无 Onig 适配 |
| `202` | `nsh-platform-windows` | 待落地 | 预留：Windows 平台壳层补丁（无边框/标题栏/输入与系统集成） |
| `203` | `nsh-base` | 待落地 | 预留：基础控件与文本/编辑器/主题能力补丁 |
