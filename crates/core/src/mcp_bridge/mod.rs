//! Pocket4D generic external MCP Streamable HTTP + Events Webhook Gateway (`WO-137A`).
//!
//! Default-off (`enabled: false`), strictly bound to `127.0.0.1:<port>`, protected by
//! constant-time Bearer token verification (`constant_time_eq`), SSRF-hardened webhook
//! subscriptions, and Standard Webhooks HMAC-SHA256 delivery.

pub mod events;
pub mod server;
pub mod types;
pub mod webhook;

use std::sync::atomic::{AtomicU64, Ordering};

use base64::Engine as _;
use ring::rand::{SecureRandom, SystemRandom};

pub use events::McpBridgeEventBridge;
pub use server::{McpBridgeServerHandle, McpBridgeSharedState, start_mcp_bridge_server};
pub use types::{
    DEFAULT_MCP_BRIDGE_PORT, DEFAULT_MCP_PROTOCOL_VERSION, DEFAULT_MCP_SUBSCRIPTION_TTL_MS,
    LEGACY_MCP_EVENT_APPROVAL_REQUIRED, LEGACY_MCP_EVENT_MESSAGE_CREATED,
    LEGACY_MCP_EVENT_THREAD_COMPLETED, MAX_MCP_SUBSCRIPTION_TTL_MS, MCP_EVENT_APPROVAL_REQUIRED,
    MCP_EVENT_MESSAGE_CREATED, MCP_EVENT_THREAD_COMPLETED, MCP_EXTERNAL_REPLY_ID_PREFIX,
    MIN_MCP_SUBSCRIPTION_TTL_MS, McpBridgeAction, McpBridgeActionReply, McpBridgeConfig,
    McpBridgeStatusSnapshot, McpBridgeSubscriptionSummary, McpEventFilter,
    McpEventSubscriptionRecord, McpReplyMode, canonical_mcp_event_name, extract_callback_host,
};
pub use webhook::{
    LoopbackTestWebhookClient, ProductionWebhookClient, WebhookDeliveryClient, WebhookHttpResponse,
    is_forbidden_ip, parse_webhook_url_for_loopback_test, sign_standard_webhook,
    validate_webhook_url, verify_standard_webhook_signature,
};

static MCP_UNIQUE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Constant-time byte-slice equality helper avoiding short-circuit branches.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Generates a 256-bit high-entropy URL-safe bearer token using `ring::rand::SystemRandom`.
pub fn generate_mcp_bearer_token() -> String {
    let mut bytes = [0u8; 32];
    let rng = SystemRandom::new();
    rng.fill(&mut bytes)
        .expect("OS CSPRNG failed while generating MCP bearer token");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Generates a Standard Webhooks signing secret (`whsec_` + base64(32 random bytes)).
pub fn generate_webhook_secret() -> String {
    let mut bytes = [0u8; 32];
    let rng = SystemRandom::new();
    rng.fill(&mut bytes)
        .expect("OS CSPRNG failed while generating webhook secret");
    format!(
        "whsec_{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    )
}

/// Generates a high-entropy random challenge string for webhook callback verification.
pub fn generate_verification_challenge() -> String {
    let mut bytes = [0u8; 24];
    let rng = SystemRandom::new();
    rng.fill(&mut bytes)
        .expect("OS CSPRNG failed while generating webhook challenge");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Generates a unique subscription ID (`sub_<random>`).
pub fn generate_subscription_id() -> String {
    let mut bytes = [0u8; 16];
    let rng = SystemRandom::new();
    rng.fill(&mut bytes)
        .expect("OS CSPRNG failed while generating subscription id");
    format!(
        "sub_{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    )
}

/// Generates a unique event ID (`evt_<seq>_<random>`).
pub fn generate_event_id() -> String {
    let seq = MCP_UNIQUE_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut bytes = [0u8; 12];
    let rng = SystemRandom::new();
    rng.fill(&mut bytes)
        .expect("OS CSPRNG failed while generating event id");
    format!(
        "evt_{seq}_{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    )
}

/// Formats a Unix epoch timestamp in milliseconds as an RFC 3339 UTC string
/// (`YYYY-MM-DDTHH:MM:SS.mmmZ`) without external datetime crates.
pub fn format_rfc3339_utc_ms(epoch_ms: i64) -> String {
    let secs = epoch_ms.div_euclid(1000);
    let millis = epoch_ms.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z"
    )
}

/// Howard Hinnant's civil-from-days algorithm converting Unix epoch days to `(year, month, day)`.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32)
}
