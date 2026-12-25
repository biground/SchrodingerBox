# 派工任务书：`215` — Wave 2C 设置高级三页 Peers / Usage / Monitor 1:1 迁移（`features/settings_extra/**`）

- **冻结基线与分支**：切自 `feat/nsh-migration @ 2f8c99258f61aafaed5d3193b1d591379b57ab2a`（独立 worktree 分支 `wo/215-feature-settings-extra`）。
- **独占可写白名单**：**仅限** `crates/app-nsh/src/features/settings_extra/**`（子模块如 `peers.rs`, `qr.rs`, `usage.rs`, `monitor.rs`, `tests.rs` 均放该目录下）。**严禁**修改 42 份冻结父文件、`features/mod.rs`、`features/settings_shell/**`、`features/composer/**`、`shell/**`、`store/**`、`bridge/**`、`contracts/**`、`third_party/**`、`Cargo.toml`、`Cargo.lock`！
- **绝对红线**：
  1. **严禁运行任何 `cargo` / `rustc` 命令**（由主监督 S 统一串行编译测试）；允许 `rustfmt --edition 2024 --check` 与 `git` 命令；严禁调用交互提问工具。
  2. **15px 最小字号铁律**：所有表单、表格、图表图例、按钮与告警文字 `>= px(15.)`，指纹/密钥/路径等宽文本 `>= px(13.)`。
  3. **按页响应与 Monitor 严格 5s 生命周期（R2 §四 必验）**：
     - 完整实现 `SettingsExtraPagesPort`（`Peers` / `Usage` / `Monitor`）；
     - **Monitor 5 秒轮询守卫**：仅当设置窗打开、处于 `SettingsSection::Monitor` 且监控启用时才每 5s 发起采样请求；切换至其他设置页或关闭设置窗时**立即取消并复位**，与主窗顶栏内存监控及已展开远端刷新完全隔离！
     - **Usage 复用 `208` 估算纯函数**：直接复用 `features::composer` 导出的 `estimate_quota` 与 `crate::platform_open` 本地时间助手（绝不重复拷贝一套不一致的估算逻辑或手写 UTC 偏移）。
- **1:1 对照参考基线**：
  - `crates/app/src/settings/pages/peers.rs`（7,300+ LOC：mTLS 配对、公网/直连/中继地址、分享通道、单工作区授权粒度、撤销与移除配对二次确认） + `crates/app/src/settings/qr.rs`（625 LOC：QR 码矩阵渲染与配对 URI 复制）
  - `crates/app/src/settings/pages/usage.rs`（Token / 费用 / 引擎分组统计、Codex 5h/周窗口、agy 配额、日期范围过滤与柱状图）
  - `crates/app/src/settings/pages/monitor.rs`（CPU / 内存 / 句柄 / 活跃进程与子代理监控、强制清理、5s 周期生命周期）
- **单元测试（`features/settings_extra/tests.rs`）**：覆盖 Peers 授权粒度/撤权/移除状态机与 QR 矩阵生成、Usage 复用 `estimate_quota` 与本地时间聚合、Monitor 仅在开启且处于 Monitor 页时轮询且切页/关窗立即取消复位、以及本域零 `< 15px` UI 字号静态检查。

## 提交与回报
- 运行 `rustfmt --edition 2024 --check` 覆盖 `crates/app-nsh/src/features/settings_extra/**/*.rs` 确认 `exit=0`；
- 核对 `git status --short` 100% 落在 `crates/app-nsh/src/features/settings_extra/**`，提交干净 commit 至 `wo/215-feature-settings-extra` 并回报精确 HEAD SHA。

