# 工单 215 Round 2 增量复审报告（R-215 R2）

## 0. 审查对象与核验

| 项 | 值 |
| --- | --- |
| Worktree | `D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__215-feature-settings-extra` |
| 分支 | `wo/215-feature-settings-extra` |
| R1 审查 HEAD | `595b13d775882476db4d405137d27e290e68d828` |
| R2 交付 HEAD | `50695787f4619d0958068a3805baa837139578b8`（已用 `git rev-parse HEAD` 核对一致） |
| 增量范围（`595b13d7..50695787`） | `mod.rs`、`peers.rs`、`tests.rs`、`usage.rs`（`monitor.rs` / `qr.rs` 本轮未改动）；累计绝对基线 `2f8c9925..50695787` 仍严格为 `features/settings_extra/**` 6 个文件，零冻结父文件改动，`git status --porcelain` 为空 |
| 增量补丁核验 | `REVIEW_DIFF_R2_INCR.patch` 去除 CRLF 后与 `git diff 595b13d7..50695787` 的 SHA-256 完全一致（`225c9ff1…`） |
| 主监督 S 串行复验（引用，本审查员未重跑） | `rustfmt --edition 2024 --check` exit 0；`cargo check -p workbench-app-nsh --bins --tests --locked` 0 告警；连续 3 轮多线程 `cargo test -p workbench-app-nsh --locked` 全绿 **`201 passed; 0 failed`**（较 R1 新增 4 条 R2 回归单测） |

> 纪律声明：本轮全程未运行任何 `cargo` / `rustc` 命令，未修改任何业务源码；仅只读查码、`git diff` / 哈希核验与 `rg` 检索，并写入本报告。

---

## 1. 审查结论

**Verdict: `approve_with_notes`**

**P0: 0 / P1: 0 / P2: 4**

- Round 1 的 **3 项 P1 全部闭环**，实现方式与主监督点名的验收条件一致，并有新增回归单测覆盖；
- Round 1 的 **8 项 P2 中 6 项完整修复、2 项主体修复并仅余边界小项**；
- 未发现新引入的 P0/P1、编译告警或全局红线回归；
- 仅余 4 项非阻塞 P2（详见 §3），建议后续顺手收口，不阻塞本单合入。

---

## 2. Round 1 问题闭环核验

### 2.1 P1 闭环（全部通过）

| 编号 | 要求 | 核验结果 | 证据 |
| --- | --- | --- | --- |
| **P1-1** | `invalidate_active_permissioned_invite` 派发 `CancelPeerInvite` + 全部范围/通道/地址/开关入口接入 + `is_permissioned_invite_active` 过滤所有 `last_cancelled_invite`（不区分 bool）及已兑换 `source_invite_id` | **已闭环** | `peers.rs:1045-1082` `is_permissioned_invite_active` / `active_permissioned_invite`：过滤 `invalidated_invite_id`、任意 `last_cancelled_invite` 命中、`peer_grants.source_invite_id` 命中；`peers.rs:1421-1456` `invalidate_active_permissioned_invite` 设置本地失效 ID/隐藏 QR/停倒计时并派发 `UiCommand::CancelPeerInvite`；入口已接入：通道切换 `select_peer_share_channel`（`:1549`）、远程访问关闭（`:1466`）、中继保存（`:1601`）、自定义地址保存/清空（`:1604-1654`）、限制范围开关（`:3385-3390`）、工作区/引擎/模型/预设/能力位切换与手动模型添加（`:3548`/`:3615`/`:3689`/`:3760`/`:3874`/`:3917`）；`render_pairing_qr_core` 改用 `active_permissioned_invite`；观察者对 `PeerInviteCancelled`（任意 `cancelled`）与 `PeerGrantUpdated.source_invite_id` 命中均立即置 `invalidated_invite_id`。新增 `p1_1_...` 单测覆盖通道切换、中继保存、自定义地址保存/清空、`cancelled=false` 隐藏与停止倒计时、已兑换邀请隐藏。 |
| **P1-2** | 启用时解析绑定地址派发 `StartPeerServer`、按配置恢复 `SetPeerRelayUrl`，无地址给明确 Warning，关闭时取消邀请并隐藏二维码 | **已闭环** | `peers.rs:1458-1546` `toggle_remote_access_enabled`：启用先持久化偏好，再按 `peer_server_listen_addr` 或首个 `tailnet_ips:41234` 派发 `StartPeerServer { addr, allow_loopback_for_test: false }`，配置了 `peer_relay_url` 时派发 `SetPeerRelayUrl`；两者皆无时弹 `ToastTone::Warning` 明确提示；关闭派发 `RemoteAccessEnabled(false)`（父级 `dispatch.rs:3908-3913` 负责 `StopPeerServer`）并调用 `invalidate_active_permissioned_invite`、隐藏 QR、停倒计时。新增 `p1_2_...` 单测验证直连地址、Tailnet 回退、双无 Warning、关闭取消邀请与 `StartPeerServer`/`SetPeerRelayUrl` 派发。 |
| **P1-3** | `AgyQuotaUpdated`/`CodexRateLimitsUpdated`/`InitialStateLoaded` 在 Usage 页驱动 `requery_usage_page` 重查 `quota_samples`；切页重进自动刷新不再被 `loaded_once` 永久锁死 | **已闭环** | `mod.rs:393-425` 观察者监听 `AgyQuotaUpdated` / `CodexRateLimitsUpdated` / `InitialStateLoaded`，在 `settings_open && section == Usage` 时置 `pending_quota_requery=true` 并 `bump_usage_requery()`；新增 `mod.rs:353-371` effect 消费 pending 并调用 `requery_usage_page`（重查 `quota_samples` + 报表）；`usage.rs` 以 `active_in_usage_section` + `pending_quota_requery` + `quota_requery_count` 取代永久 `loaded_once`，离开/关闭时 `cancel_background_work` 复位，重进前 effect `mod.rs:328-352` 在 `!active && !scanning && !querying` 时自动 `refresh_usage_page`。新增 `p1_3_...` 单测验证三类事件各触发一次 requery、离开后不重查、重进自动刷新。 |

### 2.2 R1 P2 闭环/改善情况

| R1 编号 | 状态 | 说明 |
| --- | --- | --- |
| P2-1 单任务倒计时 + 过滤已取消/已兑换 | **基本闭环（余 1 边界）** | `PeersPageState` 新增 `countdown_running`/`countdown_generation` 单任务守卫（`mod.rs:280-332`），`transient_rev` 多次变化不再重复 spawn（测试验证代际不变）；`should_run_any_pairing_countdown` 纳入 `last_cancelled_invite`/`peer_grants`/`invalidated_invite_id`。余：自然过期最终 tick 未 `bump_local`（见 §3 P2-1）。 |
| P2-2 手动模型 UI | **已闭环** | `render_grant_scope_editor` 每个已选引擎下新增手动模型输入（`mono_font >= 13`）+「添加模型」按钮（`ui_font >= 15`），配对生成器与行内编辑双模式复用 `add_manual_model`，成功清空输入并刷新，失败写入对应错误区；生成器模式成功后调用 `invalidate_active_permissioned_invite`。`manual_model_inputs`/`edit_manual_model_inputs` 已实际使用。 |
| P2-3 敏感状态清理 / 轮换后隐藏 Token | **已闭环** | 确认轮换时同步 `mcp_token_revealed = false`（`peers.rs:5930-5936`）；`on_leave_or_close` 清空 `pairing_code_input`、关闭行内授权编辑与错误、复位两个草稿的 `allow_read_file_bytes`、停止并推进倒计时代际（`peers.rs:1290-1308`）；新增单测覆盖离开清理。 |
| P2-4 `DraftFieldGuard` 空白归一化 | **已闭环** | `save_peer_relay_url` 先 `trim` 再 `on_user_edit` + `begin_submit`（`peers.rs:1582-1602`）；`save_mcp_bridge_port` 先校验取 `port` 再 `normalized = port.to_string()` 后 `on_user_edit` + `begin_submit`（`peers.rs:1656-1680`）；新增测试验证服务端规范化回显后 `pending_submit`/`dirty` 均清零。 |
| P2-5 Peers 小项 | **已闭环（附带 1 观察项）** | 同通道点击严格 no-op（`select_peer_share_channel` 先比较当前值）；`generate_permissioned_pairing_code` 前置 `remote_access_enabled` 防御性校验并反馈；首次进入 Peers 时 `refresh_peers_section_data` 自动触发 `probe_tailnet_async`。观察项：`try_os().is_none()` 分支不再同步发现 IP（见 §3 P2-3）。 |
| P2-6 乐观版本冲突重同步 | **已闭环** | `Error` 中 `UpdatePeerGrant` 的 `version_conflict`/`版本冲突` 置 `editing_grant_needs_version_resync` 并 `bump_peer_resync()`，新增 effect 派发 `ListPeerGrants`；`PeerGrantsLoaded` 观察者在 resync 标志下按最新 grant（或缺失置 v0/default）刷新 `editing_grant_expected_version` 与草稿并给出“已同步最新权限版本”反馈；新增单测覆盖冲突→`ListPeerGrants`→`PeerGrantsLoaded` 全链路；各编辑切换（限制范围/工作区/引擎/模型/预设/能力位/手动模型）均清空 `editing_grant_error`。 |
| P2-7 静态审计截断 `mod.rs` | **已闭环** | `tests.rs:1419-1441` 新增 `extract_production_lines`：仅跳过 `#[cfg(test)] mod tests;` 两行声明，遇内联 `#[cfg(test)] mod ... {` 才停止；两处静态测试均加 `mod_rs_scanned_lines > 200` 防截断回归断言（`mod.rs` 共 599 行，实际扫描约 597 行）。 |
| P2-8 Usage/Monitor/测试小项 | **主体闭环（余小项）** | Usage 额度卡新增 `detail_hint`（`estimate.tooltip_text` 或无法反推说明，`ui_font`）；Monitor effect 的 `allowed` 与 `reconcile_lifecycle` 纳入 `automation_disable_polling`，避免自动化模式下假“实时开启”；`MemoryTelemetryUpdated` 仅在 `app_private_ws_bytes > 0` 时打点刷新。余：额度 key 格式串仍未与 composer specs 做交叉断言、QR 仍无完整矩阵/解码向量（见 §3 P2-4）。 |

---

## 3. 本轮剩余 P2（4 项，均非阻塞）

### P2-1 倒计时自然过期的最后一个 tick 未触发重绘
- **位置**：`mod.rs:316-323`（计数循环 `if !still_active { ... break; } rt_tick.bump_local();`）。
- **现象**：当倒计时因 TTL 到期使 `still_active == false` 时，循环仅在代际匹配时把 `countdown_running` 置 false 后直接 `break`，没有 `bump_local()`；最后一次成功渲染发生在 `now < expires_at_ms` 的上一秒，界面可能停在「剩 00:00」或仍按未过期渲染二维码卡片，直到其他无关状态触发重绘（设置窗聚焦时主窗顶栏常不采样，可能持续较久）。
- **建议**：在 `!still_active` 分支中，若 `st.countdown_generation == my_gen`，置 `countdown_running=false` 后仍调用一次 `rt_tick.bump_local()`（或仅在由 active→inactive 转换时 bump），确保过期态即时落屏。

### P2-2 兼容 `sbpair1:` 旧配对码未纳入远程访问关闭/隐藏生命周期
- **位置**：`peers.rs:1466-1475`（关闭分支只处理 v2 邀请与 QR）、`peers.rs:4022`/`:4278`（高级卡始终展示 `last_pairing_code` 与生成按钮）、`peers.rs:1098`（`should_run_any_pairing_countdown` 的 `legacy_active` 未看 `remote_access_enabled`）。
- **现象**：R1 之后 v2 邀请已完整失效；但旧版 `sbpair1:` 码仍保存在 `transient.last_pairing_code`，关闭远程访问时不会隐藏/作废，偏离基线 `toggle_remote_access_enabled`（`issued_pairing_code = None`）与 `generate_pairing_code` 的 `remote_access_enabled` 守卫。用户若在关闭前生成过 `sbpair1:` 码，关闭后仍可在高级卡看到/复制、重新展开高级卡时 legacy 倒计时仍可能重启；在 TTL 内重新启用并启动 PeerServer 后旧码又可被使用。
- **建议**：在 runtime 记录 `invalidated_legacy_pairing_code_id`（或在关闭/离开时令 legacy 展示与倒计时统一失效），关闭远程访问时隐藏旧码并禁止倒计时；给「生成 sbpair1 配对码」按钮补 `remote_access_enabled` 守卫（与 `generate_permissioned_pairing_code` 对齐）。

### P2-3 Headless 探测分支与首次启动默认启用观察项
- **位置**：`peers.rs:1869-1875`（`probe_tailnet_async` 的 `try_os().is_none()` 分支不再调用 `discover_tailnet_ips()`）。
- **现象**：R1 时 headless 分支会同步发现 Tailnet IP，本轮改为直接标记 `tailnet_probed_once=true` 且保持空列表（推测为避免新增自动探测在测试中触发外部命令）。真实桌面 `try_os().is_some()` 仍走后台线程不受影响；测试已手动注入 `tailnet_ips`。若存在非 OS 但需要真实 Tailnet 发现能力的运行形态，该分支会缺失结果。
- **附注（与基线一致，仅提示）**：首次启动默认 `remote_access_enabled=true` 且 `peer_server_listen_addr` 为空时，仍需用户切换一次开关或保存中继才会派发 `StartPeerServer`；基线同样如此，若 NSH 期望“默认即监听”可后续在进入 Peers 且 `tailnet_ips` 就绪/配置了中继时补一次幂等启动。

### P2-4 覆盖与细节收口
- 额度缓存键 `agy_quota_backcalc_key` / `codex_quota_backcalc_key`（`usage.rs:344`/`:349`）仍手写与 `features::composer` 相同格式串，建议补一条断言 `build_agy_quota_backcalc_specs` / `build_codex_quota_backcalc_specs` 产出的 `cache_key` 与二者一致，防止 composer 侧格式演进时静默退化为「反推待采样」。
- QR 单测（`tests.rs:563`）仍为结构性校验，未包含固定 payload 的完整矩阵/解码向量；当前实现经表值/格式位/RS/掩码核对无错，建议后续补一条紧凑矩阵断言。
- `CoreEvent::PeerInviteCancelled` 观察者统一写反馈「已取消待配对邀请」，在保存自定义地址/中继同时作废旧码的场景会覆盖调用方更具体的「旧配对码已作废」文案（仅文案精度，无功能影响）。

---

## 4. 回归红线与隔离复核

- **改动白名单**：R2 仅 `features/settings_extra/{mod,peers,tests,usage}.rs`；累计基线仍 6 文件全在允许子树；零冻结父文件改动。
- **字号铁律**：生产文件显式 `.text_size(px(...))` 仅 `px(17.)` / `px(28.)`；其余全部经 `ui_font = typo.ui_sm_size.max(15.)` / `title_font = typo.ui_size.max(15.)` / `mono_font = typo.code_size.max(13.)`；新增手动模型输入使用 `mono_font`（`>=13`），按钮/说明使用 `ui_font`（`>=15`）。
- **单写者**：5 个生产文件无 `store.model.borrow_mut()`；新逻辑仍全部经 `UiIntent`/`UiCommand` 修改业务模型，未触碰 `store.model` 写入口。
- **零 panic 类**：`rg` 复核生产文件无 `.unwrap()` / `.expect(` / `panic!` / `todo!` / `unimplemented!` / `unreachable!`；新增逻辑无新增无保护索引。
- **非流式订阅**：观察者仍忽略流式 delta，仅对指定非流式事件置脏/派发重查；无每 token 全页重算。
- **Monitor 5s 守卫**：本轮未改 `monitor.rs`，`mod.rs` 在既有 `!shutdown && effective(...)` 基础上把 `automation_off` 纳入 `allowed` 与 `reconcile_lifecycle`，并保持 `monitor_live_enabled` 复位与代际失效；切页/关窗立即取消语义保持不变。`MemoryTelemetryUpdated` 打点条件改为 `app_private_ws_bytes > 0`，避免空采样刷新。
- **测试可信度**：新增 4 条回归单测直接覆盖 R1 三项 P1 与 P2-1/3/4/5/6/7；`TestHarness::run_with_prefs` 在测试内拦截偏好补丁以隔离全局/磁盘偏好副作用，行为与生产 `apply_preference_patch` 关键语义一致（远端关闭仍派发 `StopPeerServer`）。

---

## 5. 审查员声明

本报告基于 R2 HEAD `50695787f4619d0958068a3805baa837139578b8` 与 `595b13d7..50695787` 增量 diff 的只读静态复核；未执行任何 `cargo`/`rustc` 命令，未修改任何业务源码，仅写入 `D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\215\REVIEW_R2.md`。
