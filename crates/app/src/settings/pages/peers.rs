use std::collections::{BTreeMap, BTreeSet};

use gpui::{
    Bounds, Context, InteractiveElement, IntoElement, ParentElement, Pixels, SharedString,
    StatefulInteractiveElement, Styled, Window, canvas, div, fill, point,
    prelude::FluentBuilder as _, px, rgb, size, svg,
};
use gpui_component::input::Input;
use gpui_kit_assets::IconName;
use workbench_core::model::{HarnessKind, ModelOption, PeerConnectionStatus};
use workbench_core::peer::grant::{
    PeerCapabilities, PeerCapabilityKind, PeerGrantDraft, PeerPermissionGrant,
    decode_pairing_v2_code, is_pairing_v2_code_prefix, validate_grant_draft,
};
use workbench_core::peer::{
    IssuedPairingCode, decode_pairing_code, is_pairing_v1_code_prefix,
};
use workbench_core::store::unix_epoch_ms;
use workbench_core::theme::SignalPriority;

use crate::settings::qr::{QR_QUIET_ZONE_MODULES, QrCode};
use crate::settings::state::{PeerShareChannel, PeersSettingsTab};
use crate::settings::{SettingsSection, SettingsSnapshot, SettingsWindow};
use crate::sidebar::peer_panel::{
    format_pairing_countdown, format_short_fingerprint, render_peer_status_dot,
    render_transport_badge, small_copy_button,
};
use crate::theme::GpuiTheme;

use super::{
    render_choice_pill, render_hairline_panel, render_kv_row, render_section_card,
    render_segmented_tray,
};

/// Canonical engine display order inside the permissioned pairing & grant editors (`WO-119A-2`).
pub const GRANT_HARNESS_ORDER: [HarnessKind; 3] =
    [HarnessKind::Codex, HarnessKind::Agy, HarnessKind::Pi];

/// Ready-to-paste Chinese AI deployment prompt for `p4d-relay` (`WO-136`).
///
/// Strictly matches the real CLI flags in `crates/relay/src/main.rs` and WebSocket routes in
/// `crates/relay/src/protocol.rs`.
pub const SELF_HOSTED_RELAY_AI_PROMPT: &str = "\
请帮我在这台 Linux VPS 上部署 Pocket4D 的自建加密中转服务 `p4d-relay`（不透明 WSS 中继，业务流量由设备间端到端 mTLS 加密，注册阶段采用绑定 `--relay-host` 的 Ed25519 挑战签名校验，无需额外静态 Token 参数）。

请按以下步骤执行并逐步验证：

1. **下载或安装 `p4d-relay` 二进制**
   - 检查系统架构（`uname -m`），从 Pocket4D GitHub Releases 下载对应架构的 `p4d-relay` 可执行文件（或从仓库通过 `cargo build --release -p workbench-relay --bin p4d-relay` 编译）。
   - 安装到 `/usr/local/bin/p4d-relay` 并赋予执行权限（`chmod +x /usr/local/bin/p4d-relay`），运行 `p4d-relay --help` 确认可用。

2. **准备域名与 HTTPS/WSS 证书（二选一）**
   - 注意：`--relay-host <你的域名>` 必须与最终客户端填写的 `wss://<你的域名>` 域名完全一致（Ed25519 注册签名强绑定该主机名）。
   - **方案 A（推荐 · `p4d-relay` 直接终止 TLS，监听 443）**：
     - 使用 `certbot` 或 `acme.sh` 为 `<你的域名>` 申请 Let's Encrypt 证书，拿到 `fullchain.pem` 与 `privkey.pem`。
     - 启动参数示例：
       `p4d-relay --listen 0.0.0.0:443 --relay-host <你的域名> --tls-cert /etc/letsencrypt/live/<你的域名>/fullchain.pem --tls-key /etc/letsencrypt/live/<你的域名>/privkey.pem --max-global-conns 1024 --max-tunnels-per-slot 32 --idle-timeout-secs 120 --heartbeat-interval-secs 25`
   - **方案 B（通过 Caddy / Nginx 反向代理 443）**：
     - 由 Caddy 或 Nginx 监听公网 443 并自动签发 HTTPS 证书，将以下 WebSocket 路径完整反代到本机回环 `127.0.0.1:8443`（务必保留 `Upgrade`、`Connection` 与 `x-workbench-tunnel-token` 头，且调大读取超时）：
       - `/register`（主机控制面注册）
       - `/dial` 与 `/dial/*`（发起数据隧道）
       - `/tunnel/*`（数据面二进制转发）
     - `p4d-relay` 仅绑定回环：`--listen 127.0.0.1:8443 --relay-host <你的域名>`，配合内部 PEM 证书（`--tls-cert` + `--tls-key`）或仅限本机回环反代时启用 `--allow-plaintext-ws-for-test`（严禁将明文端口暴露到 `0.0.0.0`）。

3. **配置 `systemd` 守护进程**
   - 创建 `/etc/systemd/system/p4d-relay.service`（若采用方案 A 绑定 443 且非 root 运行，请添加 `AmbientCapabilities=CAP_NET_BIND_SERVICE`），配置 `Restart=always`、`RestartSec=3`。
   - 执行 `systemctl daemon-reload && systemctl enable --now p4d-relay` 并检查 `systemctl status p4d-relay` 与 `journalctl -u p4d-relay -n 30`。

4. **配置防火墙并验证连通性**
   - 放行 TCP 443 端口（如 `ufw allow 443/tcp`；若使用 ACME HTTP-01 验证同时放行 80/tcp）。
   - 验证 `wss://<你的域名>/register` 可正常完成 WebSocket 握手并收到服务端下发的 `register_challenge` JSON 消息。

5. **返回结果**
   - 部署验收通过后，请直接把最终可粘贴回 Pocket4D「设置 → 远程访问 → 自建加密中转」的地址以 `wss://<你的域名>` 格式发给我。";

/// Quick capability presets presented in the restricted-scope fine-tuning panel (`WO-119A-2` / `WO-136`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerGrantPreset {
    ReadOnly,
    Collaborate,
    FullControl,
}

impl PeerGrantPreset {
    pub const ALL: [Self; 3] = [Self::ReadOnly, Self::Collaborate, Self::FullControl];

    pub const fn label(self) -> &'static str {
        match self {
            Self::ReadOnly => "仅查看",
            Self::Collaborate => "协作开发",
            Self::FullControl => "完整控制",
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::ReadOnly => "只读浏览会话、文件、Diff、附件、工具输出与用量",
            Self::Collaborate => "允许新建会话、发送消息、引导执行与停止运行",
            Self::FullControl => {
                "开放全部 17 项基础能力（含审批、提问、配置、上传与子任务委派；文件原件读取需单独勾选）"
            }
        }
    }

    pub const fn capabilities(self) -> PeerCapabilities {
        match self {
            Self::ReadOnly => PeerCapabilities::read_only(),
            Self::Collaborate => {
                let mut caps = PeerCapabilities::read_only();
                caps.allow_create_thread = true;
                caps.allow_send = true;
                caps.allow_steer = true;
                caps.allow_stop = true;
                caps
            }
            Self::FullControl => PeerCapabilities::all(),
        }
    }

    pub fn detect(caps: &PeerCapabilities) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|preset| &preset.capabilities() == caps)
    }
}

/// Human-readable capability tier label for summaries and badges.
pub fn capability_preset_label(caps: &PeerCapabilities) -> &'static str {
    match PeerGrantPreset::detect(caps) {
        Some(preset) => preset.label(),
        None => "自定义权限",
    }
}

/// Coarse read-only vs read-write tag displayed on paired peer grant badges.
pub fn peer_grant_read_write_tag(caps: &PeerCapabilities) -> &'static str {
    if caps.allow_create_thread
        || caps.allow_send
        || caps.allow_steer
        || caps.allow_stop
        || caps.allow_change_config
        || caps.allow_resolve_approval
        || caps.allow_answer_question
        || caps.allow_upload
        || caps.allow_delegate
        || caps.allow_watch
    {
        "读写"
    } else {
        "只读"
    }
}

/// Toggles one fine-grained boolean capability bit on [`PeerCapabilities`].
pub fn toggle_capability_bit(caps: &mut PeerCapabilities, cap: PeerCapabilityKind) {
    match cap {
        PeerCapabilityKind::ListThreads => caps.allow_list_threads = !caps.allow_list_threads,
        PeerCapabilityKind::ReadThread => caps.allow_read_thread = !caps.allow_read_thread,
        PeerCapabilityKind::CreateThread => caps.allow_create_thread = !caps.allow_create_thread,
        PeerCapabilityKind::Send => caps.allow_send = !caps.allow_send,
        PeerCapabilityKind::Steer => caps.allow_steer = !caps.allow_steer,
        PeerCapabilityKind::Stop => caps.allow_stop = !caps.allow_stop,
        PeerCapabilityKind::ChangeConfig => caps.allow_change_config = !caps.allow_change_config,
        PeerCapabilityKind::ResolveApproval => {
            caps.allow_resolve_approval = !caps.allow_resolve_approval
        }
        PeerCapabilityKind::AnswerQuestion => {
            caps.allow_answer_question = !caps.allow_answer_question
        }
        PeerCapabilityKind::ReadFiles => caps.allow_read_files = !caps.allow_read_files,
        PeerCapabilityKind::ReadFileBytes => {
            caps.allow_read_file_bytes = !caps.allow_read_file_bytes
        }
        PeerCapabilityKind::ReadDiff => caps.allow_read_diff = !caps.allow_read_diff,
        PeerCapabilityKind::Upload => caps.allow_upload = !caps.allow_upload,
        PeerCapabilityKind::ReadAttachment => {
            caps.allow_read_attachment = !caps.allow_read_attachment
        }
        PeerCapabilityKind::ReadToolOutput => {
            caps.allow_read_tool_output = !caps.allow_read_tool_output
        }
        PeerCapabilityKind::ViewUsage => caps.allow_view_usage = !caps.allow_view_usage,
        PeerCapabilityKind::Delegate => caps.allow_delegate = !caps.allow_delegate,
        PeerCapabilityKind::Watch => caps.allow_watch = !caps.allow_watch,
    }
}

const CAPABILITY_GROUPS: [(&str, &[(PeerCapabilityKind, &str)]); 3] = [
    (
        "浏览与读取",
        &[
            (PeerCapabilityKind::ListThreads, "会话列表"),
            (PeerCapabilityKind::ReadThread, "读取会话"),
            (PeerCapabilityKind::ReadFiles, "读取文件"),
            (PeerCapabilityKind::ReadFileBytes, "读取文件原件"),
            (PeerCapabilityKind::ReadDiff, "查看 Diff"),
            (PeerCapabilityKind::ReadAttachment, "读取附件"),
            (PeerCapabilityKind::ReadToolOutput, "工具输出"),
            (PeerCapabilityKind::ViewUsage, "查看用量"),
        ],
    ),
    (
        "对话与执行",
        &[
            (PeerCapabilityKind::CreateThread, "新建会话"),
            (PeerCapabilityKind::Send, "发送消息"),
            (PeerCapabilityKind::Steer, "引导执行"),
            (PeerCapabilityKind::Stop, "停止运行"),
            (PeerCapabilityKind::ChangeConfig, "修改配置"),
            (PeerCapabilityKind::Upload, "上传附件"),
        ],
    ),
    (
        "审批与协同",
        &[
            (PeerCapabilityKind::ResolveApproval, "处理审批"),
            (PeerCapabilityKind::AnswerQuestion, "回答提问"),
            (PeerCapabilityKind::Delegate, "委派子任务"),
            (PeerCapabilityKind::Watch, "监听状态"),
        ],
    ),
];

/// Fallback default model ID offered when a harness has no cached dynamic catalog yet.
fn fallback_default_model_id(harness: HarnessKind) -> String {
    ModelOption::default_catalog()
        .into_iter()
        .find(|m| m.harness == harness)
        .map(|m| m.id)
        .unwrap_or_else(|| match harness {
            HarnessKind::Codex => "gpt-5.4".to_string(),
            HarnessKind::Agy => "gemini-2.5-pro".to_string(),
            HarnessKind::Pi => "claude-sonnet-4".to_string(),
        })
}

fn default_models_for_harness(harness: HarnessKind) -> Vec<String> {
    let mut set: BTreeSet<String> = ModelOption::default_catalog()
        .into_iter()
        .filter(|m| m.harness == harness)
        .map(|m| m.id)
        .collect();
    if set.is_empty() {
        set.insert(fallback_default_model_id(harness));
    }
    set.into_iter().collect()
}

fn expected_full_models_for_harness(
    harness: HarnessKind,
    snap: Option<&SettingsSnapshot>,
) -> BTreeSet<String> {
    let mut set: BTreeSet<String> = snap
        .map(|s| {
            s.models_for_harness(harness)
                .into_iter()
                .map(|m| m.id)
                .collect()
        })
        .unwrap_or_default();
    if set.is_empty() {
        set.extend(default_models_for_harness(harness));
    }
    set
}

fn covers_all_expected_models(
    selected_models: &BTreeMap<HarnessKind, BTreeSet<String>>,
    snap: Option<&SettingsSnapshot>,
) -> bool {
    GRANT_HARNESS_ORDER.iter().all(|&harness| {
        let expected = expected_full_models_for_harness(harness, snap);
        selected_models
            .get(&harness)
            .is_some_and(|selected| expected.iter().all(|id| selected.contains(id)))
    })
}

/// Masks a self-hosted relay access token so full secrets are never shoulder-surfed in UI summaries (`WO-156`).
pub fn mask_relay_auth_token(token: &str) -> String {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 8 {
        "••••••••".to_string()
    } else {
        let tail: String = chars[chars.len() - 4..].iter().collect();
        format!("••••••••••••{tail}")
    }
}

/// Produces a semantic priority and Chinese connectivity summary for the self-hosted relay config area (`WO-156`).
pub fn describe_relay_connectivity(snap: &SettingsSnapshot) -> (SignalPriority, String) {
    let relay_url = snap.peer_relay_url.as_deref().map(str::trim).unwrap_or("");
    let has_token = snap
        .peer_relay_token
        .as_deref()
        .is_some_and(|t| !t.trim().is_empty());
    if relay_url.is_empty() {
        return (
            SignalPriority::Idle,
            "尚未配置自建中继：可粘贴 p4d-relay:// 链接一键导入，或手动填写中继 URL 后保存"
                .to_string(),
        );
    }
    if snap.peer_relay_connected {
        let auth_note = if has_token {
            "Token + Ed25519 双重鉴权"
        } else {
            "Ed25519 鉴权"
        };
        return (
            SignalPriority::Success,
            format!("连通性正常：已连接到 {relay_url}（{auth_note}）"),
        );
    }
    let status = snap
        .peer_relay_status_message
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Relay 连接中…");
    if status.contains("连接中") {
        (
            SignalPriority::Pending,
            format!("正在连接并验证自建中继 {relay_url}…"),
        )
    } else {
        (
            SignalPriority::Error,
            format!("连通性异常（{relay_url}）：{status}"),
        )
    }
}

/// Strictly validates a custom public `host:port` (or IPv6 `[addr]:port`) address (`WO-136`).
///
/// Rejects whitespace, scheme prefixes (`://`), port `0`, and malformed hostnames/IPs.
pub fn validate_custom_public_addr(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("请输入公网地址，例如 my.host.com:47821".to_string());
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err("公网地址不能包含空白字符，请输入 主机:端口 格式".to_string());
    }
    if trimmed.contains("://") {
        return Err("公网地址不需要协议前缀（如 https:// 或 wss://），请直接输入 主机:端口".to_string());
    }

    let (host, port_str) = if let Some(rest) = trimmed.strip_prefix('[') {
        let Some((ipv6_str, port_str)) = rest.split_once("]:") else {
            return Err("IPv6 地址必须使用 [地址]:端口 格式，例如 [2001:db8::1]:47821".to_string());
        };
        if ipv6_str.parse::<std::net::Ipv6Addr>().is_err() {
            return Err("方括号内不是有效的 IPv6 地址".to_string());
        }
        (ipv6_str, port_str)
    } else {
        let Some((host, port_str)) = trimmed.rsplit_once(':') else {
            return Err("请输入 主机:端口 格式，例如 my.host.com:47821".to_string());
        };
        if host.is_empty() || host.contains(':') {
            return Err("主机名格式无效（IPv6 请使用 [地址]:端口 格式）".to_string());
        }
        let valid_host = host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
            && !host.starts_with('.')
            && !host.ends_with('.')
            && !host.starts_with('-')
            && !host.ends_with('-')
            && !host.contains("..");
        if !valid_host {
            return Err("主机名包含非法字符，请输入有效域名或 IPv4 地址".to_string());
        }
        (host, port_str)
    };

    let port: u16 = port_str
        .parse()
        .map_err(|_| "端口必须是 1–65535 之间的整数".to_string())?;
    if port == 0 {
        return Err("端口不能为 0，请输入 1–65535 之间的有效端口".to_string());
    }
    let _ = host;
    Ok(trimmed.to_string())
}

/// Resolves `(endpoints_override, relay_url_override)` for pairing code generation based on
/// the active [`PeerShareChannel`] (`WO-136`).
pub fn resolve_channel_pairing_transport(
    channel: PeerShareChannel,
    snap: &SettingsSnapshot,
    tailnet_ips: &[String],
    custom_public_addr: Option<&str>,
) -> Result<(Option<Vec<String>>, Option<Option<String>>), String> {
    let listen_port = snap
        .peer_server_listen_addr
        .as_deref()
        .and_then(|s| s.parse::<std::net::SocketAddr>().ok())
        .map(|a| a.port())
        .unwrap_or(41234);

    match channel {
        PeerShareChannel::SelfHostedRelay => Ok((None, Some(snap.peer_relay_url.clone()))),
        PeerShareChannel::Lan => {
            let reachable = snap
                .peer_server_listen_addr
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|raw| {
                    if let Ok(sock) = raw.parse::<std::net::SocketAddr>() {
                        (!sock.ip().is_unspecified() && sock.port() > 0).then(|| raw.to_string())
                    } else if raw.starts_with("0.0.0.0:") || raw.starts_with("[::]:") || raw == "::"
                    {
                        None
                    } else {
                        Some(raw.to_string())
                    }
                });
            let Some(addr) = reachable else {
                return Err(
                    "当前未检测到可达的局域网直连监听地址（空或通配地址），无法生成「同一 Wi-Fi」配对码，请先启动可达监听或切换至自建加密中转"
                        .to_string(),
                );
            };
            Ok((Some(vec![addr]), Some(None)))
        }
        PeerShareChannel::Tailscale => {
            let eps: Vec<String> = tailnet_ips
                .iter()
                .filter_map(|raw| raw.parse::<std::net::IpAddr>().ok())
                .map(|ip| match ip {
                    std::net::IpAddr::V4(v4) => format!("{v4}:{listen_port}"),
                    std::net::IpAddr::V6(v6) => format!("[{v6}]:{listen_port}"),
                })
                .collect();
            if eps.is_empty() {
                return Err(
                    "未检测到本机 Tailscale Tailnet 地址，无法生成 Tailscale 配对码，请先登录 Tailscale 后点击「刷新检测」"
                        .to_string(),
                );
            }
            Ok((Some(eps), Some(None)))
        }
        PeerShareChannel::CustomAddress => {
            let Some(raw) = custom_public_addr else {
                return Err("请先填写并保存有效的自定义公网地址（主机:端口）".to_string());
            };
            let validated = validate_custom_public_addr(raw)?;
            Ok((Some(vec![validated]), Some(None)))
        }
    }
}

fn is_issued_invite_full_open(
    invite: &crate::settings::state::GeneratedPermissionedInvite,
    snap: &SettingsSnapshot,
) -> bool {
    let full_draft = PeerGrantDraftState::default().to_core_draft_for_snapshot(snap);
    if !full_draft.allowed_workspace_ids.is_empty() && invite.grant_digest == full_draft.digest_hex()
    {
        return true;
    }
    if let Ok(payload) = decode_pairing_v2_code(&invite.code) {
        let enabled_ws_count = snap.shared_workspaces.iter().filter(|w| w.enabled).count();
        let expected_models_count: usize = GRANT_HARNESS_ORDER
            .iter()
            .map(|&h| expected_full_models_for_harness(h, Some(snap)).len())
            .sum();
        let full_tags = PeerCapabilities::all().summary_tags();
        return payload.summary.workspace_count >= enabled_ws_count
            && enabled_ws_count > 0
            && payload.summary.harness_count >= GRANT_HARNESS_ORDER.len()
            && payload.summary.model_count >= expected_models_count
            && payload.summary.capability_tags == full_tags;
    }
    false
}

/// Interactive draft state shared between the permissioned pairing generator and the inline
/// paired-peer grant editor (`WO-119A-2` / `WO-136`).
///
/// Defaults to `restricted = false` (full open access to all enabled shared workspaces, all
/// engines & models, and `PeerCapabilities::all()`), expanding fine-grained selectors only when
/// the user opts into `限制访问范围`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerGrantDraftState {
    pub restricted: bool,
    pub selected_workspace_ids: BTreeSet<String>,
    pub selected_harnesses: BTreeSet<HarnessKind>,
    pub selected_models: BTreeMap<HarnessKind, BTreeSet<String>>,
    pub capabilities: PeerCapabilities,
    pub custom_caps_expanded: bool,
    pub expires_at_ms: Option<i64>,
}

impl Default for PeerGrantDraftState {
    fn default() -> Self {
        Self {
            restricted: false,
            selected_workspace_ids: BTreeSet::new(),
            selected_harnesses: BTreeSet::new(),
            selected_models: BTreeMap::new(),
            capabilities: PeerCapabilities::all(),
            custom_caps_expanded: false,
            expires_at_ms: None,
        }
    }
}

impl PeerGrantDraftState {
    pub fn from_grant(grant: &PeerPermissionGrant) -> Self {
        let mut selected_models = BTreeMap::new();
        for (harness, list) in &grant.allowed_models {
            let set: BTreeSet<String> = list
                .iter()
                .map(|m| m.trim().to_string())
                .filter(|m| !m.is_empty())
                .collect();
            if !set.is_empty() {
                selected_models.insert(*harness, set);
            }
        }
        // Re-editing a previously revoked grant MUST clear opt-in `allow_read_file_bytes` so
        // re-granting access requires an explicit fresh opt-in (`P1-R4-01`).
        let mut capabilities = grant.capabilities.clone();
        if grant.revoked_at_ms.is_some() {
            capabilities.allow_read_file_bytes = false;
        }
        let is_full_caps = capabilities == PeerCapabilities::all();
        let covers_all_harnesses = GRANT_HARNESS_ORDER
            .iter()
            .all(|h| grant.allowed_harnesses.contains(h));
        let covers_all_models = covers_all_expected_models(&selected_models, None);
        let restricted = !(is_full_caps && covers_all_harnesses && covers_all_models);
        let custom_caps_expanded = PeerGrantPreset::detect(&capabilities).is_none();
        Self {
            restricted,
            selected_workspace_ids: grant.allowed_workspace_ids.iter().cloned().collect(),
            selected_harnesses: grant.allowed_harnesses.iter().copied().collect(),
            selected_models,
            capabilities,
            custom_caps_expanded,
            expires_at_ms: grant.expires_at_ms,
        }
    }

    pub fn from_grant_for_snapshot(grant: &PeerPermissionGrant, snap: &SettingsSnapshot) -> Self {
        let mut state = Self::from_grant(grant);
        let enabled_ws: BTreeSet<&str> = snap
            .shared_workspaces
            .iter()
            .filter(|w| w.enabled)
            .map(|w| w.shared_workspace_id.as_str())
            .collect();
        let covers_all_ws = !enabled_ws.is_empty()
            && enabled_ws
                .iter()
                .all(|id| state.selected_workspace_ids.contains(*id));
        let is_full_caps = state.capabilities == PeerCapabilities::all();
        let covers_all_harnesses = GRANT_HARNESS_ORDER
            .iter()
            .all(|h| grant.allowed_harnesses.contains(h));
        let covers_all_models = covers_all_expected_models(&state.selected_models, Some(snap));
        state.restricted = !(is_full_caps
            && covers_all_harnesses
            && (enabled_ws.is_empty() || covers_all_ws)
            && covers_all_models);
        state
    }

    /// Resets opt-in `allow_read_file_bytes` after issuing an invite or completing pairing so
    /// subsequent pairing / invite re-generation always requires explicit opt-in (`P1-R4-01`).
    pub fn reset_read_file_bytes_for_next_pairing(&mut self) {
        self.capabilities.allow_read_file_bytes = false;
    }

    pub fn set_restricted(&mut self, restricted: bool, snap: &SettingsSnapshot) {
        self.restricted = restricted;
        // Scope mode changes MUST always reset opt-in `allow_read_file_bytes`, while preserving
        // the original 17 capability bits so `restricted: true -> false -> true` round-trips
        // never silently escalate a read-only or custom draft (`P1-R3-01` / `P1-R4-02`).
        self.capabilities.allow_read_file_bytes = false;
        if !restricted {
            self.custom_caps_expanded = false;
            return;
        }
        if self.selected_workspace_ids.is_empty() {
            for rec in snap.shared_workspaces.iter().filter(|w| w.enabled) {
                self.selected_workspace_ids
                    .insert(rec.shared_workspace_id.clone());
            }
        }
        if self.selected_harnesses.is_empty() {
            for harness in GRANT_HARNESS_ORDER {
                self.selected_harnesses.insert(harness);
                let entry = self.selected_models.entry(harness).or_default();
                if entry.is_empty() {
                    let catalog = snap.models_for_harness(harness);
                    if catalog.is_empty() {
                        for id in default_models_for_harness(harness) {
                            entry.insert(id);
                        }
                    } else {
                        for model in catalog {
                            entry.insert(model.id);
                        }
                    }
                }
            }
        }
    }

    pub fn toggle_workspace(&mut self, shared_workspace_id: &str) {
        let trimmed = shared_workspace_id.trim();
        if trimmed.is_empty() {
            return;
        }
        if !self.selected_workspace_ids.remove(trimmed) {
            self.selected_workspace_ids.insert(trimmed.to_string());
        }
        // Workspace scope mutations always reset opt-in binary file reads (`P1-R3-01`).
        self.capabilities.allow_read_file_bytes = false;
    }

    pub fn toggle_harness(&mut self, harness: HarnessKind, catalog_models: &[ModelOption]) {
        if self.selected_harnesses.remove(&harness) {
            return;
        }
        self.selected_harnesses.insert(harness);
        let entry = self.selected_models.entry(harness).or_default();
        if entry.is_empty()
            && let Some(first) = catalog_models.first()
        {
            entry.insert(first.id.clone());
        }
    }

    pub fn toggle_model(&mut self, harness: HarnessKind, model_id: &str) {
        let trimmed = model_id.trim();
        if trimmed.is_empty() {
            return;
        }
        let entry = self.selected_models.entry(harness).or_default();
        if !entry.remove(trimmed) {
            entry.insert(trimmed.to_string());
            self.selected_harnesses.insert(harness);
        }
    }

    pub fn add_manual_model(
        &mut self,
        harness: HarnessKind,
        raw_model_id: &str,
    ) -> Result<(), String> {
        let trimmed = raw_model_id.trim();
        if trimmed.is_empty() {
            return Err("请输入有效的模型 ID".to_string());
        }
        if trimmed.len() > 256 || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err("模型 ID 含非法控制字符或超过 256 字符限制".to_string());
        }
        self.selected_harnesses.insert(harness);
        self.selected_models
            .entry(harness)
            .or_default()
            .insert(trimmed.to_string());
        Ok(())
    }

    pub fn apply_preset(&mut self, preset: PeerGrantPreset) {
        // Switching presets always resets `allow_read_file_bytes` to `false` (`P1-R3-01`).
        self.capabilities = preset.capabilities();
    }

    pub fn toggle_capability(&mut self, cap: PeerCapabilityKind) {
        toggle_capability_bit(&mut self.capabilities, cap);
    }

    pub fn selected_model_count(&self) -> usize {
        self.selected_harnesses
            .iter()
            .map(|h| self.selected_models.get(h).map_or(0, BTreeSet::len))
            .sum()
    }

    pub fn to_core_draft(&self) -> PeerGrantDraft {
        if !self.restricted {
            let mut allowed_models = BTreeMap::new();
            for harness in GRANT_HARNESS_ORDER {
                let mut set: BTreeSet<String> = default_models_for_harness(harness)
                    .into_iter()
                    .collect();
                if let Some(extra) = self.selected_models.get(&harness) {
                    set.extend(extra.iter().cloned());
                }
                allowed_models.insert(harness, set.into_iter().collect());
            }
            return PeerGrantDraft {
                allowed_workspace_ids: self.selected_workspace_ids.iter().cloned().collect(),
                allowed_harnesses: GRANT_HARNESS_ORDER.to_vec(),
                allowed_models,
                capabilities: PeerCapabilities::all(),
                expires_at_ms: self.expires_at_ms,
            };
        }

        let mut allowed_models = BTreeMap::new();
        for &harness in &self.selected_harnesses {
            let models: Vec<String> = self
                .selected_models
                .get(&harness)
                .map(|set| set.iter().cloned().collect())
                .unwrap_or_default();
            if !models.is_empty() {
                allowed_models.insert(harness, models);
            }
        }
        PeerGrantDraft {
            allowed_workspace_ids: self.selected_workspace_ids.iter().cloned().collect(),
            allowed_harnesses: self.selected_harnesses.iter().copied().collect(),
            allowed_models,
            capabilities: self.capabilities.clone(),
            expires_at_ms: self.expires_at_ms,
        }
    }

    pub fn to_core_draft_for_snapshot(&self, snap: &SettingsSnapshot) -> PeerGrantDraft {
        if !self.restricted {
            let mut ws_set: BTreeSet<String> = snap
                .shared_workspaces
                .iter()
                .filter(|w| w.enabled)
                .map(|w| w.shared_workspace_id.clone())
                .collect();
            if ws_set.is_empty() {
                ws_set.extend(self.selected_workspace_ids.iter().cloned());
            }

            let mut allowed_models = BTreeMap::new();
            for harness in GRANT_HARNESS_ORDER {
                let mut model_set: BTreeSet<String> = snap
                    .models_for_harness(harness)
                    .into_iter()
                    .map(|m| m.id)
                    .collect();
                if model_set.is_empty() {
                    model_set.extend(default_models_for_harness(harness));
                }
                if let Some(extra) = self.selected_models.get(&harness) {
                    model_set.extend(extra.iter().cloned());
                }
                allowed_models.insert(harness, model_set.into_iter().collect());
            }

            return PeerGrantDraft {
                allowed_workspace_ids: ws_set.into_iter().collect(),
                allowed_harnesses: GRANT_HARNESS_ORDER.to_vec(),
                allowed_models,
                capabilities: PeerCapabilities::all(),
                expires_at_ms: self.expires_at_ms,
            };
        }

        self.to_core_draft()
    }

    /// Validates this draft locally and through Core's `validate_grant_draft`, returning
    /// user-facing missing-item messages on failure.
    pub fn validate(&self) -> Result<PeerGrantDraft, Vec<String>> {
        if !self.restricted {
            let draft = self.to_core_draft();
            if draft.allowed_workspace_ids.is_empty() {
                return Err(vec!["请至少勾选 1 个已共享的工作区".to_string()]);
            }
            return validate_grant_draft(&draft).map_err(|err| vec![err.to_string()]);
        }

        let mut missing = Vec::new();
        if self.selected_workspace_ids.is_empty() {
            missing.push("请至少勾选 1 个已共享的工作区".to_string());
        }
        if self.selected_harnesses.is_empty() {
            missing.push("请至少勾选 1 个允许的引擎".to_string());
        } else {
            for &harness in &self.selected_harnesses {
                let count = self.selected_models.get(&harness).map_or(0, BTreeSet::len);
                if count == 0 {
                    missing.push(format!(
                        "请为 {} 至少选择或录入 1 个白名单模型",
                        harness.label()
                    ));
                }
            }
        }
        if !missing.is_empty() {
            return Err(missing);
        }
        validate_grant_draft(&self.to_core_draft()).map_err(|err| vec![err.to_string()])
    }

    pub fn validate_for_snapshot(&self, snap: &SettingsSnapshot) -> Result<PeerGrantDraft, Vec<String>> {
        if !self.restricted {
            let draft = self.to_core_draft_for_snapshot(snap);
            if draft.allowed_workspace_ids.is_empty() {
                return Err(vec![
                    "当前尚无已启用共享的工作区，请先前往「工作区」页开启项目共享白名单。".to_string(),
                ]);
            }
            return validate_grant_draft(&draft).map_err(|err| vec![err.to_string()]);
        }
        self.validate()
    }

    pub fn summary_line(&self) -> String {
        if !self.restricted {
            return "默认完全开放（全部已共享工作区 · 全部引擎与模型 · 完整控制 · 原件读取已关闭）"
                .to_string();
        }
        let base = format!(
            "已选 {} 个工作区 · {} 个引擎 · {} 个模型 · {}",
            self.selected_workspace_ids.len(),
            self.selected_harnesses.len(),
            self.selected_model_count(),
            capability_preset_label(&self.capabilities)
        );
        if self.capabilities.allow_read_file_bytes {
            format!("{base} · 已开启文件原件读取")
        } else {
            base
        }
    }
}

/// Real-time local preview produced from user-pasted `p4dpair2:` / `p4dpair1:` (and legacy
/// `sbpair2:` / `sbpair1:` / `wbpair2:` / `wbpair1:`) pairing codes.
///
/// Security invariant: deliberately omits `secret` and `nonce` fields so secrets can never be
/// formatted or rendered anywhere in UI previews or logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairingCodePreview {
    Empty,
    ValidV2 {
        invite_id: String,
        host_id: String,
        display_name: String,
        fingerprint_prefix_12: String,
        workspace_count: usize,
        harness_count: usize,
        model_count: usize,
        capability_summary: String,
        grant_digest_prefix_12: String,
        expires_at_ms: i64,
        expired: bool,
        has_relay: bool,
        endpoint_count: usize,
    },
    ValidV1 {
        host_id: String,
        display_name: String,
        fingerprint_prefix_12: String,
        expires_at_ms: i64,
        expired: bool,
        has_relay: bool,
        endpoint_count: usize,
    },
    Invalid {
        message: String,
    },
}

fn prefix_12(hex: &str) -> String {
    hex.chars().take(12).collect()
}

fn format_capability_tags(tags: &[String]) -> String {
    if tags.is_empty() {
        return "无能力标签".to_string();
    }
    tags.iter()
        .map(|tag| match tag.as_str() {
            "browse" => "浏览",
            "execute" => "执行",
            "approve" => "审批",
            other => other,
        })
        .collect::<Vec<_>>()
        .join(" / ")
}

/// Locally parses a pasted `p4dpair2:` / `p4dpair1:` (or legacy `sbpair2:` / `sbpair1:` /
/// `wbpair2:` / `wbpair1:`) pairing code for live UI verification without leaking any embedded
/// secret or nonce (`WO-119A-2`/`WO-130`).
pub fn parse_pairing_code_preview(raw: &str, now_ms: i64) -> PairingCodePreview {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return PairingCodePreview::Empty;
    }
    if is_pairing_v2_code_prefix(trimmed) {
        match decode_pairing_v2_code(trimmed) {
            Ok(payload) => PairingCodePreview::ValidV2 {
                invite_id: payload.invite_id,
                host_id: payload.issuer_host_id,
                display_name: payload.issuer_display_name,
                fingerprint_prefix_12: prefix_12(&payload.issuer_fp),
                workspace_count: payload.summary.workspace_count,
                harness_count: payload.summary.harness_count,
                model_count: payload.summary.model_count,
                capability_summary: format_capability_tags(&payload.summary.capability_tags),
                grant_digest_prefix_12: prefix_12(&payload.grant_digest),
                expires_at_ms: payload.expires_at_ms,
                expired: now_ms >= payload.expires_at_ms,
                has_relay: payload.relay_url.is_some(),
                endpoint_count: payload.endpoints.len(),
            },
            Err(err) => PairingCodePreview::Invalid {
                message: format!("p4dpair2 配对码校验失败：{err}"),
            },
        }
    } else if is_pairing_v1_code_prefix(trimmed) {
        match decode_pairing_code(trimmed) {
            Ok(payload) => PairingCodePreview::ValidV1 {
                host_id: payload.host_id,
                display_name: payload.display_name,
                fingerprint_prefix_12: prefix_12(&payload.cert_sha256),
                expires_at_ms: payload.expires_at_ms,
                expired: now_ms >= payload.expires_at_ms,
                has_relay: payload.relay_url.is_some(),
                endpoint_count: payload.endpoints.len(),
            },
            Err(err) => PairingCodePreview::Invalid {
                message: format!("p4dpair1 配对码校验失败：{err}"),
            },
        }
    } else {
        PairingCodePreview::Invalid {
            message: "配对码格式无效：必须以 p4dpair2: 或 p4dpair1: 开头（兼容旧版 sbpair2:/sbpair1:/wbpair2:/wbpair1:）"
                .to_string(),
        }
    }
}

pub fn render_page(
    theme: &GpuiTheme,
    window_view: &SettingsWindow,
    _window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) -> impl IntoElement {
    let snap = window_view.snapshot();
    let active_tab = window_view.peers_tab();
    let peer_count = snap.paired_peers.len();
    let mcp_sub_count = snap.mcp_bridge.subscriptions.len();

    let tab_bar = div().flex().flex_row().items_center().child(
        div()
            .id("settings-peers-tabs")
            .p(px(3.))
            .rounded(theme.r_control)
            .bg(theme.inset)
            .border_1()
            .border_color(theme.line)
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.))
            .child(render_tab_button(
                "settings-peers-tab-share",
                PeersSettingsTab::Share,
                active_tab == PeersSettingsTab::Share,
                None,
                theme,
                cx,
            ))
            .child(render_tab_button(
                "settings-peers-tab-remote",
                PeersSettingsTab::Remote,
                active_tab == PeersSettingsTab::Remote,
                (peer_count > 0).then_some(peer_count),
                theme,
                cx,
            ))
            .child(render_tab_button(
                "settings-peers-tab-mcp-gateway",
                PeersSettingsTab::McpGateway,
                active_tab == PeersSettingsTab::McpGateway,
                (mcp_sub_count > 0).then_some(mcp_sub_count),
                theme,
                cx,
            )),
    );

    let tab_body = match active_tab {
        PeersSettingsTab::Share => render_share_tab(theme, window_view, cx).into_any_element(),
        PeersSettingsTab::Remote => render_remote_tab(theme, window_view, cx).into_any_element(),
        PeersSettingsTab::McpGateway => {
            render_mcp_gateway_tab(theme, window_view, cx).into_any_element()
        }
    };

    div()
        .flex()
        .flex_col()
        .gap(px(16.))
        .child(tab_bar)
        .child(tab_body)
}

fn render_tab_button(
    id: &'static str,
    tab: PeersSettingsTab,
    selected: bool,
    badge_count: Option<usize>,
    theme: &GpuiTheme,
    cx: &mut Context<SettingsWindow>,
) -> impl IntoElement {
    div()
        .id(id)
        .h(px(34.))
        .px(px(16.))
        .rounded(theme.r_chip)
        .cursor_pointer()
        .bg(if selected { theme.raised } else { theme.inset })
        .border_1()
        .border_color(if selected {
            theme.line_strong
        } else {
            theme.inset
        })
        .when(!selected, |el| el.hover(|s| s.bg(theme.hover)))
        .active(|s| s.bg(theme.active))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.select_peers_tab(tab, cx);
        }))
        .child(
            div()
                .text_size(px(theme.typo.ui_sm_size))
                .font_weight(if selected {
                    gpui::FontWeight::SEMIBOLD
                } else {
                    gpui::FontWeight::MEDIUM
                })
                .text_color(if selected {
                    theme.text
                } else {
                    theme.text_muted
                })
                .child(tab.label()),
        )
        .when_some(badge_count, |row, count| {
            row.child(
                div()
                    .min_w(px(22.))
                    .h(px(22.))
                    .px(px(6.))
                    .rounded_full()
                    .bg(if selected { theme.active } else { theme.panel })
                    .border_1()
                    .border_color(theme.line)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .font(theme.fonts.mono_font.clone())
                            .font_features(theme.tabular_nums())
                            .text_size(px(theme.typo.caption_size))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(if selected {
                                theme.brand
                            } else {
                                theme.text_muted
                            })
                            .child(count.to_string()),
                    ),
            )
        })
}

fn render_toggle_switch_pill(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    checked: bool,
    theme: &GpuiTheme,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .cursor_pointer()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.))
        .flex_shrink_0()
        .child(
            div()
                .text_size(px(theme.typo.ui_sm_size))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(theme.text)
                .child(label),
        )
        .child(
            div()
                .w(px(42.))
                .h(px(24.))
                .p(px(2.))
                .rounded_full()
                .bg(if checked { theme.brand } else { theme.active })
                .border_1()
                .border_color(if checked {
                    theme.brand
                } else {
                    theme.line_strong
                })
                .flex()
                .flex_row()
                .items_center()
                .when(checked, |track| track.justify_end())
                .when(!checked, |track| track.justify_start())
                .child(
                    div()
                        .w(px(18.))
                        .h(px(18.))
                        .rounded_full()
                        .bg(rgb(0xFFFFFF)),
                ),
        )
}

// =========================================================================
// TAB 1 · 共享本机
// =========================================================================

fn render_share_tab(
    theme: &GpuiTheme,
    window_view: &SettingsWindow,
    cx: &mut Context<SettingsWindow>,
) -> impl IntoElement {
    let snap = window_view.snapshot();
    let enabled = window_view.is_remote_access_enabled();
    let channel = window_view.peer_share_channel();
    let copied_key = window_view.copied_key();
    let draft = window_view.pairing_grant_draft();

    let access_sig = theme.signal(if enabled {
        SignalPriority::Success
    } else {
        SignalPriority::Idle
    });

    // Main Card: 连接这台电脑
    let mut main_card = div()
        .w_full()
        .p(px(18.))
        .rounded(theme.r_dock)
        .bg(theme.panel)
        .border_1()
        .border_color(theme.line)
        .flex()
        .flex_col()
        .gap(px(16.))
        .child(
            div()
                .flex()
                .flex_row()
                .items_start()
                .justify_between()
                .gap(px(14.))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            div()
                                .text_size(px(17.))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.text)
                                .child("连接这台电脑"),
                        )
                        .child(
                            div()
                                .text_size(px(theme.typo.caption_size))
                                .text_color(theme.text_muted)
                                .child("手机或其他电脑扫码 / 粘贴配对码，即可通过端到端 mTLS 访问本机会话"),
                        ),
                )
                .child(
                    div()
                        .id("settings-peers-access-switch")
                        .h(px(34.))
                        .px(px(12.))
                        .rounded_full()
                        .cursor_pointer()
                        .bg(if enabled { access_sig.bg } else { theme.inset })
                        .border_1()
                        .border_color(if enabled {
                            access_sig.border
                        } else {
                            theme.line_strong
                        })
                        .hover(|s| s.opacity(0.9))
                        .active(|s| s.bg(theme.active))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .flex_shrink_0()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_remote_access_enabled(cx);
                        }))
                        .child(
                            div()
                                .w(px(8.))
                                .h(px(8.))
                                .rounded_full()
                                .bg(if enabled {
                                    access_sig.dot
                                } else {
                                    theme.text_faint
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(theme.typo.caption_size))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(if enabled {
                                    access_sig.ink
                                } else {
                                    theme.text_muted
                                })
                                .child(if enabled {
                                    "设备访问已启用"
                                } else {
                                    "未启用"
                                }),
                        ),
                ),
        );

    if !enabled {
        main_card = main_card.child(
            div()
                .px(px(12.))
                .py(px(10.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line_strong)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.))
                .child(
                    svg()
                        .path(IconName::ShieldAlert.path())
                        .size(px(16.))
                        .text_color(theme.text_muted),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(theme.typo.caption_size))
                        .text_color(theme.text_muted)
                        .child("本机远程访问已关闭：不再签发配对码，已配对设备也无法连接。既有配置会被保留，点击右上角即可随时重新开启。"),
                ),
        );
    } else {
        main_card = main_card
            .child(render_channel_selector_grid(
                theme,
                snap,
                window_view,
                channel,
                cx,
            ))
            .child(render_selected_channel_detail(
                theme,
                snap,
                window_view,
                channel,
                copied_key,
                cx,
            ))
            .child(
                div()
                    .pt(px(14.))
                    .border_t_1()
                    .border_color(theme.line)
                    .child(render_pairing_qr_core(
                        theme,
                        snap,
                        window_view,
                        channel,
                        copied_key,
                        cx,
                    )),
            );
    }

    div()
        .flex()
        .flex_col()
        .gap(px(14.))
        .child(main_card)
        .child(render_progressive_scope_card(
            theme,
            snap,
            draft,
            window_view,
            cx,
        ))
        .child(render_advanced_identity_card(
            theme,
            snap,
            window_view,
            copied_key,
            cx,
        ))
}

fn render_channel_selector_grid(
    theme: &GpuiTheme,
    snap: &SettingsSnapshot,
    window_view: &SettingsWindow,
    selected: PeerShareChannel,
    cx: &mut Context<SettingsWindow>,
) -> impl IntoElement {
    let relay_has_url = snap
        .peer_relay_url
        .as_deref()
        .is_some_and(|u| !u.trim().is_empty());
    let relay_status = if snap.peer_relay_connected {
        (SignalPriority::Success, "已连接".to_string())
    } else if relay_has_url {
        let msg = snap
            .peer_relay_status_message
            .as_deref()
            .unwrap_or("连接中…");
        let prio = if msg.contains("连接中") {
            SignalPriority::Pending
        } else {
            SignalPriority::Error
        };
        (prio, msg.to_string())
    } else {
        (SignalPriority::Idle, "未配置".to_string())
    };

    let lan_status = (
        SignalPriority::Idle,
        snap.peer_server_listen_addr
            .as_deref()
            .map(|a| format!("监听 {a}"))
            .unwrap_or_else(|| "按需直连".to_string()),
    );

    let tailnet_ips = window_view.tailnet_ips();
    let ts_status = if window_view.is_tailnet_probing() {
        (SignalPriority::Pending, "检测中…".to_string())
    } else if !tailnet_ips.is_empty() {
        (
            SignalPriority::Success,
            format!("就绪 · {}", tailnet_ips[0]),
        )
    } else if window_view.tailnet_probed_once() {
        (SignalPriority::Idle, "未检测到 Tailnet".to_string())
    } else {
        (SignalPriority::Idle, "尚未检测".to_string())
    };

    let custom_status = match window_view.custom_public_addr() {
        Some(addr) => (SignalPriority::Success, addr.to_string()),
        None => (SignalPriority::Idle, "未填写地址".to_string()),
    };

    let card_for = |ch: PeerShareChannel,
                    id: &'static str,
                    icon: IconName,
                    rec: bool,
                    (sig_prio, status_text): (SignalPriority, String),
                    cx: &mut Context<SettingsWindow>| {
        let is_sel = selected == ch;
        let sig = theme.signal(sig_prio);
        div()
            .id(id)
            .flex_1()
            .min_w(px(0.))
            .p(px(12.))
            .rounded(theme.r_control)
            .cursor_pointer()
            .bg(if is_sel { theme.active } else { theme.inset })
            .border_1()
            .border_color(if is_sel { theme.brand } else { theme.line })
            .hover(|s| s.bg(theme.hover))
            .flex()
            .flex_row()
            .items_start()
            .gap(px(10.))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.select_peer_share_channel(ch, cx);
            }))
            .child(
                div()
                    .w(px(36.))
                    .h(px(36.))
                    .rounded(theme.r_control)
                    .bg(if is_sel { theme.brand } else { theme.panel })
                    .border_1()
                    .border_color(if is_sel { theme.brand } else { theme.line })
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .child(
                        svg()
                            .path(icon.path())
                            .size(px(18.))
                            .text_color(if is_sel {
                                theme.ink_fg
                            } else {
                                theme.text_muted
                            }),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.))
                                    .min_w(px(0.))
                                    .child(
                                        div()
                                            .text_size(px(theme.typo.ui_sm_size))
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(theme.text)
                                            .truncate()
                                            .child(ch.title()),
                                    )
                                    .when(rec, |r| {
                                        r.child(
                                            div()
                                                .px(px(6.))
                                                .h(px(20.))
                                                .rounded(theme.r_chip)
                                                .bg(theme.panel)
                                                .border_1()
                                                .border_color(theme.brand)
                                                .flex()
                                                .items_center()
                                                .child(
                                                    div()
                                                        .text_size(px(theme.typo.caption_size))
                                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                                        .text_color(theme.brand)
                                                        .child("推荐"),
                                                ),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .w(px(18.))
                                    .h(px(18.))
                                    .rounded_full()
                                    .bg(if is_sel { theme.brand } else { theme.panel })
                                    .border_1()
                                    .border_color(if is_sel {
                                        theme.brand
                                    } else {
                                        theme.line_strong
                                    })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .flex_shrink_0()
                                    .when(is_sel, |dot| {
                                        dot.child(
                                            svg()
                                                .path(IconName::Check.path())
                                                .size(px(11.))
                                                .text_color(theme.ink_fg),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(theme.typo.caption_size))
                            .text_color(theme.text_faint)
                            .truncate()
                            .child(ch.subtitle()),
                    )
                    .child(
                        div()
                            .mt(px(2.))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(5.))
                            .child(
                                div()
                                    .px(px(7.))
                                    .h(px(22.))
                                    .rounded_full()
                                    .bg(sig.bg)
                                    .border_1()
                                    .border_color(sig.border)
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(5.))
                                    .child(
                                        div()
                                            .w(px(6.))
                                            .h(px(6.))
                                            .rounded_full()
                                            .bg(sig.dot),
                                    )
                                    .child(
                                        div()
                                            .font(theme.fonts.mono_font.clone())
                                            .text_size(px(theme.typo.caption_size))
                                            .text_color(sig.ink)
                                            .truncate()
                                            .child(status_text),
                                    ),
                            ),
                    ),
            )
    };

    div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(
            div()
                .flex()
                .flex_row()
                .items_baseline()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(px(theme.typo.ui_sm_size))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.text)
                        .child("连接方式"),
                )
                .child(
                    div()
                        .text_size(px(theme.typo.caption_size))
                        .text_color(theme.text_faint)
                        .child("点击卡片切换，立即生效"),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .gap(px(10.))
                .child(card_for(
                    PeerShareChannel::SelfHostedRelay,
                    "settings-channel-relay",
                    IconName::Globe,
                    true,
                    relay_status,
                    cx,
                ))
                .child(card_for(
                    PeerShareChannel::Lan,
                    "settings-channel-lan",
                    IconName::Link,
                    false,
                    lan_status,
                    cx,
                )),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .gap(px(10.))
                .child(card_for(
                    PeerShareChannel::Tailscale,
                    "settings-channel-tailscale",
                    IconName::Layers,
                    false,
                    ts_status,
                    cx,
                ))
                .child(card_for(
                    PeerShareChannel::CustomAddress,
                    "settings-channel-custom",
                    IconName::Server,
                    false,
                    custom_status,
                    cx,
                )),
        )
}

fn render_selected_channel_detail(
    theme: &GpuiTheme,
    snap: &SettingsSnapshot,
    window_view: &SettingsWindow,
    channel: PeerShareChannel,
    copied_key: Option<&str>,
    cx: &mut Context<SettingsWindow>,
) -> impl IntoElement {
    match channel {
        PeerShareChannel::SelfHostedRelay => {
            let relay_url = snap.peer_relay_url.as_deref().unwrap_or("");
            let has_url = !relay_url.trim().is_empty();
            let has_saved_token = snap
                .peer_relay_token
                .as_deref()
                .is_some_and(|t| !t.trim().is_empty());
            let cfg_open = window_view.is_relay_config_expanded();
            let relay_link_input = window_view.relay_link_input();
            let relay_link_error = window_view.relay_link_error().map(str::to_string);
            let relay_input = window_view.relay_url_input();
            let relay_token_input = window_view.relay_token_input();
            let relay_token_draft = window_view.relay_token_guard().draft().clone();
            let relay_token_revealed = window_view.is_relay_token_revealed();
            let relay_dirty = window_view.relay_url_guard().is_dirty()
                || window_view.relay_token_guard().is_dirty();
            let relay_saving = window_view.relay_url_guard().has_pending_submit()
                || window_view.relay_token_guard().has_pending_submit();
            let prompt_copied = copied_key == Some("settings-peer-relay-ai-prompt");
            let lock_progress = window_view
                .peer_lock_progress(crate::theme::motion::PeerLockFeedbackState::RELAY_KEY);
            let (conn_prio, conn_summary) = describe_relay_connectivity(snap);
            let conn_sig = theme.signal(conn_prio);

            let (badge_bg, badge_border, badge_fg, badge_label) = if let Some(p) = lock_progress {
                let sig = theme.signal(SignalPriority::Success);
                let boost = (1.0 - p) * 0.16;
                (
                    theme.signal_success.opacity(0.16 + boost),
                    sig.dot,
                    sig.ink,
                    "Relay 已锁定",
                )
            } else if snap.peer_relay_connected {
                let sig = theme.signal(SignalPriority::Success);
                (sig.bg, sig.border, sig.ink, "Relay 已连接")
            } else if has_url {
                let msg = snap
                    .peer_relay_status_message
                    .as_deref()
                    .unwrap_or("Relay 连接中…");
                let sig = theme.signal(if msg.contains("连接中") {
                    SignalPriority::Pending
                } else {
                    SignalPriority::Error
                });
                (sig.bg, sig.border, sig.ink, msg)
            } else {
                (theme.panel, theme.line, theme.text_faint, "未配置 Relay")
            };

            let mut panel = render_hairline_panel(theme).child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(180.))
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_size(px(theme.typo.ui_size))
                                    .text_color(theme.text_faint)
                                    .flex_shrink_0()
                                    .child("中继地址"),
                            )
                            .child(
                                div()
                                    .font(theme.fonts.mono_font.clone())
                                    .text_size(px(theme.typo.ui_size))
                                    .text_color(if has_url {
                                        theme.text
                                    } else {
                                        theme.text_faint
                                    })
                                    .truncate()
                                    .child(if has_url {
                                        relay_url.to_string()
                                    } else {
                                        "尚未配置（点击右侧「配置」导入 p4d-relay:// 链接或填写 wss:// 地址）".to_string()
                                    }),
                            )
                            .when(has_saved_token, |row| {
                                let sig = theme.signal(SignalPriority::Success);
                                row.child(
                                    div()
                                        .id("settings-relay-token-badge")
                                        .h(px(26.))
                                        .px(px(8.))
                                        .rounded_full()
                                        .bg(sig.bg)
                                        .border_1()
                                        .border_color(sig.border)
                                        .flex()
                                        .items_center()
                                        .flex_shrink_0()
                                        .child(
                                            div()
                                                .text_size(px(theme.typo.ui_size))
                                                .font_weight(gpui::FontWeight::MEDIUM)
                                                .text_color(sig.ink)
                                                .child("已配置 Token"),
                                        ),
                                )
                            })
                            .child(
                                div()
                                    .id("settings-relay-status-badge")
                                    .h(px(26.))
                                    .px(px(8.))
                                    .rounded_full()
                                    .bg(badge_bg)
                                    .border_1()
                                    .border_color(badge_border)
                                    .flex()
                                    .items_center()
                                    .flex_shrink_0()
                                    .child(
                                        div()
                                            .text_size(px(theme.typo.ui_size))
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(badge_fg)
                                            .child(badge_label.to_string()),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.))
                            .flex_shrink_0()
                            .child(
                                div()
                                    .id("settings-btn-copy-ai-relay-prompt")
                                    .h(px(34.))
                                    .px(px(10.))
                                    .rounded(theme.r_control)
                                    .bg(if prompt_copied {
                                        theme.signal(SignalPriority::Success).bg
                                    } else {
                                        theme.panel
                                    })
                                    .border_1()
                                    .border_color(if prompt_copied {
                                        theme.signal(SignalPriority::Success).border
                                    } else {
                                        theme.brand
                                    })
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme.hover))
                                    .active(|s| s.bg(theme.active))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(5.))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.copy_ai_relay_prompt(cx);
                                    }))
                                    .child(
                                        svg()
                                            .path(if prompt_copied {
                                                IconName::Check.path()
                                            } else {
                                                IconName::Sparkles.path()
                                            })
                                            .size(px(14.))
                                            .text_color(if prompt_copied {
                                                theme.signal(SignalPriority::Success).ink
                                            } else {
                                                theme.brand
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(theme.typo.ui_size))
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(if prompt_copied {
                                                theme.signal(SignalPriority::Success).ink
                                            } else {
                                                theme.text
                                            })
                                            .child(if prompt_copied {
                                                "已复制 Prompt"
                                            } else {
                                                "复制 AI 部署中转 Prompt"
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .id("settings-btn-toggle-relay-cfg")
                                    .h(px(34.))
                                    .px(px(10.))
                                    .rounded(theme.r_control)
                                    .bg(theme.panel)
                                    .border_1()
                                    .border_color(theme.line_strong)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme.hover))
                                    .active(|s| s.bg(theme.active))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(4.))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toggle_relay_config_expanded(cx);
                                    }))
                                    .child(
                                        div()
                                            .text_size(px(theme.typo.ui_size))
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(theme.text)
                                            .child(if cfg_open { "收起配置" } else { "配置" }),
                                    )
                                    .child(
                                        svg()
                                            .path(if cfg_open {
                                                IconName::ChevronDown.path()
                                            } else {
                                                IconName::ChevronRight.path()
                                            })
                                            .size(px(14.))
                                            .text_color(theme.text_muted),
                                    ),
                            ),
                    ),
            );

            if cfg_open {
                let token_control = if relay_token_revealed || relay_token_draft.is_empty() {
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .child(Input::new(relay_token_input).text_size(px(theme.typo.ui_size)))
                        .into_any_element()
                } else {
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .h(px(36.))
                        .px(px(10.))
                        .rounded(theme.r_control)
                        .bg(theme.panel)
                        .border_1()
                        .border_color(theme.line)
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .font(theme.fonts.mono_font.clone())
                                .text_size(px(theme.typo.ui_size))
                                .text_color(theme.text_muted)
                                .truncate()
                                .child(mask_relay_auth_token(&relay_token_draft)),
                        )
                        .into_any_element()
                };

                let conn_icon = match conn_prio {
                    SignalPriority::Success => IconName::CircleCheck,
                    SignalPriority::Error => IconName::CircleAlert,
                    _ => IconName::Link,
                };

                panel = panel.child(
                    div()
                        .pt(px(12.))
                        .border_t_1()
                        .border_color(theme.line)
                        .flex()
                        .flex_col()
                        .gap(px(12.))
                        // 1) 一键粘贴导入中继链接 (`WO-156`)
                        .child(
                            div()
                                .p(px(10.))
                                .rounded(theme.r_control)
                                .bg(theme.panel)
                                .border_1()
                                .border_color(theme.line_strong)
                                .flex()
                                .flex_col()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(
                                            svg()
                                                .path(IconName::Link.path())
                                                .size(px(15.))
                                                .text_color(theme.brand),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(theme.typo.ui_size))
                                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                                .text_color(theme.text)
                                                .child("一键粘贴导入中继链接"),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(8.))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w(px(0.))
                                                .child(
                                                    Input::new(relay_link_input)
                                                        .text_size(px(theme.typo.ui_size)),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .id("settings-btn-import-relay-link")
                                                .px(px(14.))
                                                .h(px(36.))
                                                .rounded(theme.r_control)
                                                .cursor_pointer()
                                                .bg(theme.ink)
                                                .hover(|s| s.opacity(0.9))
                                                .active(|s| s.bg(theme.press_ink_bg()))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .flex_shrink_0()
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.import_relay_link(window, cx);
                                                }))
                                                .child(
                                                    div()
                                                        .text_size(px(theme.typo.ui_size))
                                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                                        .text_color(theme.ink_fg)
                                                        .child("一键粘贴导入"),
                                                ),
                                        ),
                                )
                                .when_some(relay_link_error, |box_el, err_msg| {
                                    let err_sig = theme.signal(SignalPriority::Error);
                                    box_el.child(
                                        div()
                                            .id("settings-relay-link-error")
                                            .p(px(8.))
                                            .rounded(theme.r_chip)
                                            .bg(err_sig.bg)
                                            .border_1()
                                            .border_color(err_sig.border)
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(6.))
                                            .child(
                                                svg()
                                                    .path(IconName::ShieldAlert.path())
                                                    .size(px(15.))
                                                    .text_color(err_sig.ink)
                                                    .flex_shrink_0(),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.))
                                                    .text_size(px(theme.typo.ui_size))
                                                    .text_color(err_sig.ink)
                                                    .child(err_msg),
                                            ),
                                    )
                                })
                                .child(
                                    div()
                                        .text_size(px(theme.typo.ui_size))
                                        .text_color(theme.text_faint)
                                        .child("在 VPS 上运行 p4d-relay link（或 scripts/install-relay.sh 安装结束打印的输出）即可获得 p4d-relay:// 链接；留空直接点击按钮会自动读取剪贴板并导入保存。"),
                                ),
                        )
                        // 2) 中继 URL 手动配置 / 导入后自动回填
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .w(px(96.))
                                        .text_size(px(theme.typo.ui_size))
                                        .text_color(theme.text_muted)
                                        .flex_shrink_0()
                                        .child("中继 URL"),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .child(
                                            Input::new(relay_input)
                                                .text_size(px(theme.typo.ui_size)),
                                        ),
                                ),
                        )
                        // 3) 鉴权 Token 手动配置 / 导入后自动回填 + 保存按钮
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .w(px(96.))
                                        .text_size(px(theme.typo.ui_size))
                                        .text_color(theme.text_muted)
                                        .flex_shrink_0()
                                        .child("鉴权 Token"),
                                )
                                .child(token_control)
                                .when(!relay_token_draft.is_empty(), |row| {
                                    row.child(
                                        div()
                                            .id("settings-btn-toggle-relay-token")
                                            .h(px(36.))
                                            .px(px(10.))
                                            .rounded(theme.r_control)
                                            .bg(theme.panel)
                                            .border_1()
                                            .border_color(theme.line_strong)
                                            .cursor_pointer()
                                            .hover(|s| s.bg(theme.hover))
                                            .active(|s| s.bg(theme.active))
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(5.))
                                            .flex_shrink_0()
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.toggle_relay_token_revealed(cx);
                                            }))
                                            .child(
                                                svg()
                                                    .path(if relay_token_revealed {
                                                        IconName::EyeOff.path()
                                                    } else {
                                                        IconName::ShieldCheck.path()
                                                    })
                                                    .size(px(14.))
                                                    .text_color(theme.text_muted),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(theme.typo.ui_size))
                                                    .font_weight(gpui::FontWeight::MEDIUM)
                                                    .text_color(theme.text)
                                                    .child(if relay_token_revealed {
                                                        "隐藏"
                                                    } else {
                                                        "显示"
                                                    }),
                                            ),
                                    )
                                })
                                .child(
                                    div()
                                        .id("settings-save-relay-url")
                                        .px(px(14.))
                                        .h(px(36.))
                                        .rounded(theme.r_control)
                                        .cursor_pointer()
                                        .bg(theme.ink)
                                        .hover(|s| s.opacity(0.9))
                                        .active(|s| s.bg(theme.press_ink_bg()))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .flex_shrink_0()
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.save_relay_url(window, cx);
                                        }))
                                        .child(
                                            div()
                                                .text_size(px(theme.typo.ui_size))
                                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                                .text_color(theme.ink_fg)
                                                .child(if relay_saving {
                                                    "保存中…"
                                                } else if relay_dirty {
                                                    "保存*"
                                                } else {
                                                    "保存"
                                                }),
                                        ),
                                ),
                        )
                        // 4) 实时连通性反馈横幅 (`WO-156`)
                        .child(
                            div()
                                .id("settings-relay-connectivity-feedback")
                                .p(px(10.))
                                .rounded(theme.r_chip)
                                .bg(conn_sig.bg)
                                .border_1()
                                .border_color(conn_sig.border)
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    svg()
                                        .path(conn_icon.path())
                                        .size(px(15.))
                                        .text_color(conn_sig.ink)
                                        .flex_shrink_0(),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .text_size(px(theme.typo.ui_size))
                                        .text_color(conn_sig.ink)
                                        .child(conn_summary),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(theme.typo.ui_size))
                                .text_color(theme.text_faint)
                                .child("p4d-relay 支持 Ed25519 注册签名与可选访问 Token（通过 Docker Compose 或 scripts/install-relay.sh 部署时自动生成）；也可点击上方「复制 AI 部署中转 Prompt」让 VPS 助手完成部署。"),
                        ),
                );
            }

            panel.into_any_element()
        }
        PeerShareChannel::Lan => {
            let listen = snap
                .peer_server_listen_addr
                .as_deref()
                .unwrap_or("按需监听（局域网 mTLS）");
            let listen_copy = listen.to_string();
            let copied = copied_key == Some("settings-peer-lan-addr");
            render_hairline_panel(theme)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(10.))
                                .child(
                                    div()
                                        .text_size(px(theme.typo.caption_size))
                                        .text_color(theme.text_faint)
                                        .child("局域网监听"),
                                )
                                .child(
                                    div()
                                        .font(theme.fonts.mono_font.clone())
                                        .text_size(px(theme.typo.caption_size))
                                        .text_color(theme.text)
                                        .child(listen.to_string()),
                                ),
                        )
                        .child(small_copy_button(
                            "settings-btn-copy-lan-addr",
                            copied,
                            theme,
                            cx.listener(move |this, _, _, cx| {
                                this.copy_text_to_clipboard(
                                    "settings-peer-lan-addr".into(),
                                    listen_copy.clone(),
                                    cx,
                                );
                            }),
                        )),
                )
                .into_any_element()
        }
        PeerShareChannel::Tailscale => {
            let tailnet_ips = window_view.tailnet_ips();
            let probing = window_view.is_tailnet_probing();
            let probed = window_view.tailnet_probed_once();
            let status_desc = if probing {
                "正在检测本机 Tailnet 接口…".to_string()
            } else if !tailnet_ips.is_empty() {
                tailnet_ips.join(", ")
            } else if probed {
                "未检测到活跃 Tailscale 接口（请确认本机已登录 Tailscale）".to_string()
            } else {
                "点击右侧按钮检测本机 Tailnet IP".to_string()
            };
            render_hairline_panel(theme)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(10.))
                                .child(
                                    div()
                                        .text_size(px(theme.typo.caption_size))
                                        .text_color(theme.text_faint)
                                        .flex_shrink_0()
                                        .child("Tailnet IP"),
                                )
                                .child(
                                    div()
                                        .font(theme.fonts.mono_font.clone())
                                        .text_size(px(theme.typo.caption_size))
                                        .text_color(theme.text)
                                        .truncate()
                                        .child(status_desc),
                                ),
                        )
                        .child(
                            div()
                                .id("settings-btn-refresh-tailnet")
                                .h(px(28.))
                                .px(px(10.))
                                .rounded(theme.r_control)
                                .bg(theme.panel)
                                .border_1()
                                .border_color(theme.line_strong)
                                .cursor_pointer()
                                .hover(|s| s.bg(theme.hover))
                                .active(|s| s.bg(theme.active))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.))
                                .flex_shrink_0()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.probe_tailnet_status(cx);
                                }))
                                .child(
                                    svg()
                                        .path(IconName::RotateCcw.path())
                                        .size(px(12.))
                                        .text_color(theme.text_muted),
                                )
                                .child(
                                    div()
                                        .text_size(px(theme.typo.caption_size))
                                        .text_color(theme.text)
                                        .child("刷新检测"),
                                ),
                        ),
                )
                .into_any_element()
        }
        PeerShareChannel::CustomAddress => {
            let custom_input = window_view.custom_public_addr_input();
            render_hairline_panel(theme)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(theme.typo.caption_size))
                                .text_color(theme.text_faint)
                                .flex_shrink_0()
                                .child("公网地址"),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .child(
                                    Input::new(custom_input).text_size(px(theme.typo.ui_size)),
                                ),
                        )
                        .child(
                            div()
                                .id("settings-btn-save-custom-addr")
                                .h(px(32.))
                                .px(px(12.))
                                .rounded(theme.r_control)
                                .bg(theme.ink)
                                .cursor_pointer()
                                .hover(|s| s.opacity(0.9))
                                .active(|s| s.bg(theme.press_ink_bg()))
                                .flex()
                                .items_center()
                                .flex_shrink_0()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.save_custom_public_addr(window, cx);
                                }))
                                .child(
                                    div()
                                        .text_size(px(theme.typo.caption_size))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(theme.ink_fg)
                                        .child("保存地址"),
                                ),
                        ),
                )
                .into_any_element()
        }
    }
}

fn render_pairing_qr_core(
    theme: &GpuiTheme,
    snap: &SettingsSnapshot,
    window_view: &SettingsWindow,
    channel: PeerShareChannel,
    copied_key: Option<&str>,
    cx: &mut Context<SettingsWindow>,
) -> impl IntoElement {
    let draft = window_view.pairing_grant_draft();
    let validation = draft.validate_for_snapshot(snap);
    let can_generate = validation.is_ok();
    let missing_hint = validation.err().map(|errs| errs.join("；"));
    let active_invite = snap.generated_permissioned_invite.as_ref();
    let scope_dirty = window_view.permissioned_invite_invalidated_notice();
    let qr_revealed = window_view.is_qr_revealed();
    let now_ms = unix_epoch_ms();
    let v2_copied = copied_key == Some("settings-peer-v2-code");

    let channel_hint = match channel {
        PeerShareChannel::SelfHostedRelay => match snap.peer_relay_url.as_deref() {
            Some(url) if !url.trim().is_empty() => format!("当前通道：自建加密中转 · {url}"),
            _ => "当前通道：自建加密中转（未配置中继地址）".to_string(),
        },
        PeerShareChannel::Lan => format!(
            "当前通道：同一 Wi-Fi · {}",
            snap.peer_server_listen_addr
                .as_deref()
                .unwrap_or("局域网按需监听")
        ),
        PeerShareChannel::Tailscale => {
            if let Some(ip) = window_view.tailnet_ips().first() {
                format!("当前通道：Tailscale · {ip}")
            } else {
                "当前通道：Tailscale（待检测 Tailnet IP）".to_string()
            }
        }
        PeerShareChannel::CustomAddress => match window_view.custom_public_addr() {
            Some(addr) => format!("当前通道：自定义公网地址 · {addr}"),
            None => "当前通道：自定义公网地址（尚未填写）".to_string(),
        },
    };

    match active_invite {
        Some(invite) => {
            let (countdown, expired) = format_pairing_countdown(invite.expires_at_ms, now_ms);
            let full_code = invite.code.clone();
            let preview = truncate_code_preview(&full_code);
            let cancel_id = invite.invite_id.clone();
            let invite_full_open = is_issued_invite_full_open(invite, snap);
            let scope_sig = theme.signal(if invite_full_open {
                SignalPriority::Success
            } else {
                SignalPriority::Pending
            });

            let qr_box = div()
                .w(px(236.))
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(render_privacy_qr_card(
                    theme,
                    &full_code,
                    qr_revealed,
                    expired,
                    cx,
                ))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(theme.typo.caption_size))
                                .text_color(theme.text_faint)
                                .child("有效期"),
                        )
                        .child(
                            div()
                                .font(theme.fonts.mono_font.clone())
                                .font_features(theme.tabular_nums())
                                .text_size(px(theme.typo.caption_size))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(if expired {
                                    theme.signal_error_ink
                                } else {
                                    theme.text
                                })
                                .child(countdown),
                        ),
                );

            let right_col = div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(
                    div()
                        .px(px(10.))
                        .py(px(8.))
                        .rounded(theme.r_control)
                        .bg(theme.inset)
                        .border_1()
                        .border_color(theme.line)
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            svg()
                                .path(IconName::Globe.path())
                                .size(px(14.))
                                .text_color(theme.brand),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .font(theme.fonts.mono_font.clone())
                                .text_size(px(theme.typo.caption_size))
                                .text_color(theme.text_muted)
                                .truncate()
                                .child(channel_hint),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .text_size(px(theme.typo.ui_sm_size))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(theme.text)
                                        .child("配对码"),
                                )
                                .child(
                                    div()
                                        .text_size(px(theme.typo.caption_size))
                                        .text_color(theme.text_faint)
                                        .child("· p4dpair2 · 一次性 · 带权限签名"),
                                ),
                        )
                        .child(
                            div()
                                .px(px(10.))
                                .py(px(9.))
                                .rounded(theme.r_control)
                                .bg(theme.inset)
                                .border_1()
                                .border_color(theme.line_strong)
                                .font(theme.fonts.mono_font.clone())
                                .text_size(px(theme.typo.caption_size))
                                .text_color(theme.text)
                                .truncate()
                                .child(preview),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(theme.typo.caption_size))
                                .text_color(theme.text_muted)
                                .child("授权范围"),
                        )
                        .child(
                            div()
                                .h(px(24.))
                                .px(px(8.))
                                .rounded_full()
                                .bg(scope_sig.bg)
                                .border_1()
                                .border_color(scope_sig.border)
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.))
                                .child(
                                    div()
                                        .w(px(6.))
                                        .h(px(6.))
                                        .rounded_full()
                                        .bg(scope_sig.dot),
                                )
                                .child(
                                    div()
                                        .text_size(px(theme.typo.caption_size))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(scope_sig.ink)
                                        .child(if invite_full_open {
                                            "完全开放"
                                        } else {
                                            "受限授权"
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(theme.typo.caption_size))
                                .text_color(theme.text_faint)
                                .truncate()
                                .child(invite.summary_text.clone()),
                        ),
                )
                .when(scope_dirty, |col| {
                    let warn_sig = theme.signal(SignalPriority::Pending);
                    col.child(
                        div()
                            .px(px(10.))
                            .py(px(7.))
                            .rounded(theme.r_control)
                            .bg(warn_sig.bg)
                            .border_1()
                            .border_color(warn_sig.border)
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                svg()
                                    .path(IconName::ShieldAlert.path())
                                    .size(px(14.))
                                    .text_color(warn_sig.ink),
                            )
                            .child(
                                div()
                                    .text_size(px(theme.typo.caption_size))
                                    .text_color(warn_sig.ink)
                                    .child("范围已变更，重新生成配对码后生效"),
                            ),
                    )
                })
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .id("settings-btn-copy-v2-pairing-code")
                                .h(px(36.))
                                .px(px(16.))
                                .rounded(theme.r_control)
                                .bg(if v2_copied {
                                    theme.signal(SignalPriority::Success).bg
                                } else {
                                    theme.ink
                                })
                                .border_1()
                                .border_color(if v2_copied {
                                    theme.signal(SignalPriority::Success).border
                                } else {
                                    theme.ink
                                })
                                .cursor_pointer()
                                .hover(|s| s.opacity(0.9))
                                .active(|s| s.bg(theme.press_ink_bg()))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.copy_text_to_clipboard(
                                        "settings-peer-v2-code".into(),
                                        full_code.clone(),
                                        cx,
                                    );
                                }))
                                .child(
                                    svg()
                                        .path(if v2_copied {
                                            IconName::Check.path()
                                        } else {
                                            IconName::Copy.path()
                                        })
                                        .size(px(14.))
                                        .text_color(if v2_copied {
                                            theme.signal(SignalPriority::Success).ink
                                        } else {
                                            theme.ink_fg
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(px(theme.typo.ui_sm_size))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(if v2_copied {
                                            theme.signal(SignalPriority::Success).ink
                                        } else {
                                            theme.ink_fg
                                        })
                                        .child(if v2_copied {
                                            "已复制配对码"
                                        } else {
                                            "复制配对码"
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .id("settings-btn-generate-permissioned-code")
                                .h(px(36.))
                                .px(px(14.))
                                .rounded(theme.r_control)
                                .bg(theme.raised)
                                .border_1()
                                .border_color(if scope_dirty {
                                    theme.brand
                                } else {
                                    theme.line_strong
                                })
                                .when(can_generate, |btn| {
                                    btn.cursor_pointer()
                                        .hover(|s| s.bg(theme.hover))
                                        .active(|s| s.bg(theme.active))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.generate_permissioned_pairing_code(cx);
                                        }))
                                })
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    svg()
                                        .path(IconName::RotateCcw.path())
                                        .size(px(14.))
                                        .text_color(if can_generate {
                                            theme.text
                                        } else {
                                            theme.text_ghost
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(px(theme.typo.ui_sm_size))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(if can_generate {
                                            theme.text
                                        } else {
                                            theme.text_ghost
                                        })
                                        .child("重新生成"),
                                ),
                        )
                        .child(
                            div()
                                .id("settings-btn-cancel-v2-invite")
                                .h(px(36.))
                                .px(px(12.))
                                .rounded(theme.r_control)
                                .bg(theme.panel)
                                .border_1()
                                .border_color(theme.signal_error.opacity(0.4))
                                .cursor_pointer()
                                .hover(|s| s.bg(theme.signal_error.opacity(0.14)))
                                .active(|s| s.bg(theme.press_danger_bg()))
                                .flex()
                                .items_center()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.cancel_permissioned_pairing_invite(cancel_id.clone(), cx);
                                }))
                                .child(
                                    div()
                                        .text_size(px(theme.typo.ui_sm_size))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(theme.signal_error_ink)
                                        .child("取消邀请"),
                                ),
                        ),
                );

            div()
                .flex()
                .flex_row()
                .items_start()
                .gap(px(22.))
                .child(qr_box)
                .child(right_col)
                .into_any_element()
        }
        None => div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(20.))
            .p(px(16.))
            .rounded(theme.r_control)
            .bg(theme.inset)
            .border_1()
            .border_color(theme.line)
            .child(
                div()
                    .w(px(72.))
                    .h(px(72.))
                    .rounded(theme.r_dock)
                    .bg(theme.panel)
                    .border_1()
                    .border_color(theme.line_strong)
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .child(
                        svg()
                            .path(IconName::ShieldCheck.path())
                            .size(px(30.))
                            .text_color(theme.brand),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(theme.typo.ui_size))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.text)
                            .child("生成一次性配对二维码"),
                    )
                    .child(
                        div()
                            .text_size(px(theme.typo.caption_size))
                            .text_color(theme.text_muted)
                            .child(format!("{channel_hint} · {}", draft.summary_line())),
                    )
                    .when(scope_dirty, |col| {
                        let warn_sig = theme.signal(SignalPriority::Pending);
                        col.child(
                            div()
                                .px(px(10.))
                                .py(px(6.))
                                .rounded(theme.r_control)
                                .bg(warn_sig.bg)
                                .border_1()
                                .border_color(warn_sig.border)
                                .text_size(px(theme.typo.caption_size))
                                .text_color(warn_sig.ink)
                                .child("范围或连接方式已变更，旧配对码已自动作废，请重新生成。"),
                        )
                    })
                    .when_some(missing_hint, |col, hint| {
                        let pend_sig = theme.signal(SignalPriority::Pending);
                        col.child(
                            div()
                                .mt(px(2.))
                                .px(px(10.))
                                .py(px(6.))
                                .rounded(theme.r_control)
                                .bg(pend_sig.bg)
                                .border_1()
                                .border_color(pend_sig.border)
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .text_size(px(theme.typo.caption_size))
                                        .text_color(pend_sig.ink)
                                        .child(hint),
                                )
                                .child(
                                    div()
                                        .id("settings-empty-goto-workspaces")
                                        .h(px(26.))
                                        .px(px(8.))
                                        .rounded(theme.r_chip)
                                        .bg(theme.ink)
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .flex_shrink_0()
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.select_section(
                                                SettingsSection::Workspaces,
                                                window,
                                                cx,
                                            );
                                        }))
                                        .child(
                                            div()
                                                .text_size(px(theme.typo.caption_size))
                                                .text_color(theme.ink_fg)
                                                .child("前往工作区 →"),
                                        ),
                                ),
                        )
                    }),
            )
            .child(
                div()
                    .id("settings-btn-generate-permissioned-code")
                    .h(px(38.))
                    .px(px(18.))
                    .rounded(theme.r_control)
                    .bg(if can_generate { theme.ink } else { theme.panel })
                    .border_1()
                    .border_color(if can_generate { theme.ink } else { theme.line })
                    .when(can_generate, |btn| {
                        btn.cursor_pointer()
                            .hover(|s| s.opacity(0.9))
                            .active(|s| s.bg(theme.press_ink_bg()))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.generate_permissioned_pairing_code(cx);
                            }))
                    })
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .flex_shrink_0()
                    .child(
                        svg()
                            .path(IconName::Sparkles.path())
                            .size(px(14.))
                            .text_color(if can_generate {
                                theme.ink_fg
                            } else {
                                theme.text_ghost
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(theme.typo.ui_sm_size))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(if can_generate {
                                theme.ink_fg
                            } else {
                                theme.text_ghost
                            })
                            .child("生成配对码"),
                    ),
            )
            .into_any_element(),
    }
}

fn render_privacy_qr_card(
    theme: &GpuiTheme,
    code: &str,
    revealed: bool,
    expired: bool,
    cx: &mut Context<SettingsWindow>,
) -> impl IntoElement {
    if expired {
        return div()
            .id("settings-qr-card-expired")
            .w(px(236.))
            .h(px(236.))
            .p(px(16.))
            .rounded(px(14.))
            .bg(rgb(0xFFFFFF))
            .border_1()
            .border_color(theme.signal_error)
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .child(
                svg()
                    .path(IconName::ShieldAlert.path())
                    .size(px(28.))
                    .text_color(rgb(0x90342E)),
            )
            .child(
                div()
                    .text_size(px(theme.typo.ui_sm_size))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgb(0x90342E))
                    .child("配对码已过期"),
            )
            .child(
                div()
                    .text_size(px(theme.typo.caption_size))
                    .text_color(rgb(0x4C5059))
                    .child("为安全起见请重新生成"),
            )
            .into_any_element();
    }

    if !revealed {
        return div()
            .id("settings-qr-card-masked")
            .w(px(236.))
            .h(px(236.))
            .p(px(16.))
            .rounded(px(14.))
            .bg(rgb(0xFFFFFF))
            .border_1()
            .border_color(theme.line_strong)
            .cursor_pointer()
            .hover(|s| s.opacity(0.95))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .on_click(cx.listener(|this, _, _, cx| {
                this.toggle_qr_revealed(cx);
            }))
            .child(
                div()
                    .w(px(50.))
                    .h(px(50.))
                    .rounded(px(14.))
                    .bg(rgb(0x2A2C30))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        svg()
                            .path(IconName::ShieldCheck.path())
                            .size(px(26.))
                            .text_color(rgb(0xF5F3EE)),
                    ),
            )
            .child(
                div()
                    .text_size(px(theme.typo.ui_sm_size))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgb(0x2A2C30))
                    .child("点击查看二维码"),
            )
            .child(
                div()
                    .text_size(px(theme.typo.caption_size))
                    .text_color(rgb(0x4C5059))
                    .child("包含访问令牌，请勿泄露"),
            )
            .into_any_element();
    }

    match QrCode::encode(code.as_bytes()) {
        Ok(qr) => div()
            .id("settings-qr-card-revealed")
            .relative()
            .w(px(236.))
            .h(px(236.))
            .rounded(px(14.))
            .overflow_hidden()
            .bg(rgb(0xFFFFFF))
            .border_1()
            .border_color(theme.line_strong)
            .cursor_pointer()
            .on_click(cx.listener(|this, _, _, cx| {
                this.toggle_qr_revealed(cx);
            }))
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
                        window.paint_quad(fill(bounds, rgb(0xFFFFFF)));
                        let x0 = f32::from(bounds.origin.x);
                        let y0 = f32::from(bounds.origin.y);
                        let w = f32::from(bounds.size.width);
                        let h = f32::from(bounds.size.height);
                        let total = (qr.size() + QR_QUIET_ZONE_MODULES * 2) as f32;
                        if total <= 0.0 || w <= 0.0 || h <= 0.0 {
                            return;
                        }
                        let cell = (w.min(h) / total).floor().max(1.0);
                        let drawn = cell * total;
                        let ox = x0 + ((w - drawn) * 0.5).floor();
                        let oy = y0 + ((h - drawn) * 0.5).floor();
                        let dark = rgb(0x000000);
                        let n = qr.size();
                        for y in 0..n {
                            let mut x = 0usize;
                            while x < n {
                                if !qr.get(x, y) {
                                    x += 1;
                                    continue;
                                }
                                let run_start = x;
                                while x < n && qr.get(x, y) {
                                    x += 1;
                                }
                                let run_len = x - run_start;
                                let rect = Bounds::new(
                                    point(
                                        px(ox + (QR_QUIET_ZONE_MODULES + run_start) as f32 * cell),
                                        px(oy + (QR_QUIET_ZONE_MODULES + y) as f32 * cell),
                                    ),
                                    size(px(run_len as f32 * cell), px(cell)),
                                );
                                window.paint_quad(fill(rect, dark));
                            }
                        }
                    },
                )
                .size_full(),
            )
            .child(
                div()
                    .absolute()
                    .bottom(px(6.))
                    .left(px(58.))
                    .px(px(10.))
                    .py(px(2.))
                    .rounded_full()
                    .bg(gpui::Hsla::from(rgb(0x2A2C30)).opacity(0.84))
                    .child(
                        div()
                            .text_size(px(theme.typo.caption_size))
                            .text_color(rgb(0xF5F3EE))
                            .child("点击隐藏"),
                    ),
            )
            .into_any_element(),
        Err(err) => div()
            .id("settings-qr-card-error")
            .w(px(236.))
            .h(px(236.))
            .p(px(14.))
            .rounded(px(14.))
            .bg(theme.inset)
            .border_1()
            .border_color(theme.line)
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(theme.typo.caption_size))
            .text_color(theme.text_muted)
            .child(format!("配对码过长暂无法生成二维码：{err}"))
            .into_any_element(),
    }
}

fn render_progressive_scope_card(
    theme: &GpuiTheme,
    snap: &SettingsSnapshot,
    draft: &PeerGrantDraftState,
    window_view: &SettingsWindow,
    cx: &mut Context<SettingsWindow>,
) -> impl IntoElement {
    let icon_sig = theme.signal(if draft.restricted {
        SignalPriority::Pending
    } else {
        SignalPriority::Success
    });

    let mut card = div()
        .w_full()
        .p(px(16.))
        .rounded(theme.r_dock)
        .bg(theme.panel)
        .border_1()
        .border_color(theme.line)
        .flex()
        .flex_col()
        .gap(px(12.))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(12.))
                        .child(
                            div()
                                .w(px(38.))
                                .h(px(38.))
                                .rounded(theme.r_control)
                                .bg(icon_sig.bg)
                                .border_1()
                                .border_color(icon_sig.border)
                                .flex()
                                .items_center()
                                .justify_center()
                                .flex_shrink_0()
                                .child(
                                    svg()
                                        .path(if draft.restricted {
                                            IconName::SlidersHorizontal.path()
                                        } else {
                                            IconName::ShieldCheck.path()
                                        })
                                        .size(px(18.))
                                        .text_color(icon_sig.ink),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_size(px(theme.typo.ui_size))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(theme.text)
                                        .child("访问权限与模型"),
                                )
                                .child(
                                    div()
                                        .text_size(px(theme.typo.caption_size))
                                        .text_color(theme.text_muted)
                                        .truncate()
                                        .child(draft.summary_line()),
                                ),
                        ),
                )
                .child(
                    render_toggle_switch_pill(
                        "settings-toggle-restrict-scope",
                        "限制访问范围",
                        draft.restricted,
                        theme,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_pairing_grant_restricted(cx);
                    })),
                ),
        );

    if draft.restricted {
        card = card.child(
            div()
                .pt(px(12.))
                .border_t_1()
                .border_color(theme.line)
                .child(render_grant_scope_editor(
                    GrantEditorMode::PairingGenerator,
                    "settings-grant-gen",
                    theme,
                    snap,
                    draft,
                    window_view,
                    cx,
                )),
        );
    }

    card
}

fn render_advanced_identity_card(
    theme: &GpuiTheme,
    snap: &SettingsSnapshot,
    window_view: &SettingsWindow,
    copied_key: Option<&str>,
    cx: &mut Context<SettingsWindow>,
) -> impl IntoElement {
    let expanded = window_view.is_peers_advanced_expanded();
    let identity = snap.local_host_identity.as_ref();
    let host_id = identity
        .map(|h| h.host_id.clone())
        .unwrap_or_else(|| "未初始化（回放或启动中）".to_string());
    let full_fp = identity.map(|h| h.cert_sha256.clone()).unwrap_or_default();
    let short_fp = if full_fp.is_empty() {
        "-".to_string()
    } else {
        format_short_fingerprint(&full_fp)
    };
    let host_copied = copied_key == Some("settings-peer-host-id");
    let fp_copied = copied_key == Some("settings-peer-cert-fp");
    let copy_host = host_id.clone();
    let copy_fp = full_fp.clone();

    let legacy_expanded = window_view.is_generate_pairing_expanded();
    let issued_legacy_code = window_view.issued_pairing_code();
    let v1_copied = copied_key == Some("settings-peer-issued-code");
    let now_ms = unix_epoch_ms();
    let enabled_ws_count = snap.shared_workspaces.iter().filter(|w| w.enabled).count();

    let mut card = div()
        .w_full()
        .p(px(14.))
        .rounded(theme.r_dock)
        .bg(theme.panel)
        .border_1()
        .border_color(theme.line)
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(
            div()
                .id("settings-toggle-peers-advanced")
                .cursor_pointer()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.toggle_peers_advanced_expanded(cx);
                }))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            svg()
                                .path(if expanded {
                                    IconName::ChevronDown.path()
                                } else {
                                    IconName::ChevronRight.path()
                                })
                                .size(px(14.))
                                .text_color(theme.text_muted),
                        )
                        .child(
                            div()
                                .text_size(px(theme.typo.ui_sm_size))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.text)
                                .child("高级信息 · 本机身份与证书"),
                        ),
                )
                .child(
                    div()
                        .text_size(px(theme.typo.caption_size))
                        .text_color(theme.text_faint)
                        .child(if expanded { "收起" } else { "一般无需改动" }),
                ),
        );

    if expanded {
        card = card.child(
            div()
                .pt(px(10.))
                .border_t_1()
                .border_color(theme.line)
                .flex()
                .flex_col()
                .gap(px(8.))
                // Host ID
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(12.))
                                .child(
                                    div()
                                        .text_size(px(theme.typo.caption_size))
                                        .text_color(theme.text_faint)
                                        .flex_shrink_0()
                                        .child("本机 Host ID"),
                                )
                                .child(
                                    div()
                                        .font(theme.fonts.mono_font.clone())
                                        .text_size(px(theme.typo.caption_size))
                                        .text_color(theme.text)
                                        .truncate()
                                        .child(host_id),
                                ),
                        )
                        .when(identity.is_some(), |row| {
                            row.child(small_copy_button(
                                "settings-btn-copy-host-id",
                                host_copied,
                                theme,
                                cx.listener(move |this, _, _, cx| {
                                    this.copy_text_to_clipboard(
                                        "settings-peer-host-id".into(),
                                        copy_host.clone(),
                                        cx,
                                    );
                                }),
                            ))
                        }),
                )
                // TLS Fingerprint
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(12.))
                                .child(
                                    div()
                                        .text_size(px(theme.typo.caption_size))
                                        .text_color(theme.text_faint)
                                        .flex_shrink_0()
                                        .child("TLS 证书指纹"),
                                )
                                .child(
                                    div()
                                        .font(theme.fonts.mono_font.clone())
                                        .text_size(px(theme.typo.caption_size))
                                        .text_color(theme.text_muted)
                                        .truncate()
                                        .child(short_fp),
                                ),
                        )
                        .when(!full_fp.is_empty(), |row| {
                            row.child(small_copy_button(
                                "settings-btn-copy-cert-fp",
                                fp_copied,
                                theme,
                                cx.listener(move |this, _, _, cx| {
                                    this.copy_text_to_clipboard(
                                        "settings-peer-cert-fp".into(),
                                        copy_fp.clone(),
                                        cx,
                                    );
                                }),
                            ))
                        }),
                )
                // mTLS listen addr
                .child(render_kv_row(
                    theme,
                    "mTLS 监听地址",
                    snap.peer_server_listen_addr
                        .as_deref()
                        .unwrap_or("按需监听（Tailnet / 局域网）"),
                    true,
                ))
                // Shared workspaces shortcut
                .child(
                    div()
                        .py(px(4.))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(theme.typo.caption_size))
                                .text_color(theme.text_muted)
                                .child(format!(
                                    "已共享工作区：{} / {} 个项目",
                                    enabled_ws_count,
                                    snap.workspaces.len()
                                )),
                        )
                        .child(
                            div()
                                .id("settings-peers-manage-shared-workspaces")
                                .h(px(26.))
                                .px(px(10.))
                                .rounded(theme.r_control)
                                .bg(theme.inset)
                                .border_1()
                                .border_color(theme.line_strong)
                                .cursor_pointer()
                                .hover(|s| s.bg(theme.hover))
                                .flex()
                                .items_center()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.select_section(SettingsSection::Workspaces, window, cx);
                                }))
                                .child(
                                    div()
                                        .text_size(px(theme.typo.caption_size))
                                        .text_color(theme.text)
                                        .child("前往工作区管理 →"),
                                ),
                        ),
                )
                // Legacy p4dpair1 generator
                .child(render_legacy_v1_generator_box(
                    theme,
                    legacy_expanded,
                    issued_legacy_code,
                    now_ms,
                    v1_copied,
                    cx,
                )),
        );
    }

    card
}

fn render_legacy_v1_generator_box(
    theme: &GpuiTheme,
    expanded: bool,
    issued_legacy_code: Option<&IssuedPairingCode>,
    now_ms: i64,
    v1_copied: bool,
    cx: &mut Context<SettingsWindow>,
) -> impl IntoElement {
    div()
        .rounded(theme.r_control)
        .bg(theme.inset)
        .border_1()
        .border_color(theme.line)
        .p(px(10.))
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            div()
                .id("settings-toggle-generate-pairing")
                .cursor_pointer()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.toggle_generate_pairing_expanded(cx);
                }))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            svg()
                                .path(if expanded {
                                    IconName::ChevronDown.path()
                                } else {
                                    IconName::ChevronRight.path()
                                })
                                .size(px(13.))
                                .text_color(theme.text_muted),
                        )
                        .child(
                            div()
                                .text_size(px(theme.typo.caption_size))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(theme.text_muted)
                                .child("兼容基础 p4dpair1 配对码（桌面互控 · 默认零入站授权）"),
                        ),
                )
                .child(
                    div()
                        .text_size(px(theme.typo.caption_size))
                        .text_color(theme.text_faint)
                        .child(if expanded { "收起" } else { "展开" }),
                ),
        )
        .when(expanded, |box_col| {
            box_col
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .id("settings-btn-generate-pairing-code")
                                .h(px(28.))
                                .px(px(10.))
                                .rounded(theme.r_control)
                                .bg(theme.panel)
                                .border_1()
                                .border_color(theme.line_strong)
                                .cursor_pointer()
                                .hover(|s| s.bg(theme.hover))
                                .active(|s| s.bg(theme.active))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.generate_pairing_code(cx);
                                }))
                                .child(
                                    svg()
                                        .path(IconName::Sparkles.path())
                                        .size(px(12.))
                                        .text_color(theme.text),
                                )
                                .child(
                                    div()
                                        .text_size(px(theme.typo.caption_size))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(theme.text)
                                        .child(if issued_legacy_code.is_some() {
                                            "重新生成 p4dpair1 配对码"
                                        } else {
                                            "生成 p4dpair1 配对码"
                                        }),
                                ),
                        )
                        .when_some(issued_legacy_code, |row, code| {
                            let (countdown, expired) =
                                format_pairing_countdown(code.payload.expires_at_ms, now_ms);
                            row.child(
                                div()
                                    .font_features(theme.tabular_nums())
                                    .text_size(px(theme.typo.caption_size))
                                    .text_color(if expired {
                                        theme.signal_error_ink
                                    } else {
                                        theme.text_muted
                                    })
                                    .child(countdown),
                            )
                        }),
                )
                .when_some(issued_legacy_code, |col, issued| {
                    let full_code = issued.code.clone();
                    let preview = truncate_code_preview(&full_code);
                    col.child(
                        div()
                            .px(px(9.))
                            .py(px(7.))
                            .rounded(theme.r_control)
                            .bg(theme.panel)
                            .border_1()
                            .border_color(theme.line)
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .font(theme.fonts.mono_font.clone())
                                    .text_size(px(theme.typo.caption_size))
                                    .text_color(theme.text)
                                    .truncate()
                                    .child(preview),
                            )
                            .child(small_copy_button(
                                "settings-btn-copy-pairing-code",
                                v1_copied,
                                theme,
                                cx.listener(move |this, _, _, cx| {
                                    this.copy_text_to_clipboard(
                                        "settings-peer-issued-code".into(),
                                        full_code.clone(),
                                        cx,
                                    );
                                }),
                            )),
                    )
                })
        })
}

// =========================================================================
// TAB 2 · 远程主机
// =========================================================================

fn render_remote_tab(
    theme: &GpuiTheme,
    window_view: &SettingsWindow,
    cx: &mut Context<SettingsWindow>,
) -> impl IntoElement {
    let snap = window_view.snapshot();
    let pairing_input = window_view.pairing_code_input();
    let raw_pairing_input = pairing_input.read(cx).value().to_string();

    div()
        .flex()
        .flex_col()
        .gap(px(16.))
        .child(render_compact_consume_pairing_card(
            theme,
            pairing_input,
            &raw_pairing_input,
            cx,
        ))
        .child(render_paired_peers_card(theme, snap, window_view, cx))
}

fn render_compact_consume_pairing_card(
    theme: &GpuiTheme,
    pairing_input: &gpui::Entity<gpui_component::input::InputState>,
    raw_input: &str,
    cx: &mut Context<SettingsWindow>,
) -> impl IntoElement {
    let now_ms = unix_epoch_ms();
    let preview = parse_pairing_code_preview(raw_input, now_ms);
    let can_submit = matches!(
        preview,
        PairingCodePreview::ValidV1 { expired: false, .. }
            | PairingCodePreview::ValidV2 { expired: false, .. }
    );

    let mut card = div()
        .w_full()
        .p(px(16.))
        .rounded(theme.r_dock)
        .bg(theme.panel)
        .border_1()
        .border_color(theme.line)
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(
                    div()
                        .text_size(px(17.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.text)
                        .child("连接远程主机"),
                )
                .child(
                    div()
                        .text_size(px(theme.typo.caption_size))
                        .text_color(theme.text_muted)
                        .child("粘贴 p4dpair1: 建立桌面配对，或粘贴 p4dpair2: 预览权限（实时核验指纹与授权摘要，不暴露明文密钥）"),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .child(Input::new(pairing_input).text_size(px(theme.typo.ui_size))),
                )
                .child(
                    div()
                        .id("settings-btn-submit-pairing-code")
                        .h(px(34.))
                        .px(px(14.))
                        .rounded(theme.r_control)
                        .bg(if can_submit { theme.ink } else { theme.inset })
                        .border_1()
                        .border_color(if can_submit { theme.ink } else { theme.line })
                        .when(can_submit, |btn| {
                            btn.cursor_pointer()
                                .hover(|s| s.opacity(0.9))
                                .active(|s| s.bg(theme.press_ink_bg()))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.submit_pairing_code(window, cx);
                                }))
                        })
                        .flex()
                        .items_center()
                        .justify_center()
                        .flex_shrink_0()
                        .child(
                            div()
                                .text_size(px(theme.typo.ui_sm_size))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(if can_submit {
                                    theme.ink_fg
                                } else {
                                    theme.text_ghost
                                })
                                .child("确认配对"),
                        ),
                ),
        );

    match preview {
        PairingCodePreview::Empty => {}
        PairingCodePreview::Invalid { message } => {
            let err_sig = theme.signal(SignalPriority::Error);
            card = card.child(
                div()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(theme.r_control)
                    .bg(err_sig.bg)
                    .border_1()
                    .border_color(err_sig.border)
                    .text_size(px(theme.typo.caption_size))
                    .text_color(err_sig.ink)
                    .child(message),
            );
        }
        PairingCodePreview::ValidV2 {
            invite_id,
            host_id,
            display_name,
            fingerprint_prefix_12,
            workspace_count,
            harness_count,
            model_count,
            capability_summary,
            grant_digest_prefix_12,
            expires_at_ms,
            expired,
            has_relay,
            endpoint_count,
        } => {
            let sig = theme.signal(if expired {
                SignalPriority::Error
            } else {
                SignalPriority::Success
            });
            let (countdown, _) = format_pairing_countdown(expires_at_ms, now_ms);
            let net_desc = match (endpoint_count > 0, has_relay) {
                (true, true) => format!("{endpoint_count} 个直连端点 + Relay"),
                (true, false) => format!("{endpoint_count} 个直连端点"),
                (false, true) => "仅 Relay 隧道".to_string(),
                (false, false) => "无预设地址".to_string(),
            };
            card = card.child(
                div()
                    .p(px(12.))
                    .rounded(theme.r_control)
                    .bg(theme.inset)
                    .border_1()
                    .border_color(sig.border)
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                div()
                                    .px(px(7.))
                                    .h(px(24.))
                                    .rounded(theme.r_chip)
                                    .bg(sig.bg)
                                    .border_1()
                                    .border_color(sig.border)
                                    .flex()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_size(px(theme.typo.caption_size))
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(sig.ink)
                                            .child(if expired {
                                                "p4dpair2 权限预览（已过期）"
                                            } else {
                                                "p4dpair2 权限预览（核验通过）"
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .font_features(theme.tabular_nums())
                                    .text_size(px(theme.typo.caption_size))
                                    .text_color(if expired {
                                        theme.signal_error_ink
                                    } else {
                                        theme.text_muted
                                    })
                                    .child(countdown),
                            ),
                    )
                    .child(render_kv_row(
                        theme,
                        "对方主机",
                        format!("{display_name}（{host_id}）"),
                        true,
                    ))
                    .child(render_kv_row(
                        theme,
                        "指纹前 12 位",
                        format!("{fingerprint_prefix_12}… · 邀请 {invite_id}"),
                        true,
                    ))
                    .child(render_kv_row(
                        theme,
                        "授权摘要",
                        format!(
                            "{workspace_count} 个工作区 · {harness_count} 个引擎 · {model_count} 个模型 · {capability_summary}"
                        ),
                        false,
                    ))
                    .child(render_kv_row(
                        theme,
                        "授权摘要哈希 / 链路",
                        format!("{grant_digest_prefix_12}… · {net_desc}"),
                        true,
                    )),
            );
        }
        PairingCodePreview::ValidV1 {
            host_id,
            display_name,
            fingerprint_prefix_12,
            expires_at_ms,
            expired,
            has_relay,
            endpoint_count,
        } => {
            let sig = theme.signal(if expired {
                SignalPriority::Error
            } else {
                SignalPriority::Success
            });
            let (countdown, _) = format_pairing_countdown(expires_at_ms, now_ms);
            let net_desc = match (endpoint_count > 0, has_relay) {
                (true, true) => format!("{endpoint_count} 个直连端点 + Relay"),
                (true, false) => format!("{endpoint_count} 个直连端点"),
                (false, true) => "仅 Relay 隧道".to_string(),
                (false, false) => "无预设地址".to_string(),
            };
            card = card.child(
                div()
                    .p(px(12.))
                    .rounded(theme.r_control)
                    .bg(theme.inset)
                    .border_1()
                    .border_color(sig.border)
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                div()
                                    .px(px(7.))
                                    .h(px(24.))
                                    .rounded(theme.r_chip)
                                    .bg(sig.bg)
                                    .border_1()
                                    .border_color(sig.border)
                                    .flex()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_size(px(theme.typo.caption_size))
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(sig.ink)
                                            .child(if expired {
                                                "p4dpair1 桌面配对码（已过期）"
                                            } else {
                                                "p4dpair1 桌面配对码（可建立互控）"
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .font_features(theme.tabular_nums())
                                    .text_size(px(theme.typo.caption_size))
                                    .text_color(if expired {
                                        theme.signal_error_ink
                                    } else {
                                        theme.text_muted
                                    })
                                    .child(countdown),
                            ),
                    )
                    .child(render_kv_row(
                        theme,
                        "对方主机",
                        format!("{display_name}（{host_id}）"),
                        true,
                    ))
                    .child(render_kv_row(
                        theme,
                        "指纹前 12 位 / 链路",
                        format!("{fingerprint_prefix_12}… · {net_desc}"),
                        true,
                    )),
            );
        }
    }

    card
}

fn render_peer_permission_summary_tag(
    theme: &GpuiTheme,
    peer_revoked: bool,
    grant: Option<&PeerPermissionGrant>,
    snap: &SettingsSnapshot,
    now_ms: i64,
) -> impl IntoElement {
    let (sig_priority, badge_label) = if peer_revoked {
        (SignalPriority::Error, "已吊销".to_string())
    } else {
        match grant {
            None => (SignalPriority::Idle, "零授权".to_string()),
            Some(g) if g.revoked_at_ms.is_some() => (SignalPriority::Error, "已吊销".to_string()),
            Some(g) if g.expires_at_ms.is_some_and(|exp| now_ms >= exp) => {
                (SignalPriority::Error, format!("已过期 v{}", g.version))
            }
            Some(g) => {
                let draft_state = PeerGrantDraftState::from_grant_for_snapshot(g, snap);
                let file_bytes_suffix = if g.capabilities.allow_read_file_bytes {
                    " · 原件读取"
                } else {
                    ""
                };
                if !draft_state.restricted {
                    (
                        SignalPriority::Success,
                        format!("完全开放{file_bytes_suffix}"),
                    )
                } else {
                    (
                        SignalPriority::Pending,
                        format!(
                            "受限授权 · {} 工作区 · {}{file_bytes_suffix}",
                            g.allowed_workspace_ids.len(),
                            peer_grant_read_write_tag(&g.capabilities)
                        ),
                    )
                }
            }
        }
    };
    let sig = theme.signal(sig_priority);

    div()
        .h(px(24.))
        .px(px(8.))
        .rounded_full()
        .bg(sig.bg)
        .border_1()
        .border_color(sig.border)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.))
        .child(div().w(px(6.)).h(px(6.)).rounded_full().bg(sig.dot))
        .child(
            div()
                .text_size(px(theme.typo.caption_size))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(sig.ink)
                .child(badge_label),
        )
}

fn render_paired_peers_card(
    theme: &GpuiTheme,
    snap: &SettingsSnapshot,
    window_view: &SettingsWindow,
    cx: &mut Context<SettingsWindow>,
) -> impl IntoElement {
    let now_ms = unix_epoch_ms();
    let online_count = snap
        .paired_peers
        .iter()
        .filter(|p| !p.revoked && snap.peer_status_for(p) == PeerConnectionStatus::Online)
        .count();

    let mut peers_card = render_section_card(theme, "已配对设备").child(
        div()
            .font(theme.fonts.mono_font.clone())
            .font_features(theme.tabular_nums())
            .text_size(px(theme.typo.caption_size))
            .text_color(theme.text_muted)
            .child(format!(
                "{} 台设备 · {} 台在线",
                snap.paired_peers.len(),
                online_count
            )),
    );

    if snap.paired_peers.is_empty() {
        peers_card = peers_card.child(
            div()
                .p(px(16.))
                .rounded(theme.r_control)
                .bg(theme.panel)
                .border_1()
                .border_color(theme.line)
                .text_size(px(theme.typo.caption_size))
                .text_color(theme.text_faint)
                .child("暂无已配对设备。可在「共享本机」生成配对码给手机扫码，或在上方粘贴对方配对码建立连接。"),
        );
        return peers_card;
    }

    for (idx, peer) in snap.paired_peers.iter().enumerate() {
        let status = snap.peer_status_for(peer);
        let peer_state = snap.peer_statuses.get(&peer.host_id);
        let transport = peer_state.and_then(|s| s.transport).unwrap_or_else(|| {
            if peer.endpoints.iter().any(|ep| !ep.trim().is_empty()) {
                workbench_core::model::PeerTransportKind::TailscaleDirect
            } else {
                workbench_core::model::PeerTransportKind::Relay
            }
        });
        let last_error = snap.peer_last_error_for(&peer.host_id);
        let short_fp = format_short_fingerprint(&peer.cert_sha256);
        let grant = snap.peer_grant_for(&peer.host_id);
        let has_active_grant = grant.is_some_and(|g| g.revoked_at_ms.is_none());
        let is_editing = window_view.editing_grant_peer_id() == Some(peer.host_id.as_str());
        let is_confirming_revoke =
            window_view.pending_revoke_peer_id() == Some(peer.host_id.as_str());
        let is_confirming_unpair =
            window_view.pending_inline_unpair_peer_id() == Some(peer.host_id.as_str());

        let host_refresh = peer.host_id.clone();
        let host_edit_grant = peer.host_id.clone();
        let host_revoke_grant = peer.host_id.clone();
        let host_revoke_req = peer.host_id.clone();
        let host_revoke_confirm = peer.host_id.clone();
        let host_restore = peer.host_id.clone();
        let host_unpair_req = peer.host_id.clone();
        let host_unpair_confirm = peer.host_id.clone();

        let has_error_state = matches!(
            status,
            PeerConnectionStatus::Offline | PeerConnectionStatus::Revoked
        ) || last_error.is_some();
        let lock_progress = window_view.peer_lock_progress(&peer.host_id);

        let mut peer_row = div()
            .id(SharedString::from(format!("settings-peer-row-{idx}")))
            .p(px(14.))
            .rounded(theme.r_dock)
            .bg(theme.panel)
            .when(has_error_state, |row| {
                row.border_2().border_color(theme.signal_error)
            })
            .when(!has_error_state, |row| {
                row.border_1().border_color(if is_editing {
                    theme.brand
                } else {
                    theme.line
                })
            })
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.))
                            .child(
                                div()
                                    .w(px(38.))
                                    .h(px(38.))
                                    .rounded(theme.r_control)
                                    .bg(theme.inset)
                                    .border_1()
                                    .border_color(theme.line)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .flex_shrink_0()
                                    .child(
                                        svg()
                                            .path(IconName::Server.path())
                                            .size(px(18.))
                                            .text_color(if peer.revoked {
                                                theme.text_ghost
                                            } else {
                                                theme.text_muted
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .flex_wrap()
                                            .items_center()
                                            .gap(px(7.))
                                            .child(render_peer_status_dot(theme, status))
                                            .child(
                                                div()
                                                    .text_size(px(theme.typo.ui_size))
                                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                                    .text_color(if peer.revoked {
                                                        theme.text_muted
                                                    } else {
                                                        theme.text
                                                    })
                                                    .truncate()
                                                    .child(peer.display_name.clone()),
                                            )
                                            .child(render_peer_permission_summary_tag(
                                                theme,
                                                peer.revoked,
                                                grant,
                                                snap,
                                                now_ms,
                                            ))
                                            .child(render_transport_badge(theme, transport))
                                            .child(render_fixed_peer_status_badge(
                                                theme,
                                                idx,
                                                status,
                                                lock_progress,
                                            )),
                                    )
                                    .child(
                                        div()
                                            .font(theme.fonts.mono_font.clone())
                                            .text_size(px(theme.typo.caption_size))
                                            .text_color(theme.text_faint)
                                            .truncate()
                                            .child(format!("{} · 指纹 {}", peer.host_id, short_fp)),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.))
                            .flex_shrink_0()
                            .when(!peer.revoked, |actions| {
                                actions
                                    .child(
                                        div()
                                            .id(("settings-edit-peer-grant", idx))
                                            .h(px(30.))
                                            .px(px(10.))
                                            .rounded(theme.r_control)
                                            .bg(if is_editing {
                                                theme.active
                                            } else {
                                                theme.inset
                                            })
                                            .border_1()
                                            .border_color(if is_editing {
                                                theme.brand
                                            } else {
                                                theme.line_strong
                                            })
                                            .cursor_pointer()
                                            .hover(|s| s.bg(theme.hover))
                                            .active(|s| s.bg(theme.active))
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(5.))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.toggle_edit_peer_grant(
                                                    host_edit_grant.clone(),
                                                    window,
                                                    cx,
                                                );
                                            }))
                                            .child(
                                                svg()
                                                    .path(IconName::SlidersHorizontal.path())
                                                    .size(px(12.))
                                                    .text_color(if is_editing {
                                                        theme.brand
                                                    } else {
                                                        theme.text_muted
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(theme.typo.caption_size))
                                                    .font_weight(gpui::FontWeight::MEDIUM)
                                                    .text_color(theme.text)
                                                    .child(if is_editing {
                                                        "收起权限"
                                                    } else {
                                                        "编辑权限"
                                                    }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id(("settings-refresh-peer", idx))
                                            .h(px(30.))
                                            .px(px(9.))
                                            .rounded(theme.r_control)
                                            .bg(theme.inset)
                                            .border_1()
                                            .border_color(theme.line_strong)
                                            .cursor_pointer()
                                            .hover(|s| s.bg(theme.hover))
                                            .flex()
                                            .items_center()
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.refresh_peer_host(host_refresh.clone(), cx);
                                            }))
                                            .child(
                                                div()
                                                    .text_size(px(theme.typo.caption_size))
                                                    .text_color(theme.text)
                                                    .child("刷新"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id(("settings-revoke-peer", idx))
                                            .min_w(px(crate::theme::MIN_DANGEROUS_HIT_SIZE))
                                            .h(px(crate::theme::MIN_DANGEROUS_HIT_SIZE))
                                            .px(px(10.))
                                            .rounded(theme.r_control)
                                            .bg(theme.inset)
                                            .border_1()
                                            .border_color(theme.signal_pending.opacity(0.5))
                                            .cursor_pointer()
                                            .hover(|s| s.bg(theme.hover))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.request_inline_revoke_peer(
                                                    host_revoke_req.clone(),
                                                    cx,
                                                );
                                            }))
                                            .child(
                                                div()
                                                    .text_size(px(theme.typo.caption_size))
                                                    .font_weight(gpui::FontWeight::MEDIUM)
                                                    .text_color(theme.signal_pending_ink)
                                                    .child("吊销"),
                                            ),
                                    )
                            })
                            .when(peer.revoked, |actions| {
                                actions.child(
                                    div()
                                        .id(("settings-restore-peer", idx))
                                        .h(px(30.))
                                        .px(px(10.))
                                        .rounded(theme.r_control)
                                        .bg(theme.inset)
                                        .border_1()
                                        .border_color(theme.signal_idle.opacity(0.5))
                                        .cursor_pointer()
                                        .hover(|s| s.bg(theme.hover))
                                        .flex()
                                        .items_center()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.set_paired_peer_revoked(
                                                host_restore.clone(),
                                                false,
                                                cx,
                                            );
                                        }))
                                        .child(
                                            div()
                                                .text_size(px(theme.typo.caption_size))
                                                .font_weight(gpui::FontWeight::MEDIUM)
                                                .text_color(theme.text)
                                                .child("恢复"),
                                        ),
                                )
                            })
                            .child(
                                div()
                                    .id(("settings-unpair-peer", idx))
                                    .min_w(px(crate::theme::MIN_DANGEROUS_HIT_SIZE))
                                    .h(px(crate::theme::MIN_DANGEROUS_HIT_SIZE))
                                    .px(px(10.))
                                    .rounded(theme.r_control)
                                    .bg(theme.signal_error.opacity(0.12))
                                    .border_1()
                                    .border_color(theme.signal_error.opacity(0.42))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme.signal_error.opacity(0.2)))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.request_inline_unpair_peer(
                                            host_unpair_req.clone(),
                                            cx,
                                        );
                                    }))
                                    .child(
                                        div()
                                            .text_size(px(theme.typo.caption_size))
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(theme.signal_error_ink)
                                            .child("解除配对"),
                                    ),
                            ),
                    ),
            )
            .when_some(last_error.map(str::to_string), |col, err| {
                col.child(
                    div()
                        .text_size(px(theme.typo.caption_size))
                        .text_color(theme.signal_error_ink)
                        .truncate()
                        .child(format!("连接异常：{err}")),
                )
            });

        // Inline secondary confirmation for Revoke
        if is_confirming_revoke {
            let err_sig = theme.signal(SignalPriority::Error);
            peer_row = peer_row.child(
                div()
                    .p(px(10.))
                    .rounded(theme.r_control)
                    .bg(err_sig.bg)
                    .border_1()
                    .border_color(err_sig.border)
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                svg()
                                    .path(IconName::ShieldAlert.path())
                                    .size(px(15.))
                                    .text_color(err_sig.ink),
                            )
                            .child(
                                div()
                                    .text_size(px(theme.typo.caption_size))
                                    .text_color(theme.text)
                                    .child(format!(
                                        "确认吊销「{}」？吊销后将立即断开连接，随时可恢复。",
                                        peer.display_name
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.))
                            .flex_shrink_0()
                            .child(
                                div()
                                    .id(("settings-cancel-inline-revoke", idx))
                                    .h(px(28.))
                                    .px(px(10.))
                                    .rounded(theme.r_control)
                                    .bg(theme.panel)
                                    .border_1()
                                    .border_color(theme.line_strong)
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.cancel_inline_revoke_peer(cx);
                                    }))
                                    .child(
                                        div()
                                            .text_size(px(theme.typo.caption_size))
                                            .text_color(theme.text)
                                            .child("取消"),
                                    ),
                            )
                            .child(
                                div()
                                    .id(("settings-confirm-inline-revoke", idx))
                                    .h(px(28.))
                                    .px(px(10.))
                                    .rounded(theme.r_control)
                                    .bg(theme.signal_error)
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.confirm_inline_revoke_peer(
                                            host_revoke_confirm.clone(),
                                            cx,
                                        );
                                    }))
                                    .child(
                                        div()
                                            .text_size(px(theme.typo.caption_size))
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(rgb(0xFFFFFF))
                                            .child("确认吊销"),
                                    ),
                            ),
                    ),
            );
        }

        // Inline secondary confirmation for Unpair
        if is_confirming_unpair {
            let err_sig = theme.signal(SignalPriority::Error);
            peer_row = peer_row.child(
                div()
                    .p(px(10.))
                    .rounded(theme.r_control)
                    .bg(err_sig.bg)
                    .border_1()
                    .border_color(err_sig.border)
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                svg()
                                    .path(IconName::ShieldAlert.path())
                                    .size(px(15.))
                                    .text_color(err_sig.ink),
                            )
                            .child(
                                div()
                                    .text_size(px(theme.typo.caption_size))
                                    .text_color(theme.text)
                                    .child(format!(
                                        "确认永久解除与「{}」的配对？将移除双向 mTLS 信任并清理缓存。",
                                        peer.display_name
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.))
                            .flex_shrink_0()
                            .child(
                                div()
                                    .id(("settings-cancel-inline-unpair", idx))
                                    .h(px(28.))
                                    .px(px(10.))
                                    .rounded(theme.r_control)
                                    .bg(theme.panel)
                                    .border_1()
                                    .border_color(theme.line_strong)
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.cancel_inline_unpair_peer(cx);
                                    }))
                                    .child(
                                        div()
                                            .text_size(px(theme.typo.caption_size))
                                            .text_color(theme.text)
                                            .child("取消"),
                                    ),
                            )
                            .child(
                                div()
                                    .id(("settings-confirm-inline-unpair", idx))
                                    .h(px(28.))
                                    .px(px(10.))
                                    .rounded(theme.r_control)
                                    .bg(theme.signal_error)
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.unpair_peer(host_unpair_confirm.clone(), window, cx);
                                    }))
                                    .child(
                                        div()
                                            .text_size(px(theme.typo.caption_size))
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(rgb(0xFFFFFF))
                                            .child("确认解除配对"),
                                    ),
                            ),
                    ),
            );
        }

        // Inline expandable permission editor reusing the same progressive toggle + fine-tuning panel
        if is_editing {
            let edit_draft = window_view.editing_grant_draft();
            let edit_validation = edit_draft.validate_for_snapshot(snap);
            let can_save = edit_validation.is_ok();
            let missing_hint = edit_validation.err().map(|errs| errs.join("；"));
            let expected_ver = window_view.editing_grant_expected_version();
            let edit_error = window_view.editing_grant_error().map(str::to_string);

            let mut editor = div()
                .mt(px(4.))
                .p(px(14.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line_strong)
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_size(px(theme.typo.ui_sm_size))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(theme.text)
                                        .child(format!("「{}」可访问本机的范围", peer.display_name)),
                                )
                                .child(
                                    div()
                                        .text_size(px(theme.typo.caption_size))
                                        .text_color(theme.text_muted)
                                        .truncate()
                                        .child(edit_draft.summary_line()),
                                ),
                        )
                        .child(
                            render_toggle_switch_pill(
                                ("settings-toggle-edit-restrict-scope", idx),
                                "限制访问范围",
                                edit_draft.restricted,
                                theme,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_editing_grant_restricted(cx);
                            })),
                        ),
                )
                .when_some(edit_error, |col, err| {
                    let err_sig = theme.signal(SignalPriority::Error);
                    col.child(
                        div()
                            .px(px(9.))
                            .py(px(7.))
                            .rounded(theme.r_control)
                            .bg(err_sig.bg)
                            .border_1()
                            .border_color(err_sig.border)
                            .text_size(px(theme.typo.caption_size))
                            .text_color(err_sig.ink)
                            .child(err),
                    )
                });

            if edit_draft.restricted {
                editor = editor.child(
                    div()
                        .pt(px(10.))
                        .border_t_1()
                        .border_color(theme.line)
                        .child(render_grant_scope_editor(
                            GrantEditorMode::InlinePeerEdit,
                            "settings-edit-grant",
                            theme,
                            snap,
                            edit_draft,
                            window_view,
                            cx,
                        )),
                );
            }

            editor = editor
                .when_some(missing_hint, |col, hint| {
                    let pend_sig = theme.signal(SignalPriority::Pending);
                    col.child(
                        div()
                            .px(px(9.))
                            .py(px(6.))
                            .rounded(theme.r_control)
                            .bg(pend_sig.bg)
                            .border_1()
                            .border_color(pend_sig.border)
                            .text_size(px(theme.typo.caption_size))
                            .text_color(pend_sig.ink)
                            .child(format!("保存前需补充：{hint}")),
                    )
                })
                .child(
                    div()
                        .pt(px(8.))
                        .border_t_1()
                        .border_color(theme.line)
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .font(theme.fonts.mono_font.clone())
                                .text_size(px(theme.typo.caption_size))
                                .text_color(theme.text_faint)
                                .child(if expected_ver == 0 {
                                    "新建授权（v0 → v1）".to_string()
                                } else {
                                    format!("基线 v{expected_ver} · 保存后立即生效")
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.))
                                .flex_shrink_0()
                                .when(has_active_grant, |btns| {
                                    btns.child(
                                        div()
                                            .id(("settings-revoke-peer-grant", idx))
                                            .h(px(28.))
                                            .px(px(10.))
                                            .rounded(theme.r_control)
                                            .bg(theme.panel)
                                            .border_1()
                                            .border_color(theme.signal_pending.opacity(0.5))
                                            .cursor_pointer()
                                            .hover(|s| s.bg(theme.hover))
                                            .flex()
                                            .items_center()
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.revoke_peer_grant(
                                                    host_revoke_grant.clone(),
                                                    cx,
                                                );
                                            }))
                                            .child(
                                                div()
                                                    .text_size(px(theme.typo.caption_size))
                                                    .text_color(theme.signal_pending_ink)
                                                    .child("撤销入站授权"),
                                            ),
                                    )
                                })
                                .child(
                                    div()
                                        .id("settings-btn-cancel-edit-peer-grant")
                                        .h(px(28.))
                                        .px(px(10.))
                                        .rounded(theme.r_control)
                                        .bg(theme.panel)
                                        .border_1()
                                        .border_color(theme.line_strong)
                                        .cursor_pointer()
                                        .hover(|s| s.bg(theme.hover))
                                        .flex()
                                        .items_center()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.close_edit_peer_grant(cx);
                                        }))
                                        .child(
                                            div()
                                                .text_size(px(theme.typo.caption_size))
                                                .text_color(theme.text)
                                                .child("取消"),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("settings-btn-save-peer-grant")
                                        .h(px(28.))
                                        .px(px(12.))
                                        .rounded(theme.r_control)
                                        .bg(if can_save { theme.ink } else { theme.panel })
                                        .border_1()
                                        .border_color(if can_save {
                                            theme.ink
                                        } else {
                                            theme.line
                                        })
                                        .when(can_save, |btn| {
                                            btn.cursor_pointer()
                                                .hover(|s| s.opacity(0.9))
                                                .active(|s| s.bg(theme.press_ink_bg()))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.save_editing_peer_grant(cx);
                                                }))
                                        })
                                        .flex()
                                        .items_center()
                                        .child(
                                            div()
                                                .text_size(px(theme.typo.caption_size))
                                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                                .text_color(if can_save {
                                                    theme.ink_fg
                                                } else {
                                                    theme.text_ghost
                                                })
                                                .child("保存权限"),
                                        ),
                                ),
                        ),
                );

            peer_row = peer_row.child(editor);
        }

        peers_card = peers_card.child(peer_row);
    }

    peers_card
}

// =========================================================================
// Shared Fine-Grained Scope Editor (only shown when `restricted == true`)
// =========================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum GrantEditorMode {
    PairingGenerator,
    InlinePeerEdit,
}

#[allow(clippy::too_many_arguments)]
fn render_grant_scope_editor(
    mode: GrantEditorMode,
    id_prefix: &'static str,
    theme: &GpuiTheme,
    snap: &SettingsSnapshot,
    draft: &PeerGrantDraftState,
    window_view: &SettingsWindow,
    cx: &mut Context<SettingsWindow>,
) -> impl IntoElement {
    let enabled_shared: Vec<_> = snap
        .shared_workspaces
        .iter()
        .filter(|w| w.enabled)
        .collect();
    let enabled_id_set: BTreeSet<&str> = enabled_shared
        .iter()
        .map(|w| w.shared_workspace_id.as_str())
        .collect();
    let stale_selected_ws: Vec<String> = draft
        .selected_workspace_ids
        .iter()
        .filter(|id| !enabled_id_set.contains(id.as_str()))
        .cloned()
        .collect();

    // Section 1: Workspaces
    let mut step1_body = div().flex().flex_col().gap(px(8.)).child(
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .text_size(px(theme.typo.ui_sm_size))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .child("可访问工作区"),
            )
            .child(
                div()
                    .font(theme.fonts.mono_font.clone())
                    .font_features(theme.tabular_nums())
                    .text_size(px(theme.typo.caption_size))
                    .text_color(theme.text_faint)
                    .child(format!(
                        "已选 {} / {} 个已共享工作区",
                        draft.selected_workspace_ids.len(),
                        enabled_shared.len()
                    )),
            ),
    );

    if enabled_shared.is_empty() && stale_selected_ws.is_empty() {
        step1_body = step1_body.child(
            div()
                .p(px(10.))
                .rounded(theme.r_control)
                .bg(theme.panel)
                .border_1()
                .border_color(theme.line)
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(theme.typo.caption_size))
                        .text_color(theme.text_muted)
                        .child("当前尚无已启用共享的工作区，请先前往「工作区」页开启项目共享白名单。"),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("{id_prefix}-goto-workspaces")))
                        .h(px(28.))
                        .px(px(10.))
                        .rounded(theme.r_control)
                        .bg(theme.ink)
                        .cursor_pointer()
                        .hover(|s| s.opacity(0.9))
                        .active(|s| s.bg(theme.press_ink_bg()))
                        .flex()
                        .items_center()
                        .flex_shrink_0()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.select_section(SettingsSection::Workspaces, window, cx);
                        }))
                        .child(
                            div()
                                .text_size(px(theme.typo.caption_size))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(theme.ink_fg)
                                .child("前往工作区开启共享 →"),
                        ),
                ),
        );
    } else {
        let mut ws_wrap = div().flex().flex_row().flex_wrap().gap(px(6.));
        for (idx, rec) in enabled_shared.iter().enumerate() {
            let ws_id = rec.shared_workspace_id.clone();
            let selected = draft.selected_workspace_ids.contains(&ws_id);
            let ws_name = snap
                .workspaces
                .iter()
                .find(|w| w.id == rec.project_id)
                .map(|w| w.name.clone())
                .unwrap_or_else(|| rec.project_id.clone());
            let click_ws_id = ws_id.clone();
            ws_wrap = ws_wrap.child(
                div()
                    .id(SharedString::from(format!("{id_prefix}-ws-{idx}")))
                    .h(px(30.))
                    .px(px(10.))
                    .rounded(theme.r_chip)
                    .cursor_pointer()
                    .bg(if selected { theme.active } else { theme.panel })
                    .border_1()
                    .border_color(if selected { theme.brand } else { theme.line })
                    .hover(|s| s.bg(theme.hover))
                    .active(|s| s.bg(theme.active))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .on_click(cx.listener(move |this, _, _, cx| match mode {
                        GrantEditorMode::PairingGenerator => {
                            this.toggle_pairing_grant_workspace(click_ws_id.clone(), cx);
                        }
                        GrantEditorMode::InlinePeerEdit => {
                            this.toggle_editing_grant_workspace(click_ws_id.clone(), cx);
                        }
                    }))
                    .child(
                        svg()
                            .path(if selected {
                                IconName::SquareCheck.path()
                            } else {
                                IconName::Square.path()
                            })
                            .size(px(13.))
                            .text_color(if selected {
                                theme.brand
                            } else {
                                theme.text_faint
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(theme.typo.caption_size))
                            .font_weight(if selected {
                                gpui::FontWeight::SEMIBOLD
                            } else {
                                gpui::FontWeight::MEDIUM
                            })
                            .text_color(if selected {
                                theme.text
                            } else {
                                theme.text_muted
                            })
                            .child(ws_name),
                    )
                    .child(
                        div()
                            .font(theme.fonts.mono_font.clone())
                            .text_size(px(theme.typo.caption_size))
                            .text_color(theme.text_faint)
                            .child(ws_id),
                    ),
            );
        }
        for (sidx, stale_id) in stale_selected_ws.iter().enumerate() {
            let click_ws_id = stale_id.clone();
            let err_sig = theme.signal(SignalPriority::Pending);
            ws_wrap = ws_wrap.child(
                div()
                    .id(SharedString::from(format!("{id_prefix}-ws-stale-{sidx}")))
                    .h(px(30.))
                    .px(px(10.))
                    .rounded(theme.r_chip)
                    .cursor_pointer()
                    .bg(err_sig.bg)
                    .border_1()
                    .border_color(err_sig.border)
                    .hover(|s| s.opacity(0.88))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .on_click(cx.listener(move |this, _, _, cx| match mode {
                        GrantEditorMode::PairingGenerator => {
                            this.toggle_pairing_grant_workspace(click_ws_id.clone(), cx);
                        }
                        GrantEditorMode::InlinePeerEdit => {
                            this.toggle_editing_grant_workspace(click_ws_id.clone(), cx);
                        }
                    }))
                    .child(
                        svg()
                            .path(IconName::SquareCheck.path())
                            .size(px(13.))
                            .text_color(err_sig.ink),
                    )
                    .child(
                        div()
                            .font(theme.fonts.mono_font.clone())
                            .text_size(px(theme.typo.caption_size))
                            .text_color(err_sig.ink)
                            .child(format!("{stale_id}（共享已停用，点击移除）")),
                    ),
            );
        }
        step1_body = step1_body.child(ws_wrap);
    }

    // Section 2: Engines & Models
    let mut step2_body = div().flex().flex_col().gap(px(8.)).child(
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .text_size(px(theme.typo.ui_sm_size))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .child("引擎与模型白名单"),
            )
            .child(
                div()
                    .font(theme.fonts.mono_font.clone())
                    .font_features(theme.tabular_nums())
                    .text_size(px(theme.typo.caption_size))
                    .text_color(theme.text_faint)
                    .child(format!(
                        "{} 个引擎 · {} 个模型",
                        draft.selected_harnesses.len(),
                        draft.selected_model_count()
                    )),
            ),
    );

    for harness in GRANT_HARNESS_ORDER {
        let harness_selected = draft.selected_harnesses.contains(&harness);
        let catalog = snap
            .models_by_harness
            .get(&harness)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let selected_set = draft.selected_models.get(&harness);
        let selected_count = selected_set.map_or(0, BTreeSet::len);
        let catalog_ids: BTreeSet<&str> = catalog.iter().map(|m| m.id.as_str()).collect();
        let manual_only_models: Vec<String> = selected_set
            .map(|set| {
                set.iter()
                    .filter(|id| !catalog_ids.contains(id.as_str()))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let manual_input = match mode {
            GrantEditorMode::PairingGenerator => window_view.grant_manual_model_input(harness),
            GrantEditorMode::InlinePeerEdit => window_view.edit_grant_manual_model_input(harness),
        };

        let mut harness_box = div()
            .p(px(9.))
            .rounded(theme.r_control)
            .bg(theme.panel)
            .border_1()
            .border_color(if harness_selected {
                theme.line_strong
            } else {
                theme.line
            })
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .id(SharedString::from(format!(
                        "{id_prefix}-harness-{}",
                        harness.code()
                    )))
                    .cursor_pointer()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .on_click(cx.listener(move |this, _, _, cx| match mode {
                        GrantEditorMode::PairingGenerator => {
                            this.toggle_pairing_grant_harness(harness, cx);
                        }
                        GrantEditorMode::InlinePeerEdit => {
                            this.toggle_editing_grant_harness(harness, cx);
                        }
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(7.))
                            .child(
                                svg()
                                    .path(if harness_selected {
                                        IconName::SquareCheck.path()
                                    } else {
                                        IconName::Square.path()
                                    })
                                    .size(px(14.))
                                    .text_color(if harness_selected {
                                        theme.brand
                                    } else {
                                        theme.text_faint
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(theme.typo.ui_sm_size))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(if harness_selected {
                                        theme.text
                                    } else {
                                        theme.text_muted
                                    })
                                    .child(harness.label()),
                            )
                            .child(
                                div()
                                    .font(theme.fonts.mono_font.clone())
                                    .text_size(px(theme.typo.caption_size))
                                    .text_color(theme.text_faint)
                                    .child(format!("目录 {} 个模型", catalog.len())),
                            ),
                    )
                    .child(
                        div()
                            .font(theme.fonts.mono_font.clone())
                            .font_features(theme.tabular_nums())
                            .text_size(px(theme.typo.caption_size))
                            .text_color(if harness_selected && selected_count == 0 {
                                theme.signal_error_ink
                            } else {
                                theme.text_muted
                            })
                            .child(if harness_selected {
                                format!("已选 {selected_count} 个模型")
                            } else {
                                "未启用".to_string()
                            }),
                    ),
            );

        if harness_selected {
            let mut models_wrap = div().flex().flex_row().flex_wrap().gap(px(6.));
            if catalog.is_empty() {
                let fallback_id = fallback_default_model_id(harness);
                let is_checked = selected_set.is_some_and(|s| s.contains(&fallback_id));
                let click_id = fallback_id.clone();
                models_wrap = models_wrap.child(
                    div()
                        .id(SharedString::from(format!(
                            "{id_prefix}-fallback-model-{}",
                            harness.code()
                        )))
                        .h(px(26.))
                        .px(px(8.))
                        .rounded(theme.r_chip)
                        .cursor_pointer()
                        .bg(if is_checked { theme.active } else { theme.inset })
                        .border_1()
                        .border_color(if is_checked { theme.brand } else { theme.line })
                        .hover(|s| s.bg(theme.hover))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.))
                        .on_click(cx.listener(move |this, _, _, cx| match mode {
                            GrantEditorMode::PairingGenerator => {
                                this.toggle_pairing_grant_model(harness, click_id.clone(), cx);
                            }
                            GrantEditorMode::InlinePeerEdit => {
                                this.toggle_editing_grant_model(harness, click_id.clone(), cx);
                            }
                        }))
                        .child(
                            svg()
                                .path(if is_checked {
                                    IconName::SquareCheck.path()
                                } else {
                                    IconName::Square.path()
                                })
                                .size(px(12.))
                                .text_color(if is_checked {
                                    theme.brand
                                } else {
                                    theme.text_faint
                                }),
                        )
                        .child(
                            div()
                                .font(theme.fonts.mono_font.clone())
                                .text_size(px(theme.typo.caption_size))
                                .text_color(theme.text)
                                .child(format!("默认：{fallback_id}")),
                        ),
                );
            } else {
                for (m_idx, model) in catalog.iter().enumerate() {
                    let is_checked = selected_set.is_some_and(|s| s.contains(&model.id));
                    let click_id = model.id.clone();
                    models_wrap = models_wrap.child(
                        div()
                            .id(SharedString::from(format!(
                                "{id_prefix}-model-{}-{m_idx}",
                                harness.code()
                            )))
                            .h(px(26.))
                            .px(px(8.))
                            .rounded(theme.r_chip)
                            .cursor_pointer()
                            .bg(if is_checked { theme.active } else { theme.inset })
                            .border_1()
                            .border_color(if is_checked { theme.brand } else { theme.line })
                            .hover(|s| s.bg(theme.hover))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(5.))
                            .on_click(cx.listener(move |this, _, _, cx| match mode {
                                GrantEditorMode::PairingGenerator => {
                                    this.toggle_pairing_grant_model(harness, click_id.clone(), cx);
                                }
                                GrantEditorMode::InlinePeerEdit => {
                                    this.toggle_editing_grant_model(harness, click_id.clone(), cx);
                                }
                            }))
                            .child(
                                svg()
                                    .path(if is_checked {
                                        IconName::SquareCheck.path()
                                    } else {
                                        IconName::Square.path()
                                    })
                                    .size(px(12.))
                                    .text_color(if is_checked {
                                        theme.brand
                                    } else {
                                        theme.text_faint
                                    }),
                            )
                            .child(
                                div()
                                    .font(theme.fonts.mono_font.clone())
                                    .text_size(px(theme.typo.caption_size))
                                    .text_color(if is_checked {
                                        theme.text
                                    } else {
                                        theme.text_muted
                                    })
                                    .child(model.id.clone()),
                            ),
                    );
                }
            }

            for (c_idx, custom_id) in manual_only_models.iter().enumerate() {
                let click_id = custom_id.clone();
                models_wrap = models_wrap.child(
                    div()
                        .id(SharedString::from(format!(
                            "{id_prefix}-custom-model-{}-{c_idx}",
                            harness.code()
                        )))
                        .h(px(26.))
                        .px(px(8.))
                        .rounded(theme.r_chip)
                        .cursor_pointer()
                        .bg(theme.active)
                        .border_1()
                        .border_color(theme.brand)
                        .hover(|s| s.bg(theme.hover))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.))
                        .on_click(cx.listener(move |this, _, _, cx| match mode {
                            GrantEditorMode::PairingGenerator => {
                                this.toggle_pairing_grant_model(harness, click_id.clone(), cx);
                            }
                            GrantEditorMode::InlinePeerEdit => {
                                this.toggle_editing_grant_model(harness, click_id.clone(), cx);
                            }
                        }))
                        .child(
                            svg()
                                .path(IconName::SquareCheck.path())
                                .size(px(12.))
                                .text_color(theme.brand),
                        )
                        .child(
                            div()
                                .font(theme.fonts.mono_font.clone())
                                .text_size(px(theme.typo.caption_size))
                                .text_color(theme.text)
                                .child(custom_id.clone()),
                        ),
                );
            }

            harness_box = harness_box.child(models_wrap);

            if let Some(input_entity) = manual_input {
                harness_box = harness_box.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div().flex_1().min_w(px(0.)).child(
                                Input::new(input_entity).text_size(px(theme.typo.caption_size)),
                            ),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "{id_prefix}-add-model-{}",
                                    harness.code()
                                )))
                                .h(px(28.))
                                .px(px(10.))
                                .rounded(theme.r_control)
                                .bg(theme.inset)
                                .border_1()
                                .border_color(theme.line_strong)
                                .cursor_pointer()
                                .hover(|s| s.bg(theme.hover))
                                .active(|s| s.bg(theme.active))
                                .flex()
                                .items_center()
                                .flex_shrink_0()
                                .on_click(cx.listener(move |this, _, window, cx| match mode {
                                    GrantEditorMode::PairingGenerator => {
                                        this.add_manual_model_to_pairing_draft(harness, window, cx);
                                    }
                                    GrantEditorMode::InlinePeerEdit => {
                                        this.add_manual_model_to_editing_grant(harness, window, cx);
                                    }
                                }))
                                .child(
                                    div()
                                        .text_size(px(theme.typo.caption_size))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(theme.text)
                                        .child("添加模型"),
                                ),
                        ),
                );
            }
        }

        step2_body = step2_body.child(harness_box);
    }

    // Section 3: 3-tier presets + collapsible 18 fine-grained capability bits (17 base + opt-in file bytes)
    let active_preset = PeerGrantPreset::detect(&draft.capabilities);
    let mut step3_body = div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(px(theme.typo.ui_sm_size))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.text)
                        .child("能力权限预设与细项"),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("{id_prefix}-toggle-custom-caps")))
                        .cursor_pointer()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.))
                        .on_click(cx.listener(move |this, _, _, cx| match mode {
                            GrantEditorMode::PairingGenerator => {
                                this.toggle_pairing_grant_custom_caps_expanded(cx);
                            }
                            GrantEditorMode::InlinePeerEdit => {
                                this.toggle_editing_grant_custom_caps_expanded(cx);
                            }
                        }))
                        .child(
                            svg()
                                .path(if draft.custom_caps_expanded {
                                    IconName::ChevronDown.path()
                                } else {
                                    IconName::ChevronRight.path()
                                })
                                .size(px(12.))
                                .text_color(theme.text_muted),
                        )
                        .child(
                            div()
                                .text_size(px(theme.typo.caption_size))
                                .text_color(theme.text_muted)
                                .child(if draft.custom_caps_expanded {
                                    "收起 18 项细粒度权限"
                                } else {
                                    "展开 18 项细粒度权限"
                                }),
                        ),
                ),
        )
        .child(
            render_segmented_tray(theme).children(
                PeerGrantPreset::ALL
                    .into_iter()
                    .enumerate()
                    .map(|(p_idx, preset)| {
                        render_choice_pill(
                            SharedString::from(format!("{id_prefix}-preset-{p_idx}")),
                            preset.label(),
                            active_preset == Some(preset),
                            theme,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| match mode {
                            GrantEditorMode::PairingGenerator => {
                                this.apply_pairing_grant_preset(preset, cx);
                            }
                            GrantEditorMode::InlinePeerEdit => {
                                this.apply_editing_grant_preset(preset, cx);
                            }
                        }))
                    }),
            ),
        )
        .child(
            div()
                .text_size(px(theme.typo.caption_size))
                .text_color(theme.text_faint)
                .child(match active_preset {
                    Some(p) => p.description(),
                    None => "当前为自定义权限组合（已在细粒度开关中微调）",
                }),
        );

    if draft.custom_caps_expanded {
        let mut groups_col = div()
            .p(px(9.))
            .rounded(theme.r_control)
            .bg(theme.panel)
            .border_1()
            .border_color(theme.line)
            .flex()
            .flex_col()
            .gap(px(8.));

        for (g_idx, (group_name, items)) in CAPABILITY_GROUPS.iter().enumerate() {
            let mut items_wrap = div().flex().flex_row().flex_wrap().gap(px(6.));
            for (c_idx, &(cap, label)) in items.iter().enumerate() {
                let enabled = draft.capabilities.has(cap);
                items_wrap = items_wrap.child(
                    div()
                        .id(SharedString::from(format!(
                            "{id_prefix}-cap-{g_idx}-{c_idx}"
                        )))
                        .h(px(26.))
                        .px(px(8.))
                        .rounded(theme.r_chip)
                        .cursor_pointer()
                        .bg(if enabled { theme.active } else { theme.inset })
                        .border_1()
                        .border_color(if enabled { theme.brand } else { theme.line })
                        .hover(|s| s.bg(theme.hover))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.))
                        .on_click(cx.listener(move |this, _, _, cx| match mode {
                            GrantEditorMode::PairingGenerator => {
                                this.toggle_pairing_grant_capability(cap, cx);
                            }
                            GrantEditorMode::InlinePeerEdit => {
                                this.toggle_editing_grant_capability(cap, cx);
                            }
                        }))
                        .child(
                            svg()
                                .path(if enabled {
                                    IconName::SquareCheck.path()
                                } else {
                                    IconName::Square.path()
                                })
                                .size(px(12.))
                                .text_color(if enabled {
                                    theme.brand
                                } else {
                                    theme.text_faint
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(theme.typo.caption_size))
                                .text_color(if enabled {
                                    theme.text
                                } else {
                                    theme.text_muted
                                })
                                .child(label),
                        ),
                );
            }

            groups_col = groups_col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .child(
                        div()
                            .font(theme.fonts.mono_font.clone())
                            .text_size(px(theme.typo.caption_size))
                            .text_color(theme.text_faint)
                            .child(*group_name),
                    )
                    .child(items_wrap),
            );
        }

        step3_body = step3_body.child(groups_col);
    }

    div()
        .flex()
        .flex_col()
        .gap(px(12.))
        .child(step1_body)
        .child(
            div()
                .pt(px(10.))
                .border_t_1()
                .border_color(theme.line.opacity(0.65))
                .child(step2_body),
        )
        .child(
            div()
                .pt(px(10.))
                .border_t_1()
                .border_color(theme.line.opacity(0.65))
                .child(step3_body),
        )
}

fn truncate_code_preview(full_code: &str) -> String {
    if full_code.len() > 62 {
        format!(
            "{}…{}",
            &full_code[..40],
            &full_code[full_code.len() - 14..]
        )
    } else {
        full_code.to_string()
    }
}

/// Fixed-width (`86 DIP`) host status badge in Settings `Peers` with optional 200ms short lock
/// confirmation feedback (`V4-13`), preventing any horizontal layout jitter.
fn render_fixed_peer_status_badge(
    theme: &GpuiTheme,
    idx: usize,
    status: PeerConnectionStatus,
    lock_progress: Option<f32>,
) -> impl IntoElement {
    let (bg, border, fg, label, locked) = if let Some(p) = lock_progress {
        let sig = theme.signal(SignalPriority::Success);
        let boost = (1.0 - p) * 0.16;
        (
            theme.signal_success.opacity(0.16 + boost),
            sig.dot,
            sig.ink,
            "已锁定",
            true,
        )
    } else {
        let priority = match status {
            PeerConnectionStatus::Offline | PeerConnectionStatus::Revoked => SignalPriority::Error,
            PeerConnectionStatus::Reconnecting => SignalPriority::Pending,
            PeerConnectionStatus::Online | PeerConnectionStatus::Idle => SignalPriority::Idle,
        };
        let sig = theme.signal(priority);
        (sig.bg, sig.border, sig.ink, status.label(), false)
    };

    div()
        .id(SharedString::from(format!("settings-peer-status-badge-{idx}")))
        .w(px(86.))
        .h(px(24.))
        .px(px(6.))
        .rounded(theme.r_chip)
        .bg(bg)
        .border_1()
        .border_color(border)
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(3.))
        .flex_shrink_0()
        .when(locked, |el| {
            el.child(
                svg()
                    .path(IconName::Check.path())
                    .size(px(10.))
                    .text_color(fg),
            )
        })
        .child(
            div()
                .text_size(px(theme.typo.caption_size))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(fg)
                .truncate()
                .child(label),
        )
}

// =========================================================================
// TAB 3 · MCP 网关 (`WO-137B`)
// =========================================================================

/// Validates a user-entered local MCP Gateway listen port (`1024..=65535`).
pub fn validate_mcp_bridge_port(raw: &str) -> Result<u16, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("请输入监听端口（1024–65535 之间的整数）".to_string());
    }
    let port: u16 = trimmed
        .parse()
        .map_err(|_| "端口格式无效，请输入 1024–65535 之间的整数".to_string())?;
    if port < 1024 {
        return Err("端口必须在 1024–65535 之间（禁止使用 0 或系统保留端口）".to_string());
    }
    Ok(port)
}

/// Formats the local loopback MCP Streamable HTTP endpoint URL for `port`.
pub fn format_mcp_endpoint_url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/mcp")
}

/// Returns a redacted display mask for the MCP Bearer token so plaintext is hidden by default.
pub fn mask_mcp_bearer_token(token: &str) -> String {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        "尚未生成（启用或轮换后自动创建）".to_string()
    } else {
        let chars: Vec<char> = trimmed.chars().collect();
        if chars.len() > 8 {
            let tail: String = chars[chars.len() - 4..].iter().collect();
            format!("••••••••••••{tail}")
        } else {
            "••••••••••••".to_string()
        }
    }
}

/// Formats the Tailscale Funnel command exposing the local MCP port over HTTPS.
pub fn format_mcp_tailscale_funnel_command(port: u16) -> String {
    format!("tailscale funnel {port}")
}

/// Builds a ready-to-paste ChatGPT Dot subscription setup prompt.
///
/// Security invariant: NEVER embeds the real Bearer token; only contains placeholder instructions.
pub fn build_mcp_dot_subscription_prompt() -> String {
    "\
你现在已连接到我本机的 Pocket4D MCP 网关。请按以下规则配置事件监听与会话协作：

1. **订阅新消息事件**：
   - 调用 MCP `events/subscribe` 方法订阅 `p4d.message.created` 事件（可通过 `events/list` 查看当前已注册订阅）。
   - 建议在过滤条件中设置 `mention: \"@dot\"`（仅在消息中提及 `@dot` 时触发，避免普通对话刷屏）。
   - 鉴权 Header 请使用我在连接器设置中填写的 Bearer Token（`<YOUR_MCP_BEARER_TOKEN>`，切勿在对话中明文输出）。

2. **被事件唤醒后的处理流程**：
   - 先调用 `p4d_read_thread` 读取对应 `thread_id` 的近期上下文，理解当前代码任务与问题。
   - 组织好答复后，调用 `p4d_reply_thread` 将回复写回原会话，且保持默认 `mode: \"external_reply\"`（以「外部助手回复」呈现，不会触发本地编码引擎重跑，避免死循环）。
   - 仅当我明确要求你代替我发起新一轮本地编码执行、且我已手动开启 `send_user_turn` 权限时，才可使用 `mode: \"send_user_turn\"`。"
        .to_string()
}

/// Builds a generic MCP client JSON configuration snippet for `port`.
///
/// Security invariant: NEVER embeds the real Bearer token; uses `<YOUR_TOKEN>` placeholder.
pub fn build_mcp_generic_client_json(port: u16) -> String {
    format!(
        "{{\n  \"mcpServers\": {{\n    \"pocket4d\": {{\n      \"type\": \"streamable-http\",\n      \"url\": \"http://127.0.0.1:{port}/mcp\",\n      \"headers\": {{\n        \"Authorization\": \"Bearer <YOUR_TOKEN>\"\n      }}\n    }}\n  }}\n}}"
    )
}

fn format_mcp_subscription_expiry(expires_at_ms: i64, now_ms: i64) -> String {
    let remaining_ms = expires_at_ms.saturating_sub(now_ms);
    if remaining_ms <= 0 {
        return "已过期".to_string();
    }
    let total_secs = remaining_ms / 1000;
    let days = total_secs / 86_400;
    let hours = (total_secs % 86_400) / 3_600;
    let mins = (total_secs % 3_600) / 60;
    if days > 0 {
        format!("{days} 天 {hours} 小时后到期")
    } else if hours > 0 {
        format!("{hours} 小时 {mins} 分钟后到期")
    } else if mins > 0 {
        format!("{mins} 分钟后到期")
    } else {
        format!("{total_secs} 秒后到期")
    }
}

fn render_mcp_gateway_tab(
    theme: &GpuiTheme,
    window_view: &SettingsWindow,
    cx: &mut Context<SettingsWindow>,
) -> impl IntoElement {
    let snap = window_view.snapshot();
    let mcp = &snap.mcp_bridge;
    let copied_key = window_view.copied_key();
    let now_ms = unix_epoch_ms();

    div()
        .flex()
        .flex_col()
        .gap(px(14.))
        .child(render_mcp_status_card(
            theme,
            mcp,
            window_view,
            copied_key,
            cx,
        ))
        .child(render_mcp_auth_and_permission_card(
            theme,
            mcp,
            window_view,
            copied_key,
            cx,
        ))
        .child(render_mcp_quick_connect_card(
            theme,
            mcp,
            copied_key,
            cx,
        ))
        .child(render_mcp_subscriptions_card(
            theme,
            mcp,
            now_ms,
            cx,
        ))
}

fn render_mcp_status_card(
    theme: &GpuiTheme,
    mcp: &workbench_core::mcp_bridge::McpBridgeStatusSnapshot,
    window_view: &SettingsWindow,
    copied_key: Option<&str>,
    cx: &mut Context<SettingsWindow>,
) -> impl IntoElement {
    let has_error = mcp
        .last_error
        .as_deref()
        .is_some_and(|err| !err.trim().is_empty());
    let (status_sig, status_label) = if has_error {
        (theme.signal(SignalPriority::Error), "启动失败")
    } else if mcp.running {
        (theme.signal(SignalPriority::Success), "运行中")
    } else {
        (theme.signal(SignalPriority::Idle), "已停止")
    };
    let switch_sig = theme.signal(if mcp.enabled {
        SignalPriority::Success
    } else {
        SignalPriority::Idle
    });

    let endpoint_url = mcp
        .listen_addr
        .as_deref()
        .map(str::trim)
        .filter(|addr| !addr.is_empty())
        .map(|addr| format!("http://{addr}/mcp"))
        .unwrap_or_else(|| format_mcp_endpoint_url(mcp.port));
    let endpoint_copied = copied_key == Some("settings-mcp-endpoint");
    let port_input = window_view.mcp_port_input();

    div()
        .w_full()
        .p(px(18.))
        .rounded(theme.r_dock)
        .bg(theme.panel)
        .border_1()
        .border_color(theme.line)
        .flex()
        .flex_col()
        .gap(px(14.))
        .child(
            div()
                .flex()
                .flex_row()
                .items_start()
                .justify_between()
                .gap(px(14.))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(10.))
                                .child(
                                    div()
                                        .text_size(px(17.))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(theme.text)
                                        .child("服务状态与主开关"),
                                )
                                .child(
                                    div()
                                        .h(px(24.))
                                        .px(px(10.))
                                        .rounded_full()
                                        .bg(status_sig.bg)
                                        .border_1()
                                        .border_color(status_sig.border)
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(
                                            div()
                                                .w(px(7.))
                                                .h(px(7.))
                                                .rounded_full()
                                                .bg(status_sig.dot),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(theme.typo.caption_size))
                                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                                .text_color(status_sig.ink)
                                                .child(status_label),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(theme.typo.caption_size))
                                .text_color(theme.text_muted)
                                .child("仅监听本机回环 127.0.0.1，供 ChatGPT Dot、Claude Desktop、Cursor、n8n 等外部 MCP 客户端接入"),
                        ),
                )
                .child(
                    div()
                        .id("settings-mcp-enable-switch")
                        .h(px(34.))
                        .px(px(12.))
                        .rounded_full()
                        .cursor_pointer()
                        .bg(if mcp.enabled {
                            switch_sig.bg
                        } else {
                            theme.inset
                        })
                        .border_1()
                        .border_color(if mcp.enabled {
                            switch_sig.border
                        } else {
                            theme.line_strong
                        })
                        .hover(|s| s.opacity(0.9))
                        .active(|s| s.bg(theme.active))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .flex_shrink_0()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_mcp_bridge_enabled(cx);
                        }))
                        .child(
                            div()
                                .w(px(8.))
                                .h(px(8.))
                                .rounded_full()
                                .bg(if mcp.enabled {
                                    switch_sig.dot
                                } else {
                                    theme.text_faint
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(theme.typo.caption_size))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(if mcp.enabled {
                                    switch_sig.ink
                                } else {
                                    theme.text_muted
                                })
                                .child(if mcp.enabled {
                                    "停用网关"
                                } else {
                                    "启用网关"
                                }),
                        ),
                ),
        )
        .when_some(
            mcp.last_error
                .as_deref()
                .filter(|err| !err.trim().is_empty()),
            |card, err_msg| {
                let err_sig = theme.signal(SignalPriority::Error);
                card.child(
                    div()
                        .px(px(12.))
                        .py(px(10.))
                        .rounded(theme.r_control)
                        .bg(err_sig.bg)
                        .border_1()
                        .border_color(err_sig.border)
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(10.))
                        .child(
                            svg()
                                .path(IconName::ShieldAlert.path())
                                .size(px(16.))
                                .text_color(err_sig.ink),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .text_size(px(theme.typo.caption_size))
                                .text_color(err_sig.ink)
                                .child(format!("网关错误：{err_msg}")),
                        ),
                )
            },
        )
        .child(
            render_hairline_panel(theme)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(10.))
                                .child(
                                    div()
                                        .text_size(px(theme.typo.caption_size))
                                        .text_color(theme.text_faint)
                                        .flex_shrink_0()
                                        .child("本机端点"),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .font(theme.fonts.mono_font.clone())
                                        .font_features(theme.tabular_nums())
                                        .text_size(px(theme.typo.ui_sm_size))
                                        .text_color(theme.text)
                                        .truncate()
                                        .child(endpoint_url),
                                ),
                        )
                        .child(
                            div()
                                .id("settings-mcp-copy-endpoint")
                                .h(px(30.))
                                .px(px(10.))
                                .rounded(theme.r_control)
                                .bg(if endpoint_copied {
                                    theme.signal(SignalPriority::Success).bg
                                } else {
                                    theme.panel
                                })
                                .border_1()
                                .border_color(if endpoint_copied {
                                    theme.signal(SignalPriority::Success).border
                                } else {
                                    theme.line_strong
                                })
                                .cursor_pointer()
                                .hover(|s| s.bg(theme.hover))
                                .active(|s| s.bg(theme.active))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.))
                                .flex_shrink_0()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.copy_mcp_endpoint(cx);
                                }))
                                .child(
                                    svg()
                                        .path(if endpoint_copied {
                                            IconName::Check.path()
                                        } else {
                                            IconName::Copy.path()
                                        })
                                        .size(px(13.))
                                        .text_color(if endpoint_copied {
                                            theme.signal(SignalPriority::Success).ink
                                        } else {
                                            theme.text_muted
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(px(theme.typo.caption_size))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(if endpoint_copied {
                                            theme.signal(SignalPriority::Success).ink
                                        } else {
                                            theme.text
                                        })
                                        .child(if endpoint_copied {
                                            "已复制端点"
                                        } else {
                                            "复制端点"
                                        }),
                                ),
                        ),
                )
                .child(
                    div()
                        .pt(px(8.))
                        .border_t_1()
                        .border_color(theme.line)
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.))
                        .child(
                            div()
                                .text_size(px(theme.typo.caption_size))
                                .text_color(theme.text_faint)
                                .flex_shrink_0()
                                .child("监听端口"),
                        )
                        .child(
                            div()
                                .w(px(180.))
                                .child(Input::new(port_input).text_size(px(theme.typo.ui_size))),
                        )
                        .child(
                            div()
                                .id("settings-mcp-save-port")
                                .h(px(32.))
                                .px(px(12.))
                                .rounded(theme.r_control)
                                .bg(theme.ink)
                                .cursor_pointer()
                                .hover(|s| s.opacity(0.9))
                                .active(|s| s.bg(theme.press_ink_bg()))
                                .flex()
                                .items_center()
                                .flex_shrink_0()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.save_mcp_bridge_port(window, cx);
                                }))
                                .child(
                                    div()
                                        .text_size(px(theme.typo.caption_size))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(theme.ink_fg)
                                        .child("保存端口"),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .text_size(px(theme.typo.caption_size))
                                .text_color(theme.text_faint)
                                .truncate()
                                .child("范围 1024–65535，修改后将自动重新绑定"),
                        ),
                ),
        )
}

fn render_mcp_auth_and_permission_card(
    theme: &GpuiTheme,
    mcp: &workbench_core::mcp_bridge::McpBridgeStatusSnapshot,
    window_view: &SettingsWindow,
    copied_key: Option<&str>,
    cx: &mut Context<SettingsWindow>,
) -> impl IntoElement {
    let token_revealed = window_view.is_mcp_token_revealed();
    let pending_rotate = window_view.is_pending_rotate_mcp_token();
    let token_copied = copied_key == Some("settings-mcp-token");
    let has_token = !mcp.bearer_token.trim().is_empty();
    let displayed_token = if token_revealed && has_token {
        mcp.bearer_token.clone()
    } else {
        mask_mcp_bearer_token(&mcp.bearer_token)
    };
    let warn_sig = theme.signal(SignalPriority::Pending);

    div()
        .w_full()
        .p(px(18.))
        .rounded(theme.r_dock)
        .bg(theme.panel)
        .border_1()
        .border_color(theme.line)
        .flex()
        .flex_col()
        .gap(px(14.))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(17.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.text)
                        .child("访问鉴权与写入权限"),
                )
                .child(
                    div()
                        .text_size(px(theme.typo.caption_size))
                        .text_color(theme.text_muted)
                        .child("所有 MCP 请求均须携带 Bearer Token 并通过恒定时间校验；离开本页或关闭设置窗时自动隐藏明文"),
                ),
        )
        .child(
            render_hairline_panel(theme)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .text_size(px(theme.typo.caption_size))
                                        .text_color(theme.text_faint)
                                        .child("Bearer Token"),
                                )
                                .child(
                                    div()
                                        .font(theme.fonts.mono_font.clone())
                                        .text_size(px(theme.typo.ui_sm_size))
                                        .text_color(if has_token {
                                            theme.text
                                        } else {
                                            theme.text_muted
                                        })
                                        .truncate()
                                        .child(displayed_token),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.))
                                .flex_shrink_0()
                                .child(
                                    div()
                                        .id("settings-mcp-toggle-token-visibility")
                                        .h(px(30.))
                                        .px(px(10.))
                                        .rounded(theme.r_control)
                                        .bg(theme.panel)
                                        .border_1()
                                        .border_color(theme.line_strong)
                                        .cursor_pointer()
                                        .hover(|s| s.bg(theme.hover))
                                        .active(|s| s.bg(theme.active))
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(5.))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.toggle_mcp_token_revealed(cx);
                                        }))
                                        .child(
                                            svg()
                                                .path(if token_revealed {
                                                    IconName::EyeOff.path()
                                                } else {
                                                    IconName::ShieldCheck.path()
                                                })
                                                .size(px(13.))
                                                .text_color(theme.text_muted),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(theme.typo.caption_size))
                                                .font_weight(gpui::FontWeight::MEDIUM)
                                                .text_color(theme.text)
                                                .child(if token_revealed { "隐藏" } else { "显示" }),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("settings-mcp-copy-token")
                                        .h(px(30.))
                                        .px(px(10.))
                                        .rounded(theme.r_control)
                                        .bg(if token_copied {
                                            theme.signal(SignalPriority::Success).bg
                                        } else {
                                            theme.panel
                                        })
                                        .border_1()
                                        .border_color(if token_copied {
                                            theme.signal(SignalPriority::Success).border
                                        } else {
                                            theme.line_strong
                                        })
                                        .cursor_pointer()
                                        .hover(|s| s.bg(theme.hover))
                                        .active(|s| s.bg(theme.active))
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(5.))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.copy_mcp_bearer_token(cx);
                                        }))
                                        .child(
                                            svg()
                                                .path(if token_copied {
                                                    IconName::Check.path()
                                                } else {
                                                    IconName::Copy.path()
                                                })
                                                .size(px(13.))
                                                .text_color(if token_copied {
                                                    theme.signal(SignalPriority::Success).ink
                                                } else {
                                                    theme.text_muted
                                                }),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(theme.typo.caption_size))
                                                .font_weight(gpui::FontWeight::MEDIUM)
                                                .text_color(if token_copied {
                                                    theme.signal(SignalPriority::Success).ink
                                                } else {
                                                    theme.text
                                                })
                                                .child(if token_copied {
                                                    "已复制"
                                                } else {
                                                    "复制 Token"
                                                }),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("settings-mcp-request-rotate-token")
                                        .h(px(30.))
                                        .px(px(10.))
                                        .rounded(theme.r_control)
                                        .bg(theme.panel)
                                        .border_1()
                                        .border_color(theme.line_strong)
                                        .cursor_pointer()
                                        .hover(|s| s.bg(theme.hover))
                                        .active(|s| s.bg(theme.active))
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(5.))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.request_rotate_mcp_token(cx);
                                        }))
                                        .child(
                                            svg()
                                                .path(IconName::RotateCcw.path())
                                                .size(px(13.))
                                                .text_color(theme.text_muted),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(theme.typo.caption_size))
                                                .font_weight(gpui::FontWeight::MEDIUM)
                                                .text_color(theme.text)
                                                .child("轮换 Token"),
                                        ),
                                ),
                        ),
                )
                .when(pending_rotate, |panel| {
                    panel.child(
                        div()
                            .mt(px(4.))
                            .px(px(12.))
                            .py(px(10.))
                            .rounded(theme.r_control)
                            .bg(warn_sig.bg)
                            .border_1()
                            .border_color(warn_sig.border)
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(10.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(
                                        svg()
                                            .path(IconName::ShieldAlert.path())
                                            .size(px(15.))
                                            .text_color(warn_sig.ink),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.))
                                            .text_size(px(theme.typo.caption_size))
                                            .text_color(warn_sig.ink)
                                            .child("确认轮换 Token？生成新密钥后，所有仍在使用旧 Token 的外部客户端将立即鉴权失效。"),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.))
                                    .flex_shrink_0()
                                    .child(
                                        div()
                                            .id("settings-mcp-cancel-rotate-token")
                                            .h(px(28.))
                                            .px(px(10.))
                                            .rounded(theme.r_control)
                                            .bg(theme.panel)
                                            .border_1()
                                            .border_color(theme.line_strong)
                                            .cursor_pointer()
                                            .hover(|s| s.bg(theme.hover))
                                            .flex()
                                            .items_center()
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.cancel_rotate_mcp_token(cx);
                                            }))
                                            .child(
                                                div()
                                                    .text_size(px(theme.typo.caption_size))
                                                    .text_color(theme.text)
                                                    .child("取消"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("settings-mcp-confirm-rotate-token")
                                            .h(px(28.))
                                            .px(px(10.))
                                            .rounded(theme.r_control)
                                            .bg(theme.signal(SignalPriority::Error).dot)
                                            .cursor_pointer()
                                            .hover(|s| s.opacity(0.9))
                                            .flex()
                                            .items_center()
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.confirm_rotate_mcp_token(cx);
                                            }))
                                            .child(
                                                div()
                                                    .text_size(px(theme.typo.caption_size))
                                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                                    .text_color(rgb(0xFFFFFF))
                                                    .child("确认轮换"),
                                            ),
                                    ),
                            ),
                    )
                }),
        )
        .child(
            div()
                .pt(px(12.))
                .border_t_1()
                .border_color(theme.line)
                .flex()
                .flex_row()
                .items_start()
                .justify_between()
                .gap(px(14.))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            div()
                                .text_size(px(theme.typo.ui_sm_size))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.text)
                                .child("允许外部 MCP 驱动本地编码引擎（send_user_turn）"),
                        )
                        .child(
                            div()
                                .text_size(px(theme.typo.caption_size))
                                .text_color(theme.text_muted)
                                .child("默认关闭：关闭时外部服务（如 Dot）仅能以「外部助手回复」写回原会话，绝不触发 Codex / Agy / Pi 重跑，防止事件死循环；开启后外部客户端才可作为新用户指令触发本地引擎执行。"),
                        ),
                )
                .child(
                    render_toggle_switch_pill(
                        "settings-mcp-toggle-user-turn",
                        if mcp.allow_user_turn_trigger {
                            "已开启"
                        } else {
                            "已关闭"
                        },
                        mcp.allow_user_turn_trigger,
                        theme,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_mcp_allow_user_turn_trigger(cx);
                    })),
                ),
        )
}

fn render_mcp_quick_connect_card(
    theme: &GpuiTheme,
    mcp: &workbench_core::mcp_bridge::McpBridgeStatusSnapshot,
    copied_key: Option<&str>,
    cx: &mut Context<SettingsWindow>,
) -> impl IntoElement {
    let tailscale_cmd = format_mcp_tailscale_funnel_command(mcp.port);
    let generic_json = build_mcp_generic_client_json(mcp.port);
    let tailscale_copied = copied_key == Some("settings-mcp-tailscale-cmd");
    let dot_copied = copied_key == Some("settings-mcp-dot-prompt");
    let json_copied = copied_key == Some("settings-mcp-generic-json");

    div()
        .w_full()
        .p(px(18.))
        .rounded(theme.r_dock)
        .bg(theme.panel)
        .border_1()
        .border_color(theme.line)
        .flex()
        .flex_col()
        .gap(px(14.))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(17.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.text)
                        .child("公网穿透与快捷接入（ChatGPT Dot / 通用 MCP）"),
                )
                .child(
                    div()
                        .text_size(px(theme.typo.caption_size))
                        .text_color(theme.text_muted)
                        .child("下方模板与 JSON 片段均不含真实 Bearer Token，可安全复制或粘贴给 AI 助手配置"),
                ),
        )
        .child(
            render_hairline_panel(theme)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    svg()
                                        .path(IconName::Terminal.path())
                                        .size(px(15.))
                                        .text_color(theme.brand),
                                )
                                .child(
                                    div()
                                        .text_size(px(theme.typo.ui_sm_size))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(theme.text)
                                        .child("1. Tailscale Funnel 公网 HTTPS 穿透"),
                                ),
                        )
                        .child(
                            div()
                                .id("settings-mcp-copy-tailscale-cmd")
                                .h(px(30.))
                                .px(px(10.))
                                .rounded(theme.r_control)
                                .bg(if tailscale_copied {
                                    theme.signal(SignalPriority::Success).bg
                                } else {
                                    theme.panel
                                })
                                .border_1()
                                .border_color(if tailscale_copied {
                                    theme.signal(SignalPriority::Success).border
                                } else {
                                    theme.line_strong
                                })
                                .cursor_pointer()
                                .hover(|s| s.bg(theme.hover))
                                .active(|s| s.bg(theme.active))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.))
                                .flex_shrink_0()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.copy_mcp_tailscale_funnel_cmd(cx);
                                }))
                                .child(
                                    svg()
                                        .path(if tailscale_copied {
                                            IconName::Check.path()
                                        } else {
                                            IconName::Copy.path()
                                        })
                                        .size(px(13.))
                                        .text_color(if tailscale_copied {
                                            theme.signal(SignalPriority::Success).ink
                                        } else {
                                            theme.text_muted
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(px(theme.typo.caption_size))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(if tailscale_copied {
                                            theme.signal(SignalPriority::Success).ink
                                        } else {
                                            theme.text
                                        })
                                        .child(if tailscale_copied {
                                            "已复制命令"
                                        } else {
                                            "复制命令"
                                        }),
                                ),
                        ),
                )
                .child(
                    div()
                        .px(px(10.))
                        .py(px(8.))
                        .rounded(theme.r_chip)
                        .bg(theme.panel)
                        .border_1()
                        .border_color(theme.line)
                        .font(theme.fonts.mono_font.clone())
                        .text_size(px(theme.typo.ui_sm_size))
                        .text_color(theme.text)
                        .child(tailscale_cmd),
                )
                .child(
                    div()
                        .text_size(px(theme.typo.caption_size))
                        .text_color(theme.text_muted)
                        .child("在终端执行上述命令将本机端口暴露为公网 HTTPS 后，在 ChatGPT 自定义 MCP 中填入 https://<你的机器名>.<你的tailnet>.ts.net/mcp 与上方 Bearer Token 即可连通。"),
                ),
        )
        .child(
            render_hairline_panel(theme).child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(
                                        svg()
                                            .path(IconName::Sparkles.path())
                                            .size(px(15.))
                                            .text_color(theme.brand),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(theme.typo.ui_sm_size))
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(theme.text)
                                            .child("2. ChatGPT Dot 订阅配置 Prompt"),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(theme.typo.caption_size))
                                    .text_color(theme.text_muted)
                                    .child("教 Dot 订阅 p4d.message.created（建议按 @dot 过滤防刷屏），被唤醒后调用 p4d_read_thread 读上下文并用 p4d_reply_thread（external_reply）写回原会话。"),
                            ),
                    )
                    .child(
                        div()
                            .id("settings-mcp-copy-dot-prompt")
                            .h(px(32.))
                            .px(px(12.))
                            .rounded(theme.r_control)
                            .bg(if dot_copied {
                                theme.signal(SignalPriority::Success).bg
                            } else {
                                theme.panel
                            })
                            .border_1()
                            .border_color(if dot_copied {
                                theme.signal(SignalPriority::Success).border
                            } else {
                                theme.brand
                            })
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.hover))
                            .active(|s| s.bg(theme.active))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.))
                            .flex_shrink_0()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.copy_mcp_dot_prompt(cx);
                            }))
                            .child(
                                svg()
                                    .path(if dot_copied {
                                        IconName::Check.path()
                                    } else {
                                        IconName::Sparkles.path()
                                    })
                                    .size(px(13.))
                                    .text_color(if dot_copied {
                                        theme.signal(SignalPriority::Success).ink
                                    } else {
                                        theme.brand
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(theme.typo.caption_size))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(if dot_copied {
                                        theme.signal(SignalPriority::Success).ink
                                    } else {
                                        theme.text
                                    })
                                    .child(if dot_copied {
                                        "已复制 Dot Prompt"
                                    } else {
                                        "复制 Dot 订阅 Prompt"
                                    }),
                            ),
                    ),
            ),
        )
        .child(
            render_hairline_panel(theme)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    svg()
                                        .path(IconName::Code.path())
                                        .size(px(15.))
                                        .text_color(theme.brand),
                                )
                                .child(
                                    div()
                                        .text_size(px(theme.typo.ui_sm_size))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(theme.text)
                                        .child("3. 通用 MCP 客户端 JSON 配置片段"),
                                ),
                        )
                        .child(
                            div()
                                .id("settings-mcp-copy-generic-json")
                                .h(px(30.))
                                .px(px(10.))
                                .rounded(theme.r_control)
                                .bg(if json_copied {
                                    theme.signal(SignalPriority::Success).bg
                                } else {
                                    theme.panel
                                })
                                .border_1()
                                .border_color(if json_copied {
                                    theme.signal(SignalPriority::Success).border
                                } else {
                                    theme.line_strong
                                })
                                .cursor_pointer()
                                .hover(|s| s.bg(theme.hover))
                                .active(|s| s.bg(theme.active))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.))
                                .flex_shrink_0()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.copy_mcp_generic_json(cx);
                                }))
                                .child(
                                    svg()
                                        .path(if json_copied {
                                            IconName::Check.path()
                                        } else {
                                            IconName::Copy.path()
                                        })
                                        .size(px(13.))
                                        .text_color(if json_copied {
                                            theme.signal(SignalPriority::Success).ink
                                        } else {
                                            theme.text_muted
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(px(theme.typo.caption_size))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(if json_copied {
                                            theme.signal(SignalPriority::Success).ink
                                        } else {
                                            theme.text
                                        })
                                        .child(if json_copied {
                                            "已复制 JSON"
                                        } else {
                                            "复制 JSON 片段"
                                        }),
                                ),
                        ),
                )
                .child(
                    div()
                        .px(px(10.))
                        .py(px(8.))
                        .rounded(theme.r_chip)
                        .bg(theme.panel)
                        .border_1()
                        .border_color(theme.line)
                        .font(theme.fonts.mono_font.clone())
                        .text_size(px(theme.typo.caption_size))
                        .text_color(theme.text_muted)
                        .child(generic_json),
                ),
        )
}

fn render_mcp_subscriptions_card(
    theme: &GpuiTheme,
    mcp: &workbench_core::mcp_bridge::McpBridgeStatusSnapshot,
    now_ms: i64,
    cx: &mut Context<SettingsWindow>,
) -> impl IntoElement {
    let subs = &mcp.subscriptions;

    let mut card = div()
        .w_full()
        .p(px(18.))
        .rounded(theme.r_dock)
        .bg(theme.panel)
        .border_1()
        .border_color(theme.line)
        .flex()
        .flex_col()
        .gap(px(12.))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            div()
                                .text_size(px(17.))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.text)
                                .child("活跃事件订阅"),
                        )
                        .child(
                            div()
                                .text_size(px(theme.typo.caption_size))
                                .text_color(theme.text_muted)
                                .child("外部 MCP 客户端注册的 Webhook 回调（已脱敏展示，不含签名密钥）"),
                        ),
                )
                .child(
                    div()
                        .h(px(24.))
                        .px(px(10.))
                        .rounded_full()
                        .bg(theme.inset)
                        .border_1()
                        .border_color(theme.line)
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .font(theme.fonts.mono_font.clone())
                                .font_features(theme.tabular_nums())
                                .text_size(px(theme.typo.caption_size))
                                .text_color(theme.text_muted)
                                .child(format!("{} 条", subs.len())),
                        ),
                ),
        );

    if subs.is_empty() {
        card = card.child(
            render_hairline_panel(theme).child(
                div()
                    .py(px(8.))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        svg()
                            .path(IconName::Globe.path())
                            .size(px(16.))
                            .text_color(theme.text_faint),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(px(theme.typo.caption_size))
                            .text_color(theme.text_muted)
                            .child("当前尚无活跃事件订阅。连接 ChatGPT Dot 或其他 MCP 客户端并注册 p4d.message.created / p4d.thread.completed 后，订阅会实时显示在这里。"),
                    ),
            ),
        );
    } else {
        let mut list = div().flex().flex_col().gap(px(8.));
        for (idx, sub) in subs.iter().enumerate() {
            let sub_id = sub.subscription_id.clone();
            let expiry_label = format_mcp_subscription_expiry(sub.expires_at_ms, now_ms);
            list = list.child(
                div()
                    .id(SharedString::from(format!("settings-mcp-sub-row-{idx}")))
                    .px(px(12.))
                    .py(px(10.))
                    .rounded(theme.r_control)
                    .bg(theme.inset)
                    .border_1()
                    .border_color(theme.line)
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .font(theme.fonts.mono_font.clone())
                                            .text_size(px(theme.typo.ui_sm_size))
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(theme.text)
                                            .child(sub.event_name.clone()),
                                    )
                                    .child(
                                        div()
                                            .px(px(8.))
                                            .py(px(2.))
                                            .rounded(theme.r_chip)
                                            .bg(theme.panel)
                                            .border_1()
                                            .border_color(theme.line)
                                            .font(theme.fonts.mono_font.clone())
                                            .text_size(px(theme.typo.caption_size))
                                            .text_color(theme.text_muted)
                                            .child(sub.callback_host.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(theme.typo.caption_size))
                                    .text_color(theme.text_faint)
                                    .truncate()
                                    .child(format!(
                                        "过滤：{} · {}",
                                        sub.filter_summary, expiry_label
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "settings-mcp-sub-remove-{idx}"
                            )))
                            .h(px(30.))
                            .px(px(10.))
                            .rounded(theme.r_control)
                            .bg(theme.panel)
                            .border_1()
                            .border_color(theme.line_strong)
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.hover))
                            .active(|s| s.bg(theme.active))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(4.))
                            .flex_shrink_0()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.remove_mcp_bridge_subscription(sub_id.clone(), cx);
                            }))
                            .child(
                                svg()
                                    .path(IconName::X.path())
                                    .size(px(12.))
                                    .text_color(theme.text_muted),
                            )
                            .child(
                                div()
                                    .text_size(px(theme.typo.caption_size))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(theme.text)
                                    .child("撤销"),
                            ),
                    ),
            );
        }
        card = card.child(list);
    }

    card
}

#[cfg(test)]
mod tests {
    use super::*;
    use workbench_core::peer::HostIdentity;
    use workbench_core::peer::grant::{
        PAIRING_V2_VERSION, PairingV2Payload, PairingV2Summary, encode_pairing_v2_code,
        generate_pairing_v2_secret_hex,
    };
    use workbench_core::peer::SharedWorkspaceRecord;
    use workbench_core::theme::ThemeMode;

    #[test]
    fn wo_119a2_grant_presets_map_exact_capabilities_and_detect_custom() {
        let ro = PeerGrantPreset::ReadOnly.capabilities();
        assert_eq!(ro, PeerCapabilities::read_only());
        assert_eq!(PeerGrantPreset::detect(&ro), Some(PeerGrantPreset::ReadOnly));
        assert_eq!(capability_preset_label(&ro), "仅查看");
        assert_eq!(peer_grant_read_write_tag(&ro), "只读");
        assert!(!ro.allow_send);
        assert!(!ro.allow_resolve_approval);

        let collab = PeerGrantPreset::Collaborate.capabilities();
        assert_eq!(
            PeerGrantPreset::detect(&collab),
            Some(PeerGrantPreset::Collaborate)
        );
        assert_eq!(capability_preset_label(&collab), "协作开发");
        assert_eq!(peer_grant_read_write_tag(&collab), "读写");
        assert!(collab.allow_create_thread);
        assert!(collab.allow_send);
        assert!(collab.allow_steer);
        assert!(collab.allow_stop);
        assert!(!collab.allow_resolve_approval);
        assert!(!collab.allow_answer_question);

        let full = PeerGrantPreset::FullControl.capabilities();
        assert_eq!(full, PeerCapabilities::all());
        assert_eq!(
            PeerGrantPreset::detect(&full),
            Some(PeerGrantPreset::FullControl)
        );
        assert_eq!(capability_preset_label(&full), "完整控制");
        assert_eq!(peer_grant_read_write_tag(&full), "读写");
        assert!(full.allow_resolve_approval);
        assert!(full.allow_answer_question);
        assert!(full.allow_delegate);
        assert!(full.allow_watch);

        let mut custom = ro.clone();
        toggle_capability_bit(&mut custom, PeerCapabilityKind::Upload);
        assert_eq!(PeerGrantPreset::detect(&custom), None);
        assert_eq!(capability_preset_label(&custom), "自定义权限");
        assert_eq!(peer_grant_read_write_tag(&custom), "读写");
    }

    #[test]
    fn wo_119a2_grant_draft_validation_blocks_empty_workspace_or_models_and_accepts_valid() {
        let mut draft = PeerGrantDraftState {
            restricted: true,
            capabilities: PeerCapabilities::read_only(),
            ..PeerGrantDraftState::default()
        };
        assert!(draft.validate().is_err(), "empty restricted draft must be rejected");

        // Workspace only -> still missing harness/models.
        draft.toggle_workspace("sws-alpha");
        let errs_no_harness = draft.validate().expect_err("missing harness must fail");
        assert!(errs_no_harness.iter().any(|e| e.contains("引擎")));

        // Select harness with empty catalog -> missing models.
        draft.toggle_harness(HarnessKind::Codex, &[]);
        let errs_no_model = draft.validate().expect_err("missing models must fail");
        assert!(errs_no_model.iter().any(|e| e.contains("模型")));

        // Add valid model -> passes both local and Core validation.
        draft
            .add_manual_model(HarnessKind::Codex, "gpt-5.4")
            .expect("valid manual model");
        let validated = draft.validate().expect("complete draft must pass");
        assert_eq!(validated.allowed_workspace_ids, vec!["sws-alpha"]);
        assert_eq!(validated.allowed_harnesses, vec![HarnessKind::Codex]);
        assert_eq!(
            validated.allowed_models.get(&HarnessKind::Codex),
            Some(&vec!["gpt-5.4".to_string()])
        );
        assert_eq!(
            draft.summary_line(),
            "已选 1 个工作区 · 1 个引擎 · 1 个模型 · 仅查看"
        );

        // Removing workspace again must fail.
        draft.toggle_workspace("sws-alpha");
        let errs_empty_ws = draft.validate().expect_err("empty workspace must fail");
        assert!(errs_empty_ws.iter().any(|e| e.contains("工作区")));
    }

    #[test]
    fn wo_136_remote_access_redesign_defaults_to_full_access_and_includes_ai_relay_prompt() {
        // 1. Default state is unrestricted (`restricted == false`) and produces full permissions.
        let mut draft = PeerGrantDraftState::default();
        assert!(!draft.restricted, "default grant draft must not be restricted");
        draft.toggle_workspace("sws-main");

        let open_core = draft.to_core_draft();
        assert_eq!(open_core.capabilities, PeerCapabilities::all());
        assert_eq!(open_core.allowed_harnesses, GRANT_HARNESS_ORDER.to_vec());
        for harness in GRANT_HARNESS_ORDER {
            assert!(
                open_core
                    .allowed_models
                    .get(&harness)
                    .is_some_and(|ms| !ms.is_empty()),
                "unrestricted draft must populate models for {harness:?}"
            );
        }
        assert_eq!(open_core.allowed_workspace_ids, vec!["sws-main"]);

        // Snapshot-backed unrestricted draft automatically collects all enabled shared workspaces.
        let mut snap = SettingsSnapshot::from_theme(ThemeMode::Dark);
        snap.shared_workspaces = vec![
            SharedWorkspaceRecord {
                shared_workspace_id: "sws-enabled-1".into(),
                project_id: "ws-1".into(),
                enabled: true,
                updated_at_ms: 100,
            },
            SharedWorkspaceRecord {
                shared_workspace_id: "sws-disabled-2".into(),
                project_id: "ws-2".into(),
                enabled: false,
                updated_at_ms: 100,
            },
        ];
        let snap_open = PeerGrantDraftState::default()
            .validate_for_snapshot(&snap)
            .expect("unrestricted draft with enabled shared workspace must pass");
        assert_eq!(snap_open.allowed_workspace_ids, vec!["sws-enabled-1"]);
        assert_eq!(snap_open.capabilities, PeerCapabilities::all());
        assert!(
            !snap_open.capabilities.allow_read_file_bytes,
            "default desktop pairing flow MUST keep allow_read_file_bytes disabled (P0-02)"
        );
        assert!(
            PeerGrantDraftState::default()
                .summary_line()
                .contains("原件读取已关闭"),
            "unrestricted summary must explicitly surface that original file reads are off"
        );

        // P1-R3-01: Opting into `ReadFileBytes` in restricted mode surfaces clearly in summary_line,
        // and MUST reset to `false` on expanding scope (`set_restricted(false)`), switching presets
        // (e.g. downgrading to `ReadOnly`), or mutating workspace whitelist (`toggle_workspace`).
        let mut scoped_opt_in = PeerGrantDraftState::default();
        scoped_opt_in.set_restricted(true, &snap);
        scoped_opt_in.toggle_capability(PeerCapabilityKind::ReadFileBytes);
        assert!(scoped_opt_in.capabilities.allow_read_file_bytes);
        assert!(
            scoped_opt_in.summary_line().contains("已开启文件原件读取"),
            "summary_line must visibly display enabled original file reads even when collapsed"
        );
        let scoped_validated = scoped_opt_in
            .validate_for_snapshot(&snap)
            .expect("restricted opt-in draft must validate");
        assert!(scoped_validated.capabilities.allow_read_file_bytes);

        // 1) Turning off restriction (expanding to all shared workspaces) clears `allow_read_file_bytes`.
        let mut expanded = scoped_opt_in.clone();
        expanded.set_restricted(false, &snap);
        assert!(
            !expanded.capabilities.allow_read_file_bytes,
            "closing restriction scope MUST clear allow_read_file_bytes"
        );
        let expanded_draft = expanded
            .validate_for_snapshot(&snap)
            .expect("expanded draft must validate");
        assert!(!expanded_draft.capabilities.allow_read_file_bytes);

        // 2) Switching preset (e.g. downgrading to ReadOnly or FullControl) clears `allow_read_file_bytes`.
        let mut downgraded = scoped_opt_in.clone();
        downgraded.apply_preset(PeerGrantPreset::ReadOnly);
        assert!(
            !downgraded.capabilities.allow_read_file_bytes,
            "downgrading to ReadOnly preset MUST clear allow_read_file_bytes"
        );
        let mut reset_full = scoped_opt_in.clone();
        reset_full.apply_preset(PeerGrantPreset::FullControl);
        assert!(
            !reset_full.capabilities.allow_read_file_bytes,
            "switching to FullControl preset MUST NOT preserve allow_read_file_bytes"
        );

        // 3) Mutating workspace whitelist clears `allow_read_file_bytes`.
        let mut ws_mutated = scoped_opt_in.clone();
        ws_mutated.toggle_workspace("sws-extra");
        assert!(
            !ws_mutated.capabilities.allow_read_file_bytes,
            "modifying workspace whitelist MUST clear allow_read_file_bytes"
        );

        // 4) P1-R4-01 Path A: Resetting after invite generation / pairing clears `allow_read_file_bytes`
        //    so re-generating an invite requires explicit re-opt-in.
        let mut regenerated = scoped_opt_in.clone();
        regenerated.reset_read_file_bytes_for_next_pairing();
        assert!(!regenerated.capabilities.allow_read_file_bytes);
        let regen_draft = regenerated
            .validate_for_snapshot(&snap)
            .expect("post-submit draft must still validate");
        assert!(!regen_draft.capabilities.allow_read_file_bytes);

        // 5) P1-R4-01 Path B: Re-editing a previously revoked grant clears `allow_read_file_bytes`
        //    while an active (unrevoked) grant preserves its explicit opt-in.
        let mut models_map = BTreeMap::new();
        models_map.insert(HarnessKind::Codex, vec!["gpt-5.4".into()]);
        let active_grant = PeerPermissionGrant {
            peer_id: "wb-peer-r4".into(),
            grant_id: "pgr-r4".into(),
            bound_fp: "b".repeat(64),
            version: 2,
            source_invite_id: None,
            allowed_workspace_ids: vec!["sws-enabled-1".into()],
            allowed_harnesses: vec![HarnessKind::Codex],
            allowed_models: models_map,
            capabilities: PeerCapabilities::read_only().with_read_file_bytes(true),
            expires_at_ms: None,
            revoked_at_ms: None,
            updated_at_ms: 200,
        };
        assert!(
            PeerGrantDraftState::from_grant(&active_grant)
                .capabilities
                .allow_read_file_bytes
        );
        let mut revoked_grant = active_grant.clone();
        revoked_grant.revoked_at_ms = Some(300);
        let revoked_draft = PeerGrantDraftState::from_grant(&revoked_grant);
        assert!(
            !revoked_draft.capabilities.allow_read_file_bytes,
            "from_grant on revoked grant MUST clear allow_read_file_bytes"
        );
        assert_eq!(revoked_draft.capabilities, PeerCapabilities::read_only());
        let revoked_snap_draft = PeerGrantDraftState::from_grant_for_snapshot(&revoked_grant, &snap);
        assert!(
            !revoked_snap_draft.capabilities.allow_read_file_bytes,
            "from_grant_for_snapshot on revoked grant MUST clear allow_read_file_bytes"
        );

        // 6) P1-R4-02: `restricted: true -> false -> true` round-trip MUST preserve the original
        //    17 capability bits without silent escalation (both ReadOnly and custom sets), while
        //    clearing `allow_read_file_bytes`.
        let mut ro_roundtrip = PeerGrantDraftState::default();
        ro_roundtrip.set_restricted(true, &snap);
        ro_roundtrip.apply_preset(PeerGrantPreset::ReadOnly);
        ro_roundtrip.toggle_capability(PeerCapabilityKind::ReadFileBytes);
        assert!(ro_roundtrip.capabilities.allow_read_file_bytes);
        ro_roundtrip.set_restricted(false, &snap);
        assert!(!ro_roundtrip.restricted);
        assert!(!ro_roundtrip.capabilities.allow_read_file_bytes);
        assert_eq!(
            ro_roundtrip.validate_for_snapshot(&snap).unwrap().capabilities,
            PeerCapabilities::all()
        );
        ro_roundtrip.set_restricted(true, &snap);
        assert!(ro_roundtrip.restricted);
        assert_eq!(
            ro_roundtrip.capabilities,
            PeerCapabilities::read_only(),
            "ReadOnly draft round-trip must preserve all 17 base bits and keep allow_read_file_bytes false"
        );

        let mut custom_roundtrip = PeerGrantDraftState::default();
        custom_roundtrip.set_restricted(true, &snap);
        custom_roundtrip.apply_preset(PeerGrantPreset::ReadOnly);
        custom_roundtrip.toggle_capability(PeerCapabilityKind::Upload);
        custom_roundtrip.toggle_capability(PeerCapabilityKind::ReadFileBytes);
        let mut expected_custom_17 = PeerCapabilities::read_only();
        expected_custom_17.allow_upload = true;
        custom_roundtrip.set_restricted(false, &snap);
        custom_roundtrip.set_restricted(true, &snap);
        assert_eq!(
            custom_roundtrip.capabilities, expected_custom_17,
            "custom 17-bit draft round-trip must preserve exact custom bits and clear allow_read_file_bytes"
        );
        assert_eq!(
            snap_open
                .allowed_harnesses
                .iter()
                .copied()
                .collect::<BTreeSet<_>>(),
            GRANT_HARNESS_ORDER.into_iter().collect::<BTreeSet<_>>()
        );

        // 2. Enabling `restricted == true` strictly trims to checked workspaces, harnesses, models, and capabilities.
        let mut restricted = PeerGrantDraftState {
            restricted: true,
            ..PeerGrantDraftState::default()
        };
        restricted.toggle_workspace("sws-enabled-1");
        restricted
            .add_manual_model(HarnessKind::Codex, "gpt-5.4")
            .expect("add manual model");
        restricted.apply_preset(PeerGrantPreset::ReadOnly);

        let trimmed = restricted
            .validate()
            .expect("restricted draft with explicit selections must pass");
        assert_eq!(trimmed.allowed_workspace_ids, vec!["sws-enabled-1"]);
        assert_eq!(trimmed.allowed_harnesses, vec![HarnessKind::Codex]);
        assert_eq!(
            trimmed.allowed_models.get(&HarnessKind::Codex),
            Some(&vec!["gpt-5.4".to_string()])
        );
        assert!(!trimmed.allowed_models.contains_key(&HarnessKind::Pi));
        assert!(!trimmed.allowed_models.contains_key(&HarnessKind::Agy));
        assert_eq!(trimmed.capabilities, PeerCapabilities::read_only());

        // 3. SELF_HOSTED_RELAY_AI_PROMPT is non-empty and documents real `p4d-relay` CLI args & `wss://` guidance.
        assert!(!SELF_HOSTED_RELAY_AI_PROMPT.trim().is_empty());
        for needle in [
            "p4d-relay",
            "--listen",
            "--relay-host",
            "--tls-cert",
            "--tls-key",
            "/register",
            "wss://",
            "systemd",
        ] {
            assert!(
                SELF_HOSTED_RELAY_AI_PROMPT.contains(needle),
                "SELF_HOSTED_RELAY_AI_PROMPT must contain `{needle}`"
            );
        }
    }

    #[test]
    fn wo_136_subset_models_grant_stays_restricted_and_never_enlarges_on_save() {
        let mut snap = SettingsSnapshot::from_theme(ThemeMode::Dark);
        snap.shared_workspaces = vec![SharedWorkspaceRecord {
            shared_workspace_id: "sws-only".into(),
            project_id: "ws-1".into(),
            enabled: true,
            updated_at_ms: 100,
        }];
        snap.models_by_harness.insert(
            HarnessKind::Codex,
            vec![
                ModelOption {
                    id: "gpt-5.4".into(),
                    label: "GPT-5.4".into(),
                    harness: HarnessKind::Codex,
                    context_window_tokens: None,
                    supports_image: None,
                    supported_thinking_levels: Vec::new(),
                },
                ModelOption {
                    id: "o4-mini".into(),
                    label: "o4-mini".into(),
                    harness: HarnessKind::Codex,
                    context_window_tokens: None,
                    supports_image: None,
                    supported_thinking_levels: Vec::new(),
                },
            ],
        );
        snap.models_by_harness.insert(
            HarnessKind::Agy,
            vec![ModelOption {
                id: "gemini-2.5-pro".into(),
                label: "Gemini 2.5 Pro".into(),
                harness: HarnessKind::Agy,
                context_window_tokens: None,
                supports_image: None,
                supported_thinking_levels: Vec::new(),
            }],
        );
        snap.models_by_harness.insert(
            HarnessKind::Pi,
            vec![ModelOption {
                id: "claude-sonnet-4".into(),
                label: "Claude Sonnet 4".into(),
                harness: HarnessKind::Pi,
                context_window_tokens: None,
                supports_image: None,
                supported_thinking_levels: Vec::new(),
            }],
        );

        // Full capabilities + all 3 harnesses + all shared workspaces, but ONLY 1 of 2 Codex models.
        let mut allowed_models = BTreeMap::new();
        allowed_models.insert(HarnessKind::Codex, vec!["gpt-5.4".into()]);
        allowed_models.insert(HarnessKind::Agy, vec!["gemini-2.5-pro".into()]);
        allowed_models.insert(HarnessKind::Pi, vec!["claude-sonnet-4".into()]);

        let subset_grant = PeerPermissionGrant {
            peer_id: "wb-peer-sub".into(),
            grant_id: "pgr-sub".into(),
            bound_fp: "a".repeat(64),
            version: 1,
            source_invite_id: None,
            allowed_workspace_ids: vec!["sws-only".into()],
            allowed_harnesses: GRANT_HARNESS_ORDER.to_vec(),
            allowed_models: allowed_models.clone(),
            capabilities: PeerCapabilities::all(),
            expires_at_ms: None,
            revoked_at_ms: None,
            updated_at_ms: 100,
        };

        let edited = PeerGrantDraftState::from_grant_for_snapshot(&subset_grant, &snap);
        assert!(
            edited.restricted,
            "grant with only a subset of catalog models must be marked restricted"
        );
        let saved = edited
            .validate_for_snapshot(&snap)
            .expect("saving subset grant must succeed");
        assert_eq!(
            saved.allowed_models.get(&HarnessKind::Codex),
            Some(&vec!["gpt-5.4".to_string()]),
            "saving must never enlarge the model whitelist to include o4-mini"
        );

        // When all catalog models ARE covered, `restricted` is false.
        let mut full_grant = subset_grant.clone();
        full_grant
            .allowed_models
            .insert(HarnessKind::Codex, vec!["gpt-5.4".into(), "o4-mini".into()]);
        let full_state = PeerGrantDraftState::from_grant_for_snapshot(&full_grant, &snap);
        assert!(
            !full_state.restricted,
            "grant covering all capabilities, harnesses, workspaces, and catalog models is unrestricted"
        );
    }

    #[test]
    fn wo_136_custom_public_addr_validation_and_channel_transport_resolution() {
        // Valid host:port, IPv4:port, and IPv6 [addr]:port.
        assert_eq!(
            validate_custom_public_addr("my.host.com:47821").as_deref(),
            Ok("my.host.com:47821")
        );
        assert_eq!(
            validate_custom_public_addr("203.0.113.10:443").as_deref(),
            Ok("203.0.113.10:443")
        );
        assert_eq!(
            validate_custom_public_addr("[2001:db8::1]:47821").as_deref(),
            Ok("[2001:db8::1]:47821")
        );

        // Reject whitespace, protocol schemes, port 0, missing port, and malformed hosts.
        for bad in [
            "",
            "   ",
            "my host.com:47821",
            "https://my.host.com:443",
            "wss://relay.example.com:443",
            "my.host.com:0",
            "[2001:db8::1]:0",
            "my.host.com",
            "2001:db8::1:47821",
            "[not-ipv6]:47821",
            "-bad.host:47821",
            "bad..host:47821",
        ] {
            assert!(
                validate_custom_public_addr(bad).is_err(),
                "expected `{bad}` to be rejected"
            );
        }

        // Channel transport resolution reflects each channel distinctly.
        let mut snap = SettingsSnapshot::from_theme(ThemeMode::Dark);
        snap.peer_relay_url = Some("wss://relay.example.com".into());
        snap.peer_server_listen_addr = Some("100.64.0.8:41234".into());
        let tailnet = vec!["100.64.0.8".to_string()];

        assert_eq!(
            resolve_channel_pairing_transport(
                PeerShareChannel::SelfHostedRelay,
                &snap,
                &tailnet,
                Some("my.host.com:47821")
            )
            .unwrap(),
            (None, Some(Some("wss://relay.example.com".to_string())))
        );
        assert_eq!(
            resolve_channel_pairing_transport(
                PeerShareChannel::CustomAddress,
                &snap,
                &tailnet,
                Some("my.host.com:47821")
            )
            .unwrap(),
            (Some(vec!["my.host.com:47821".to_string()]), Some(None))
        );
        assert!(
            resolve_channel_pairing_transport(
                PeerShareChannel::CustomAddress,
                &snap,
                &tailnet,
                None
            )
            .is_err()
        );
        assert_eq!(
            resolve_channel_pairing_transport(PeerShareChannel::Tailscale, &snap, &tailnet, None)
                .unwrap(),
            (Some(vec!["100.64.0.8:41234".to_string()]), Some(None))
        );
        assert!(
            resolve_channel_pairing_transport(PeerShareChannel::Tailscale, &snap, &[], None)
                .is_err(),
            "Tailscale channel with no detected tailnet_ips must reject dead zero-endpoint code"
        );
        assert_eq!(
            resolve_channel_pairing_transport(PeerShareChannel::Lan, &snap, &tailnet, None)
                .unwrap(),
            (Some(vec!["100.64.0.8:41234".to_string()]), Some(None))
        );
        for unroutable_lan in [None, Some("0.0.0.0:41234"), Some("[::]:41234")] {
            let mut bad_lan_snap = snap.clone();
            bad_lan_snap.peer_server_listen_addr = unroutable_lan.map(str::to_string);
            assert!(
                resolve_channel_pairing_transport(
                    PeerShareChannel::Lan,
                    &bad_lan_snap,
                    &tailnet,
                    None
                )
                .is_err(),
                "Lan channel with unroutable listen addr `{unroutable_lan:?}` must be rejected"
            );
        }

        // UiPreferences persistence round-trip with backwards-compatible default `remote_access_enabled = true`.
        let legacy = crate::theme::UiPreferences::from_conf_str("prose_size=standard\n");
        assert!(legacy.remote_access_enabled);
        assert_eq!(legacy.peer_share_channel, "relay");
        assert_eq!(legacy.custom_public_addr, None);

        let mut prefs = crate::theme::UiPreferences::default();
        prefs.remote_access_enabled = false;
        prefs.peer_share_channel = "custom".to_string();
        prefs.custom_public_addr = Some("my.host.com:47821".to_string());
        let conf = prefs.to_conf_string();
        let reloaded = crate::theme::UiPreferences::from_conf_str(&conf);
        assert!(!reloaded.remote_access_enabled);
        assert_eq!(reloaded.peer_share_channel, "custom");
        assert_eq!(
            reloaded.custom_public_addr.as_deref(),
            Some("my.host.com:47821")
        );
    }

    #[test]
    fn wo_119a2_pairing_code_preview_parses_wbpair2_without_leaking_secret_and_rejects_invalid() {
        let host = HostIdentity::generate_ephemeral().expect("host identity");
        let secret = generate_pairing_v2_secret_hex().expect("secret");
        let mut allowed_models = BTreeMap::new();
        allowed_models.insert(HarnessKind::Codex, vec!["gpt-5.4".into()]);
        allowed_models.insert(HarnessKind::Agy, vec!["gemini-2.5-pro".into()]);
        let draft = PeerGrantDraft {
            allowed_workspace_ids: vec!["sws-alpha".into(), "sws-beta".into()],
            allowed_harnesses: vec![HarnessKind::Codex, HarnessKind::Agy],
            allowed_models,
            capabilities: PeerGrantPreset::Collaborate.capabilities(),
            expires_at_ms: None,
        };
        let expires_at_ms = 1_900_000_000_000_i64;
        let payload = PairingV2Payload {
            version: PAIRING_V2_VERSION,
            invite_id: "inv-preview-1".into(),
            secret: secret.clone(),
            issuer_host_id: host.host_id().to_string(),
            issuer_display_name: "Build Studio".into(),
            issuer_fp: host.cert_sha256().to_string(),
            endpoints: vec!["100.64.0.10:41234".into()],
            relay_url: Some("wss://relay.example.com/ws".into()),
            expires_at_ms,
            summary: PairingV2Summary::from_draft(&draft),
            grant_digest: draft.digest_hex(),
        };
        use workbench_core::peer::grant::{
            LEGACY_PAIRING_V2_PREFIX, LEGACY_SB_PAIRING_V2_PREFIX, PAIRING_V2_PREFIX,
        };
        let code = encode_pairing_v2_code(&payload).expect("encode p4dpair2");
        assert!(code.starts_with(PAIRING_V2_PREFIX));

        // Legacy sbpair2: and wbpair2: prefixes remain accepted by preview parser.
        for legacy_prefix in [LEGACY_SB_PAIRING_V2_PREFIX, LEGACY_PAIRING_V2_PREFIX] {
            let legacy_code = format!(
                "{legacy_prefix}{}",
                code.strip_prefix(PAIRING_V2_PREFIX).unwrap()
            );
            assert!(matches!(
                parse_pairing_code_preview(&legacy_code, expires_at_ms - 60_000),
                PairingCodePreview::ValidV2 { expired: false, .. }
            ));
        }

        // Valid unexpired preview.
        let preview = parse_pairing_code_preview(&code, expires_at_ms - 60_000);
        let debug_str = format!("{preview:?}");
        assert!(
            !debug_str.contains(&secret),
            "preview must never contain plaintext secret"
        );
        match preview {
            PairingCodePreview::ValidV2 {
                invite_id,
                host_id,
                display_name,
                fingerprint_prefix_12,
                workspace_count,
                harness_count,
                model_count,
                capability_summary,
                expired,
                has_relay,
                endpoint_count,
                ..
            } => {
                assert_eq!(invite_id, "inv-preview-1");
                assert_eq!(host_id, host.host_id());
                assert_eq!(display_name, "Build Studio");
                assert_eq!(fingerprint_prefix_12.len(), 12);
                assert!(host.cert_sha256().starts_with(&fingerprint_prefix_12));
                assert_eq!(workspace_count, 2);
                assert_eq!(harness_count, 2);
                assert_eq!(model_count, 2);
                assert!(capability_summary.contains("浏览"));
                assert!(capability_summary.contains("执行"));
                assert!(!expired);
                assert!(has_relay);
                assert_eq!(endpoint_count, 1);
            }
            other => panic!("expected ValidV2 preview, got {other:?}"),
        }

        // Expired preview flips expired flag.
        let expired_preview = parse_pairing_code_preview(&code, expires_at_ms + 1);
        assert!(matches!(
            expired_preview,
            PairingCodePreview::ValidV2 { expired: true, .. }
        ));

        // Empty input returns Empty.
        assert_eq!(
            parse_pairing_code_preview("   ", 1_000),
            PairingCodePreview::Empty
        );

        // Invalid prefix / corrupted payload return clear Chinese errors.
        for bad in [
            "random-invalid-code",
            "p4dpair2:!!!not-base64!!!",
            "sbpair2:!!!not-base64!!!",
            "wbpair2:!!!not-base64!!!",
            "p4dpair1:e30",
            "sbpair1:e30",
            "wbpair1:e30",
        ] {
            match parse_pairing_code_preview(bad, 1_000) {
                PairingCodePreview::Invalid { message } => {
                    assert!(!message.trim().is_empty(), "error message must not be empty");
                }
                other => panic!("expected Invalid for `{bad}`, got {other:?}"),
            }
        }
    }

    #[test]
    fn wo_137b_mcp_bridge_port_validation() {
        assert_eq!(validate_mcp_bridge_port("1024"), Ok(1024));
        assert_eq!(validate_mcp_bridge_port("41235"), Ok(41235));
        assert_eq!(validate_mcp_bridge_port(" 65535 "), Ok(65535));

        for invalid in ["", "   ", "0", "80", "1023", "65536", "-1", "abc", "41235a"] {
            assert!(
                validate_mcp_bridge_port(invalid).is_err(),
                "expected port `{invalid}` to be rejected"
            );
        }
    }

    #[test]
    fn wo_137b_mcp_bridge_snippets_and_prompt_never_leak_token() {
        let fake_real_token = "super_secret_bearer_token_do_not_leak_998877";

        assert_eq!(
            format_mcp_endpoint_url(41235),
            "http://127.0.0.1:41235/mcp"
        );
        assert_eq!(
            format_mcp_tailscale_funnel_command(41235),
            "tailscale funnel 41235"
        );

        let masked = mask_mcp_bearer_token(fake_real_token);
        assert!(masked.starts_with("••••••••••••"));
        assert!(!masked.starts_with("p4d_mcp_"));
        assert!(!masked.contains(fake_real_token));

        let dot_prompt = build_mcp_dot_subscription_prompt();
        assert!(dot_prompt.contains(workbench_core::mcp_bridge::MCP_EVENT_MESSAGE_CREATED));
        assert!(dot_prompt.contains("events/subscribe"));
        assert!(dot_prompt.contains("events/list"));
        assert!(dot_prompt.contains("p4d_read_thread"));
        assert!(dot_prompt.contains("p4d_reply_thread"));
        assert!(dot_prompt.contains("external_reply"));
        assert!(dot_prompt.contains("@dot"));
        assert!(!dot_prompt.contains(fake_real_token));

        let generic_json = build_mcp_generic_client_json(41235);
        assert!(generic_json.contains("http://127.0.0.1:41235/mcp"));
        assert!(generic_json.contains("Authorization"));
        assert!(generic_json.contains("Bearer <YOUR_TOKEN>"));
        assert!(!generic_json.contains(fake_real_token));
    }

    #[test]
    fn wo_137b_peers_settings_tab_and_live_status_sync() {
        assert_eq!(PeersSettingsTab::ALL.len(), 3);
        assert_eq!(
            PeersSettingsTab::ALL,
            [
                PeersSettingsTab::Share,
                PeersSettingsTab::Remote,
                PeersSettingsTab::McpGateway,
            ]
        );
        assert_eq!(PeersSettingsTab::Share.label(), "共享本机");
        assert_eq!(PeersSettingsTab::Remote.label(), "远程主机");
        assert_eq!(PeersSettingsTab::McpGateway.label(), "MCP 网关");

        let mut store = workbench_core::model::WorkbenchStore::with_demo_data();
        let status = workbench_core::mcp_bridge::McpBridgeStatusSnapshot {
            enabled: true,
            running: true,
            listen_addr: Some("127.0.0.1:42000".into()),
            port: 42000,
            bearer_token: "tok_live_123456".into(),
            allow_user_turn_trigger: false,
            last_error: None,
            subscriptions: vec![workbench_core::mcp_bridge::McpBridgeSubscriptionSummary {
                subscription_id: "sub_1".into(),
                event_name: workbench_core::mcp_bridge::MCP_EVENT_MESSAGE_CREATED.into(),
                callback_host: "dot.example.com".into(),
                filter_summary: "mention=@dot".into(),
                created_at_ms: 1_000,
                expires_at_ms: 86_401_000,
            }],
        };

        let forwarded = crate::settings::filter_core_event_for_settings(
            &workbench_core::command::CoreEvent::McpBridgeStatusUpdated(status.clone()),
            &store,
            ThemeMode::Dark,
        );
        let Some(crate::settings::SettingsEvent::McpBridgeStatusUpdated(ev_status)) = forwarded
        else {
            panic!("expected CoreEvent::McpBridgeStatusUpdated to forward to SettingsEvent");
        };
        assert_eq!(ev_status, status);

        store.apply_mcp_bridge_status(status.clone());
        let mut snap = SettingsSnapshot::from_store(&store, ThemeMode::Dark);
        assert_eq!(snap.mcp_bridge, status);

        let mut updated = status.clone();
        updated.port = 43000;
        updated.subscriptions.clear();
        let res = snap.apply_event(crate::settings::SettingsEvent::McpBridgeStatusUpdated(
            updated.clone(),
        ));
        assert!(res.changed);
        assert_eq!(res.mcp_bridge_port_update.as_deref(), Some("43000"));
        assert_eq!(snap.mcp_bridge, updated);
    }

    #[test]
    fn wo_156_relay_link_import_token_masking_and_connectivity_feedback() {
        // 1) Token masking never leaks full token.
        let secret = "sbr_super_secret_relay_token_987654";
        let masked = mask_relay_auth_token(secret);
        assert!(masked.starts_with("••••••••••••"));
        assert!(masked.ends_with("7654"));
        assert!(!masked.contains(secret));
        assert_eq!(mask_relay_auth_token("short"), "••••••••");
        assert_eq!(mask_relay_auth_token("   "), "");

        // 2) Connectivity feedback covers unconfigured, connecting, connected (with/without token), and error states.
        let mut snap = SettingsSnapshot::from_theme(ThemeMode::Dark);
        let (prio_idle, msg_idle) = describe_relay_connectivity(&snap);
        assert_eq!(prio_idle, SignalPriority::Idle);
        assert!(msg_idle.contains("p4d-relay://"));

        snap.peer_relay_url = Some("wss://relay.example.com".into());
        snap.peer_relay_token = Some(secret.into());
        snap.peer_relay_status_message = Some("Relay 连接中…".into());
        let (prio_pending, msg_pending) = describe_relay_connectivity(&snap);
        assert_eq!(prio_pending, SignalPriority::Pending);
        assert!(msg_pending.contains("relay.example.com"));

        snap.peer_relay_connected = true;
        let (prio_ok, msg_ok) = describe_relay_connectivity(&snap);
        assert_eq!(prio_ok, SignalPriority::Success);
        assert!(msg_ok.contains("Token + Ed25519"));
        assert!(!msg_ok.contains(secret));

        snap.peer_relay_connected = false;
        snap.peer_relay_status_message =
            Some("中继鉴权失败（HTTP 401）：请检查 Relay Token 是否与服务端一致".into());
        let (prio_err, msg_err) = describe_relay_connectivity(&snap);
        assert_eq!(prio_err, SignalPriority::Error);
        assert!(msg_err.contains("HTTP 401"));

        // 3) Parse boundaries via workbench_core::peer::parse_relay_connection_link (new + legacy prefixes).
        for sample in [
            "  \n p4d-relay://relay.example.com:8443/ws?token=tok_ui_123 \r\n ",
            "  \n sb-relay://relay.example.com:8443/ws?token=tok_ui_123 \r\n ",
            "  \n sbrelay://relay.example.com:8443/ws?token=tok_ui_123 \r\n ",
        ] {
            let parsed = workbench_core::peer::parse_relay_connection_link(sample)
                .expect("valid trimmed relay link");
            assert_eq!(parsed.relay_url, "wss://relay.example.com:8443/ws");
            assert_eq!(parsed.token, "tok_ui_123");
        }
        assert!(workbench_core::peer::parse_relay_connection_link("https://relay.example.com?token=x").is_err());
        assert!(workbench_core::peer::parse_relay_connection_link("p4d-relay://relay.example.com").is_err());
        assert!(workbench_core::peer::parse_relay_connection_link("p4d-relay://?token=x").is_err());
        assert!(workbench_core::peer::parse_relay_connection_link("sbrelay://relay.example.com").is_err());
        assert!(workbench_core::peer::parse_relay_connection_link("sbrelay://?token=x").is_err());
        // Non-ASCII / Chinese clipboard text must never panic during one-click import.
        for non_ascii in ["中中中中", "中文错误提示：连接失败", "🔐🔐🔐🔐"] {
            assert!(
                workbench_core::peer::parse_relay_connection_link(non_ascii).is_err(),
                "non-ASCII input `{non_ascii}` must fail gracefully without panicking"
            );
        }
    }
}
