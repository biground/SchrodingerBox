//! Shared data types for the Pocket4D external MCP Gateway (`WO-137A`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Default localhost port for the MCP Streamable HTTP gateway.
pub const DEFAULT_MCP_BRIDGE_PORT: u16 = 41235;
/// Default subscription TTL (24 hours in milliseconds).
pub const DEFAULT_MCP_SUBSCRIPTION_TTL_MS: i64 = 24 * 60 * 60 * 1000;
/// Maximum allowed subscription TTL (7 days in milliseconds).
pub const MAX_MCP_SUBSCRIPTION_TTL_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// Minimum allowed subscription TTL (10 seconds in milliseconds).
pub const MIN_MCP_SUBSCRIPTION_TTL_MS: i64 = 10 * 1000;
/// Default MCP protocol version advertised by the gateway.
pub const DEFAULT_MCP_PROTOCOL_VERSION: &str = "2026-07-28";
/// Transcript item ID prefix tagging replies written by `p4d_reply_thread` (`external_reply` mode)
/// so the outbound event bridge skips them and prevents `p4d.message.created` feedback loops.
pub const MCP_EXTERNAL_REPLY_ID_PREFIX: &str = "mcp-ext-";

/// Supported MCP gateway event names.
pub const MCP_EVENT_MESSAGE_CREATED: &str = "p4d.message.created";
pub const MCP_EVENT_THREAD_COMPLETED: &str = "p4d.thread.completed";
pub const MCP_EVENT_APPROVAL_REQUIRED: &str = "p4d.approval.required";

/// Legacy MCP gateway event names retained for backward-compatible subscription matching.
pub const LEGACY_MCP_EVENT_MESSAGE_CREATED: &str = "sb.message.created";
pub const LEGACY_MCP_EVENT_THREAD_COMPLETED: &str = "sb.thread.completed";
pub const LEGACY_MCP_EVENT_APPROVAL_REQUIRED: &str = "sb.approval.required";

/// Maps a canonical (`p4d.*`) or legacy (`sb.*`) MCP event name to its canonical `p4d.*` form.
pub fn canonical_mcp_event_name(raw: &str) -> Option<&'static str> {
    match raw.trim() {
        MCP_EVENT_MESSAGE_CREATED | LEGACY_MCP_EVENT_MESSAGE_CREATED => {
            Some(MCP_EVENT_MESSAGE_CREATED)
        }
        MCP_EVENT_THREAD_COMPLETED | LEGACY_MCP_EVENT_THREAD_COMPLETED => {
            Some(MCP_EVENT_THREAD_COMPLETED)
        }
        MCP_EVENT_APPROVAL_REQUIRED | LEGACY_MCP_EVENT_APPROVAL_REQUIRED => {
            Some(MCP_EVENT_APPROVAL_REQUIRED)
        }
        _ => None,
    }
}

/// Persisted MCP gateway configuration stored in SQLite `app_preferences`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpBridgeConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_mcp_bridge_port")]
    pub port: u16,
    #[serde(default)]
    pub bearer_token: String,
    #[serde(default)]
    pub allow_user_turn_trigger: bool,
}

const fn default_mcp_bridge_port() -> u16 {
    DEFAULT_MCP_BRIDGE_PORT
}

impl Default for McpBridgeConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            port: DEFAULT_MCP_BRIDGE_PORT,
            bearer_token: String::new(),
            allow_user_turn_trigger: false,
        }
    }
}

/// Optional filter criteria persisted as JSON on `mcp_event_subscriptions.filter_json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpEventFilter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mention: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

impl McpEventFilter {
    /// Produces a concise human-readable filter summary for UI snapshots.
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if let Some(ws) = self.workspace_id.as_deref().filter(|s| !s.is_empty()) {
            parts.push(format!("workspace={ws}"));
        }
        if let Some(tid) = self.thread_id.as_deref().filter(|s| !s.is_empty()) {
            parts.push(format!("thread={tid}"));
        }
        if let Some(role) = self.role.as_deref().filter(|s| !s.is_empty()) {
            parts.push(format!("role={role}"));
        }
        if let Some(mention) = self.mention.as_deref().filter(|s| !s.is_empty()) {
            parts.push(format!("mention={mention}"));
        }
        if parts.is_empty() {
            "all".to_string()
        } else {
            parts.join(", ")
        }
    }
}

/// Full SQLite row for an active MCP webhook event subscription.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpEventSubscriptionRecord {
    pub subscription_id: String,
    pub event_name: String,
    pub filter_json: String,
    pub callback_url: String,
    pub secret: String,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
}

impl McpEventSubscriptionRecord {
    pub fn parsed_filter(&self) -> McpEventFilter {
        serde_json::from_str::<McpEventFilter>(&self.filter_json).unwrap_or_default()
    }

    /// Converts this full record into a redacted summary safe for UI snapshots (never exposes `secret`).
    pub fn to_redacted_summary(&self) -> McpBridgeSubscriptionSummary {
        let filter = self.parsed_filter();
        McpBridgeSubscriptionSummary {
            subscription_id: self.subscription_id.clone(),
            event_name: self.event_name.clone(),
            callback_host: extract_callback_host(&self.callback_url),
            filter_summary: filter.summary(),
            created_at_ms: self.created_at_ms,
            expires_at_ms: self.expires_at_ms,
        }
    }
}

/// Redacted subscription metadata exposed in [`McpBridgeStatusSnapshot`] (NEVER contains `secret`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpBridgeSubscriptionSummary {
    pub subscription_id: String,
    pub event_name: String,
    pub callback_host: String,
    pub filter_summary: String,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
}

/// Control-plane status snapshot exposed to GPUI Settings UI (`WO-137B`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpBridgeStatusSnapshot {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen_addr: Option<String>,
    #[serde(default = "default_mcp_bridge_port")]
    pub port: u16,
    #[serde(default)]
    pub bearer_token: String,
    #[serde(default)]
    pub allow_user_turn_trigger: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub subscriptions: Vec<McpBridgeSubscriptionSummary>,
}

impl Default for McpBridgeStatusSnapshot {
    fn default() -> Self {
        Self {
            enabled: false,
            running: false,
            listen_addr: None,
            port: DEFAULT_MCP_BRIDGE_PORT,
            bearer_token: String::new(),
            allow_user_turn_trigger: false,
            last_error: None,
            subscriptions: Vec::new(),
        }
    }
}

/// Reply mode supported by the `p4d_reply_thread` MCP tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpReplyMode {
    #[default]
    ExternalReply,
    SendUserTurn,
}

impl McpReplyMode {
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        match raw.map(str::trim).filter(|s| !s.is_empty()) {
            None | Some("external_reply") => Ok(Self::ExternalReply),
            Some("send_user_turn") => Ok(Self::SendUserTurn),
            Some(other) => Err(format!(
                "unsupported mode '{other}' (expected 'external_reply' or 'send_user_turn')"
            )),
        }
    }
}

/// Internal control-plane requests dispatched from the async MCP HTTP server to `CoreWorker`.
#[derive(Debug, Clone, PartialEq)]
pub enum McpBridgeAction {
    ListWorkspaces,
    ListThreads {
        workspace_id: Option<String>,
        limit: usize,
    },
    ReadThread {
        thread_id: String,
        after_seq: Option<i64>,
        limit: usize,
        max_bytes: usize,
    },
    ReplyThread {
        thread_id: String,
        text: String,
        source_label: String,
        mode: McpReplyMode,
    },
    SaveSubscription(McpEventSubscriptionRecord),
    RemoveSubscription {
        subscription_id: String,
    },
    LookupThreadWorkspace {
        thread_id: String,
    },
}

/// Structured reply returned by `CoreWorker` for [`McpBridgeAction`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpBridgeActionReply {
    pub ok: bool,
    pub error_code: Option<i32>,
    pub error_message: Option<String>,
    pub result: Option<Value>,
}

impl McpBridgeActionReply {
    pub fn ok(result: Value) -> Self {
        Self {
            ok: true,
            error_code: None,
            error_message: None,
            result: Some(result),
        }
    }

    pub fn err(code: i32, message: impl Into<String>) -> Self {
        Self {
            ok: false,
            error_code: Some(code),
            error_message: Some(message.into()),
            result: None,
        }
    }
}

/// Extracts a safe `host[:port]` display label from a webhook callback URL without path/query.
pub fn extract_callback_host(raw_url: &str) -> String {
    let trimmed = raw_url.trim();
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let without_userinfo = authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority);
    if without_userinfo.is_empty() {
        "unknown".to_string()
    } else {
        without_userinfo.to_string()
    }
}
