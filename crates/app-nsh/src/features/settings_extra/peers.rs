//! Settings `Peers` page (`SettingsSection::Peers`, `WO-215`).
//!
//! 1:1 parity with `crates/app/src/settings/pages/peers.rs`:
//! - Tab 1 (`共享本机`): remote access toggle, 2×2 connectivity channel selector (SelfHostedRelay /
//!   LAN / Tailscale / CustomAddress), Relay URL `DraftFieldGuard` + AI deploy prompt, Tailscale
//!   live probe, custom public `host:port` validation, privacy-masked QR card via `qr::QrCode` +
//!   NSH `canvas`, progressive scope editor (single-workspace granularity, per-harness model
//!   whitelist, 3 presets + 18 capabilities with strict opt-in `allow_read_file_bytes` reset),
//!   and advanced identity + legacy `sbpair1:` generator.
//! - Tab 2 (`远程主机`): real-time non-leaking `sbpair1:`/`sbpair2:` code preview & pairing,
//!   paired host cards with live status/transport/permission badges, inline grant editor with
//!   optimistic version checking, and two-step inline secondary confirmation for Revoke & Unpair.
//! - Tab 3 (`MCP 网关`): loopback endpoint, validated port `DraftFieldGuard`, masked Bearer token
//!   (auto-hidden on leave/close), two-step token rotation confirmation, `allow_user_turn_trigger`
//!   toggle, non-leaking quick-connect snippets, and webhook subscription management.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::rc::Rc;
use std::time::Instant;

use nsh_core::element::input;
use nsh_core::prelude::*;
use workbench_core::command::UiCommand;
use workbench_core::mcp_bridge::McpBridgeStatusSnapshot;
use workbench_core::model::{
    HarnessKind, ModelOption, PeerConnectionStatus, PeerTransportKind, WorkbenchStore,
};
use workbench_core::peer::grant::{
    LEGACY_PAIRING_V2_PREFIX, PAIRING_V2_PREFIX, PeerCapabilities, PeerCapabilityKind,
    PeerGrantDraft, PeerPermissionGrant, decode_pairing_v2_code, validate_grant_draft,
};
use workbench_core::peer::{
    IssuedPairingCode, LEGACY_PAIRING_CODE_PREFIX, PAIRING_CODE_PREFIX, PairedPeerRecord,
    decode_pairing_code, discover_tailnet_ips,
};
use workbench_core::store::unix_epoch_ms;
use workbench_core::theme::SignalPriority;

use crate::config::local_host_label;
use crate::contracts::{FeatureCtx, UiIntent, UiPreferencePatch};
use crate::store::{PermissionedPairingCodePayload, UiStore};
use crate::theme::{NshTheme, TOAST_DEFAULT_DURATION, ToastTone, with_neutral_focus};
use crate::window::SettingsSection;

use super::SettingsExtraRuntime;
use super::qr::{QrCode, build_qr_canvas_painter};

/// Canonical engine display order inside the permissioned pairing & grant editors.
pub const GRANT_HARNESS_ORDER: [HarnessKind; 3] =
    [HarnessKind::Codex, HarnessKind::Agy, HarnessKind::Pi];

/// Ready-to-paste Chinese AI deployment prompt for `sb-relay`.
pub const SELF_HOSTED_RELAY_AI_PROMPT: &str = "\
请帮我在这台 Linux VPS 上部署 SchrodingerBox 的自建加密中转服务 `sb-relay`（不透明 WSS 中继，业务流量由设备间端到端 mTLS 加密，注册阶段采用绑定 `--relay-host` 的 Ed25519 挑战签名校验，无需额外静态 Token 参数）。

请按以下步骤执行并逐步验证：

1. **下载或安装 `sb-relay` 二进制**
   - 检查系统架构（`uname -m`），从 SchrodingerBox GitHub Releases 下载对应架构的 `sb-relay` 可执行文件（或从仓库通过 `cargo build --release -p workbench-relay --bin sb-relay` 编译）。
   - 安装到 `/usr/local/bin/sb-relay` 并赋予执行权限（`chmod +x /usr/local/bin/sb-relay`），运行 `sb-relay --help` 确认可用。

2. **准备域名与 HTTPS/WSS 证书（二选一）**
   - 注意：`--relay-host <你的域名>` 必须与最终客户端填写的 `wss://<你的域名>` 域名完全一致（Ed25519 注册签名强绑定该主机名）。
   - **方案 A（推荐 · `sb-relay` 直接终止 TLS，监听 443）**：
     - 使用 `certbot` 或 `acme.sh` 为 `<你的域名>` 申请 Let's Encrypt 证书，拿到 `fullchain.pem` 与 `privkey.pem`。
     - 启动参数示例：
       `sb-relay --listen 0.0.0.0:443 --relay-host <你的域名> --tls-cert /etc/letsencrypt/live/<你的域名>/fullchain.pem --tls-key /etc/letsencrypt/live/<你的域名>/privkey.pem --max-global-conns 1024 --max-tunnels-per-slot 32 --idle-timeout-secs 120 --heartbeat-interval-secs 25`
   - **方案 B（通过 Caddy / Nginx 反向代理 443）**：
     - 由 Caddy 或 Nginx 监听公网 443 并自动签发 HTTPS 证书，将 `/register`、`/dial`、`/dial/*`、`/tunnel/*` 完整反代到本机回环 `127.0.0.1:8443`（务必保留 `Upgrade`、`Connection` 与 `x-workbench-tunnel-token` 头）。

3. **配置 `systemd` 守护进程与防火墙**
   - 创建 `/etc/systemd/system/sb-relay.service` 并启用 `Restart=always`，放行 TCP 443 端口。
   - 验证 `wss://<你的域名>/register` 可正常完成 WebSocket 握手并收到服务端下发的 `register_challenge` JSON 消息。

4. **返回结果**
   - 部署验收通过后，请直接把最终地址以 `wss://<你的域名>` 格式发给我。";

/// Top-level segmented tabs inside `SettingsSection::Peers`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum PeersSettingsTab {
    #[default]
    Share,
    Remote,
    McpGateway,
}

impl PeersSettingsTab {
    pub const ALL: [Self; 3] = [Self::Share, Self::Remote, Self::McpGateway];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Share => "共享本机",
            Self::Remote => "远程主机",
            Self::McpGateway => "MCP 网关",
        }
    }
}

/// Share connectivity channel selectable via the 2×2 radio card grid in Tab 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum PeerShareChannel {
    #[default]
    SelfHostedRelay,
    Lan,
    Tailscale,
    CustomAddress,
}

impl PeerShareChannel {
    pub const ALL: [Self; 4] = [
        Self::SelfHostedRelay,
        Self::Lan,
        Self::Tailscale,
        Self::CustomAddress,
    ];

    pub const fn key(self) -> &'static str {
        match self {
            Self::SelfHostedRelay => "relay",
            Self::Lan => "lan",
            Self::Tailscale => "tailscale",
            Self::CustomAddress => "custom",
        }
    }

    pub fn from_key(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "lan" => Self::Lan,
            "tailscale" => Self::Tailscale,
            "custom" => Self::CustomAddress,
            _ => Self::SelfHostedRelay,
        }
    }

    pub const fn title(self) -> &'static str {
        match self {
            Self::SelfHostedRelay => "自建加密中转",
            Self::Lan => "同一 Wi-Fi",
            Self::Tailscale => "Tailscale",
            Self::CustomAddress => "自定义公网地址",
        }
    }

    pub const fn subtitle(self) -> &'static str {
        match self {
            Self::SelfHostedRelay => "sb-relay WSS · 任意网络可达",
            Self::Lan => "局域网直连 · 免中继最低延迟",
            Self::Tailscale => "跨网络直连 · 需对端也登录 Tailnet",
            Self::CustomAddress => "已有端口映射 / 公网 IP / 域名",
        }
    }
}

/// Quick capability presets presented in the restricted-scope fine-tuning panel.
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
pub const fn peer_grant_read_write_tag(caps: &PeerCapabilities) -> &'static str {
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

/// Guards an editable Settings input field against async save acknowledgements or external
/// snapshot refreshes overwriting newer local user edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftFieldGuard<T> {
    confirmed: T,
    draft: T,
    dirty: bool,
    pending_submit: Option<T>,
}

impl<T: Clone + PartialEq> DraftFieldGuard<T> {
    pub fn new(initial: T) -> Self {
        Self {
            confirmed: initial.clone(),
            draft: initial,
            dirty: false,
            pending_submit: None,
        }
    }

    pub fn draft(&self) -> &T {
        &self.draft
    }

    pub const fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub const fn has_pending_submit(&self) -> bool {
        self.pending_submit.is_some()
    }

    pub fn on_user_edit(&mut self, next_draft: T) {
        self.draft = next_draft;
        self.dirty = self.draft != self.confirmed || self.pending_submit.is_some();
    }

    pub fn begin_submit(&mut self) -> T {
        let submitted = self.draft.clone();
        self.pending_submit = Some(submitted.clone());
        submitted
    }

    pub fn on_submit_failed(&mut self) {
        self.pending_submit = None;
        self.dirty = self.draft != self.confirmed;
    }

    pub fn on_external_update(&mut self, server_value: T) -> bool {
        if self.pending_submit.as_ref() == Some(&server_value) {
            self.confirmed = server_value.clone();
            self.pending_submit = None;
            if self.draft == server_value {
                self.dirty = false;
            }
            return false;
        }
        self.confirmed = server_value.clone();
        if !self.dirty && self.pending_submit.is_none() && self.draft != server_value {
            self.draft = server_value;
            return true;
        }
        false
    }
}

fn fallback_default_model_id(harness: HarnessKind) -> String {
    ModelOption::default_catalog()
        .into_iter()
        .find(|m| m.harness == harness)
        .map(|m| m.id)
        .unwrap_or_else(|| match harness {
            HarnessKind::Codex => "gpt-5.4".to_owned(),
            HarnessKind::Agy => "gemini-2.5-pro".to_owned(),
            HarnessKind::Pi => "claude-sonnet-4".to_owned(),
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
    store: Option<&WorkbenchStore>,
) -> BTreeSet<String> {
    let mut set: BTreeSet<String> = store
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
    store: Option<&WorkbenchStore>,
) -> bool {
    GRANT_HARNESS_ORDER.iter().all(|&harness| {
        let expected = expected_full_models_for_harness(harness, store);
        selected_models
            .get(&harness)
            .is_some_and(|selected| expected.iter().all(|id| selected.contains(id)))
    })
}

/// Strictly validates a custom public `host:port` (or IPv6 `[addr]:port`) address.
pub fn validate_custom_public_addr(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("请输入公网地址，例如 my.host.com:47821".to_owned());
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err("公网地址不能包含空白字符，请输入 主机:端口 格式".to_owned());
    }
    if trimmed.contains("://") {
        return Err(
            "公网地址不需要协议前缀（如 https:// 或 wss://），请直接输入 主机:端口".to_owned(),
        );
    }

    let port_str = if let Some(rest) = trimmed.strip_prefix('[') {
        let Some((ipv6_str, port_str)) = rest.split_once("]:") else {
            return Err("IPv6 地址必须使用 [地址]:端口 格式，例如 [2001:db8::1]:47821".to_owned());
        };
        if ipv6_str.parse::<Ipv6Addr>().is_err() {
            return Err("方括号内不是有效的 IPv6 地址".to_owned());
        }
        port_str
    } else {
        let Some((host, port_str)) = trimmed.rsplit_once(':') else {
            return Err("请输入 主机:端口 格式，例如 my.host.com:47821".to_owned());
        };
        if host.is_empty() || host.contains(':') {
            return Err("主机名格式无效（IPv6 请使用 [地址]:端口 格式）".to_owned());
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
            return Err("主机名包含非法字符，请输入有效域名或 IPv4 地址".to_owned());
        }
        port_str
    };

    let port: u16 = port_str
        .parse()
        .map_err(|_| "端口必须是 1–65535 之间的整数".to_owned())?;
    if port == 0 {
        return Err("端口不能为 0，请输入 1–65535 之间的有效端口".to_owned());
    }
    Ok(trimmed.to_owned())
}

/// Resolves `(endpoints_override, relay_url_override)` for pairing code generation based on
/// the active [`PeerShareChannel`].
pub fn resolve_channel_pairing_transport(
    channel: PeerShareChannel,
    peer_server_listen_addr: Option<&str>,
    peer_relay_url: Option<&str>,
    tailnet_ips: &[String],
    custom_public_addr: Option<&str>,
) -> Result<(Option<Vec<String>>, Option<Option<String>>), String> {
    let listen_port = peer_server_listen_addr
        .and_then(|s| s.parse::<SocketAddr>().ok())
        .map(|a| a.port())
        .unwrap_or(41234);

    match channel {
        PeerShareChannel::SelfHostedRelay => Ok((None, Some(peer_relay_url.map(str::to_owned)))),
        PeerShareChannel::Lan => {
            let reachable = peer_server_listen_addr
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|raw| {
                    if let Ok(sock) = raw.parse::<SocketAddr>() {
                        (!sock.ip().is_unspecified() && sock.port() > 0).then(|| raw.to_owned())
                    } else if raw.starts_with("0.0.0.0:") || raw.starts_with("[::]:") || raw == "::"
                    {
                        None
                    } else {
                        Some(raw.to_owned())
                    }
                });
            let Some(addr) = reachable else {
                return Err(
                    "当前未检测到可达的局域网直连监听地址（空或通配地址），无法生成「同一 Wi-Fi」配对码，请先启动可达监听或切换至自建加密中转"
                        .to_owned(),
                );
            };
            Ok((Some(vec![addr]), Some(None)))
        }
        PeerShareChannel::Tailscale => {
            let eps: Vec<String> = tailnet_ips
                .iter()
                .filter_map(|raw| raw.parse::<IpAddr>().ok())
                .map(|ip| match ip {
                    IpAddr::V4(v4) => format!("{v4}:{listen_port}"),
                    IpAddr::V6(v6) => format!("[{v6}]:{listen_port}"),
                })
                .collect();
            if eps.is_empty() {
                return Err(
                    "未检测到本机 Tailscale Tailnet 地址，无法生成 Tailscale 配对码，请先登录 Tailscale 后点击「刷新检测」"
                        .to_owned(),
                );
            }
            Ok((Some(eps), Some(None)))
        }
        PeerShareChannel::CustomAddress => {
            let Some(raw) = custom_public_addr else {
                return Err("请先填写并保存有效的自定义公网地址（主机:端口）".to_owned());
            };
            let validated = validate_custom_public_addr(raw)?;
            Ok((Some(vec![validated]), Some(None)))
        }
    }
}

/// Interactive draft state shared between the permissioned pairing generator and the inline
/// paired-peer grant editor.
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
                .map(|m| m.trim().to_owned())
                .filter(|m| !m.is_empty())
                .collect();
            if !set.is_empty() {
                selected_models.insert(*harness, set);
            }
        }
        // Re-editing a previously revoked grant MUST clear opt-in `allow_read_file_bytes`.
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

    pub fn from_grant_for_store(grant: &PeerPermissionGrant, store: &WorkbenchStore) -> Self {
        let mut state = Self::from_grant(grant);
        let enabled_ws: BTreeSet<&str> = store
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
        let covers_all_models = covers_all_expected_models(&state.selected_models, Some(store));
        state.restricted = !(is_full_caps
            && covers_all_harnesses
            && (enabled_ws.is_empty() || covers_all_ws)
            && covers_all_models);
        state
    }

    /// Resets opt-in `allow_read_file_bytes` after issuing an invite or completing pairing.
    pub fn reset_read_file_bytes_for_next_pairing(&mut self) {
        self.capabilities.allow_read_file_bytes = false;
    }

    pub fn set_restricted(&mut self, restricted: bool, store: &WorkbenchStore) {
        self.restricted = restricted;
        // Scope mode changes always reset opt-in `allow_read_file_bytes`, while preserving the
        // original 17 capability bits so round-trips never escalate a read-only draft.
        self.capabilities.allow_read_file_bytes = false;
        if !restricted {
            self.custom_caps_expanded = false;
            return;
        }
        if self.selected_workspace_ids.is_empty() {
            for rec in store.shared_workspaces.iter().filter(|w| w.enabled) {
                self.selected_workspace_ids
                    .insert(rec.shared_workspace_id.clone());
            }
        }
        if self.selected_harnesses.is_empty() {
            for harness in GRANT_HARNESS_ORDER {
                self.selected_harnesses.insert(harness);
                let entry = self.selected_models.entry(harness).or_default();
                if entry.is_empty() {
                    let catalog = store.models_for_harness(harness);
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
            self.selected_workspace_ids.insert(trimmed.to_owned());
        }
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
            entry.insert(trimmed.to_owned());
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
            return Err("请输入有效的模型 ID".to_owned());
        }
        if trimmed.len() > 256 || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err("模型 ID 含非法控制字符或超过 256 字符限制".to_owned());
        }
        self.selected_harnesses.insert(harness);
        self.selected_models
            .entry(harness)
            .or_default()
            .insert(trimmed.to_owned());
        Ok(())
    }

    pub fn apply_preset(&mut self, preset: PeerGrantPreset) {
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
                let mut set: BTreeSet<String> =
                    default_models_for_harness(harness).into_iter().collect();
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

    pub fn to_core_draft_for_store(&self, store: &WorkbenchStore) -> PeerGrantDraft {
        if !self.restricted {
            let mut ws_set: BTreeSet<String> = store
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
                let mut model_set: BTreeSet<String> = store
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

    pub fn validate(&self) -> Result<PeerGrantDraft, Vec<String>> {
        if !self.restricted {
            let draft = self.to_core_draft();
            if draft.allowed_workspace_ids.is_empty() {
                return Err(vec!["请至少勾选 1 个已共享的工作区".to_owned()]);
            }
            return validate_grant_draft(&draft).map_err(|err| vec![err.to_string()]);
        }

        let mut missing = Vec::new();
        if self.selected_workspace_ids.is_empty() {
            missing.push("请至少勾选 1 个已共享的工作区".to_owned());
        }
        if self.selected_harnesses.is_empty() {
            missing.push("请至少勾选 1 个允许的引擎".to_owned());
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

    pub fn validate_for_store(
        &self,
        store: &WorkbenchStore,
    ) -> Result<PeerGrantDraft, Vec<String>> {
        if !self.restricted {
            let draft = self.to_core_draft_for_store(store);
            if draft.allowed_workspace_ids.is_empty() {
                return Err(vec![
                    "当前尚无已启用共享的工作区，请先前往「工作区」页开启项目共享白名单。"
                        .to_owned(),
                ]);
            }
            return validate_grant_draft(&draft).map_err(|err| vec![err.to_string()]);
        }
        self.validate()
    }

    pub fn summary_line(&self) -> String {
        if !self.restricted {
            return "默认完全开放（全部已共享工作区 · 全部引擎与模型 · 完整控制 · 原件读取已关闭）"
                .to_owned();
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

/// Real-time local preview produced from user-pasted `sbpair2:` / `sbpair1:` codes.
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
        return "无能力标签".to_owned();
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

/// Locally parses a pasted `sbpair2:` / `sbpair1:` pairing code without leaking secrets.
pub fn parse_pairing_code_preview(raw: &str, now_ms: i64) -> PairingCodePreview {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return PairingCodePreview::Empty;
    }
    if trimmed.starts_with(PAIRING_V2_PREFIX) || trimmed.starts_with(LEGACY_PAIRING_V2_PREFIX) {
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
                message: format!("sbpair2 配对码校验失败：{err}"),
            },
        }
    } else if trimmed.starts_with(PAIRING_CODE_PREFIX)
        || trimmed.starts_with(LEGACY_PAIRING_CODE_PREFIX)
    {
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
                message: format!("sbpair1 配对码校验失败：{err}"),
            },
        }
    } else {
        PairingCodePreview::Invalid {
            message:
                "配对码格式无效：必须以 sbpair2: 或 sbpair1: 开头（兼容旧版 wbpair2:/wbpair1:）"
                    .to_owned(),
        }
    }
}

/// Formats a non-leaking human-readable summary for an `sbpair2:` code.
pub fn format_permissioned_invite_summary_from_code(code: &str) -> String {
    match decode_pairing_v2_code(code) {
        Ok(payload) => {
            let cap_label = format_capability_tags(&payload.summary.capability_tags);
            format!(
                "{} 个工作区 · {} 个引擎 · {} 个模型 · 权限：{}",
                payload.summary.workspace_count,
                payload.summary.harness_count,
                payload.summary.model_count,
                cap_label
            )
        }
        Err(_) => "已生成一次性分权限配对码".to_owned(),
    }
}

/// Formats a short colon-separated fingerprint (`abcd:1234:…:90ef`) for display.
pub fn format_short_fingerprint(hex: &str) -> String {
    let trimmed = hex.trim();
    if trimmed.len() <= 16 {
        return trimmed.to_owned();
    }
    let head: String = trimmed.chars().take(8).collect();
    let tail: String = trimmed
        .chars()
        .rev()
        .take(8)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("{head}…{tail}")
}

/// Formats a pairing code countdown (`剩 09:42` or `已过期`).
pub fn format_pairing_countdown(expires_at_ms: i64, now_ms: i64) -> (String, bool) {
    let rem_ms = expires_at_ms.saturating_sub(now_ms);
    if rem_ms <= 0 {
        return ("已过期".to_owned(), true);
    }
    let total_secs = rem_ms / 1000;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    (format!("剩 {mins:02}:{secs:02}"), false)
}

/// Checks whether a permissioned `sbpair2:` invite is still active (neither locally invalidated,
/// nor cancelled with any `cancelled` outcome, nor already redeemed into `peer_grants`).
pub fn is_permissioned_invite_active(
    invite: &PermissionedPairingCodePayload,
    last_cancelled_invite: Option<&(String, bool)>,
    peer_grants: &[PeerPermissionGrant],
    invalidated_invite_id: Option<&str>,
) -> bool {
    if invalidated_invite_id == Some(invite.invite_id.as_str()) {
        return false;
    }
    if last_cancelled_invite.is_some_and(|(cancelled_id, _)| cancelled_id == &invite.invite_id) {
        return false;
    }
    if peer_grants
        .iter()
        .any(|g| g.source_invite_id.as_deref() == Some(invite.invite_id.as_str()))
    {
        return false;
    }
    true
}

/// Returns the currently active (non-cancelled, non-redeemed, non-invalidated) permissioned invite.
pub fn active_permissioned_invite(
    store: &UiStore,
    peers: &PeersPageState,
) -> Option<PermissionedPairingCodePayload> {
    let tr = store.transient.borrow();
    let inv = tr.last_permissioned_pairing_code.as_ref()?;
    is_permissioned_invite_active(
        inv,
        tr.last_cancelled_invite.as_ref(),
        &tr.peer_grants,
        peers.invalidated_invite_id.as_deref(),
    )
    .then(|| inv.clone())
}

/// Pure predicate enforcing zero-idle-repaint for pairing countdowns.
#[allow(clippy::too_many_arguments)]
pub fn should_run_any_pairing_countdown(
    settings_open: bool,
    active_section: SettingsSection,
    legacy_expanded: bool,
    issued_legacy: Option<&IssuedPairingCode>,
    permissioned_invite: Option<&PermissionedPairingCodePayload>,
    last_cancelled_invite: Option<&(String, bool)>,
    peer_grants: &[PeerPermissionGrant],
    invalidated_invite_id: Option<&str>,
    now_ms: i64,
) -> bool {
    if !settings_open || active_section != SettingsSection::Peers {
        return false;
    }
    let legacy_active =
        legacy_expanded && issued_legacy.is_some_and(|code| now_ms < code.payload.expires_at_ms);
    let v2_active = permissioned_invite.is_some_and(|inv| {
        is_permissioned_invite_active(
            inv,
            last_cancelled_invite,
            peer_grants,
            invalidated_invite_id,
        ) && now_ms < inv.expires_at_ms
    });
    legacy_active || v2_active
}

/// Validates a user-entered local MCP Gateway listen port (`1024..=65535`).
pub fn validate_mcp_bridge_port(raw: &str) -> Result<u16, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("请输入监听端口（1024–65535 之间的整数）".to_owned());
    }
    let port: u16 = trimmed
        .parse()
        .map_err(|_| "端口格式无效，请输入 1024–65535 之间的整数".to_owned())?;
    if port < 1024 {
        return Err("端口必须在 1024–65535 之间（禁止使用 0 或系统保留端口）".to_owned());
    }
    Ok(port)
}

/// Formats the local loopback MCP Streamable HTTP endpoint URL for `port`.
pub fn format_mcp_endpoint_url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/mcp")
}

/// Returns a redacted display mask for the MCP Bearer token so plaintext stays hidden by default.
pub fn mask_mcp_bearer_token(token: &str) -> String {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        "尚未生成（启用或轮换后自动创建）".to_owned()
    } else {
        let chars: Vec<char> = trimmed.chars().collect();
        if chars.len() > 8 {
            let tail: String = chars[chars.len() - 4..].iter().collect();
            format!("••••••••••••{tail}")
        } else {
            "••••••••••••".to_owned()
        }
    }
}

/// Formats the Tailscale Funnel command exposing the local MCP port over HTTPS.
pub fn format_mcp_tailscale_funnel_command(port: u16) -> String {
    format!("tailscale funnel {port}")
}

/// Builds a ready-to-paste ChatGPT Dot setup prompt without embedding any real Bearer token.
pub fn build_mcp_dot_subscription_prompt() -> String {
    "\
你现在已连接到我本机的 SchrodingerBox MCP 网关。请按以下规则配置事件监听与会话协作：

1. **订阅新消息事件**：
   - 调用 MCP `events/subscribe` 方法订阅 `sb.message.created` 事件（可通过 `events/list` 查看当前已注册订阅）。
   - 建议在过滤条件中设置 `mention: \"@dot\"`（仅在消息中提及 `@dot` 时触发）。
   - 鉴权 Header 请使用连接器设置中的 Bearer Token（`<YOUR_MCP_BEARER_TOKEN>`，切勿在对话中明文输出）。

2. **被事件唤醒后的处理流程**：
   - 先调用 `sb_read_thread` 读取对应 `thread_id` 的近期上下文。
   - 调用 `sb_reply_thread` 写回原会话并保持默认 `mode: \"external_reply\"`，避免触发死循环。"
        .to_owned()
}

/// Builds a generic MCP client JSON configuration snippet without embedding any real Bearer token.
pub fn build_mcp_generic_client_json(port: u16) -> String {
    format!(
        "{{\n  \"mcpServers\": {{\n    \"schrodingerbox\": {{\n      \"type\": \"streamable-http\",\n      \"url\": \"http://127.0.0.1:{port}/mcp\",\n      \"headers\": {{\n        \"Authorization\": \"Bearer <YOUR_TOKEN>\"\n      }}\n    }}\n  }}\n}}"
    )
}

/// Formats remaining time until an MCP webhook subscription expires.
pub fn format_mcp_subscription_expiry(expires_at_ms: i64, now_ms: i64) -> String {
    let remaining_ms = expires_at_ms.saturating_sub(now_ms);
    if remaining_ms <= 0 {
        return "已过期".to_owned();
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

fn truncate_code_preview(full_code: &str) -> String {
    if full_code.len() > 62 {
        let head: String = full_code.chars().take(40).collect();
        let tail: String = full_code
            .chars()
            .rev()
            .take(14)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        format!("{head}…{tail}")
    } else {
        full_code.to_owned()
    }
}

/// Per-store interactive state for the `SettingsSection::Peers` page.
pub struct PeersPageState {
    pub active_tab: PeersSettingsTab,
    pub relay_url_guard: DraftFieldGuard<String>,
    pub relay_config_expanded: bool,
    pub custom_public_addr_draft: String,
    pub pairing_code_input: String,
    pub qr_revealed: bool,
    pub advanced_expanded: bool,
    pub legacy_v1_expanded: bool,
    pub pairing_grant_draft: PeerGrantDraftState,
    pub permissioned_invite_invalidated: bool,
    /// Invite ID locally cancelled/invalidated or redeemed (hides stale QR immediately before Core echo).
    pub invalidated_invite_id: Option<String>,
    /// Single-task guard for the 1-second pairing countdown loop (`P2-1`).
    pub countdown_running: bool,
    pub countdown_generation: u64,
    pub manual_model_inputs: BTreeMap<HarnessKind, String>,
    pub editing_grant_peer_id: Option<String>,
    pub editing_grant_expected_version: i64,
    pub editing_grant_draft: PeerGrantDraftState,
    pub editing_grant_error: Option<String>,
    pub editing_grant_needs_version_resync: bool,
    pub edit_manual_model_inputs: BTreeMap<HarnessKind, String>,
    /// Secondary confirmation target for revoking a paired peer (`SetPairedPeerRevoked`).
    pub pending_revoke_peer_id: Option<String>,
    /// Secondary confirmation target for permanently removing a paired peer (`RemovePairedPeer`).
    pub pending_unpair_peer_id: Option<String>,
    pub mcp_port_guard: DraftFieldGuard<String>,
    pub mcp_token_revealed: bool,
    pub pending_rotate_mcp_token: bool,
    pub tailnet_ips: Vec<String>,
    pub tailnet_probing: bool,
    pub tailnet_probed_once: bool,
    pub feedback: Option<(bool, String)>,
    pub loaded_once: bool,
}

impl Default for PeersPageState {
    fn default() -> Self {
        Self {
            active_tab: PeersSettingsTab::Share,
            relay_url_guard: DraftFieldGuard::new(String::new()),
            relay_config_expanded: true,
            custom_public_addr_draft: String::new(),
            pairing_code_input: String::new(),
            qr_revealed: false,
            advanced_expanded: false,
            legacy_v1_expanded: false,
            pairing_grant_draft: PeerGrantDraftState::default(),
            permissioned_invite_invalidated: false,
            invalidated_invite_id: None,
            countdown_running: false,
            countdown_generation: 0,
            manual_model_inputs: BTreeMap::new(),
            editing_grant_peer_id: None,
            editing_grant_expected_version: 0,
            editing_grant_draft: PeerGrantDraftState::default(),
            editing_grant_error: None,
            editing_grant_needs_version_resync: false,
            edit_manual_model_inputs: BTreeMap::new(),
            pending_revoke_peer_id: None,
            pending_unpair_peer_id: None,
            mcp_port_guard: DraftFieldGuard::new("41235".to_owned()),
            mcp_token_revealed: false,
            pending_rotate_mcp_token: false,
            tailnet_ips: Vec::new(),
            tailnet_probing: false,
            tailnet_probed_once: false,
            feedback: None,
            loaded_once: false,
        }
    }
}

impl PeersPageState {
    /// Clears sensitive/ephemeral state when leaving the Peers section or closing Settings.
    pub fn on_leave_or_close(&mut self) {
        self.mcp_token_revealed = false;
        self.pending_rotate_mcp_token = false;
        self.pending_revoke_peer_id = None;
        self.pending_unpair_peer_id = None;
        self.qr_revealed = false;
        self.pairing_code_input.clear();
        self.editing_grant_peer_id = None;
        self.editing_grant_error = None;
        self.editing_grant_needs_version_resync = false;
        self.pairing_grant_draft
            .reset_read_file_bytes_for_next_pairing();
        self.editing_grant_draft
            .reset_read_file_bytes_for_next_pairing();
        self.countdown_running = false;
        self.countdown_generation = self.countdown_generation.saturating_add(1);
    }

    /// Consumes an `Esc` key if any secondary confirmation or inline grant editor is open.
    pub fn consume_escape(&mut self) -> bool {
        if self.pending_rotate_mcp_token {
            self.pending_rotate_mcp_token = false;
            return true;
        }
        if self.pending_unpair_peer_id.take().is_some() {
            return true;
        }
        if self.pending_revoke_peer_id.take().is_some() {
            return true;
        }
        if self.editing_grant_peer_id.take().is_some() {
            self.editing_grant_error = None;
            return true;
        }
        false
    }

    /// Requests inline secondary confirmation to revoke `host_id` (mutually exclusive with unpair).
    pub fn request_revoke_peer(&mut self, host_id: String) {
        self.pending_unpair_peer_id = None;
        self.pending_revoke_peer_id = Some(host_id);
    }

    /// Cancels pending revoke confirmation.
    pub fn cancel_revoke_peer(&mut self) {
        self.pending_revoke_peer_id = None;
    }

    /// Requests inline secondary confirmation to permanently remove `host_id`.
    pub fn request_unpair_peer(&mut self, host_id: String) {
        self.pending_revoke_peer_id = None;
        self.pending_unpair_peer_id = Some(host_id);
    }

    /// Cancels pending unpair confirmation.
    pub fn cancel_unpair_peer(&mut self) {
        self.pending_unpair_peer_id = None;
    }

    /// Opens or closes the inline grant editor for `peer_id`.
    pub fn toggle_edit_grant(
        &mut self,
        peer_id: &str,
        grant: Option<&PeerPermissionGrant>,
        store: &WorkbenchStore,
    ) {
        if self.editing_grant_peer_id.as_deref() == Some(peer_id) {
            self.editing_grant_peer_id = None;
            self.editing_grant_error = None;
            return;
        }
        self.editing_grant_peer_id = Some(peer_id.to_owned());
        self.editing_grant_error = None;
        if let Some(g) = grant {
            self.editing_grant_expected_version = g.version;
            self.editing_grant_draft = PeerGrantDraftState::from_grant_for_store(g, store);
        } else {
            self.editing_grant_expected_version = 0;
            self.editing_grant_draft = PeerGrantDraftState::default();
        }
    }

    /// Synchronizes external relay URL, MCP port, and custom public address drafts safely.
    pub fn sync_from_store(&mut self, store: &UiStore) {
        let (relay, mcp_port) = {
            let model = store.model.borrow();
            (
                model.peer_relay_url.clone().unwrap_or_default(),
                model.mcp_bridge.port.to_string(),
            )
        };
        let _ = self.relay_url_guard.on_external_update(relay.clone());
        let _ = self.mcp_port_guard.on_external_update(mcp_port);
        if self.custom_public_addr_draft.is_empty()
            && let Some(addr) = store.preferences.get_untracked().custom_public_addr
        {
            self.custom_public_addr_draft = addr;
        }
    }
}

/// Refreshes local host identity, grants, paired peers, and shared workspaces from Core.
pub fn refresh_peers_section_data(cx: &FeatureCtx, runtime: &Rc<SettingsExtraRuntime>) {
    let should_probe_tailnet = {
        let mut peers = runtime.peers.borrow_mut();
        peers.sync_from_store(&cx.store);
        peers.loaded_once = true;
        !peers.tailnet_probed_once && !peers.tailnet_probing
    };
    if should_probe_tailnet {
        probe_tailnet_async(runtime);
    }
    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::GetLocalHostIdentity,
    )));
    cx.dispatch(UiIntent::DispatchCore(Box::new(UiCommand::ListPeerGrants)));
    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::ListPairedPeers {
            include_revoked: true,
        },
    )));
    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::ListSharedWorkspaces {
            only_enabled: false,
        },
    )));
}

/// Immediately invalidates and cancels the active `sbpair2:` permissioned invite (if any),
/// dispatching `UiCommand::CancelPeerInvite`, hiding the QR code, marking the notice, and
/// stopping any 1s countdown loop (`P1-1`).
pub fn invalidate_active_permissioned_invite(
    cx: &FeatureCtx,
    runtime: &Rc<SettingsExtraRuntime>,
) -> bool {
    let active = {
        let st = runtime.peers.borrow();
        active_permissioned_invite(&cx.store, &st)
    };
    let Some(inv) = active else {
        let mut st = runtime.peers.borrow_mut();
        st.qr_revealed = false;
        return false;
    };
    {
        let mut st = runtime.peers.borrow_mut();
        st.invalidated_invite_id = Some(inv.invite_id.clone());
        st.qr_revealed = false;
        st.permissioned_invite_invalidated = true;
        st.countdown_running = false;
        st.countdown_generation = st.countdown_generation.saturating_add(1);
    }
    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::CancelPeerInvite {
            invite_id: inv.invite_id,
        },
    )));
    true
}

/// Toggles local remote access (`P1-2`):
/// - Disabling cancels any active permissioned invite, hides QR, stops countdowns, and dispatches
///   `UiPreferencePatch::RemoteAccessEnabled(false)` (which also dispatches `StopPeerServer`).
/// - Enabling persists `RemoteAccessEnabled(true)`, resolves a direct bind address (existing
///   `peer_server_listen_addr` or first detected Tailnet IP on port `41234`) to dispatch
///   `UiCommand::StartPeerServer`, restores `UiCommand::SetPeerRelayUrl` when configured, and
///   surfaces a truthful toast (including `ToastTone::Warning` when neither endpoint nor relay is
///   available).
pub fn toggle_remote_access_enabled(cx: &FeatureCtx, runtime: &Rc<SettingsExtraRuntime>) -> bool {
    let currently_enabled = cx.store.preferences.get_untracked().remote_access_enabled;
    let next_enabled = !currently_enabled;

    cx.dispatch(UiIntent::UpdatePreferencePatch(
        UiPreferencePatch::RemoteAccessEnabled(next_enabled),
    ));

    if !next_enabled {
        let _ = invalidate_active_permissioned_invite(cx, runtime);
        {
            let mut st = runtime.peers.borrow_mut();
            st.qr_revealed = false;
            st.permissioned_invite_invalidated = false;
            st.countdown_running = false;
            st.countdown_generation = st.countdown_generation.saturating_add(1);
        }
        show_peers_toast(
            &cx.store,
            "peers-remote-access-toggle",
            ToastTone::Info,
            "已暂停本机远程访问（直连监听与中继注册已停止，既有配置保留）",
        );
    } else {
        let (bind_addr, relay_url) = {
            let model = cx.store.model.borrow();
            let st = runtime.peers.borrow();
            let addr: Option<SocketAddr> = model
                .peer_server_listen_addr
                .as_deref()
                .and_then(|raw| raw.parse::<SocketAddr>().ok())
                .or_else(|| {
                    st.tailnet_ips
                        .first()
                        .and_then(|ip| ip.parse::<IpAddr>().ok())
                        .map(|ip| SocketAddr::new(ip, 41234))
                });
            let relay = model
                .peer_relay_url
                .clone()
                .map(|u| u.trim().to_owned())
                .filter(|u| !u.is_empty());
            (addr, relay)
        };

        let mut started_direct = false;
        if let Some(addr) = bind_addr {
            cx.dispatch(UiIntent::DispatchCore(Box::new(
                UiCommand::StartPeerServer {
                    addr,
                    allow_loopback_for_test: false,
                },
            )));
            started_direct = true;
        }
        let mut started_relay = false;
        if let Some(relay_url) = relay_url {
            cx.dispatch(UiIntent::DispatchCore(Box::new(
                UiCommand::SetPeerRelayUrl {
                    relay_url: Some(relay_url),
                },
            )));
            started_relay = true;
        }

        let (tone, msg) = match (started_direct, started_relay) {
            (true, true) => (
                ToastTone::Success,
                "已启用本机远程访问，正在恢复直连监听与中继通路",
            ),
            (true, false) => (
                ToastTone::Success,
                "已启用本机远程访问，正在恢复 Tailnet 直连监听",
            ),
            (false, true) => (
                ToastTone::Success,
                "已启用本机远程访问，正在恢复中继通路（本机未检测到可用 Tailnet 直连地址）",
            ),
            (false, false) => (
                ToastTone::Warning,
                "已启用本机远程访问（当前未检测到可用直连监听且未配置中继，请先配置连接方式）",
            ),
        };
        show_peers_toast(&cx.store, "peers-remote-access-toggle", tone, msg);
    }

    runtime.bump_local();
    next_enabled
}

/// Switches the active share channel; clicking the already-selected channel is a strict no-op (`P2-5`).
pub fn select_peer_share_channel(
    cx: &FeatureCtx,
    runtime: &Rc<SettingsExtraRuntime>,
    channel: PeerShareChannel,
) -> bool {
    let current =
        PeerShareChannel::from_key(&cx.store.preferences.get_untracked().peer_share_channel);
    if current == channel {
        return false;
    }
    cx.dispatch(UiIntent::UpdatePreferencePatch(
        UiPreferencePatch::PeerShareChannel(channel.key().to_owned()),
    ));
    let invalidated = invalidate_active_permissioned_invite(cx, runtime);
    if channel == PeerShareChannel::Tailscale {
        probe_tailnet_async(runtime);
    }
    if invalidated {
        show_peers_toast(
            &cx.store,
            "peers-channel-invalidated",
            ToastTone::Info,
            &format!(
                "已切换连接方式为「{}」，旧配对码已作废，请重新生成",
                channel.title()
            ),
        );
    }
    runtime.bump_local();
    true
}

/// Saves the normalized Relay URL via `DraftFieldGuard` and invalidates any active `sbpair2:` invite.
pub fn save_peer_relay_url(cx: &FeatureCtx, runtime: &Rc<SettingsExtraRuntime>) {
    let normalized = runtime
        .peers
        .borrow()
        .relay_url_guard
        .draft()
        .trim()
        .to_owned();
    let submitted = {
        let mut st = runtime.peers.borrow_mut();
        st.relay_url_guard.on_user_edit(normalized);
        st.relay_url_guard.begin_submit()
    };
    let payload = (!submitted.is_empty()).then_some(submitted);
    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::SetPeerRelayUrl { relay_url: payload },
    )));
    let _ = invalidate_active_permissioned_invite(cx, runtime);
    runtime.bump_local();
}

/// Saves or clears the custom public `host:port` address and invalidates any active `sbpair2:` invite.
pub fn save_custom_public_addr(cx: &FeatureCtx, runtime: &Rc<SettingsExtraRuntime>) -> bool {
    let raw = runtime.peers.borrow().custom_public_addr_draft.clone();
    if raw.trim().is_empty() {
        cx.dispatch(UiIntent::UpdatePreferencePatch(
            UiPreferencePatch::CustomPublicAddr(None),
        ));
        let invalidated = invalidate_active_permissioned_invite(cx, runtime);
        {
            let mut st = runtime.peers.borrow_mut();
            st.custom_public_addr_draft.clear();
            st.feedback = Some((
                false,
                if invalidated {
                    "已清空自定义公网地址，旧配对码已作废".to_owned()
                } else {
                    "已清空自定义公网地址".to_owned()
                },
            ));
        }
        runtime.bump_local();
        return true;
    }
    match validate_custom_public_addr(&raw) {
        Ok(valid) => {
            cx.dispatch(UiIntent::UpdatePreferencePatch(
                UiPreferencePatch::CustomPublicAddr(Some(valid.clone())),
            ));
            let invalidated = invalidate_active_permissioned_invite(cx, runtime);
            {
                let mut st = runtime.peers.borrow_mut();
                st.custom_public_addr_draft = valid;
                st.feedback = Some((
                    false,
                    if invalidated {
                        "已保存自定义公网地址，旧配对码已作废，请重新生成".to_owned()
                    } else {
                        "已保存自定义公网地址".to_owned()
                    },
                ));
            }
            runtime.bump_local();
            true
        }
        Err(err) => {
            runtime.peers.borrow_mut().feedback = Some((true, err));
            runtime.bump_local();
            false
        }
    }
}

/// Validates, normalizes, and submits the MCP Gateway listen port via `DraftFieldGuard` (`P2-4`).
pub fn save_mcp_bridge_port(cx: &FeatureCtx, runtime: &Rc<SettingsExtraRuntime>) -> bool {
    let raw = runtime.peers.borrow().mcp_port_guard.draft().clone();
    match validate_mcp_bridge_port(&raw) {
        Ok(port) => {
            let normalized = port.to_string();
            {
                let mut st = runtime.peers.borrow_mut();
                st.mcp_port_guard.on_user_edit(normalized);
                let _ = st.mcp_port_guard.begin_submit();
            }
            cx.dispatch(UiIntent::DispatchCore(Box::new(
                UiCommand::ConfigureMcpBridge {
                    enabled: None,
                    port: Some(port),
                    allow_user_turn_trigger: None,
                },
            )));
            runtime.bump_local();
            true
        }
        Err(err) => {
            runtime.peers.borrow_mut().feedback = Some((true, err));
            runtime.bump_local();
            false
        }
    }
}

/// Executes confirmed revocation of a paired peer and clears the inline confirmation gate.
pub fn confirm_revoke_peer(cx: &FeatureCtx, runtime: &Rc<SettingsExtraRuntime>, host_id: String) {
    {
        let mut st = runtime.peers.borrow_mut();
        if st.pending_revoke_peer_id.as_deref() == Some(host_id.as_str()) {
            st.pending_revoke_peer_id = None;
        }
    }
    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::SetPairedPeerRevoked {
            host_id,
            revoked: true,
        },
    )));
    runtime.bump_local();
}

/// Restores a previously revoked paired peer.
pub fn restore_revoked_peer(cx: &FeatureCtx, runtime: &Rc<SettingsExtraRuntime>, host_id: String) {
    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::SetPairedPeerRevoked {
            host_id,
            revoked: false,
        },
    )));
    runtime.bump_local();
}

/// Executes confirmed permanent removal of a paired peer and closes any inline editor for it.
pub fn confirm_unpair_peer(cx: &FeatureCtx, runtime: &Rc<SettingsExtraRuntime>, host_id: String) {
    {
        let mut st = runtime.peers.borrow_mut();
        if st.pending_unpair_peer_id.as_deref() == Some(host_id.as_str()) {
            st.pending_unpair_peer_id = None;
        }
        if st.editing_grant_peer_id.as_deref() == Some(host_id.as_str()) {
            st.editing_grant_peer_id = None;
            st.editing_grant_error = None;
        }
    }
    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::RemovePairedPeer { host_id },
    )));
    runtime.bump_local();
}

/// Saves the inline-edited permission grant via `UiCommand::UpdatePeerGrant`.
pub fn save_editing_peer_grant(cx: &FeatureCtx, runtime: &Rc<SettingsExtraRuntime>) -> bool {
    let (peer_id, expected_version, validation) = {
        let st = runtime.peers.borrow();
        let Some(ref pid) = st.editing_grant_peer_id else {
            return false;
        };
        let model = cx.store.model.borrow();
        (
            pid.clone(),
            st.editing_grant_expected_version,
            st.editing_grant_draft.validate_for_store(&model),
        )
    };
    match validation {
        Ok(draft) => {
            {
                let mut st = runtime.peers.borrow_mut();
                st.editing_grant_error = None;
                st.editing_grant_draft
                    .reset_read_file_bytes_for_next_pairing();
            }
            cx.dispatch(UiIntent::DispatchCore(Box::new(
                UiCommand::UpdatePeerGrant {
                    peer_id,
                    expected_version,
                    draft,
                },
            )));
            runtime.bump_local();
            true
        }
        Err(errs) => {
            runtime.peers.borrow_mut().editing_grant_error = Some(errs.join("；"));
            runtime.bump_local();
            false
        }
    }
}

/// Generates a permissioned `sbpair2:` pairing invite for the currently selected share channel.
pub fn generate_permissioned_pairing_code(
    cx: &FeatureCtx,
    runtime: &Rc<SettingsExtraRuntime>,
) -> bool {
    let prefs = cx.store.preferences.get_untracked();
    if !prefs.remote_access_enabled {
        runtime.peers.borrow_mut().feedback = Some((
            true,
            "本机远程访问已关闭，请先开启「设备访问」后再生成配对码".to_owned(),
        ));
        runtime.bump_local();
        return false;
    }
    let channel = PeerShareChannel::from_key(&prefs.peer_share_channel);
    let custom_addr = prefs.custom_public_addr.clone();

    let (validation, transport_res) = {
        let st = runtime.peers.borrow();
        let model = cx.store.model.borrow();
        let val = st.pairing_grant_draft.validate_for_store(&model);
        let tr = resolve_channel_pairing_transport(
            channel,
            model.peer_server_listen_addr.as_deref(),
            model.peer_relay_url.as_deref(),
            &st.tailnet_ips,
            custom_addr.as_deref(),
        );
        (val, tr)
    };

    let draft = match validation {
        Ok(d) => d,
        Err(errs) => {
            runtime.peers.borrow_mut().feedback = Some((true, errs.join("；")));
            runtime.bump_local();
            return false;
        }
    };
    let (endpoints_override, relay_url_override) = match transport_res {
        Ok(pair) => pair,
        Err(err) => {
            runtime.peers.borrow_mut().feedback = Some((true, err));
            runtime.bump_local();
            return false;
        }
    };

    {
        let mut st = runtime.peers.borrow_mut();
        st.feedback = None;
        st.permissioned_invite_invalidated = false;
        st.invalidated_invite_id = None;
        st.qr_revealed = false;
        st.pairing_grant_draft
            .reset_read_file_bytes_for_next_pairing();
    }
    cx.dispatch(UiIntent::DispatchCore(Box::new(
        UiCommand::GeneratePermissionedPairingCode {
            draft,
            ttl_ms: None,
            endpoints_override,
            relay_url_override,
        },
    )));
    runtime.bump_local();
    true
}

fn show_peers_toast(store: &UiStore, dedup_key: &str, tone: ToastTone, toast_msg: &str) {
    let id = store.toast.borrow_mut().show_deduped(
        dedup_key,
        tone,
        toast_msg.to_owned(),
        TOAST_DEFAULT_DURATION,
        Instant::now(),
    );
    store.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
    let next = store.signals.toast_rev.get_untracked().saturating_add(1);
    store.signals.toast_rev.set(next);
}

fn copy_text_with_feedback(store: &UiStore, dedup_key: &str, content: &str, toast_msg: &str) {
    if try_os().is_some() {
        let _ = set_clipboard_text(content.to_owned());
    }
    show_peers_toast(store, dedup_key, ToastTone::Info, toast_msg);
}

fn probe_tailnet_async(runtime: &Rc<SettingsExtraRuntime>) {
    {
        let mut st = runtime.peers.borrow_mut();
        if st.tailnet_probing {
            return;
        }
        st.tailnet_probing = true;
    }
    runtime.bump_local();

    if try_os().is_none() {
        let mut st = runtime.peers.borrow_mut();
        st.tailnet_probing = false;
        st.tailnet_probed_once = true;
        drop(st);
        runtime.bump_local();
        return;
    }

    let (tx, rx) = flume::bounded::<Vec<String>>(1);
    std::thread::spawn(move || {
        let ips = discover_tailnet_ips()
            .into_iter()
            .map(|ip| ip.to_string())
            .collect();
        let _ = tx.send(ips);
    });
    let rt = Rc::clone(runtime);
    spawn(async move {
        if let Ok(ips) = rx.recv_async().await {
            let mut st = rt.peers.borrow_mut();
            st.tailnet_ips = ips;
            st.tailnet_probing = false;
            st.tailnet_probed_once = true;
        } else {
            let mut st = rt.peers.borrow_mut();
            st.tailnet_probing = false;
            st.tailnet_probed_once = true;
        }
        rt.bump_local();
    });
}

/// Renders the `SettingsSection::Peers` page (`>= 15px` UI text, `>= 13px` mono fingerprints/keys/URLs).
pub fn render_peers_page(
    cx: &FeatureCtx,
    runtime: &Rc<SettingsExtraRuntime>,
    theme: &NshTheme,
) -> AnyElement {
    let _ = cx.store.signals.peers_rev.get();
    let _ = cx.store.signals.settings_rev.get();
    let _ = cx.store.signals.transient_rev.get();
    let prefs = cx.store.preferences.get();

    let (peer_count, mcp_sub_count) = {
        let model = cx.store.model.borrow();
        (
            model.paired_peers.len(),
            model.mcp_bridge.subscriptions.len(),
        )
    };
    let (active_tab, feedback) = {
        let st = runtime.peers.borrow();
        (st.active_tab, st.feedback.clone())
    };

    let ui_font = px(theme.typo.ui_sm_size.max(15.));
    let title_font = px(theme.typo.ui_size.max(15.));
    let mono_font = px(theme.typo.code_size.max(13.));
    let hover_bg = theme.hover;

    let mut tab_bar = view()
        .test_id("settings-peers-tabs")
        .p(px(4.))
        .rounded(theme.r_control)
        .bg(theme.inset)
        .border_1()
        .border_color(theme.line)
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(4.));

    for (tab, test_id, count_opt) in [
        (PeersSettingsTab::Share, "settings-peers-tab-share", None),
        (
            PeersSettingsTab::Remote,
            "settings-peers-tab-remote",
            (peer_count > 0).then_some(peer_count),
        ),
        (
            PeersSettingsTab::McpGateway,
            "settings-peers-tab-mcp-gateway",
            (mcp_sub_count > 0).then_some(mcp_sub_count),
        ),
    ] {
        let selected = active_tab == tab;
        let rt_tab = Rc::clone(runtime);
        let label = match count_opt {
            Some(n) => format!("{} ({n})", tab.label()),
            None => tab.label().to_owned(),
        };
        tab_bar = tab_bar.child(with_neutral_focus(
            view()
                .test_id(test_id)
                .h(px(34.))
                .px(px(14.))
                .rounded(theme.r_chip)
                .cursor_pointer()
                .bg(if selected { theme.raised } else { theme.inset })
                .border_1()
                .border_color(if selected {
                    theme.line_strong
                } else {
                    Hsla::transparent_black()
                })
                .when(!selected, |el| el.hover(move |s| s.bg(hover_bg)))
                .flex()
                .items_center()
                .on_press(move || {
                    {
                        let mut st = rt_tab.peers.borrow_mut();
                        if st.active_tab == PeersSettingsTab::McpGateway
                            && tab != PeersSettingsTab::McpGateway
                        {
                            st.mcp_token_revealed = false;
                            st.pending_rotate_mcp_token = false;
                        }
                        st.active_tab = tab;
                    }
                    rt_tab.bump_local();
                })
                .child(
                    text(SharedString::from(label))
                        .text_size(ui_font)
                        .font_weight(if selected {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if selected {
                            theme.text
                        } else {
                            theme.text_muted
                        }),
                ),
            theme,
        ));
    }

    let body = match active_tab {
        PeersSettingsTab::Share => render_share_tab(
            cx,
            runtime,
            theme,
            prefs.remote_access_enabled,
            PeerShareChannel::from_key(&prefs.peer_share_channel),
            prefs.custom_public_addr.as_deref(),
            ui_font,
            title_font,
            mono_font,
        ),
        PeersSettingsTab::Remote => {
            render_remote_tab(cx, runtime, theme, ui_font, title_font, mono_font)
        }
        PeersSettingsTab::McpGateway => {
            render_mcp_gateway_tab(cx, runtime, theme, ui_font, title_font, mono_font)
        }
    };

    let mut page = view()
        .w_full()
        .p(px(20.))
        .flex()
        .flex_col()
        .gap(px(16.))
        .child(tab_bar);

    if let Some((is_err, msg)) = feedback {
        let sig = theme.signal(if is_err {
            SignalPriority::Error
        } else {
            SignalPriority::Success
        });
        page = page.child(
            view()
                .test_id("settings-peers-feedback")
                .px(px(12.))
                .py(px(8.))
                .rounded(theme.r_control)
                .bg(sig.bg)
                .border_1()
                .border_color(sig.border)
                .child(
                    text(SharedString::from(msg))
                        .text_size(ui_font)
                        .text_color(sig.ink),
                ),
        );
    }

    page = page.child(body);

    scroll()
        .test_id("settings-page-peers")
        .flex_1()
        .w_full()
        .child(page)
        .into_element()
}

// =========================================================================
// TAB 1 · 共享本机
// =========================================================================

#[allow(clippy::too_many_arguments)]
fn render_share_tab(
    cx: &FeatureCtx,
    runtime: &Rc<SettingsExtraRuntime>,
    theme: &NshTheme,
    enabled: bool,
    channel: PeerShareChannel,
    saved_custom_addr: Option<&str>,
    ui_font: Points,
    title_font: Points,
    mono_font: Points,
) -> AnyElement {
    let access_sig = theme.signal(if enabled {
        SignalPriority::Success
    } else {
        SignalPriority::Idle
    });
    let cx_toggle = cx.clone();
    let rt_toggle = Rc::clone(runtime);

    let mut main_card = view()
        .test_id("settings-peers-share-card")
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
            view()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_start()
                .justify_between()
                .gap(px(12.))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(220.))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            text("连接这台电脑")
                                .text_size(px(17.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text),
                        )
                        .child(
                            text(
                                "手机或其他电脑扫码 / 粘贴配对码，即可通过端到端 mTLS 访问本机会话",
                            )
                            .text_size(ui_font)
                            .text_color(theme.text_muted),
                        ),
                )
                .child(with_neutral_focus(
                    view()
                        .test_id("settings-peers-access-switch")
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
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .flex_shrink_0()
                        .on_press(move || {
                            let _ = toggle_remote_access_enabled(&cx_toggle, &rt_toggle);
                        })
                        .child(view().w(px(8.)).h(px(8.)).rounded_full().bg(if enabled {
                            access_sig.dot
                        } else {
                            theme.text_faint
                        }))
                        .child(
                            text(if enabled {
                                "设备访问已启用"
                            } else {
                                "未启用"
                            })
                            .text_size(ui_font)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if enabled {
                                access_sig.ink
                            } else {
                                theme.text_muted
                            }),
                        ),
                    theme,
                )),
        );

    if !enabled {
        main_card = main_card.child(
            view()
                .px(px(12.))
                .py(px(10.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line_strong)
                .child(
                    text("本机远程访问已关闭：不再签发配对码，已配对设备也无法连接。既有配置会被保留，点击右上角即可随时重新开启。")
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                ),
        );
    } else {
        main_card = main_card
            .child(render_channel_selector_grid(
                cx,
                runtime,
                theme,
                channel,
                saved_custom_addr,
                ui_font,
                mono_font,
            ))
            .child(render_selected_channel_detail(
                cx, runtime, theme, channel, ui_font, mono_font,
            ))
            .child(
                view()
                    .w_full()
                    .pt(px(14.))
                    .border_t_1()
                    .border_color(theme.line)
                    .child(render_pairing_qr_core(
                        cx,
                        runtime,
                        theme,
                        channel,
                        saved_custom_addr,
                        ui_font,
                        title_font,
                        mono_font,
                    )),
            );
    }

    view()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(14.))
        .child(main_card)
        .child(render_progressive_scope_card(
            cx, runtime, theme, ui_font, title_font, mono_font,
        ))
        .child(render_advanced_identity_card(
            cx, runtime, theme, ui_font, mono_font,
        ))
        .into_element()
}

fn render_channel_selector_grid(
    cx: &FeatureCtx,
    runtime: &Rc<SettingsExtraRuntime>,
    theme: &NshTheme,
    selected: PeerShareChannel,
    saved_custom_addr: Option<&str>,
    ui_font: Points,
    mono_font: Points,
) -> AnyElement {
    let (relay_url, relay_connected, relay_msg, listen_addr) = {
        let model = cx.store.model.borrow();
        (
            model.peer_relay_url.clone(),
            model.peer_relay_connected,
            model.peer_relay_status_message.clone(),
            model.peer_server_listen_addr.clone(),
        )
    };
    let (tailnet_ips, probing, probed) = {
        let st = runtime.peers.borrow();
        (
            st.tailnet_ips.clone(),
            st.tailnet_probing,
            st.tailnet_probed_once,
        )
    };
    let mono_stack = theme.fonts.mono_stack.clone();
    let hover_bg = theme.hover;

    let relay_status = if relay_connected {
        (SignalPriority::Success, "已连接".to_owned())
    } else if relay_url.as_deref().is_some_and(|u| !u.trim().is_empty()) {
        let msg = relay_msg.unwrap_or_else(|| "连接中…".to_owned());
        let prio = if msg.contains("连接中") {
            SignalPriority::Pending
        } else {
            SignalPriority::Error
        };
        (prio, msg)
    } else {
        (SignalPriority::Idle, "未配置".to_owned())
    };
    let lan_status = (
        SignalPriority::Idle,
        listen_addr
            .map(|a| format!("监听 {a}"))
            .unwrap_or_else(|| "按需直连".to_owned()),
    );
    let ts_status = if probing {
        (SignalPriority::Pending, "检测中…".to_owned())
    } else if let Some(first_ip) = tailnet_ips.first() {
        (SignalPriority::Success, format!("就绪 · {first_ip}"))
    } else if probed {
        (SignalPriority::Idle, "未检测到 Tailnet".to_owned())
    } else {
        (SignalPriority::Idle, "尚未检测".to_owned())
    };
    let custom_status = match saved_custom_addr {
        Some(addr) if !addr.trim().is_empty() => (SignalPriority::Success, addr.to_owned()),
        _ => (SignalPriority::Idle, "未填写地址".to_owned()),
    };

    let mut cards = view().w_full().flex().flex_row().flex_wrap().gap(px(10.));

    for (ch, test_id, (prio, status_text)) in [
        (
            PeerShareChannel::SelfHostedRelay,
            "settings-channel-relay",
            relay_status,
        ),
        (PeerShareChannel::Lan, "settings-channel-lan", lan_status),
        (
            PeerShareChannel::Tailscale,
            "settings-channel-tailscale",
            ts_status,
        ),
        (
            PeerShareChannel::CustomAddress,
            "settings-channel-custom",
            custom_status,
        ),
    ] {
        let is_sel = selected == ch;
        let sig = theme.signal(prio);
        let cx_ch = cx.clone();
        let rt_ch = Rc::clone(runtime);

        cards = cards.child(with_neutral_focus(
            view()
                .test_id(test_id)
                .flex_1()
                .min_w(px(240.))
                .p(px(12.))
                .rounded(theme.r_control)
                .cursor_pointer()
                .bg(if is_sel { theme.active } else { theme.inset })
                .border_1()
                .border_color(if is_sel { theme.brand } else { theme.line })
                .hover(move |s| s.bg(hover_bg))
                .flex()
                .flex_col()
                .gap(px(6.))
                .on_press(move || {
                    let _ = select_peer_share_channel(&cx_ch, &rt_ch, ch);
                })
                .child(
                    view()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            text(ch.title())
                                .text_size(ui_font)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text),
                        )
                        .child(
                            text(if is_sel { "● 已选" } else { "○" })
                                .text_size(ui_font)
                                .text_color(if is_sel {
                                    theme.brand
                                } else {
                                    theme.text_faint
                                }),
                        ),
                )
                .child(
                    text(ch.subtitle())
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                )
                .child(
                    view()
                        .px(px(8.))
                        .h(px(26.))
                        .rounded_full()
                        .bg(sig.bg)
                        .border_1()
                        .border_color(sig.border)
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .child(view().w(px(6.)).h(px(6.)).rounded_full().bg(sig.dot))
                        .child(
                            text(SharedString::from(status_text))
                                .font_family(mono_stack.clone())
                                .text_size(mono_font)
                                .text_color(sig.ink)
                                .truncate(),
                        ),
                ),
            theme,
        ));
    }

    view()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            text("连接方式（点击卡片切换，立即生效）")
                .text_size(ui_font)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text),
        )
        .child(cards)
        .into_element()
}

fn render_selected_channel_detail(
    cx: &FeatureCtx,
    runtime: &Rc<SettingsExtraRuntime>,
    theme: &NshTheme,
    channel: PeerShareChannel,
    ui_font: Points,
    mono_font: Points,
) -> AnyElement {
    let mono_stack = theme.fonts.mono_stack.clone();
    let hover_bg = theme.hover;

    match channel {
        PeerShareChannel::SelfHostedRelay => {
            let (relay_url, relay_connected) = {
                let model = cx.store.model.borrow();
                (
                    model.peer_relay_url.clone().unwrap_or_default(),
                    model.peer_relay_connected,
                )
            };
            let (relay_draft, relay_dirty, relay_saving, cfg_open) = {
                let st = runtime.peers.borrow();
                (
                    st.relay_url_guard.draft().clone(),
                    st.relay_url_guard.is_dirty(),
                    st.relay_url_guard.has_pending_submit(),
                    st.relay_config_expanded,
                )
            };
            let store_copy = Rc::clone(&cx.store);
            let rt_toggle = Rc::clone(runtime);
            let rt_edit = Rc::clone(runtime);
            let cx_save = cx.clone();
            let rt_save = Rc::clone(runtime);
            let cx_sub = cx.clone();
            let rt_sub = Rc::clone(runtime);

            let mut panel = view()
                .w_full()
                .p(px(12.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(
                    view()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            text(SharedString::from(if relay_url.trim().is_empty() {
                                "中继地址：尚未配置".to_owned()
                            } else if relay_connected {
                                format!("中继地址：{relay_url}（已连接）")
                            } else {
                                format!("中继地址：{relay_url}")
                            }))
                            .font_family(mono_stack.clone())
                            .text_size(mono_font)
                            .text_color(theme.text)
                            .truncate(),
                        )
                        .child(
                            view()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.))
                                .child(with_neutral_focus(
                                    view()
                                        .test_id("settings-btn-copy-ai-relay-prompt")
                                        .h(px(32.))
                                        .px(px(10.))
                                        .rounded(theme.r_control)
                                        .bg(theme.panel)
                                        .border_1()
                                        .border_color(theme.brand)
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(hover_bg))
                                        .flex()
                                        .items_center()
                                        .on_press(move || {
                                            copy_text_with_feedback(
                                                &store_copy,
                                                "copy-ai-relay-prompt",
                                                SELF_HOSTED_RELAY_AI_PROMPT,
                                                "已复制 AI 部署 sb-relay Prompt",
                                            );
                                        })
                                        .child(
                                            text("复制 AI 部署中转 Prompt")
                                                .text_size(ui_font)
                                                .text_color(theme.text),
                                        ),
                                    theme,
                                ))
                                .child(with_neutral_focus(
                                    view()
                                        .test_id("settings-btn-toggle-relay-cfg")
                                        .h(px(32.))
                                        .px(px(10.))
                                        .rounded(theme.r_control)
                                        .bg(theme.panel)
                                        .border_1()
                                        .border_color(theme.line_strong)
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(hover_bg))
                                        .flex()
                                        .items_center()
                                        .on_press(move || {
                                            {
                                                let mut st = rt_toggle.peers.borrow_mut();
                                                st.relay_config_expanded =
                                                    !st.relay_config_expanded;
                                            }
                                            rt_toggle.bump_local();
                                        })
                                        .child(
                                            text(if cfg_open { "收起配置" } else { "配置" })
                                                .text_size(ui_font)
                                                .text_color(theme.text),
                                        ),
                                    theme,
                                )),
                        ),
                );

            if cfg_open {
                panel = panel.child(
                    view()
                        .w_full()
                        .pt(px(8.))
                        .border_t_1()
                        .border_color(theme.line)
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            input()
                                .test_id("settings-relay-url-input")
                                .flex_1()
                                .h(px(36.))
                                .px(px(10.))
                                .rounded(theme.r_control)
                                .bg(theme.panel)
                                .border_1()
                                .border_color(theme.line_strong)
                                .text_size(ui_font)
                                .text_color(theme.text)
                                .placeholder("wss://relay.example.com（出站 443，留空关闭）")
                                .placeholder_color(theme.text_faint)
                                .value(relay_draft)
                                .on_change(move |next: &str| {
                                    rt_edit
                                        .peers
                                        .borrow_mut()
                                        .relay_url_guard
                                        .on_user_edit(next.to_owned());
                                    rt_edit.bump_local();
                                })
                                .on_submit(move |_: &str| {
                                    save_peer_relay_url(&cx_sub, &rt_sub);
                                }),
                        )
                        .child(with_neutral_focus(
                            view()
                                .test_id("settings-save-relay-url")
                                .h(px(36.))
                                .px(px(14.))
                                .rounded(theme.r_control)
                                .bg(theme.ink)
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .on_press(move || {
                                    save_peer_relay_url(&cx_save, &rt_save);
                                })
                                .child(
                                    text(if relay_saving {
                                        "保存中…"
                                    } else if relay_dirty {
                                        "保存*"
                                    } else {
                                        "保存"
                                    })
                                    .text_size(ui_font)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.ink_fg),
                                ),
                            theme,
                        )),
                );
            }
            panel.into_element()
        }
        PeerShareChannel::Lan => {
            let listen = cx
                .store
                .model
                .borrow()
                .peer_server_listen_addr
                .clone()
                .unwrap_or_else(|| "按需监听（局域网 mTLS）".to_owned());
            let listen_copy = listen.clone();
            let store_copy = Rc::clone(&cx.store);
            view()
                .w_full()
                .p(px(12.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    text(SharedString::from(format!("局域网监听：{listen}")))
                        .font_family(mono_stack)
                        .text_size(mono_font)
                        .text_color(theme.text)
                        .truncate(),
                )
                .child(with_neutral_focus(
                    view()
                        .test_id("settings-btn-copy-lan-addr")
                        .h(px(32.))
                        .px(px(10.))
                        .rounded(theme.r_control)
                        .bg(theme.panel)
                        .border_1()
                        .border_color(theme.line_strong)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .flex()
                        .items_center()
                        .on_press(move || {
                            copy_text_with_feedback(
                                &store_copy,
                                "copy-lan-addr",
                                &listen_copy,
                                "已复制局域网监听地址",
                            );
                        })
                        .child(text("复制").text_size(ui_font).text_color(theme.text)),
                    theme,
                ))
                .into_element()
        }
        PeerShareChannel::Tailscale => {
            let (ips, probing, probed) = {
                let st = runtime.peers.borrow();
                (
                    st.tailnet_ips.clone(),
                    st.tailnet_probing,
                    st.tailnet_probed_once,
                )
            };
            let desc = if probing {
                "正在检测本机 Tailnet 接口…".to_owned()
            } else if !ips.is_empty() {
                format!("Tailnet IP：{}", ips.join(", "))
            } else if probed {
                "未检测到活跃 Tailscale 接口（请确认本机已登录 Tailscale）".to_owned()
            } else {
                "点击右侧按钮检测本机 Tailnet IP".to_owned()
            };
            let rt_probe = Rc::clone(runtime);
            view()
                .w_full()
                .p(px(12.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    text(SharedString::from(desc))
                        .font_family(mono_stack)
                        .text_size(mono_font)
                        .text_color(theme.text)
                        .truncate(),
                )
                .child(with_neutral_focus(
                    view()
                        .test_id("settings-btn-refresh-tailnet")
                        .h(px(32.))
                        .px(px(10.))
                        .rounded(theme.r_control)
                        .bg(theme.panel)
                        .border_1()
                        .border_color(theme.line_strong)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .flex()
                        .items_center()
                        .on_press(move || {
                            probe_tailnet_async(&rt_probe);
                        })
                        .child(text("刷新检测").text_size(ui_font).text_color(theme.text)),
                    theme,
                ))
                .into_element()
        }
        PeerShareChannel::CustomAddress => {
            let draft = runtime.peers.borrow().custom_public_addr_draft.clone();
            let rt_edit = Rc::clone(runtime);
            let cx_save = cx.clone();
            let rt_save = Rc::clone(runtime);
            let cx_sub = cx.clone();
            let rt_sub = Rc::clone(runtime);

            view()
                .w_full()
                .p(px(12.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(
                    input()
                        .test_id("settings-custom-addr-input")
                        .flex_1()
                        .h(px(36.))
                        .px(px(10.))
                        .rounded(theme.r_control)
                        .bg(theme.panel)
                        .border_1()
                        .border_color(theme.line_strong)
                        .text_size(ui_font)
                        .text_color(theme.text)
                        .placeholder("主机:端口，例如 my.host.com:47821 或 [::1]:47821")
                        .placeholder_color(theme.text_faint)
                        .value(draft)
                        .on_change(move |next: &str| {
                            rt_edit.peers.borrow_mut().custom_public_addr_draft = next.to_owned();
                            rt_edit.bump_local();
                        })
                        .on_submit(move |_: &str| {
                            let _ = save_custom_public_addr(&cx_sub, &rt_sub);
                        }),
                )
                .child(with_neutral_focus(
                    view()
                        .test_id("settings-btn-save-custom-addr")
                        .h(px(36.))
                        .px(px(14.))
                        .rounded(theme.r_control)
                        .bg(theme.ink)
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .on_press(move || {
                            let _ = save_custom_public_addr(&cx_save, &rt_save);
                        })
                        .child(
                            text("保存地址")
                                .text_size(ui_font)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.ink_fg),
                        ),
                    theme,
                ))
                .into_element()
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_pairing_qr_core(
    cx: &FeatureCtx,
    runtime: &Rc<SettingsExtraRuntime>,
    theme: &NshTheme,
    channel: PeerShareChannel,
    saved_custom_addr: Option<&str>,
    ui_font: Points,
    title_font: Points,
    mono_font: Points,
) -> AnyElement {
    let active_invite = {
        let st = runtime.peers.borrow();
        active_permissioned_invite(&cx.store, &st)
    };
    let (validation, scope_dirty, qr_revealed, draft_summary) = {
        let st = runtime.peers.borrow();
        let model = cx.store.model.borrow();
        (
            st.pairing_grant_draft.validate_for_store(&model),
            st.permissioned_invite_invalidated,
            st.qr_revealed,
            st.pairing_grant_draft.summary_line(),
        )
    };
    let can_generate = validation.is_ok();
    let missing_hint = validation.err().map(|errs| errs.join("；"));
    let now_ms = unix_epoch_ms();
    let mono_stack = theme.fonts.mono_stack.clone();
    let hover_bg = theme.hover;

    let channel_hint = {
        let model = cx.store.model.borrow();
        match channel {
            PeerShareChannel::SelfHostedRelay => match model.peer_relay_url.as_deref() {
                Some(u) if !u.trim().is_empty() => format!("当前通道：自建加密中转 · {u}"),
                _ => "当前通道：自建加密中转（未配置中继地址）".to_owned(),
            },
            PeerShareChannel::Lan => format!(
                "当前通道：同一 Wi-Fi · {}",
                model
                    .peer_server_listen_addr
                    .as_deref()
                    .unwrap_or("局域网按需监听")
            ),
            PeerShareChannel::Tailscale => runtime
                .peers
                .borrow()
                .tailnet_ips
                .first()
                .map(|ip| format!("当前通道：Tailscale · {ip}"))
                .unwrap_or_else(|| "当前通道：Tailscale（待检测 Tailnet IP）".to_owned()),
            PeerShareChannel::CustomAddress => match saved_custom_addr {
                Some(addr) if !addr.trim().is_empty() => {
                    format!("当前通道：自定义公网地址 · {addr}")
                }
                _ => "当前通道：自定义公网地址（尚未填写）".to_owned(),
            },
        }
    };

    let cx_gen = cx.clone();
    let rt_gen = Rc::clone(runtime);

    match active_invite {
        Some(invite) => {
            let (countdown, expired) = format_pairing_countdown(invite.expires_at_ms, now_ms);
            let preview = truncate_code_preview(&invite.code);
            let summary_text = format_permissioned_invite_summary_from_code(&invite.code);
            let qr_card =
                render_privacy_qr_card(runtime, theme, &invite.code, qr_revealed, expired, ui_font);
            let store_copy = Rc::clone(&cx.store);
            let full_code = invite.code.clone();
            let cx_cancel = cx.clone();
            let cancel_id = invite.invite_id.clone();

            view()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_start()
                .gap(px(20.))
                .child(
                    view()
                        .w(px(236.))
                        .flex_shrink_0()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(qr_card)
                        .child(
                            view()
                                .w_full()
                                .flex()
                                .flex_row()
                                .justify_between()
                                .child(
                                    text("有效期")
                                        .text_size(ui_font)
                                        .text_color(theme.text_faint),
                                )
                                .child(
                                    text(SharedString::from(countdown))
                                        .text_size(ui_font)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(if expired {
                                            theme.signal_error_ink
                                        } else {
                                            theme.text
                                        }),
                                ),
                        ),
                )
                .child(
                    view()
                        .flex_1()
                        .min_w(px(260.))
                        .flex()
                        .flex_col()
                        .gap(px(10.))
                        .child(
                            text(SharedString::from(channel_hint))
                                .font_family(mono_stack.clone())
                                .text_size(mono_font)
                                .text_color(theme.text_muted)
                                .truncate(),
                        )
                        .child(
                            view()
                                .p(px(10.))
                                .rounded(theme.r_control)
                                .bg(theme.inset)
                                .border_1()
                                .border_color(theme.line_strong)
                                .child(
                                    text(SharedString::from(preview))
                                        .font_family(mono_stack)
                                        .text_size(mono_font)
                                        .text_color(theme.text)
                                        .truncate(),
                                ),
                        )
                        .child(
                            text(SharedString::from(format!("授权摘要：{summary_text}")))
                                .text_size(ui_font)
                                .text_color(theme.text_muted),
                        )
                        .when(scope_dirty, |col| {
                            let warn_sig = theme.signal(SignalPriority::Pending);
                            col.child(
                                view()
                                    .px(px(10.))
                                    .py(px(6.))
                                    .rounded(theme.r_control)
                                    .bg(warn_sig.bg)
                                    .border_1()
                                    .border_color(warn_sig.border)
                                    .child(
                                        text("范围或通道已变更，重新生成配对码后生效")
                                            .text_size(ui_font)
                                            .text_color(warn_sig.ink),
                                    ),
                            )
                        })
                        .child(
                            view()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .gap(px(8.))
                                .child(with_neutral_focus(
                                    view()
                                        .test_id("settings-btn-copy-v2-pairing-code")
                                        .h(px(36.))
                                        .px(px(14.))
                                        .rounded(theme.r_control)
                                        .bg(theme.ink)
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .on_press(move || {
                                            copy_text_with_feedback(
                                                &store_copy,
                                                "copy-v2-code",
                                                &full_code,
                                                "已复制 sbpair2 配对码",
                                            );
                                        })
                                        .child(
                                            text("复制配对码")
                                                .text_size(ui_font)
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme.ink_fg),
                                        ),
                                    theme,
                                ))
                                .child(with_neutral_focus(
                                    view()
                                        .test_id("settings-btn-generate-permissioned-code")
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
                                        .when(can_generate, |b| {
                                            b.cursor_pointer()
                                                .hover(move |s| s.bg(hover_bg))
                                                .on_press(move || {
                                                    let _ = generate_permissioned_pairing_code(
                                                        &cx_gen, &rt_gen,
                                                    );
                                                })
                                        })
                                        .flex()
                                        .items_center()
                                        .child(text("重新生成").text_size(ui_font).text_color(
                                            if can_generate {
                                                theme.text
                                            } else {
                                                theme.text_ghost
                                            },
                                        )),
                                    theme,
                                ))
                                .child(with_neutral_focus(
                                    view()
                                        .test_id("settings-btn-cancel-v2-invite")
                                        .h(px(36.))
                                        .px(px(12.))
                                        .rounded(theme.r_control)
                                        .bg(theme.panel)
                                        .border_1()
                                        .border_color(theme.signal_error.opacity(0.45))
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .on_press(move || {
                                            cx_cancel.dispatch(UiIntent::DispatchCore(Box::new(
                                                UiCommand::CancelPeerInvite {
                                                    invite_id: cancel_id.clone(),
                                                },
                                            )));
                                        })
                                        .child(
                                            text("取消邀请")
                                                .text_size(ui_font)
                                                .text_color(theme.signal_error_ink),
                                        ),
                                    theme,
                                )),
                        ),
                )
                .into_element()
        }
        None => {
            let cx_ws = cx.clone();
            view()
                .w_full()
                .p(px(14.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(260.))
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(
                            text("生成一次性配对二维码")
                                .text_size(title_font)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text),
                        )
                        .child(
                            text(SharedString::from(format!(
                                "{channel_hint} · {draft_summary}"
                            )))
                            .text_size(ui_font)
                            .text_color(theme.text_muted),
                        )
                        .when(scope_dirty, |col| {
                            let warn_sig = theme.signal(SignalPriority::Pending);
                            col.child(
                                view()
                                    .px(px(10.))
                                    .py(px(6.))
                                    .rounded(theme.r_control)
                                    .bg(warn_sig.bg)
                                    .border_1()
                                    .border_color(warn_sig.border)
                                    .child(
                                        text("范围或通道已变更，旧配对码已作废，请重新生成")
                                            .text_size(ui_font)
                                            .text_color(warn_sig.ink),
                                    ),
                            )
                        })
                        .when_some(missing_hint, |col, hint| {
                            let pend = theme.signal(SignalPriority::Pending);
                            col.child(
                                view()
                                    .p(px(8.))
                                    .rounded(theme.r_control)
                                    .bg(pend.bg)
                                    .border_1()
                                    .border_color(pend.border)
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.))
                                    .child(
                                        text(SharedString::from(hint))
                                            .text_size(ui_font)
                                            .text_color(pend.ink),
                                    )
                                    .child(with_neutral_focus(
                                        view()
                                            .test_id("settings-empty-goto-workspaces")
                                            .h(px(30.))
                                            .px(px(10.))
                                            .rounded(theme.r_chip)
                                            .bg(theme.ink)
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .on_press(move || {
                                                cx_ws.dispatch(UiIntent::OpenSettings(
                                                    SettingsSection::Workspaces,
                                                ));
                                            })
                                            .child(
                                                text("前往工作区 →")
                                                    .text_size(ui_font)
                                                    .text_color(theme.ink_fg),
                                            ),
                                        theme,
                                    )),
                            )
                        }),
                )
                .child(with_neutral_focus(
                    view()
                        .test_id("settings-btn-generate-permissioned-code")
                        .h(px(38.))
                        .px(px(16.))
                        .rounded(theme.r_control)
                        .bg(if can_generate { theme.ink } else { theme.panel })
                        .border_1()
                        .border_color(if can_generate { theme.ink } else { theme.line })
                        .when(can_generate, |btn| {
                            btn.cursor_pointer().on_press(move || {
                                let _ = generate_permissioned_pairing_code(&cx_gen, &rt_gen);
                            })
                        })
                        .flex()
                        .items_center()
                        .child(
                            text("生成配对码")
                                .text_size(ui_font)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if can_generate {
                                    theme.ink_fg
                                } else {
                                    theme.text_ghost
                                }),
                        ),
                    theme,
                ))
                .into_element()
        }
    }
}

fn render_privacy_qr_card(
    runtime: &Rc<SettingsExtraRuntime>,
    theme: &NshTheme,
    code: &str,
    revealed: bool,
    expired: bool,
    ui_font: Points,
) -> AnyElement {
    if expired {
        return view()
            .test_id("settings-qr-card-expired")
            .w(px(236.))
            .h(px(236.))
            .p(px(16.))
            .rounded(px(14.))
            .bg(Hsla::from(rgb(0xFFFFFF)))
            .border_1()
            .border_color(theme.signal_error)
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .child(
                text("配对码已过期")
                    .text_size(ui_font)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(Hsla::from(rgb(0x90342E))),
            )
            .child(
                text("为安全起见请重新生成")
                    .text_size(ui_font)
                    .text_color(Hsla::from(rgb(0x4C5059))),
            )
            .into_element();
    }

    let rt_toggle = Rc::clone(runtime);
    if !revealed {
        return view()
            .test_id("settings-qr-card-masked")
            .w(px(236.))
            .h(px(236.))
            .p(px(16.))
            .rounded(px(14.))
            .bg(Hsla::from(rgb(0xFFFFFF)))
            .border_1()
            .border_color(theme.line_strong)
            .cursor_pointer()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .on_press(move || {
                {
                    let mut st = rt_toggle.peers.borrow_mut();
                    st.qr_revealed = !st.qr_revealed;
                }
                rt_toggle.bump_local();
            })
            .child(
                text("点击查看二维码")
                    .text_size(ui_font)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(Hsla::from(rgb(0x2A2C30))),
            )
            .child(
                text("包含访问令牌，请勿泄露")
                    .text_size(ui_font)
                    .text_color(Hsla::from(rgb(0x4C5059))),
            )
            .into_element();
    }

    match QrCode::encode(code.as_bytes()) {
        Ok(qr) => {
            let painter = build_qr_canvas_painter(&qr, 236.0, 236.0);
            view()
                .test_id("settings-qr-card-revealed")
                .relative()
                .w(px(236.))
                .h(px(236.))
                .rounded(px(14.))
                .overflow_hidden()
                .bg(Hsla::from(rgb(0xFFFFFF)))
                .border_1()
                .border_color(theme.line_strong)
                .cursor_pointer()
                .on_press(move || {
                    {
                        let mut st = rt_toggle.peers.borrow_mut();
                        st.qr_revealed = false;
                    }
                    rt_toggle.bump_local();
                })
                .child(canvas(painter).w(px(236.)).h(px(236.)))
                .into_element()
        }
        Err(err) => view()
            .test_id("settings-qr-card-error")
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
            .child(
                text(SharedString::from(format!(
                    "配对码过长无法生成二维码：{err}"
                )))
                .text_size(ui_font)
                .text_color(theme.text_muted),
            )
            .into_element(),
    }
}

fn render_progressive_scope_card(
    cx: &FeatureCtx,
    runtime: &Rc<SettingsExtraRuntime>,
    theme: &NshTheme,
    ui_font: Points,
    title_font: Points,
    mono_font: Points,
) -> AnyElement {
    let draft = runtime.peers.borrow().pairing_grant_draft.clone();
    let cx_toggle = cx.clone();
    let rt_toggle = Rc::clone(runtime);

    let mut card = view()
        .test_id("settings-peers-scope-card")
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
            view()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(220.))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            text("访问权限与模型")
                                .text_size(title_font)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text),
                        )
                        .child(
                            text(SharedString::from(draft.summary_line()))
                                .text_size(ui_font)
                                .text_color(theme.text_muted),
                        ),
                )
                .child(with_neutral_focus(
                    view()
                        .test_id("settings-toggle-restrict-scope")
                        .h(px(34.))
                        .px(px(12.))
                        .rounded(theme.r_control)
                        .bg(if draft.restricted {
                            theme.accent_soft
                        } else {
                            theme.inset
                        })
                        .border_1()
                        .border_color(if draft.restricted {
                            theme.brand
                        } else {
                            theme.line_strong
                        })
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .on_press(move || {
                            {
                                let model = cx_toggle.store.model.borrow();
                                let mut st = rt_toggle.peers.borrow_mut();
                                let next = !st.pairing_grant_draft.restricted;
                                st.pairing_grant_draft.set_restricted(next, &model);
                            }
                            let _ = invalidate_active_permissioned_invite(&cx_toggle, &rt_toggle);
                            rt_toggle.bump_local();
                        })
                        .child(
                            text(if draft.restricted {
                                "限制访问范围：已开启"
                            } else {
                                "限制访问范围：关闭"
                            })
                            .text_size(ui_font)
                            .text_color(if draft.restricted {
                                theme.brand
                            } else {
                                theme.text
                            }),
                        ),
                    theme,
                )),
        );

    if draft.restricted {
        card = card.child(
            view()
                .w_full()
                .pt(px(12.))
                .border_t_1()
                .border_color(theme.line)
                .child(render_grant_scope_editor(
                    cx,
                    runtime,
                    theme,
                    false,
                    "settings-grant-gen",
                    &draft,
                    ui_font,
                    mono_font,
                )),
        );
    }

    card.into_element()
}

#[allow(clippy::too_many_arguments)]
fn render_grant_scope_editor(
    cx: &FeatureCtx,
    runtime: &Rc<SettingsExtraRuntime>,
    theme: &NshTheme,
    is_inline_edit: bool,
    id_prefix: &'static str,
    draft: &PeerGrantDraftState,
    ui_font: Points,
    mono_font: Points,
) -> AnyElement {
    let mono_stack = theme.fonts.mono_stack.clone();
    let hover_bg = theme.hover;

    let (enabled_shared, ws_names, models_by_harness) = {
        let model = cx.store.model.borrow();
        let shared: Vec<_> = model
            .shared_workspaces
            .iter()
            .filter(|w| w.enabled)
            .cloned()
            .collect();
        let names: BTreeMap<String, String> = model
            .workspaces
            .iter()
            .map(|w| (w.id.clone(), w.name.clone()))
            .collect();
        let mut models = BTreeMap::new();
        for h in GRANT_HARNESS_ORDER {
            models.insert(h, model.models_for_harness(h));
        }
        (shared, names, models)
    };

    // 1. Single-workspace grant granularity checkboxes
    let mut ws_wrap = view().flex().flex_row().flex_wrap().gap(px(6.));
    if enabled_shared.is_empty() {
        let cx_ws = cx.clone();
        ws_wrap = ws_wrap.child(
            view()
                .w_full()
                .p(px(10.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    text("当前尚无已启用共享的工作区，请先前往「工作区」页开启项目共享白名单。")
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                )
                .child(with_neutral_focus(
                    view()
                        .test_id(&format!("{id_prefix}-goto-workspaces"))
                        .h(px(32.))
                        .px(px(10.))
                        .rounded(theme.r_control)
                        .bg(theme.ink)
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .on_press(move || {
                            cx_ws.dispatch(UiIntent::OpenSettings(SettingsSection::Workspaces));
                        })
                        .child(
                            text("前往工作区 →")
                                .text_size(ui_font)
                                .text_color(theme.ink_fg),
                        ),
                    theme,
                )),
        );
    } else {
        for (idx, rec) in enabled_shared.iter().enumerate() {
            let ws_id = rec.shared_workspace_id.clone();
            let selected = draft.selected_workspace_ids.contains(&ws_id);
            let ws_name = ws_names
                .get(&rec.project_id)
                .cloned()
                .unwrap_or_else(|| rec.project_id.clone());
            let cx_ws = cx.clone();
            let rt_ws = Rc::clone(runtime);
            let click_id = ws_id.clone();
            ws_wrap = ws_wrap.child(with_neutral_focus(
                view()
                    .test_id(&format!("{id_prefix}-ws-{idx}"))
                    .h(px(32.))
                    .px(px(10.))
                    .rounded(theme.r_chip)
                    .cursor_pointer()
                    .bg(if selected { theme.active } else { theme.inset })
                    .border_1()
                    .border_color(if selected { theme.brand } else { theme.line })
                    .hover(move |s| s.bg(hover_bg))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .on_press(move || {
                        {
                            let mut st = rt_ws.peers.borrow_mut();
                            if is_inline_edit {
                                st.editing_grant_draft.toggle_workspace(&click_id);
                                st.editing_grant_error = None;
                            } else {
                                st.pairing_grant_draft.toggle_workspace(&click_id);
                            }
                        }
                        if !is_inline_edit {
                            let _ = invalidate_active_permissioned_invite(&cx_ws, &rt_ws);
                        }
                        rt_ws.bump_local();
                    })
                    .child(
                        text(SharedString::from(format!(
                            "{} {ws_name}",
                            if selected { "☑" } else { "☐" }
                        )))
                        .text_size(ui_font)
                        .text_color(if selected {
                            theme.text
                        } else {
                            theme.text_muted
                        }),
                    )
                    .child(
                        text(SharedString::from(ws_id))
                            .font_family(mono_stack.clone())
                            .text_size(mono_font)
                            .text_color(theme.text_faint),
                    ),
                theme,
            ));
        }
    }

    // 2. Harnesses & Models
    let mut engines_col = view().w_full().flex().flex_col().gap(px(8.));
    for harness in GRANT_HARNESS_ORDER {
        let h_sel = draft.selected_harnesses.contains(&harness);
        let catalog = models_by_harness.get(&harness).cloned().unwrap_or_default();
        let selected_set = draft.selected_models.get(&harness);
        let cx_h = cx.clone();
        let rt_h = Rc::clone(runtime);
        let catalog_for_toggle = catalog.clone();

        let mut h_box = view()
            .w_full()
            .p(px(10.))
            .rounded(theme.r_control)
            .bg(theme.inset)
            .border_1()
            .border_color(if h_sel { theme.line_strong } else { theme.line })
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(with_neutral_focus(
                view()
                    .test_id(&format!("{id_prefix}-harness-{}", harness.code()))
                    .cursor_pointer()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .on_press(move || {
                        {
                            let mut st = rt_h.peers.borrow_mut();
                            if is_inline_edit {
                                st.editing_grant_draft
                                    .toggle_harness(harness, &catalog_for_toggle);
                                st.editing_grant_error = None;
                            } else {
                                st.pairing_grant_draft
                                    .toggle_harness(harness, &catalog_for_toggle);
                            }
                        }
                        if !is_inline_edit {
                            let _ = invalidate_active_permissioned_invite(&cx_h, &rt_h);
                        }
                        rt_h.bump_local();
                    })
                    .child(
                        text(SharedString::from(format!(
                            "{} {}",
                            if h_sel { "☑" } else { "☐" },
                            harness.label()
                        )))
                        .text_size(ui_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if h_sel {
                            theme.text
                        } else {
                            theme.text_muted
                        }),
                    )
                    .child(
                        text(SharedString::from(format!(
                            "已选 {} 个模型",
                            selected_set.map_or(0, BTreeSet::len)
                        )))
                        .text_size(ui_font)
                        .text_color(theme.text_faint),
                    ),
                theme,
            ));

        if h_sel {
            let mut m_wrap = view().flex().flex_row().flex_wrap().gap(px(6.));
            let model_ids: Vec<String> = if catalog.is_empty() {
                vec![fallback_default_model_id(harness)]
            } else {
                let mut ids: Vec<String> = catalog.iter().map(|m| m.id.clone()).collect();
                if let Some(set) = selected_set {
                    for extra in set {
                        if !ids.contains(extra) {
                            ids.push(extra.clone());
                        }
                    }
                }
                ids
            };
            for (m_idx, mid) in model_ids.into_iter().enumerate() {
                let checked = selected_set.is_some_and(|s| s.contains(&mid));
                let cx_m = cx.clone();
                let rt_m = Rc::clone(runtime);
                let click_mid = mid.clone();
                m_wrap = m_wrap.child(with_neutral_focus(
                    view()
                        .test_id(&format!("{id_prefix}-model-{}-{m_idx}", harness.code()))
                        .h(px(30.))
                        .px(px(8.))
                        .rounded(theme.r_chip)
                        .cursor_pointer()
                        .bg(if checked { theme.active } else { theme.panel })
                        .border_1()
                        .border_color(if checked { theme.brand } else { theme.line })
                        .flex()
                        .items_center()
                        .on_press(move || {
                            {
                                let mut st = rt_m.peers.borrow_mut();
                                if is_inline_edit {
                                    st.editing_grant_draft.toggle_model(harness, &click_mid);
                                    st.editing_grant_error = None;
                                } else {
                                    st.pairing_grant_draft.toggle_model(harness, &click_mid);
                                }
                            }
                            if !is_inline_edit {
                                let _ = invalidate_active_permissioned_invite(&cx_m, &rt_m);
                            }
                            rt_m.bump_local();
                        })
                        .child(
                            text(SharedString::from(format!(
                                "{} {mid}",
                                if checked { "☑" } else { "☐" }
                            )))
                            .font_family(mono_stack.clone())
                            .text_size(mono_font)
                            .text_color(if checked {
                                theme.text
                            } else {
                                theme.text_muted
                            }),
                        ),
                    theme,
                ));
            }
            let manual_val = {
                let st = runtime.peers.borrow();
                if is_inline_edit {
                    st.edit_manual_model_inputs
                        .get(&harness)
                        .cloned()
                        .unwrap_or_default()
                } else {
                    st.manual_model_inputs
                        .get(&harness)
                        .cloned()
                        .unwrap_or_default()
                }
            };
            let rt_man_chg = Rc::clone(runtime);
            let cx_man_add = cx.clone();
            let rt_man_add = Rc::clone(runtime);
            let cx_man_sub = cx.clone();
            let rt_man_sub = Rc::clone(runtime);

            fn commit_manual_model(
                cx_s: &FeatureCtx,
                rt_s: &Rc<SettingsExtraRuntime>,
                harness: HarnessKind,
                is_inline_edit: bool,
            ) {
                let outcome = {
                    let mut st = rt_s.peers.borrow_mut();
                    let raw = if is_inline_edit {
                        st.edit_manual_model_inputs
                            .get(&harness)
                            .cloned()
                            .unwrap_or_default()
                    } else {
                        st.manual_model_inputs
                            .get(&harness)
                            .cloned()
                            .unwrap_or_default()
                    };
                    let res = if is_inline_edit {
                        st.editing_grant_draft.add_manual_model(harness, &raw)
                    } else {
                        st.pairing_grant_draft.add_manual_model(harness, &raw)
                    };
                    match res {
                        Ok(()) => {
                            if is_inline_edit {
                                st.edit_manual_model_inputs.remove(&harness);
                                st.editing_grant_error = None;
                            } else {
                                st.manual_model_inputs.remove(&harness);
                            }
                            Ok(())
                        }
                        Err(err) => {
                            if is_inline_edit {
                                st.editing_grant_error = Some(err);
                            } else {
                                st.feedback = Some((true, err));
                            }
                            Err(())
                        }
                    }
                };
                if outcome.is_ok() && !is_inline_edit {
                    let _ = invalidate_active_permissioned_invite(cx_s, rt_s);
                }
                rt_s.bump_local();
            }

            let manual_row = view()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .child(
                    input()
                        .test_id(&format!(
                            "{id_prefix}-manual-model-input-{}",
                            harness.code()
                        ))
                        .flex_1()
                        .h(px(32.))
                        .px(px(8.))
                        .rounded(theme.r_control)
                        .bg(theme.panel)
                        .border_1()
                        .border_color(theme.line_strong)
                        .font_family(mono_stack.clone())
                        .text_size(mono_font)
                        .text_color(theme.text)
                        .placeholder("手动添加模型 ID（回车确认）")
                        .placeholder_color(theme.text_faint)
                        .value(manual_val)
                        .on_change(move |next: &str| {
                            let mut st = rt_man_chg.peers.borrow_mut();
                            if is_inline_edit {
                                st.edit_manual_model_inputs.insert(harness, next.to_owned());
                            } else {
                                st.manual_model_inputs.insert(harness, next.to_owned());
                            }
                            drop(st);
                            rt_man_chg.bump_local();
                        })
                        .on_submit(move |_: &str| {
                            commit_manual_model(&cx_man_sub, &rt_man_sub, harness, is_inline_edit);
                        }),
                )
                .child(with_neutral_focus(
                    view()
                        .test_id(&format!("{id_prefix}-manual-model-add-{}", harness.code()))
                        .h(px(32.))
                        .px(px(10.))
                        .rounded(theme.r_control)
                        .bg(theme.panel)
                        .border_1()
                        .border_color(theme.line_strong)
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .on_press(move || {
                            commit_manual_model(&cx_man_add, &rt_man_add, harness, is_inline_edit);
                        })
                        .child(text("添加模型").text_size(ui_font).text_color(theme.text)),
                    theme,
                ));
            h_box = h_box.child(m_wrap).child(manual_row);
        }

        engines_col = engines_col.child(h_box);
    }

    // 3. Presets + 18 Granular Capabilities
    let active_preset = PeerGrantPreset::detect(&draft.capabilities);
    let mut presets_row = view().flex().flex_row().flex_wrap().gap(px(6.));
    for (p_idx, preset) in PeerGrantPreset::ALL.into_iter().enumerate() {
        let is_sel = active_preset == Some(preset);
        let cx_p = cx.clone();
        let rt_p = Rc::clone(runtime);
        presets_row = presets_row.child(with_neutral_focus(
            view()
                .test_id(&format!("{id_prefix}-preset-{p_idx}"))
                .h(px(32.))
                .px(px(10.))
                .rounded(theme.r_control)
                .cursor_pointer()
                .bg(if is_sel {
                    theme.accent_soft
                } else {
                    theme.inset
                })
                .border_1()
                .border_color(if is_sel { theme.brand } else { theme.line })
                .flex()
                .items_center()
                .on_press(move || {
                    {
                        let mut st = rt_p.peers.borrow_mut();
                        if is_inline_edit {
                            st.editing_grant_draft.apply_preset(preset);
                            st.editing_grant_error = None;
                        } else {
                            st.pairing_grant_draft.apply_preset(preset);
                        }
                    }
                    if !is_inline_edit {
                        let _ = invalidate_active_permissioned_invite(&cx_p, &rt_p);
                    }
                    rt_p.bump_local();
                })
                .child(
                    text(preset.label())
                        .text_size(ui_font)
                        .text_color(if is_sel { theme.brand } else { theme.text }),
                ),
            theme,
        ));
    }

    let mut caps_col = view().w_full().flex().flex_col().gap(px(8.));
    for (g_idx, (group_name, items)) in CAPABILITY_GROUPS.iter().enumerate() {
        let mut items_wrap = view().flex().flex_row().flex_wrap().gap(px(6.));
        for (c_idx, &(cap, label)) in items.iter().enumerate() {
            let enabled = draft.capabilities.has(cap);
            let cx_c = cx.clone();
            let rt_c = Rc::clone(runtime);
            items_wrap = items_wrap.child(with_neutral_focus(
                view()
                    .test_id(&format!("{id_prefix}-cap-{g_idx}-{c_idx}"))
                    .h(px(30.))
                    .px(px(8.))
                    .rounded(theme.r_chip)
                    .cursor_pointer()
                    .bg(if enabled { theme.active } else { theme.inset })
                    .border_1()
                    .border_color(if enabled { theme.brand } else { theme.line })
                    .flex()
                    .items_center()
                    .on_press(move || {
                        {
                            let mut st = rt_c.peers.borrow_mut();
                            if is_inline_edit {
                                st.editing_grant_draft.toggle_capability(cap);
                                st.editing_grant_error = None;
                            } else {
                                st.pairing_grant_draft.toggle_capability(cap);
                            }
                        }
                        if !is_inline_edit {
                            let _ = invalidate_active_permissioned_invite(&cx_c, &rt_c);
                        }
                        rt_c.bump_local();
                    })
                    .child(
                        text(SharedString::from(format!(
                            "{} {label}",
                            if enabled { "☑" } else { "☐" }
                        )))
                        .text_size(ui_font)
                        .text_color(if enabled {
                            theme.text
                        } else {
                            theme.text_muted
                        }),
                    ),
                theme,
            ));
        }
        caps_col = caps_col.child(
            view()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    text(*group_name)
                        .text_size(ui_font)
                        .text_color(theme.text_faint),
                )
                .child(items_wrap),
        );
    }

    view()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(12.))
        .child(
            view()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    text("1. 可访问工作区（单工作区授权粒度）")
                        .text_size(ui_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text),
                )
                .child(ws_wrap),
        )
        .child(
            view()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    text("2. 引擎与模型白名单")
                        .text_size(ui_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text),
                )
                .child(engines_col),
        )
        .child(
            view()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    text("3. 细粒度权限预设与开关")
                        .text_size(ui_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text),
                )
                .child(presets_row)
                .child(caps_col),
        )
        .into_element()
}

fn render_advanced_identity_card(
    cx: &FeatureCtx,
    runtime: &Rc<SettingsExtraRuntime>,
    theme: &NshTheme,
    ui_font: Points,
    mono_font: Points,
) -> AnyElement {
    let (expanded, legacy_expanded) = {
        let st = runtime.peers.borrow();
        (st.advanced_expanded, st.legacy_v1_expanded)
    };
    let (identity, listen_addr, enabled_ws_count, total_ws_count, relay_url) = {
        let model = cx.store.model.borrow();
        (
            model.local_host_identity.clone(),
            model.peer_server_listen_addr.clone(),
            model.shared_workspaces.iter().filter(|w| w.enabled).count(),
            model.workspaces.len(),
            model.peer_relay_url.clone(),
        )
    };
    let issued_legacy = cx.store.transient.borrow().last_pairing_code.clone();
    let mono_stack = theme.fonts.mono_stack.clone();

    let rt_toggle = Rc::clone(runtime);
    let mut card = view()
        .test_id("settings-peers-advanced-card")
        .w_full()
        .p(px(14.))
        .rounded(theme.r_dock)
        .bg(theme.panel)
        .border_1()
        .border_color(theme.line)
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(with_neutral_focus(
            view()
                .test_id("settings-toggle-peers-advanced")
                .cursor_pointer()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .on_press(move || {
                    {
                        let mut st = rt_toggle.peers.borrow_mut();
                        st.advanced_expanded = !st.advanced_expanded;
                    }
                    rt_toggle.bump_local();
                })
                .child(
                    text(if expanded {
                        "▾ 高级信息 · 本机身份与证书"
                    } else {
                        "▸ 高级信息 · 本机身份与证书"
                    })
                    .text_size(ui_font)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text),
                )
                .child(
                    text(if expanded {
                        "收起"
                    } else {
                        "一般无需改动"
                    })
                    .text_size(ui_font)
                    .text_color(theme.text_faint),
                ),
            theme,
        ));

    if expanded {
        let host_id = identity
            .as_ref()
            .map(|h| h.host_id.clone())
            .unwrap_or_else(|| "未初始化（回放或启动中）".to_owned());
        let full_fp = identity
            .as_ref()
            .map(|h| h.cert_sha256.clone())
            .unwrap_or_default();
        let short_fp = if full_fp.is_empty() {
            "—".to_owned()
        } else {
            format_short_fingerprint(&full_fp)
        };
        let store_copy_h = Rc::clone(&cx.store);
        let copy_h = host_id.clone();
        let store_copy_f = Rc::clone(&cx.store);
        let copy_f = full_fp.clone();
        let cx_ws = cx.clone();
        let rt_leg = Rc::clone(runtime);
        let cx_v1 = cx.clone();
        let listen_clone = listen_addr.clone();
        let relay_clone = relay_url.clone();

        let mut inner = view()
            .w_full()
            .pt(px(10.))
            .border_t_1()
            .border_color(theme.line)
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                view()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        text(SharedString::from(format!("本机 Host ID：{host_id}")))
                            .font_family(mono_stack.clone())
                            .text_size(mono_font)
                            .text_color(theme.text)
                            .truncate(),
                    )
                    .when(identity.is_some(), |r| {
                        r.child(with_neutral_focus(
                            view()
                                .test_id("settings-btn-copy-host-id")
                                .h(px(30.))
                                .px(px(10.))
                                .rounded(theme.r_control)
                                .bg(theme.inset)
                                .border_1()
                                .border_color(theme.line_strong)
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .on_press(move || {
                                    copy_text_with_feedback(
                                        &store_copy_h,
                                        "copy-host-id",
                                        &copy_h,
                                        "已复制本机 Host ID",
                                    );
                                })
                                .child(text("复制").text_size(ui_font).text_color(theme.text)),
                            theme,
                        ))
                    }),
            )
            .child(
                view()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        text(SharedString::from(format!("TLS 证书指纹：{short_fp}")))
                            .font_family(mono_stack.clone())
                            .text_size(mono_font)
                            .text_color(theme.text_muted)
                            .truncate(),
                    )
                    .when(!full_fp.is_empty(), |r| {
                        r.child(with_neutral_focus(
                            view()
                                .test_id("settings-btn-copy-cert-fp")
                                .h(px(30.))
                                .px(px(10.))
                                .rounded(theme.r_control)
                                .bg(theme.inset)
                                .border_1()
                                .border_color(theme.line_strong)
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .on_press(move || {
                                    copy_text_with_feedback(
                                        &store_copy_f,
                                        "copy-cert-fp",
                                        &copy_f,
                                        "已复制完整 SHA-256 证书指纹",
                                    );
                                })
                                .child(text("复制").text_size(ui_font).text_color(theme.text)),
                            theme,
                        ))
                    }),
            )
            .child(
                text(SharedString::from(format!(
                    "mTLS 监听地址：{}",
                    listen_addr
                        .as_deref()
                        .unwrap_or("按需监听（Tailnet / 局域网）")
                )))
                .font_family(mono_stack.clone())
                .text_size(mono_font)
                .text_color(theme.text_muted),
            )
            .child(
                view()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        text(SharedString::from(format!(
                            "已共享工作区：{enabled_ws_count} / {total_ws_count} 个项目"
                        )))
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                    )
                    .child(with_neutral_focus(
                        view()
                            .test_id("settings-peers-manage-shared-workspaces")
                            .h(px(30.))
                            .px(px(10.))
                            .rounded(theme.r_control)
                            .bg(theme.inset)
                            .border_1()
                            .border_color(theme.line_strong)
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .on_press(move || {
                                cx_ws.dispatch(UiIntent::OpenSettings(SettingsSection::Workspaces));
                            })
                            .child(
                                text("前往工作区管理 →")
                                    .text_size(ui_font)
                                    .text_color(theme.text),
                            ),
                        theme,
                    )),
            )
            .child(with_neutral_focus(
                view()
                    .test_id("settings-toggle-generate-pairing")
                    .cursor_pointer()
                    .p(px(8.))
                    .rounded(theme.r_control)
                    .bg(theme.inset)
                    .border_1()
                    .border_color(theme.line)
                    .on_press(move || {
                        {
                            let mut st = rt_leg.peers.borrow_mut();
                            st.legacy_v1_expanded = !st.legacy_v1_expanded;
                        }
                        rt_leg.bump_local();
                    })
                    .child(
                        text(if legacy_expanded {
                            "▾ 兼容基础 sbpair1 配对码（桌面互控 · 默认零入站授权）"
                        } else {
                            "▸ 兼容基础 sbpair1 配对码（桌面互控 · 默认零入站授权）"
                        })
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                    ),
                theme,
            ));

        if legacy_expanded {
            let mut v1_box = view()
                .w_full()
                .p(px(10.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(with_neutral_focus(
                    view()
                        .test_id("settings-btn-generate-pairing-code")
                        .h(px(32.))
                        .px(px(12.))
                        .rounded(theme.r_control)
                        .bg(theme.panel)
                        .border_1()
                        .border_color(theme.line_strong)
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .on_press(move || {
                            let endpoints: Vec<String> = listen_clone.clone().into_iter().collect();
                            cx_v1.dispatch(UiIntent::DispatchCore(Box::new(
                                UiCommand::GeneratePairingCode {
                                    display_name: local_host_label(),
                                    endpoints,
                                    relay_url: relay_clone.clone(),
                                    ttl_ms: None,
                                },
                            )));
                        })
                        .child(
                            text("生成 sbpair1 配对码")
                                .text_size(ui_font)
                                .text_color(theme.text),
                        ),
                    theme,
                ));

            if let Some(issued) = issued_legacy {
                let preview = truncate_code_preview(&issued.code);
                let full_code = issued.code.clone();
                let store_c = Rc::clone(&cx.store);
                v1_box = v1_box.child(
                    view()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            text(SharedString::from(preview))
                                .font_family(mono_stack)
                                .text_size(mono_font)
                                .text_color(theme.text)
                                .truncate(),
                        )
                        .child(with_neutral_focus(
                            view()
                                .test_id("settings-btn-copy-pairing-code")
                                .h(px(30.))
                                .px(px(10.))
                                .rounded(theme.r_control)
                                .bg(theme.panel)
                                .border_1()
                                .border_color(theme.line_strong)
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .on_press(move || {
                                    copy_text_with_feedback(
                                        &store_c,
                                        "copy-v1-code",
                                        &full_code,
                                        "已复制 sbpair1 配对码",
                                    );
                                })
                                .child(text("复制").text_size(ui_font).text_color(theme.text)),
                            theme,
                        )),
                );
            }
            inner = inner.child(v1_box);
        }

        card = card.child(inner);
    }

    card.into_element()
}

// =========================================================================
// TAB 2 · 远程主机
// =========================================================================

fn render_remote_tab(
    cx: &FeatureCtx,
    runtime: &Rc<SettingsExtraRuntime>,
    theme: &NshTheme,
    ui_font: Points,
    title_font: Points,
    mono_font: Points,
) -> AnyElement {
    view()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.))
        .child(render_consume_pairing_card(
            cx, runtime, theme, ui_font, mono_font,
        ))
        .child(render_paired_peers_card(
            cx, runtime, theme, ui_font, title_font, mono_font,
        ))
        .into_element()
}

fn render_consume_pairing_card(
    cx: &FeatureCtx,
    runtime: &Rc<SettingsExtraRuntime>,
    theme: &NshTheme,
    ui_font: Points,
    mono_font: Points,
) -> AnyElement {
    let raw_input = runtime.peers.borrow().pairing_code_input.clone();
    let now_ms = unix_epoch_ms();
    let preview = parse_pairing_code_preview(&raw_input, now_ms);
    let can_submit = matches!(
        preview,
        PairingCodePreview::ValidV1 { expired: false, .. }
            | PairingCodePreview::ValidV2 { expired: false, .. }
    );
    let mono_stack = theme.fonts.mono_stack.clone();

    let rt_change = Rc::clone(runtime);
    let cx_sub = cx.clone();
    let rt_sub = Rc::clone(runtime);
    let cx_btn = cx.clone();
    let rt_btn = Rc::clone(runtime);

    fn submit_code(cx_s: &FeatureCtx, rt_s: &Rc<SettingsExtraRuntime>) {
        let code = rt_s.peers.borrow().pairing_code_input.trim().to_owned();
        if code.is_empty() {
            return;
        }
        cx_s.dispatch(UiIntent::DispatchCore(Box::new(
            UiCommand::ConsumePairingCode { code },
        )));
        rt_s.peers.borrow_mut().pairing_code_input.clear();
        rt_s.bump_local();
    }

    let mut card = view()
        .test_id("settings-peers-consume-card")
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
            text("连接远程主机")
                .text_size(px(17.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text),
        )
        .child(
            text("粘贴 sbpair1: 建立桌面配对，或粘贴 sbpair2: 预览权限（实时核验指纹与授权摘要，不暴露明文密钥）")
                .text_size(ui_font)
                .text_color(theme.text_muted),
        )
        .child(
            view()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(
                    input()
                        .test_id("settings-pairing-code-input")
                        .flex_1()
                        .h(px(36.))
                        .px(px(10.))
                        .rounded(theme.r_control)
                        .bg(theme.inset)
                        .border_1()
                        .border_color(theme.line_strong)
                        .text_size(ui_font)
                        .text_color(theme.text)
                        .placeholder("粘贴 sbpair1: 或 sbpair2: 配对码…")
                        .placeholder_color(theme.text_faint)
                        .value(raw_input)
                        .on_change(move |next: &str| {
                            rt_change.peers.borrow_mut().pairing_code_input = next.to_owned();
                            rt_change.bump_local();
                        })
                        .on_submit(move |_: &str| {
                            if can_submit {
                                submit_code(&cx_sub, &rt_sub);
                            }
                        }),
                )
                .child(with_neutral_focus(
                    view()
                        .test_id("settings-btn-submit-pairing-code")
                        .h(px(36.))
                        .px(px(14.))
                        .rounded(theme.r_control)
                        .bg(if can_submit { theme.ink } else { theme.inset })
                        .border_1()
                        .border_color(if can_submit { theme.ink } else { theme.line })
                        .when(can_submit, |b| {
                            b.cursor_pointer().on_press(move || {
                                submit_code(&cx_btn, &rt_btn);
                            })
                        })
                        .flex()
                        .items_center()
                        .child(
                            text("确认配对")
                                .text_size(ui_font)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if can_submit {
                                    theme.ink_fg
                                } else {
                                    theme.text_ghost
                                }),
                        ),
                    theme,
                )),
        );

    match preview {
        PairingCodePreview::Empty => {}
        PairingCodePreview::Invalid { message } => {
            let err_sig = theme.signal(SignalPriority::Error);
            card = card.child(
                view()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(theme.r_control)
                    .bg(err_sig.bg)
                    .border_1()
                    .border_color(err_sig.border)
                    .child(
                        text(SharedString::from(message))
                            .text_size(ui_font)
                            .text_color(err_sig.ink),
                    ),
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
            card = card.child(
                view()
                    .p(px(12.))
                    .rounded(theme.r_control)
                    .bg(theme.inset)
                    .border_1()
                    .border_color(sig.border)
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        text(SharedString::from(format!(
                            "{} · {countdown}",
                            if expired {
                                "sbpair2 权限预览（已过期）"
                            } else {
                                "sbpair2 权限预览（核验通过）"
                            }
                        )))
                        .text_size(ui_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(sig.ink),
                    )
                    .child(
                        text(SharedString::from(format!(
                            "对方主机：{display_name}（{host_id}） · 指纹 {fingerprint_prefix_12}… · 邀请 {invite_id}"
                        )))
                        .font_family(mono_stack.clone())
                        .text_size(mono_font)
                        .text_color(theme.text),
                    )
                    .child(
                        text(SharedString::from(format!(
                            "授权摘要：{workspace_count} 个工作区 · {harness_count} 个引擎 · {model_count} 个模型 · {capability_summary}"
                        )))
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                    )
                    .child(
                        text(SharedString::from(format!(
                            "摘要哈希：{grant_digest_prefix_12}… · {} 个直连端点{}",
                            endpoint_count,
                            if has_relay { " + Relay" } else { "" }
                        )))
                        .font_family(mono_stack)
                        .text_size(mono_font)
                        .text_color(theme.text_faint),
                    ),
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
            card = card.child(
                view()
                    .p(px(12.))
                    .rounded(theme.r_control)
                    .bg(theme.inset)
                    .border_1()
                    .border_color(sig.border)
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        text(SharedString::from(format!(
                            "{} · {countdown}",
                            if expired {
                                "sbpair1 桌面配对码（已过期）"
                            } else {
                                "sbpair1 桌面配对码（可建立互控）"
                            }
                        )))
                        .text_size(ui_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(sig.ink),
                    )
                    .child(
                        text(SharedString::from(format!(
                            "对方主机：{display_name}（{host_id}） · 指纹 {fingerprint_prefix_12}… · {} 个直连端点{}",
                            endpoint_count,
                            if has_relay { " + Relay" } else { "" }
                        )))
                        .font_family(mono_stack)
                        .text_size(mono_font)
                        .text_color(theme.text),
                    ),
            );
        }
    }

    card.into_element()
}

fn render_paired_peers_card(
    cx: &FeatureCtx,
    runtime: &Rc<SettingsExtraRuntime>,
    theme: &NshTheme,
    ui_font: Points,
    title_font: Points,
    mono_font: Points,
) -> AnyElement {
    let now_ms = unix_epoch_ms();
    let mono_stack = theme.fonts.mono_stack.clone();
    let hover_bg = theme.hover;

    let (peers, grants, statuses, online_count) = {
        let model = cx.store.model.borrow();
        let grants = cx.store.transient.borrow().peer_grants.clone();
        let mut st_map = BTreeMap::new();
        let mut online = 0usize;
        for p in &model.paired_peers {
            let status = model.peer_connection_status(p);
            if !p.revoked && status == PeerConnectionStatus::Online {
                online += 1;
            }
            let transport = model.peer_transport_kind(p);
            let err = model
                .remote_host_states
                .get(&p.host_id)
                .and_then(|rs| rs.last_error.clone());
            st_map.insert(p.host_id.clone(), (status, transport, err));
        }
        (model.paired_peers.clone(), grants, st_map, online)
    };

    let (editing_id, editing_ver, editing_draft, editing_err, pending_revoke, pending_unpair) = {
        let st = runtime.peers.borrow();
        (
            st.editing_grant_peer_id.clone(),
            st.editing_grant_expected_version,
            st.editing_grant_draft.clone(),
            st.editing_grant_error.clone(),
            st.pending_revoke_peer_id.clone(),
            st.pending_unpair_peer_id.clone(),
        )
    };

    let mut card = view()
        .test_id("settings-paired-peers-card")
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
            view()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    text("已配对设备")
                        .text_size(title_font)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text),
                )
                .child(
                    text(SharedString::from(format!(
                        "{} 台设备 · {} 台在线",
                        peers.len(),
                        online_count
                    )))
                    .text_size(ui_font)
                    .text_color(theme.text_muted),
                ),
        );

    if peers.is_empty() {
        return card
            .child(
                view()
                    .p(px(14.))
                    .rounded(theme.r_control)
                    .bg(theme.inset)
                    .border_1()
                    .border_color(theme.line)
                    .child(
                        text("暂无已配对设备。可在「共享本机」生成配对码给手机扫码，或在上方粘贴对方配对码建立连接。")
                            .text_size(ui_font)
                            .text_color(theme.text_faint),
                    ),
            )
            .into_element();
    }

    for (idx, peer) in peers.iter().enumerate() {
        let (status, transport, last_err) = statuses.get(&peer.host_id).cloned().unwrap_or((
            PeerConnectionStatus::Idle,
            PeerTransportKind::Direct,
            None,
        ));
        let grant = grants.iter().find(|g| g.peer_id == peer.host_id);
        let has_active_grant = grant.is_some_and(|g| g.revoked_at_ms.is_none());
        let is_editing = editing_id.as_deref() == Some(peer.host_id.as_str());
        let is_confirming_revoke = pending_revoke.as_deref() == Some(peer.host_id.as_str());
        let is_confirming_unpair = pending_unpair.as_deref() == Some(peer.host_id.as_str());
        let short_fp = format_short_fingerprint(&peer.cert_sha256);

        let perm_label =
            format_peer_permission_badge(peer, grant, &cx.store.model.borrow(), now_ms);
        let status_sig = theme.signal(match status {
            PeerConnectionStatus::Online => SignalPriority::Success,
            PeerConnectionStatus::Reconnecting => SignalPriority::Pending,
            PeerConnectionStatus::Offline | PeerConnectionStatus::Revoked => SignalPriority::Error,
            PeerConnectionStatus::Idle => SignalPriority::Idle,
        });

        let cx_edit = cx.clone();
        let rt_edit = Rc::clone(runtime);
        let pid_edit = peer.host_id.clone();
        let grant_edit = grant.cloned();

        let cx_ref = cx.clone();
        let pid_ref = peer.host_id.clone();

        let rt_rev_req = Rc::clone(runtime);
        let pid_rev_req = peer.host_id.clone();

        let cx_rest = cx.clone();
        let rt_rest = Rc::clone(runtime);
        let pid_rest = peer.host_id.clone();

        let rt_unp_req = Rc::clone(runtime);
        let pid_unp_req = peer.host_id.clone();

        let mut peer_row = view()
            .test_id(&format!("settings-peer-row-{idx}"))
            .w_full()
            .p(px(14.))
            .rounded(theme.r_control)
            .bg(theme.inset)
            .border_1()
            .border_color(if is_editing {
                theme.brand
            } else if peer.revoked || last_err.is_some() {
                theme.signal_error
            } else {
                theme.line
            })
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                view()
                    .w_full()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(220.))
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                view()
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(
                                        text(SharedString::from(peer.display_name.clone()))
                                            .text_size(title_font)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(if peer.revoked {
                                                theme.text_muted
                                            } else {
                                                theme.text
                                            }),
                                    )
                                    .child(
                                        view()
                                            .px(px(8.))
                                            .h(px(26.))
                                            .rounded_full()
                                            .bg(status_sig.bg)
                                            .border_1()
                                            .border_color(status_sig.border)
                                            .flex()
                                            .items_center()
                                            .child(
                                                text(status.label())
                                                    .text_size(ui_font)
                                                    .text_color(status_sig.ink),
                                            ),
                                    )
                                    .child(
                                        text(SharedString::from(format!(
                                            "{} · {perm_label}",
                                            transport.label()
                                        )))
                                        .text_size(ui_font)
                                        .text_color(theme.text_muted),
                                    ),
                            )
                            .child(
                                text(SharedString::from(format!(
                                    "{} · 指纹 {short_fp}",
                                    peer.host_id
                                )))
                                .font_family(mono_stack.clone())
                                .text_size(mono_font)
                                .text_color(theme.text_faint)
                                .truncate(),
                            ),
                    )
                    .child(
                        view()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.))
                            .when(!peer.revoked, |actions| {
                                actions
                                    .child(with_neutral_focus(
                                        view()
                                            .test_id(&format!("settings-edit-peer-grant-{idx}"))
                                            .h(px(32.))
                                            .px(px(10.))
                                            .rounded(theme.r_control)
                                            .bg(if is_editing {
                                                theme.active
                                            } else {
                                                theme.panel
                                            })
                                            .border_1()
                                            .border_color(if is_editing {
                                                theme.brand
                                            } else {
                                                theme.line_strong
                                            })
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(hover_bg))
                                            .flex()
                                            .items_center()
                                            .on_press(move || {
                                                {
                                                    let model = cx_edit.store.model.borrow();
                                                    rt_edit.peers.borrow_mut().toggle_edit_grant(
                                                        &pid_edit,
                                                        grant_edit.as_ref(),
                                                        &model,
                                                    );
                                                }
                                                rt_edit.bump_local();
                                            })
                                            .child(
                                                text(if is_editing {
                                                    "收起权限"
                                                } else {
                                                    "编辑权限"
                                                })
                                                .text_size(ui_font)
                                                .text_color(theme.text),
                                            ),
                                        theme,
                                    ))
                                    .child(with_neutral_focus(
                                        view()
                                            .test_id(&format!("settings-refresh-peer-{idx}"))
                                            .h(px(32.))
                                            .px(px(10.))
                                            .rounded(theme.r_control)
                                            .bg(theme.panel)
                                            .border_1()
                                            .border_color(theme.line_strong)
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(hover_bg))
                                            .flex()
                                            .items_center()
                                            .on_press(move || {
                                                cx_ref.dispatch(UiIntent::DispatchCore(Box::new(
                                                    UiCommand::LoadRemoteHostThreads {
                                                        host_id: pid_ref.clone(),
                                                        shared_workspace_id: None,
                                                        search: None,
                                                        cursor: None,
                                                        limit: 50,
                                                    },
                                                )));
                                            })
                                            .child(
                                                text("刷新")
                                                    .text_size(ui_font)
                                                    .text_color(theme.text),
                                            ),
                                        theme,
                                    ))
                                    .child(with_neutral_focus(
                                        view()
                                            .test_id(&format!("settings-revoke-peer-{idx}"))
                                            .h(px(32.))
                                            .px(px(10.))
                                            .rounded(theme.r_control)
                                            .bg(theme.panel)
                                            .border_1()
                                            .border_color(theme.signal_pending.opacity(0.5))
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .on_press(move || {
                                                rt_rev_req
                                                    .peers
                                                    .borrow_mut()
                                                    .request_revoke_peer(pid_rev_req.clone());
                                                rt_rev_req.bump_local();
                                            })
                                            .child(
                                                text("吊销")
                                                    .text_size(ui_font)
                                                    .text_color(theme.signal_pending_ink),
                                            ),
                                        theme,
                                    ))
                            })
                            .when(peer.revoked, |actions| {
                                actions.child(with_neutral_focus(
                                    view()
                                        .test_id(&format!("settings-restore-peer-{idx}"))
                                        .h(px(32.))
                                        .px(px(10.))
                                        .rounded(theme.r_control)
                                        .bg(theme.panel)
                                        .border_1()
                                        .border_color(theme.line_strong)
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .on_press(move || {
                                            restore_revoked_peer(
                                                &cx_rest,
                                                &rt_rest,
                                                pid_rest.clone(),
                                            );
                                        })
                                        .child(
                                            text("恢复信任")
                                                .text_size(ui_font)
                                                .text_color(theme.text),
                                        ),
                                    theme,
                                ))
                            })
                            .child(with_neutral_focus(
                                view()
                                    .test_id(&format!("settings-unpair-peer-{idx}"))
                                    .h(px(32.))
                                    .px(px(10.))
                                    .rounded(theme.r_control)
                                    .bg(theme.panel)
                                    .border_1()
                                    .border_color(theme.signal_error.opacity(0.45))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .on_press(move || {
                                        rt_unp_req
                                            .peers
                                            .borrow_mut()
                                            .request_unpair_peer(pid_unp_req.clone());
                                        rt_unp_req.bump_local();
                                    })
                                    .child(
                                        text("移除配对")
                                            .text_size(ui_font)
                                            .text_color(theme.signal_error_ink),
                                    ),
                                theme,
                            )),
                    ),
            );

        if let Some(err) = last_err {
            peer_row = peer_row.child(
                text(SharedString::from(format!("最近连接异常：{err}")))
                    .text_size(ui_font)
                    .text_color(theme.bad_ink),
            );
        }

        // Inline secondary confirmation: Revoke
        if is_confirming_revoke {
            let warn = theme.signal(SignalPriority::Pending);
            let rt_cancel = Rc::clone(runtime);
            let cx_ok = cx.clone();
            let rt_ok = Rc::clone(runtime);
            let pid_ok = peer.host_id.clone();
            peer_row = peer_row.child(
                view()
                    .test_id(&format!("settings-confirm-revoke-box-{idx}"))
                    .p(px(10.))
                    .rounded(theme.r_control)
                    .bg(warn.bg)
                    .border_1()
                    .border_color(warn.border)
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        text(SharedString::from(format!(
                            "确认吊销「{}」？吊销后将立即断开其 mTLS 连接并拒绝后续请求。",
                            peer.display_name
                        )))
                        .text_size(ui_font)
                        .text_color(theme.text),
                    )
                    .child(
                        view()
                            .flex()
                            .flex_row()
                            .gap(px(6.))
                            .child(with_neutral_focus(
                                view()
                                    .test_id(&format!("settings-cancel-revoke-{idx}"))
                                    .h(px(32.))
                                    .px(px(10.))
                                    .rounded(theme.r_control)
                                    .bg(theme.panel)
                                    .border_1()
                                    .border_color(theme.line_strong)
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .on_press(move || {
                                        rt_cancel.peers.borrow_mut().cancel_revoke_peer();
                                        rt_cancel.bump_local();
                                    })
                                    .child(text("取消").text_size(ui_font).text_color(theme.text)),
                                theme,
                            ))
                            .child(with_neutral_focus(
                                view()
                                    .test_id(&format!("settings-confirm-revoke-{idx}"))
                                    .h(px(32.))
                                    .px(px(12.))
                                    .rounded(theme.r_control)
                                    .bg(theme.signal_pending)
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .on_press(move || {
                                        confirm_revoke_peer(&cx_ok, &rt_ok, pid_ok.clone());
                                    })
                                    .child(
                                        text("确认吊销")
                                            .text_size(ui_font)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(Hsla::from(rgb(0xFFFFFF))),
                                    ),
                                theme,
                            )),
                    ),
            );
        }

        // Inline secondary confirmation: Remove / Unpair
        if is_confirming_unpair {
            let err_sig = theme.signal(SignalPriority::Error);
            let rt_cancel = Rc::clone(runtime);
            let cx_ok = cx.clone();
            let rt_ok = Rc::clone(runtime);
            let pid_ok = peer.host_id.clone();
            peer_row = peer_row.child(
                view()
                    .test_id(&format!("settings-confirm-unpair-box-{idx}"))
                    .p(px(10.))
                    .rounded(theme.r_control)
                    .bg(err_sig.bg)
                    .border_1()
                    .border_color(err_sig.border)
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        text(SharedString::from(format!(
                            "确认永久解除与「{}」的配对？将移除双向 mTLS 信任并清理缓存。",
                            peer.display_name
                        )))
                        .text_size(ui_font)
                        .text_color(theme.text),
                    )
                    .child(
                        view()
                            .flex()
                            .flex_row()
                            .gap(px(6.))
                            .child(with_neutral_focus(
                                view()
                                    .test_id(&format!("settings-cancel-inline-unpair-{idx}"))
                                    .h(px(32.))
                                    .px(px(10.))
                                    .rounded(theme.r_control)
                                    .bg(theme.panel)
                                    .border_1()
                                    .border_color(theme.line_strong)
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .on_press(move || {
                                        rt_cancel.peers.borrow_mut().cancel_unpair_peer();
                                        rt_cancel.bump_local();
                                    })
                                    .child(text("取消").text_size(ui_font).text_color(theme.text)),
                                theme,
                            ))
                            .child(with_neutral_focus(
                                view()
                                    .test_id(&format!("settings-confirm-inline-unpair-{idx}"))
                                    .h(px(32.))
                                    .px(px(12.))
                                    .rounded(theme.r_control)
                                    .bg(theme.signal_error)
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .on_press(move || {
                                        confirm_unpair_peer(&cx_ok, &rt_ok, pid_ok.clone());
                                    })
                                    .child(
                                        text("确认解除配对")
                                            .text_size(ui_font)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(Hsla::from(rgb(0xFFFFFF))),
                                    ),
                                theme,
                            )),
                    ),
            );
        }

        // Inline Grant Editor
        if is_editing {
            let cx_t = cx.clone();
            let rt_t = Rc::clone(runtime);
            let cx_rev_grant = cx.clone();
            let pid_rev_grant = peer.host_id.clone();
            let rt_close = Rc::clone(runtime);
            let cx_save = cx.clone();
            let rt_save = Rc::clone(runtime);

            let mut editor = view()
                .test_id(&format!("settings-inline-grant-editor-{idx}"))
                .w_full()
                .p(px(14.))
                .rounded(theme.r_control)
                .bg(theme.panel)
                .border_1()
                .border_color(theme.line_strong)
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(
                    view()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            text(SharedString::from(format!(
                                "「{}」可访问本机的范围",
                                peer.display_name
                            )))
                            .text_size(ui_font)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text),
                        )
                        .child(with_neutral_focus(
                            view()
                                .test_id(&format!("settings-toggle-edit-restrict-scope-{idx}"))
                                .h(px(32.))
                                .px(px(10.))
                                .rounded(theme.r_control)
                                .bg(if editing_draft.restricted {
                                    theme.accent_soft
                                } else {
                                    theme.inset
                                })
                                .border_1()
                                .border_color(if editing_draft.restricted {
                                    theme.brand
                                } else {
                                    theme.line_strong
                                })
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .on_press(move || {
                                    {
                                        let model = cx_t.store.model.borrow();
                                        let mut st = rt_t.peers.borrow_mut();
                                        let next = !st.editing_grant_draft.restricted;
                                        st.editing_grant_draft.set_restricted(next, &model);
                                        st.editing_grant_error = None;
                                    }
                                    rt_t.bump_local();
                                })
                                .child(
                                    text(if editing_draft.restricted {
                                        "限制访问范围：已开启"
                                    } else {
                                        "限制访问范围：关闭"
                                    })
                                    .text_size(ui_font)
                                    .text_color(theme.text),
                                ),
                            theme,
                        )),
                );

            if let Some(ref err) = editing_err {
                let err_sig = theme.signal(SignalPriority::Error);
                editor = editor.child(
                    view()
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(theme.r_control)
                        .bg(err_sig.bg)
                        .border_1()
                        .border_color(err_sig.border)
                        .child(
                            text(SharedString::from(err.clone()))
                                .text_size(ui_font)
                                .text_color(err_sig.ink),
                        ),
                );
            }

            if editing_draft.restricted {
                editor = editor.child(render_grant_scope_editor(
                    cx,
                    runtime,
                    theme,
                    true,
                    "settings-edit-grant",
                    &editing_draft,
                    ui_font,
                    mono_font,
                ));
            }

            editor = editor.child(
                view()
                    .w_full()
                    .pt(px(8.))
                    .border_t_1()
                    .border_color(theme.line)
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        text(SharedString::from(if editing_ver == 0 {
                            "新建授权（v0 → v1）".to_owned()
                        } else {
                            format!("基线 v{editing_ver} · 保存后立即生效")
                        }))
                        .text_size(ui_font)
                        .text_color(theme.text_faint),
                    )
                    .child(
                        view()
                            .flex()
                            .flex_row()
                            .gap(px(6.))
                            .when(has_active_grant, |btns| {
                                btns.child(with_neutral_focus(
                                    view()
                                        .test_id(&format!("settings-revoke-peer-grant-{idx}"))
                                        .h(px(32.))
                                        .px(px(10.))
                                        .rounded(theme.r_control)
                                        .bg(theme.inset)
                                        .border_1()
                                        .border_color(theme.signal_pending.opacity(0.5))
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .on_press(move || {
                                            cx_rev_grant.dispatch(UiIntent::DispatchCore(
                                                Box::new(UiCommand::RevokePeerGrant {
                                                    peer_id: pid_rev_grant.clone(),
                                                }),
                                            ));
                                        })
                                        .child(
                                            text("撤销入站授权")
                                                .text_size(ui_font)
                                                .text_color(theme.signal_pending_ink),
                                        ),
                                    theme,
                                ))
                            })
                            .child(with_neutral_focus(
                                view()
                                    .test_id("settings-btn-cancel-edit-peer-grant")
                                    .h(px(32.))
                                    .px(px(10.))
                                    .rounded(theme.r_control)
                                    .bg(theme.inset)
                                    .border_1()
                                    .border_color(theme.line_strong)
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .on_press(move || {
                                        {
                                            let mut st = rt_close.peers.borrow_mut();
                                            st.editing_grant_peer_id = None;
                                            st.editing_grant_error = None;
                                        }
                                        rt_close.bump_local();
                                    })
                                    .child(text("取消").text_size(ui_font).text_color(theme.text)),
                                theme,
                            ))
                            .child(with_neutral_focus(
                                view()
                                    .test_id("settings-btn-save-peer-grant")
                                    .h(px(32.))
                                    .px(px(12.))
                                    .rounded(theme.r_control)
                                    .bg(theme.ink)
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .on_press(move || {
                                        let _ = save_editing_peer_grant(&cx_save, &rt_save);
                                    })
                                    .child(
                                        text("保存权限")
                                            .text_size(ui_font)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.ink_fg),
                                    ),
                                theme,
                            )),
                    ),
            );
            peer_row = peer_row.child(editor);
        }

        card = card.child(peer_row);
    }

    card.into_element()
}

fn format_peer_permission_badge(
    peer: &PairedPeerRecord,
    grant: Option<&PeerPermissionGrant>,
    store: &WorkbenchStore,
    now_ms: i64,
) -> String {
    if peer.revoked {
        return "已吊销".to_owned();
    }
    match grant {
        None => "零授权".to_owned(),
        Some(g) if g.revoked_at_ms.is_some() => "入站已撤销".to_owned(),
        Some(g) if g.expires_at_ms.is_some_and(|exp| now_ms >= exp) => {
            format!("已过期 v{}", g.version)
        }
        Some(g) => {
            let draft_state = PeerGrantDraftState::from_grant_for_store(g, store);
            let file_bytes_suffix = if g.capabilities.allow_read_file_bytes {
                " · 原件读取"
            } else {
                ""
            };
            if !draft_state.restricted {
                format!("完全开放{file_bytes_suffix}")
            } else {
                format!(
                    "受限授权 · {} 工作区 · {}{file_bytes_suffix}",
                    g.allowed_workspace_ids.len(),
                    peer_grant_read_write_tag(&g.capabilities)
                )
            }
        }
    }
}

// =========================================================================
// TAB 3 · MCP 网关
// =========================================================================

fn render_mcp_gateway_tab(
    cx: &FeatureCtx,
    runtime: &Rc<SettingsExtraRuntime>,
    theme: &NshTheme,
    ui_font: Points,
    title_font: Points,
    mono_font: Points,
) -> AnyElement {
    let mcp: McpBridgeStatusSnapshot = cx.store.model.borrow().mcp_bridge.clone();
    let now_ms = unix_epoch_ms();
    let mono_stack = theme.fonts.mono_stack.clone();
    let (port_draft, token_revealed, pending_rotate) = {
        let st = runtime.peers.borrow();
        (
            st.mcp_port_guard.draft().clone(),
            st.mcp_token_revealed,
            st.pending_rotate_mcp_token,
        )
    };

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
    let endpoint_url = mcp
        .listen_addr
        .as_deref()
        .map(str::trim)
        .filter(|addr| !addr.is_empty())
        .map(|addr| format!("http://{addr}/mcp"))
        .unwrap_or_else(|| format_mcp_endpoint_url(mcp.port));

    let cx_toggle = cx.clone();
    let next_enabled = !mcp.enabled;
    let store_ep = Rc::clone(&cx.store);
    let ep_copy = endpoint_url.clone();
    let rt_port_edit = Rc::clone(runtime);
    let cx_port = cx.clone();
    let rt_port = Rc::clone(runtime);

    // Card 1: Service Status & Port
    let status_card = view()
        .test_id("settings-mcp-status-card")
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
            view()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.))
                        .child(
                            text("服务状态与主开关")
                                .text_size(title_font)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text),
                        )
                        .child(
                            view()
                                .px(px(8.))
                                .h(px(26.))
                                .rounded_full()
                                .bg(status_sig.bg)
                                .border_1()
                                .border_color(status_sig.border)
                                .flex()
                                .items_center()
                                .child(
                                    text(status_label)
                                        .text_size(ui_font)
                                        .text_color(status_sig.ink),
                                ),
                        ),
                )
                .child(with_neutral_focus(
                    view()
                        .test_id("settings-mcp-enable-switch")
                        .h(px(34.))
                        .px(px(12.))
                        .rounded_full()
                        .bg(if mcp.enabled {
                            theme.signal(SignalPriority::Success).bg
                        } else {
                            theme.inset
                        })
                        .border_1()
                        .border_color(if mcp.enabled {
                            theme.signal(SignalPriority::Success).border
                        } else {
                            theme.line_strong
                        })
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .on_press(move || {
                            cx_toggle.dispatch(UiIntent::DispatchCore(Box::new(
                                UiCommand::ConfigureMcpBridge {
                                    enabled: Some(next_enabled),
                                    port: None,
                                    allow_user_turn_trigger: None,
                                },
                            )));
                        })
                        .child(
                            text(if mcp.enabled {
                                "停用网关"
                            } else {
                                "启用网关"
                            })
                            .text_size(ui_font)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text),
                        ),
                    theme,
                )),
        )
        .when_some(
            mcp.last_error
                .as_deref()
                .filter(|e| !e.trim().is_empty())
                .map(str::to_owned),
            |c, err| {
                let es = theme.signal(SignalPriority::Error);
                c.child(
                    view()
                        .px(px(10.))
                        .py(px(8.))
                        .rounded(theme.r_control)
                        .bg(es.bg)
                        .border_1()
                        .border_color(es.border)
                        .child(
                            text(SharedString::from(format!("网关错误：{err}")))
                                .text_size(ui_font)
                                .text_color(es.ink),
                        ),
                )
            },
        )
        .child(
            view()
                .w_full()
                .p(px(10.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(
                    view()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            text(SharedString::from(format!("本机端点：{endpoint_url}")))
                                .font_family(mono_stack.clone())
                                .text_size(mono_font)
                                .text_color(theme.text)
                                .truncate(),
                        )
                        .child(with_neutral_focus(
                            view()
                                .test_id("settings-mcp-copy-endpoint")
                                .h(px(32.))
                                .px(px(10.))
                                .rounded(theme.r_control)
                                .bg(theme.panel)
                                .border_1()
                                .border_color(theme.line_strong)
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .on_press(move || {
                                    copy_text_with_feedback(
                                        &store_ep,
                                        "copy-mcp-endpoint",
                                        &ep_copy,
                                        "已复制本机 MCP 端点",
                                    );
                                })
                                .child(text("复制端点").text_size(ui_font).text_color(theme.text)),
                            theme,
                        )),
                )
                .child(
                    view()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            text("监听端口")
                                .text_size(ui_font)
                                .text_color(theme.text_muted),
                        )
                        .child(
                            input()
                                .test_id("settings-mcp-port-input")
                                .w(px(160.))
                                .h(px(36.))
                                .px(px(10.))
                                .rounded(theme.r_control)
                                .bg(theme.panel)
                                .border_1()
                                .border_color(theme.line_strong)
                                .text_size(ui_font)
                                .text_color(theme.text)
                                .placeholder("41235")
                                .value(port_draft)
                                .on_change(move |next: &str| {
                                    rt_port_edit
                                        .peers
                                        .borrow_mut()
                                        .mcp_port_guard
                                        .on_user_edit(next.to_owned());
                                    rt_port_edit.bump_local();
                                }),
                        )
                        .child(with_neutral_focus(
                            view()
                                .test_id("settings-mcp-save-port")
                                .h(px(36.))
                                .px(px(12.))
                                .rounded(theme.r_control)
                                .bg(theme.ink)
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .on_press(move || {
                                    let _ = save_mcp_bridge_port(&cx_port, &rt_port);
                                })
                                .child(
                                    text("保存端口")
                                        .text_size(ui_font)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.ink_fg),
                                ),
                            theme,
                        )),
                ),
        );

    // Card 2: Auth & Permissions
    let has_token = !mcp.bearer_token.trim().is_empty();
    let displayed_token = if token_revealed && has_token {
        mcp.bearer_token.clone()
    } else {
        mask_mcp_bearer_token(&mcp.bearer_token)
    };
    let rt_vis = Rc::clone(runtime);
    let store_tok = Rc::clone(&cx.store);
    let raw_tok = mcp.bearer_token.clone();
    let rt_rot_req = Rc::clone(runtime);
    let rt_rot_cancel = Rc::clone(runtime);
    let cx_rot_ok = cx.clone();
    let rt_rot_ok = Rc::clone(runtime);
    let cx_turn = cx.clone();
    let next_turn = !mcp.allow_user_turn_trigger;

    let mut auth_card = view()
        .test_id("settings-mcp-auth-card")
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
            text("访问鉴权与写入权限")
                .text_size(title_font)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text),
        )
        .child(
            view()
                .w_full()
                .p(px(10.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    text(SharedString::from(format!(
                        "Bearer Token：{displayed_token}"
                    )))
                    .font_family(mono_stack.clone())
                    .text_size(mono_font)
                    .text_color(theme.text)
                    .truncate(),
                )
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .gap(px(6.))
                        .child(with_neutral_focus(
                            view()
                                .test_id("settings-mcp-toggle-token-visibility")
                                .h(px(32.))
                                .px(px(10.))
                                .rounded(theme.r_control)
                                .bg(theme.panel)
                                .border_1()
                                .border_color(theme.line_strong)
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .on_press(move || {
                                    {
                                        let mut st = rt_vis.peers.borrow_mut();
                                        st.mcp_token_revealed = !st.mcp_token_revealed;
                                    }
                                    rt_vis.bump_local();
                                })
                                .child(
                                    text(if token_revealed { "隐藏" } else { "显示" })
                                        .text_size(ui_font)
                                        .text_color(theme.text),
                                ),
                            theme,
                        ))
                        .when(has_token, |r| {
                            r.child(with_neutral_focus(
                                view()
                                    .test_id("settings-mcp-copy-token")
                                    .h(px(32.))
                                    .px(px(10.))
                                    .rounded(theme.r_control)
                                    .bg(theme.panel)
                                    .border_1()
                                    .border_color(theme.line_strong)
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .on_press(move || {
                                        copy_text_with_feedback(
                                            &store_tok,
                                            "copy-mcp-token",
                                            &raw_tok,
                                            "已复制 MCP Bearer Token",
                                        );
                                    })
                                    .child(text("复制").text_size(ui_font).text_color(theme.text)),
                                theme,
                            ))
                        })
                        .child(with_neutral_focus(
                            view()
                                .test_id("settings-mcp-rotate-token")
                                .h(px(32.))
                                .px(px(10.))
                                .rounded(theme.r_control)
                                .bg(theme.panel)
                                .border_1()
                                .border_color(theme.signal_pending.opacity(0.5))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .on_press(move || {
                                    rt_rot_req.peers.borrow_mut().pending_rotate_mcp_token = true;
                                    rt_rot_req.bump_local();
                                })
                                .child(
                                    text("轮换 Token")
                                        .text_size(ui_font)
                                        .text_color(theme.signal_pending_ink),
                                ),
                            theme,
                        )),
                ),
        );

    if pending_rotate {
        let warn = theme.signal(SignalPriority::Pending);
        auth_card = auth_card.child(
            view()
                .test_id("settings-mcp-rotate-confirm")
                .p(px(10.))
                .rounded(theme.r_control)
                .bg(warn.bg)
                .border_1()
                .border_color(warn.border)
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    text("确认立即轮换 Bearer Token？旧 Token 将立刻失效，外部 MCP 客户端需更新配置。")
                        .text_size(ui_font)
                        .text_color(theme.text),
                )
                .child(
                    view()
                        .flex()
                        .flex_row()
                        .gap(px(6.))
                        .child(with_neutral_focus(
                            view()
                                .test_id("settings-mcp-rotate-cancel")
                                .h(px(32.))
                                .px(px(10.))
                                .rounded(theme.r_control)
                                .bg(theme.panel)
                                .border_1()
                                .border_color(theme.line_strong)
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .on_press(move || {
                                    rt_rot_cancel.peers.borrow_mut().pending_rotate_mcp_token =
                                        false;
                                    rt_rot_cancel.bump_local();
                                })
                                .child(text("取消").text_size(ui_font).text_color(theme.text)),
                            theme,
                        ))
                        .child(with_neutral_focus(
                            view()
                                .test_id("settings-mcp-rotate-confirm-btn")
                                .h(px(32.))
                                .px(px(12.))
                                .rounded(theme.r_control)
                                .bg(theme.signal_pending)
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .on_press(move || {
                                    {
                                        let mut st = rt_rot_ok.peers.borrow_mut();
                                        st.pending_rotate_mcp_token = false;
                                        st.mcp_token_revealed = false;
                                    }
                                    cx_rot_ok.dispatch(UiIntent::DispatchCore(Box::new(
                                        UiCommand::RotateMcpBridgeToken,
                                    )));
                                    rt_rot_ok.bump_local();
                                })
                                .child(
                                    text("确认轮换")
                                        .text_size(ui_font)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(Hsla::from(rgb(0xFFFFFF))),
                                ),
                            theme,
                        )),
                ),
        );
    }

    auth_card = auth_card.child(
        view()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                text("允许外部 MCP 客户端通过 send_user_turn 触发本地引擎执行")
                    .text_size(ui_font)
                    .text_color(theme.text_muted),
            )
            .child(with_neutral_focus(
                view()
                    .test_id("settings-mcp-allow-user-turn")
                    .h(px(32.))
                    .px(px(12.))
                    .rounded(theme.r_control)
                    .bg(if mcp.allow_user_turn_trigger {
                        theme.signal(SignalPriority::Pending).bg
                    } else {
                        theme.inset
                    })
                    .border_1()
                    .border_color(if mcp.allow_user_turn_trigger {
                        theme.signal(SignalPriority::Pending).border
                    } else {
                        theme.line_strong
                    })
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .on_press(move || {
                        cx_turn.dispatch(UiIntent::DispatchCore(Box::new(
                            UiCommand::ConfigureMcpBridge {
                                enabled: None,
                                port: None,
                                allow_user_turn_trigger: Some(next_turn),
                            },
                        )));
                    })
                    .child(
                        text(if mcp.allow_user_turn_trigger {
                            "已允许"
                        } else {
                            "已禁止（推荐）"
                        })
                        .text_size(ui_font)
                        .text_color(theme.text),
                    ),
                theme,
            )),
    );

    // Card 3: Quick Connect Snippets (zero secret leak)
    let funnel_cmd = format_mcp_tailscale_funnel_command(mcp.port);
    let dot_prompt = build_mcp_dot_subscription_prompt();
    let client_json = build_mcp_generic_client_json(mcp.port);
    let store_f = Rc::clone(&cx.store);
    let store_d = Rc::clone(&cx.store);
    let store_j = Rc::clone(&cx.store);
    let funnel_c = funnel_cmd.clone();

    let quick_card = view()
        .test_id("settings-mcp-quick-connect-card")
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
            text("快捷接入模板（不含真实 Token）")
                .text_size(title_font)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text),
        )
        .child(
            view()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(8.))
                .child(with_neutral_focus(
                    view()
                        .test_id("settings-mcp-copy-funnel")
                        .h(px(32.))
                        .px(px(10.))
                        .rounded(theme.r_control)
                        .bg(theme.inset)
                        .border_1()
                        .border_color(theme.line_strong)
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .on_press(move || {
                            copy_text_with_feedback(
                                &store_f,
                                "copy-mcp-funnel",
                                &funnel_c,
                                "已复制 Tailscale Funnel 命令",
                            );
                        })
                        .child(
                            text(SharedString::from(format!("复制：{funnel_cmd}")))
                                .font_family(mono_stack.clone())
                                .text_size(mono_font)
                                .text_color(theme.text),
                        ),
                    theme,
                ))
                .child(with_neutral_focus(
                    view()
                        .test_id("settings-mcp-copy-dot-prompt")
                        .h(px(32.))
                        .px(px(10.))
                        .rounded(theme.r_control)
                        .bg(theme.inset)
                        .border_1()
                        .border_color(theme.line_strong)
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .on_press(move || {
                            copy_text_with_feedback(
                                &store_d,
                                "copy-mcp-dot-prompt",
                                &dot_prompt,
                                "已复制 Dot 订阅指引 Prompt",
                            );
                        })
                        .child(
                            text("复制 Dot 订阅指引")
                                .text_size(ui_font)
                                .text_color(theme.text),
                        ),
                    theme,
                ))
                .child(with_neutral_focus(
                    view()
                        .test_id("settings-mcp-copy-json")
                        .h(px(32.))
                        .px(px(10.))
                        .rounded(theme.r_control)
                        .bg(theme.inset)
                        .border_1()
                        .border_color(theme.line_strong)
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .on_press(move || {
                            copy_text_with_feedback(
                                &store_j,
                                "copy-mcp-json",
                                &client_json,
                                "已复制通用 MCP JSON 配置",
                            );
                        })
                        .child(
                            text("复制通用 JSON 配置")
                                .text_size(ui_font)
                                .text_color(theme.text),
                        ),
                    theme,
                )),
        );

    // Card 4: Subscriptions
    let mut subs_card = view()
        .test_id("settings-mcp-subscriptions-card")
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
            text(SharedString::from(format!(
                "活跃 Webhook 订阅（{}）",
                mcp.subscriptions.len()
            )))
            .text_size(title_font)
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.text),
        );

    if mcp.subscriptions.is_empty() {
        subs_card = subs_card.child(
            text("暂无外部 Webhook 事件订阅。")
                .text_size(ui_font)
                .text_color(theme.text_faint),
        );
    } else {
        for (idx, sub) in mcp.subscriptions.iter().enumerate() {
            let cx_rm = cx.clone();
            let sid = sub.subscription_id.clone();
            let expiry = format_mcp_subscription_expiry(sub.expires_at_ms, now_ms);
            subs_card = subs_card.child(
                view()
                    .test_id(&format!("settings-mcp-sub-{idx}"))
                    .w_full()
                    .p(px(10.))
                    .rounded(theme.r_control)
                    .bg(theme.inset)
                    .border_1()
                    .border_color(theme.line)
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        view()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                text(SharedString::from(format!(
                                    "{} → {} ({expiry})",
                                    sub.event_name, sub.callback_host
                                )))
                                .font_family(mono_stack.clone())
                                .text_size(mono_font)
                                .text_color(theme.text),
                            )
                            .child(
                                text(SharedString::from(format!(
                                    "过滤：{} · ID {}",
                                    sub.filter_summary, sub.subscription_id
                                )))
                                .font_family(mono_stack.clone())
                                .text_size(mono_font)
                                .text_color(theme.text_faint),
                            ),
                    )
                    .child(with_neutral_focus(
                        view()
                            .test_id(&format!("settings-mcp-sub-rm-{idx}"))
                            .h(px(30.))
                            .px(px(10.))
                            .rounded(theme.r_control)
                            .bg(theme.panel)
                            .border_1()
                            .border_color(theme.signal_error.opacity(0.45))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .on_press(move || {
                                cx_rm.dispatch(UiIntent::DispatchCore(Box::new(
                                    UiCommand::RemoveMcpBridgeSubscription {
                                        subscription_id: sid.clone(),
                                    },
                                )));
                            })
                            .child(
                                text("移除")
                                    .text_size(ui_font)
                                    .text_color(theme.signal_error_ink),
                            ),
                        theme,
                    )),
            );
        }
    }

    view()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(14.))
        .child(status_card)
        .child(auth_card)
        .child(quick_card)
        .child(subs_card)
        .into_element()
}
