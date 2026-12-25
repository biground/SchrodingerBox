# 工单 215 独立代码审查报告（R-215）

## 0. 审查对象与边界核验

| 项 | 值 |
| --- | --- |
| Worktree | `D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__215-feature-settings-extra` |
| 分支 | `wo/215-feature-settings-extra` |
| 基线 SHA | `2f8c99258f61aafaed5d3193b1d591379b57ab2a` |
| 待审 HEAD SHA | `595b13d775882476db4d405137d27e290e68d828`（已用 `git rev-parse HEAD` 核对一致） |
| 需求规格 | `D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\215\DISPATCH.md` |
| 改动范围核验 | `git diff --name-only <base>..<HEAD>` 精确为 6 个文件：`features/settings_extra/{mod,monitor,peers,qr,tests,usage}.rs`；零冻结父文件改动；`git status --porcelain` 为空 |
| 主监督 S 串行复验（引用，未由本审查员重跑） | `rustfmt --edition 2024 --check` exit 0；`cargo check -p workbench-app-nsh --bins --tests --locked` 0 告警；连续 3 轮多线程 `cargo test -p workbench-app-nsh --locked` 全绿 `197 passed; 0 failed` |
| 期外豁免 | 未将尚未合入的 `211`/`212`/`213`/`214`/`216` 及 Stage 3 `217`/`218` 列为阻塞项 |

> 纪律声明：本审查员全程未运行任何 `cargo` / `rustc` 命令，未修改任何业务源码；仅做只读查码、`git diff` 与 `rg` 检索，并写入本报告。

---

## 1. 审查结论

**Verdict: `changes_requested`**

**P0: 0 / P1: 3 / P2: 8**

| 级别 | 数量 | 摘要 |
| --- | --- | --- |
| P0 | 0 | 未发现崩溃、数据丢失、编译/红牌阻断或直接密钥泄露 |
| P1 | 3 | ① `sbpair2:` 活跃邀请在范围/通道/地址/开关变更时不作废，旧更宽权限二维码仍可兑换；② 重新启用「设备访问」未派发 `StartPeerServer` / 恢复中继，NSH 中无任何启动 PeerServer 的路径；③ Usage 额度快照更新（含「刷新 agy 额度」按钮）不重查 `quota_samples`，反推估值停留在旧快照/待采样 |
| P2 | 8 | 配对倒计时重复定时器与已取消/已兑换邀请仍空转、手动模型录入 UI 缺失、敏感/临时状态跨关闭残留与轮换 Token 后仍明文显示、`DraftFieldGuard` 归一化卡死、若干 Peers 小项基线偏差、乐观版本冲突不自动重同步、静态字号/禁用项审计对 `mod.rs` 截断、Usage/Monitor/测试覆盖小项 |

---

## 2. P1 阻塞项（3 项）

### P1-1 `sbpair2:` 活跃邀请未随权限/通道/地址/开关变更作废，且已取消/已兑换邀请仍显示

- **位置**：
  - `crates/app-nsh/src/features/settings_extra/peers.rs:2012`（通道卡片点击）、`:3093` / `:3248` / `:3312` / `:3380` / `:3436` / `:3475`（限制范围开关、工作区、引擎、模型、预设、能力位切换）只置 `permissioned_invite_invalidated = true`；
  - `peers.rs:2125`（`save_relay`）、`:2423`（`save_custom`）、`:1789`（`settings-peers-access-switch`）完全不取消也不标记作废旧邀请；
  - `peers.rs:2520-2530` `render_pairing_qr_core` 的 `active_invite` 仅过滤 `last_cancelled_invite` 且仅 `cancelled == true`；
  - `mod.rs:319-341` 观察者处理 `PeerInviteCancelled` / `PeerGrantUpdated` 时未清理已取消/已兑换邀请展示，也未在 `PeerGrantUpdated.source_invite_id` 命中当前邀请时隐藏二维码。
- **基线对照**：`crates/app/src/settings/mod.rs:2173-2188` `invalidate_active_permissioned_invite_if_any()` 会立即派发 `UiCommand::CancelPeerInvite`、隐藏二维码并置失效提示；并在通道切换（`:1970`）、关闭远程访问（`:1988`）、保存/清空自定义地址（`:2058`/`:2080`）、限制范围开关（`:2119`）、工作区/引擎/模型/手动模型/预设/能力位变更（`:2197`/`:2204`/`:2215`/`:2232`/`:2247`/`:2257`）全部调用。基线 `state.rs` 在 `PeerGrantUpdated` 的 `source_invite_id` 命中当前邀请时清除邀请，且 `PeerInviteCancelled` 无论 `cancelled` 真假都移除本地邀请。
- **影响**：用户把授权范围收窄（例如移除工作区、关闭「读取文件原件」）或切换通道/地址后，旧二维码仍在界面展示且服务端 `peer_invites` 记录仍有效，在 TTL（10 分钟）内仍可按**旧更宽权限**兑换，属于安全相关的行为回归；已取消（`cancelled=false`，如已被使用/失效）或已成功兑换的二维码也会继续显示、可复制并驱动倒计时。
- **修复建议**：在设置页侧实现统一的 `invalidate_active_permissioned_invite`（读取 `transient.last_permissioned_pairing_code` 并派发 `UiCommand::CancelPeerInvite { invite_id }`，同时置 `qr_revealed=false`、`permissioned_invite_invalidated=true`），接入上述全部变更入口；`render_pairing_qr_core` 过滤所有 `last_cancelled_invite` 命中项（不区分 `cancelled` 布尔）及 `peer_grants` 中 `source_invite_id` 已命中的已兑换邀请。

### P1-2 重新启用「设备访问」不派发 `StartPeerServer` / 不恢复中继，NSH 无任何启动 PeerServer 路径

- **位置**：`crates/app-nsh/src/features/settings_extra/peers.rs:1789-1813` 访问开关只派发 `UiIntent::UpdatePreferencePatch(UiPreferencePatch::RemoteAccessEnabled(!enabled))`。
- **证据**：
  - 父文件 `crates/app-nsh/src/bridge/dispatch.rs:3908-3913` 对 `RemoteAccessEnabled(enabled)` 仅在 `!enabled` 时派发 `StopPeerServer`，`enabled=true` 只写偏好，不启动监听；
  - `crates/app-nsh/src/runtime.rs:165-177` `spawn_core_runtime_with_prefs` 构造 `CoreRuntimeConfig::default()` 未调用 `with_peer_listen_addr`，而 `CoreRuntimeConfig::default().peer_listen_addr = None`（`crates/core/src/command/protocol.rs:194`），因此 Core 启动时不会自动起 PeerServer；
  - 全仓 `crates/app-nsh/src` 除本页 `peers.rs` 外不存在任何 `UiCommand::StartPeerServer` 派发点。
- **基线对照**：`crates/app/src/settings/mod.rs:1984-2040` 关闭时取消邀请、清空 `issued_pairing_code`、`qr_revealed=false` 并派发 `StopPeerServer`；启用时从 `peer_server_listen_addr` 或首个 Tailnet IP `:41234` 解析绑定地址派发 `StartPeerServer { addr, allow_loopback_for_test: false }`，并在存在 `peer_relay_url` 时派发 `SetPeerRelayUrl` 恢复中继注册。
- **影响**：用户关闭后再开启「设备访问」，UI 显示「设备访问已启用」，但直连监听与中继注册仍处于停止状态；配对码生成可能成功，但入站 mTLS 连接必然失败。当前 NSH 无任何代码路径会真正启动 PeerServer，Peers 页核心功能不可用。
- **修复建议**：启用分支按基线逻辑解析绑定地址并派发 `StartPeerServer`（无可用地址时给出明确提示），如已配置 `peer_relay_url` 则同时派发 `SetPeerRelayUrl` 恢复中继；关闭分支补上取消活跃邀请、清空旧 `last_pairing_code` / 隐藏二维码；必要时在首次进入 Peers 且已启用但 `peer_server_listen_addr` 为空时尝试启动一次并反馈。

### P1-3 Usage 额度快照更新/重进页面不重查 `quota_samples`，「刷新 agy 额度」后反推估值陈旧

- **位置**：
  - `crates/app-nsh/src/features/settings_extra/mod.rs:417-423` 观察者收到 `CoreEvent::AgyQuotaUpdated` / `CodexRateLimitsUpdated` 仅 `dirty = true`（触发重绘），不调用 `requery_usage_page`；
  - `mod.rs:287-294` Usage 生命周期仅 `!loaded_once` 时调用 `refresh_usage_page`；
  - `usage.rs:772-780` `refresh_usage_page` 将 `loaded_once = true`，离开页面时 `cancel_background_work` 取消扫描，再次进入因 `loaded_once` 为真不会自动刷新；`usage.rs:847` `requery_usage_page` 只由用户点击/筛选/预设动作触发；
  - `usage.rs:1782-1796` 「刷新 agy 额度」按钮只派发 `RefreshAgyQuota { force: true }`。
- **基线对照**：`crates/app/src/settings/mod.rs:1104-1113` 在 `AgyQuotaUpdated` / `CodexRateLimitsUpdated` / `SnapshotReplaced` 且当前在 Usage 页时调用 `usage.requery_with_quota(agy, codex, cx)`；`select_section`（`:1040-1048`）每次进入 Usage 都调用 `usage.refresh(...)`。
- **影响**：点击「刷新 agy 额度」后，`compute_usage_quota_backcalc_summary` 用新快照的百分比/重置时间去匹配**旧快照时期**查询出的 `quota_samples`：缓存键相同但窗口已滚动时会错配旧窗口花费；首次进入页面后再刷新快照则所有行一直显示「反推待采样」，直到用户再点整页「刷新」。离开 Usage 后重新进入也不会自动刷新报表/额度样本（若首次扫描被取消，`loaded_once` 已置真，页面会停在空/旧报表）。
- **修复建议**：在额度快照事件到达且 `settings_open && section == Usage` 时触发 `requery_usage_page`（可将该函数改为只依赖 `&UiStore`/runtime，或置 pending 标志由依赖 `usage_rev` 的 effect 消费）；进入 Usage 时按基线语义刷新/重查（至少 `loaded_once` 改为可重入策略：进入且无扫描/查询在途时刷新，或离开不置永久已加载）。

---

## 3. P2 非阻塞项（8 项）

### P2-1 配对倒计时存在重复 1s 定时器，且已取消/已兑换邀请仍持续空转重绘
- `mod.rs:243-281` 每次 effect 重跑（`transient_rev` 变化即触发）且 `countdown_active` 为真都会 `spawn` 一个新的 1s 循环，没有基线 `pairing_countdown_task.is_some()` 的单任务守卫；多个循环会各自 `bump_local()` 造成重复整页重绘。
- `peers.rs:1044-1060` `should_run_any_pairing_countdown` 只看 `last_permissioned_pairing_code` 是否未过期，不看 `last_cancelled_invite` 与已兑换状态；取消/兑换后 `transient.last_permissioned_pairing_code` 未清空，1s 循环会持续到原 TTL 结束，违背代码宣称的 zero-idle-repaint。
- 建议：在 `SettingsExtraRuntime` 记录倒计时任务/代际守卫；`should_run_any_pairing_countdown` 过滤已取消与已兑换邀请。

### P2-2 手动模型录入 UI 缺失（字段为死状态）
- `peers.rs:704-720` 保留了 `add_manual_model` 且测试覆盖纯函数，但 `render_grant_scope_editor`（`:3139` 起）没有任何输入框/“添加模型”按钮；`PeersPageState::manual_model_inputs`（`:1175`）与 `edit_manual_model_inputs`（`:1180`）从未被读写。
- 基线 `crates/app/src/settings/pages/peers.rs:4803`、`:5088-5099` 在配对生成器与行内编辑两种模式都提供手动模型输入与「添加模型」按钮。影响：白名单模型不在内置目录时无法通过 UI 添加。

### P2-3 敏感/临时状态清理不完整与 Token 轮换后仍明文显示
- `peers.rs:5498-5515` 确认轮换 Token 后未将 `mcp_token_revealed` 置回 `false`（基线 `mod.rs:1834-1840` 在派发成功后清除），新 Token 会继续保持明文显示。
- `peers.rs:1230-1237` `on_leave_or_close` 未清空 `pairing_code_input`（内含完整粘贴的 `sbpair2:` 密钥）、未关闭 `editing_grant_peer_id`/`editing_grant_error`、未复位 `pairing_grant_draft` 的 `allow_read_file_bytes` 显式 opt-in。由于 runtime 按 `UiStore` 常驻（跨设置窗关闭复用），基线中随设置窗销毁的状态会在 215 中残留；建议离开/关闭时清空粘贴输入、关闭编辑器并复位 opt-in。

### P2-4 `DraftFieldGuard` 对空白归一化输入会卡在 pending/dirty
- `peers.rs:2125-2133` `save_relay` 用原始草稿 `begin_submit()` 但提交 trim 后的值；`:5269-5295` MCP 端口保存校验 `trim` 后的端口但 `begin_submit()` 记录原始带空格草稿。服务端回传规范化值（如 `"41235"`）与 `pending_submit` 不相等，`on_external_update` 不会清掉 `pending_submit`，导致中继按钮长期显示「保存中…」或端口守卫长期 dirty。
- 基线在端口保存前先规范化输入再 `on_user_edit`/`begin_submit`；建议提交前 trim/规范化并同步草稿。

### P2-5 Peers 若干基线交互小项缺失
- `generate_permissioned_pairing_code`（`peers.rs:1431`）未像基线 `mod.rs:2267-2275` 一样检查 `remote_access_enabled`，关闭状态下缺少防御性拒绝（当前仅靠 UI 隐藏入口）。
- `render_channel_selector_grid`（`:1990-2015`）点击当前已选通道仍派发偏好补丁并在有活跃邀请时置 `permissioned_invite_invalidated=true`，产生“已变更”误导提示；基线同通道直接 no-op。
- 进入 Peers 时未像基线 `refresh_peers_section_data`（`mod.rs:1267-1285`）自动探测 Tailnet；若偏好中已保存通道为 Tailscale，首次进入需手动点「刷新检测」。

### P2-6 行内授权编辑乐观版本冲突不自动重同步
- `mod.rs:398-413` 对 `Error` 中 `UpdatePeerGrant` 只写错误文本，不区分 `version_conflict`、不派发 `ListPeerGrants` 重取；基线 `mod.rs:1184-1202` + `state.rs:1026-1034` 会置 `editing_grant_needs_version_resync`、拉取最新授权并刷新 `editing_grant_expected_version` 与草稿。冲突后用户只能关掉重开编辑器。
- 另：`peers.rs:4821` 行内编辑切换限制范围时未清空 `editing_grant_error`（基线 `mod.rs:2123-2128` 会清）。

### P2-7 静态字号/禁用项审计测试对 `mod.rs` 生产代码截断
- `tests.rs:893-904`、`:938-939` 用 `src.split("#[cfg(test)]").next()` 取生产部分，但 `mod.rs:15` 顶部就有 `#[cfg(test)] mod tests;`，导致 `mod.rs` 从第 15 行之后的全部生产代码未被扫描（字号、`unwrap`/`expect`/`panic`/`todo` 均漏检）。
- 本审查员用 `rg` 对 5 个生产文件实际复核：当前无违规（见 §4.4），但测试防线对 `mod.rs` 失效，建议改为仅剔除 `#[cfg(test)] mod tests;` 声明行或按 `cfg(test)` 模块边界精准截取。

### P2-8 Usage / Monitor / 测试覆盖小项
- Usage 额度卡未展示 `estimate.tooltip_text` 明细（仅显示 `short_label`；基线有 tooltip 提示「当前窗口已用不足 1% 或本地费用低于 $0.01…」）；`agy_quota_backcalc_key` / `codex_quota_backcalc_key` 在 215 内重复拼写格式串，与 `features::composer::build_*_quota_backcalc_specs` 的 `cache_key` 无交叉断言测试，composer 侧格式变更会静默退化为「反推待采样」。
- Monitor：`mod.rs:194` `allowed` 未纳入 `automation_disable_polling`，而 `should_poll_monitor_live` 纳入；自动化模式点击「实时刷新」会置 `monitor_live_enabled=true` 并显示已开启但不会 spawn 轮询循环，且后续关闭自动化标志也不会有循环自动补起。
- Monitor：`mod.rs:305-308` 对任意 `MemoryTelemetryUpdated` 都 `record_sampled_now()`（基线仅在 `app_private_ws_kib.is_some()` 时打点）。
- QR：测试只校验定位/时序/暗模块与画布可构建，未包含固定 payload 的完整矩阵向量/解码回归；当前矩阵编码实现经表值（V1–V25 ECC-L、对齐位置）、格式位 BCH/掩码/RS 逐项对照基线未发现错误，但测试无法捕获后续位序回归。

---

## 4. 重点审查维度逐项结论

### 4.1 Monitor 严格 5s 生命周期（`monitor.rs` / `mod.rs`）
**结论：通过（含 P2-8 小项）**
- `effective_monitor_live_enabled(window_open, active_section, requested_live)` 纯函数严格限定三条件；`should_poll_monitor_live` 额外检查 `shutdown_closing`（RefCell + signal）与 `automation_disable_polling`。
- `MonitorLiveCoordinator` 每次 `set_live` 递增 `poll_generation`；`stop()` 在非 live 时也递增代际；`should_dispatch_tick` 同时校验 `live_enabled && poll_generation == generation && should_poll_monitor_live(ui, true)`，切页/关窗后旧 5s 睡眠任务即使醒来也只会 `break`，不会派发采样。
- `mod.rs` 反应式 effect 仅当 `!shutdown && settings_open && section == Monitor && live_sig` 才允许；否则调用 `reconcile_lifecycle`/`stop` 并把 `store.signals.monitor_live_enabled` 复位为 `false`，并 `bump_local`；Esc/mod+w 关闭拦截器与 `CloseSettings`（`settings_open=false` 驱动 effect）均会走清理。
- 隔离性：`shell::should_poll_topbar_memory` 在 `monitor_live_enabled == true` 时让出采样权，离开/关闭后信号复位即恢复；Monitor 代码不派发任何远端刷新命令；`refresh_memory_telemetry_once` 为一次性手动采样，不置 live 标志。
- 说明：旧 5s 睡眠任务本身最多再存活 5s 才退出（不派发），从“立即停止采样/复位状态”语义看可接受；建议后续可在代际失效时用可取消任务替换。

### 4.2 Usage 复用与本地时区一致性（`usage.rs`）
**结论：复用与本地时间实现正确；存在 P1-3 额度重查生命周期缺陷及 P2-8 小项**
- 复用：`estimate_quota`、`QuotaBackcalcEstimate`、`QuotaBackcalcWindowSpec`、`QuotaWindowUsageSample`、`build_agy_quota_backcalc_specs`、`build_codex_quota_backcalc_specs`、`format_codex_reset_local_time`、`format_iso_reset_local_time` 均直接引用 `features::composer` 导出；未在 `usage.rs` 内复制美元反推公式。
- 本地时区：通过 `crate::platform_open::{local_now_ymd_hms, unix_secs_to_local_ymd_hms}` 取得本地日历分量，再由 `local_datetime_to_wall_secs` / `local_tz_offset_secs_at` 推导偏移（Windows `SystemTimeToTzSpecificLocalTime`、Unix `localtime_r`），未硬编码 UTC 偏移；`query_quota_samples_in_conn` 的 `tz_offset_secs: 0` 仅用于按精确 UTC 毫秒区间取 by_model 汇总，不影响本地日期分桶（与基线一致）。
- 日期预设/自定义闭区间/精度回退（>31 天 Hour 自动降级并提示）与基线逻辑一致；`UsageQuery::validate` 边界测试覆盖 31 天整/超 1ms。
- 后台：扫描/查询/CSV 导出均放入 `std::thread` + `flume` + `spawn` 接收，`query_gen` 丢弃过期查询结果，`cancel` 原子标志取消扫描；离开页面/关闭设置窗通过 `cancel_background_work` 复位；未阻塞 UI 线程（`try_os().is_none()` 的回放/测试兜底同步执行属预期）。
- 缺陷：额度快照更新不重查 `quota_samples`、重进页面不自动刷新（P1-3）；tooltip/键格式重复（P2-8）。

### 4.3 Peers / QR 安全与交互（`peers.rs` / `qr.rs`）
**结论：不通过（P1-1、P1-2 阻塞；另有 P2 多项）**
- 单工作区授权粒度：`PeerGrantDraftState` 与基线逐项一致；`restricted` 模式可逐个勾选工作区/引擎/模型；`allow_read_file_bytes` 默认关闭，`set_restricted` 任意切换、`toggle_workspace`、`apply_preset`、生成邀请后、保存行内授权后、重编辑已撤销授权时均会复位；`from_grant_for_store` 对全开判定与基线一致。
- 吊销/解除配对二次确认：`request_revoke_peer` 与 `request_unpair_peer` 互斥；确认框展示完整文案，确认前不派发命令；Esc `consume_escape` 按 Token 轮换 → 解除配对 → 吊销 → 行内编辑优先级消费；`PairedPeerRemoved`/`PairedPeerRevocationUpdated` 观察者清理待确认状态；`confirm_unpair_peer` 同时关闭行内编辑器。测试覆盖状态机。
- 密钥/Token 展示：MCP Bearer Token 默认 `mask_mcp_bearer_token` 掩码（保留末 4 位），显式点击才显示；离开/关闭与切换出 MCP Tab 会复位 `mcp_token_revealed`；快捷接入 Prompt/JSON 使用 `<YOUR_TOKEN>` 占位；`PairingCodePreview` 故意不含 `secret`/`nonce`，`Debug` 不泄露；`truncate_code_preview` 按字符截断（避免基线字节切片 UTF-8 风险）；二维码默认遮盖，新邀请/取消/离开/关闭复位。
- 解析与 QR：`parse_pairing_code_preview` 对 `sbpair2:`/`wbpair2:` 与 `sbpair1:`/`wbpair1:` 分别委托 Core `decode_pairing_v2_code` / `decode_pairing_code`，无效输入返回不含密钥的错误；QR 编码器表值（V1–V25 ECC-L、块分组、对齐位置）、格式位 BCH（0x537/0x5412）、版本信息 BCH（0x1F25）、8 种掩码、GF(256)/RS、交织与惩罚评分逐项核对正确；`get()` 增加越界保护，RS 对 degree=0 做保护。
- 阻塞项：P1-1（邀请不作废）、P1-2（启用不启动 PeerServer/中继）；其余见 P2-2~P2-6。

### 4.4 全局红线
**结论：通过（静态审计测试本身有 P2-7 缺口）**
- 字号：生产代码所有显式 `.text_size(px(...))` 仅 `px(17.)`（peers/monitor 标题、monitor 指标值）与 `px(28.)`（usage KPI 值），均 `>= 15.`；其余统一使用 `ui_font = theme.typo.ui_sm_size.max(15.)` / `title_font = theme.typo.ui_size.max(15.)` / `mono_font = theme.typo.code_size.max(13.)`。指纹/密钥/路径/端点/模型 ID 等等宽文本均走 `mono_font >= 13.`。未发现 `< 15px` UI 或 `< 13px` 等宽字号。
- 单写者：5 个生产文件中无 `store.model.borrow_mut()`，仅只读 `borrow()` 快照；所有业务变更经 `UiIntent` / `UiCommand` 派发；直接写的信号仅 `monitor_live_enabled`（F6 既有门闸契约）与 `toast_rev` + `store.toast`（其他 feature 已有先例的 UI Toast 路径）。
- 生产零 panic 类：`rg` 检查 5 个生产文件无 `.unwrap()` / `.expect(` / `panic!` / `todo!` / `unimplemented!` / `unreachable!`；索引访问均有固定数组/边界计算保护，QR 已加防御性边界检查。
- 非流式订阅：事件观察者只匹配显式枚举变体，流式 delta 落入 `_ => {}` 不 bump `local_rev`；无每 token 整域重算。备注：`MemoryTelemetryUpdated` 无条件 bump `local_rev`（P2-8），但非流式高频 token 路径。
- 边界：零冻结父文件改动，6 个文件全在允许子树内。

---

## 5. 单元测试评估

- 现有 8 个测试覆盖了 DISPATCH 要求的主干：授权粒度与 `allow_read_file_bytes` 复位、吊销/解除配对互斥二次确认与 Esc、通道地址校验与 `DraftFieldGuard`、配对预览不泄密与 MCP 掩码、QR 矩阵结构与 Painter、`estimate_quota` 一致性、本地时间/预设/精度/下钻/SQLite 报表、Monitor 5s 门闸与切页/关窗复位、静态字号与禁用 API 审计；S 报告 `197 passed; 0 failed` 可信。
- 缺口：未覆盖 P1-1（范围/通道变更派发 `CancelPeerInvite`、已兑换/已取消邀请隐藏）、P1-2（启用远程访问派发 `StartPeerServer`/`SetPeerRelayUrl`）、P1-3（`AgyQuotaUpdated`/`CodexRateLimitsUpdated` 触发 `quota_samples` 重查、重进 Usage 刷新）、P2-1（倒计时单任务/取消后停止）、P2-4（空白归一化提交）、P2-6（版本冲突重同步）；P2-7 静态审计对 `mod.rs` 实际失效。建议在修复 P1 时同步补回归测试，并修正 `PRODUCTION_FILES` 截取方式。

---

## 6. 审查员声明

本报告基于只读静态审查与 `git` 核对完成；未执行任何 `cargo`/`rustc` 命令，未修改任何业务源码，仅将本报告写入 `D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\215\REVIEW_R1.md`。
