//! Pure-tokio Streamable HTTP MCP Server (`127.0.0.1:<port>` only, constant-time Bearer auth,
//! JSON-RPC 2.0 `initialize`, `ping`, `tools/list`, `tools/call`, `events/list`,
//! `events/subscribe`, `events/unsubscribe`).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

use crate::command::SequencedEvent;
use crate::control::{ControlClient, ControlRequest, ControlResponse, EventSubscriptionRegistry};
use crate::delegation::{DEFAULT_THREAD_READ_MESSAGES_MAX_BYTES, MAX_THREAD_READ_MESSAGES_MAX_BYTES};
use crate::store::unix_epoch_ms;

use super::events::McpBridgeEventBridge;
use super::types::{
    DEFAULT_MCP_PROTOCOL_VERSION, DEFAULT_MCP_SUBSCRIPTION_TTL_MS, MAX_MCP_SUBSCRIPTION_TTL_MS,
    MCP_EVENT_APPROVAL_REQUIRED, MCP_EVENT_MESSAGE_CREATED, MCP_EVENT_THREAD_COMPLETED,
    MIN_MCP_SUBSCRIPTION_TTL_MS, McpBridgeAction, McpEventFilter, McpEventSubscriptionRecord,
    McpReplyMode,
};
use super::webhook::{ProductionWebhookClient, WebhookDeliveryClient};
use super::{
    constant_time_eq, format_rfc3339_utc_ms, generate_subscription_id,
    generate_verification_challenge, generate_webhook_secret,
};

const MAX_HTTP_REQUEST_LINE_BYTES: usize = 8 * 1024;
const MAX_HTTP_HEADER_BYTES: usize = 32 * 1024;
const MAX_HTTP_CHUNK_LINE_BYTES: usize = 256;
const MAX_HTTP_BODY_BYTES: usize = 2 * 1024 * 1024;
const HTTP_READ_TIMEOUT: Duration = Duration::from_secs(15);
const CHALLENGE_VERIFY_TIMEOUT: Duration = Duration::from_secs(10);
const SERVER_STOP_WAIT_TIMEOUT: Duration = Duration::from_millis(500);

/// Live mutable runtime state shared between `CoreWorker`, the HTTP server, and the event bridge.
pub struct McpBridgeSharedState {
    bearer_token: RwLock<String>,
    allow_user_turn_trigger: AtomicBool,
    subscriptions: RwLock<Vec<McpEventSubscriptionRecord>>,
    webhook_client: RwLock<Arc<dyn WebhookDeliveryClient>>,
}

impl McpBridgeSharedState {
    pub fn new(
        bearer_token: String,
        allow_user_turn_trigger: bool,
        initial_subscriptions: Vec<McpEventSubscriptionRecord>,
        webhook_client: Option<Arc<dyn WebhookDeliveryClient>>,
    ) -> Self {
        Self {
            bearer_token: RwLock::new(bearer_token),
            allow_user_turn_trigger: AtomicBool::new(allow_user_turn_trigger),
            subscriptions: RwLock::new(initial_subscriptions),
            webhook_client: RwLock::new(
                webhook_client.unwrap_or_else(|| Arc::new(ProductionWebhookClient)),
            ),
        }
    }

    pub fn set_bearer_token(&self, token: String) {
        if let Ok(mut guard) = self.bearer_token.write() {
            *guard = token;
        }
    }

    pub fn set_allow_user_turn_trigger(&self, allow: bool) {
        self.allow_user_turn_trigger.store(allow, Ordering::Release);
    }

    pub fn allow_user_turn_trigger(&self) -> bool {
        self.allow_user_turn_trigger.load(Ordering::Acquire)
    }

    pub fn set_webhook_client(&self, client: Arc<dyn WebhookDeliveryClient>) {
        if let Ok(mut guard) = self.webhook_client.write() {
            *guard = client;
        }
    }

    pub fn webhook_client(&self) -> Arc<dyn WebhookDeliveryClient> {
        self.webhook_client
            .read()
            .map(|g| Arc::clone(&*g))
            .unwrap_or_else(|_| Arc::new(ProductionWebhookClient))
    }

    pub fn replace_subscriptions(&self, subs: Vec<McpEventSubscriptionRecord>) {
        if let Ok(mut guard) = self.subscriptions.write() {
            *guard = subs;
        }
    }

    pub fn upsert_subscription(&self, sub: McpEventSubscriptionRecord) {
        if let Ok(mut guard) = self.subscriptions.write() {
            guard.retain(|existing| existing.subscription_id != sub.subscription_id);
            guard.push(sub);
        }
    }

    pub fn remove_subscription(&self, subscription_id: &str) -> bool {
        if let Ok(mut guard) = self.subscriptions.write() {
            let before = guard.len();
            guard.retain(|existing| existing.subscription_id != subscription_id);
            return guard.len() < before;
        }
        false
    }

    pub fn list_active_subscriptions(&self, now_ms: i64) -> Vec<McpEventSubscriptionRecord> {
        self.subscriptions
            .read()
            .map(|guard| {
                guard
                    .iter()
                    .filter(|s| s.expires_at_ms > now_ms)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Constant-time Bearer token check with RFC 9110 case-insensitive scheme matching.
    pub fn verify_bearer_header(&self, auth_header: Option<&str>) -> bool {
        let Some(raw) = auth_header.map(str::trim) else {
            return false;
        };
        let Some((scheme, rest)) = raw.split_once(|c: char| c.is_ascii_whitespace()) else {
            return false;
        };
        if !scheme.eq_ignore_ascii_case("bearer") {
            return false;
        }
        let candidate = rest.trim();
        let Ok(guard) = self.bearer_token.read() else {
            return false;
        };
        let expected = guard.as_str();
        if expected.is_empty() || candidate.is_empty() {
            return false;
        }
        constant_time_eq(candidate.as_bytes(), expected.as_bytes())
    }
}

/// Running MCP HTTP server + sidecar event bridge handle owned by `CoreWorker`.
pub struct McpBridgeServerHandle {
    pub listen_addr: SocketAddr,
    pub shared: Arc<McpBridgeSharedState>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    accept_done_rx: Option<flume::Receiver<()>>,
    event_bridge: McpBridgeEventBridge,
}

impl McpBridgeServerHandle {
    pub fn stop(&mut self) {
        self.event_bridge.stop();
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        // Wait briefly for the accept task to exit and drop its `TcpListener` so an immediate
        // hot-rebind on the same port does not hit `EADDRINUSE`.
        if let Some(rx) = self.accept_done_rx.take() {
            let _ = rx.recv_timeout(SERVER_STOP_WAIT_TIMEOUT);
        }
    }
}

impl Drop for McpBridgeServerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Binds `127.0.0.1:<port>` on the provided Tokio runtime handle and spawns both the HTTP server
/// accept loop and the sidecar event bridge.
pub async fn start_mcp_bridge_server(
    port: u16,
    shared: Arc<McpBridgeSharedState>,
    control: ControlClient,
    subscriptions: EventSubscriptionRegistry<SequencedEvent>,
) -> Result<McpBridgeServerHandle, String> {
    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let listener = TcpListener::bind(bind_addr)
        .await
        .map_err(|err| format!("failed to bind MCP gateway on {bind_addr}: {err}"))?;
    let listen_addr = listener
        .local_addr()
        .map_err(|err| format!("failed to query MCP gateway local_addr: {err}"))?;

    let event_bridge =
        McpBridgeEventBridge::spawn(subscriptions, control.clone(), Arc::clone(&shared));
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
    let (accept_done_tx, accept_done_rx) = flume::bounded::<()>(1);
    let accept_shared = Arc::clone(&shared);

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => {
                    break;
                }
                accept_res = listener.accept() => {
                    match accept_res {
                        Ok((stream, _peer)) => {
                            let conn_shared = Arc::clone(&accept_shared);
                            let conn_control = control.clone();
                            tokio::spawn(async move {
                                handle_http_connection(stream, conn_shared, conn_control).await;
                            });
                        }
                        Err(err) => {
                            eprintln!("[mcp_bridge] accept error: {err}");
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                    }
                }
            }
        }
        drop(listener);
        let _ = accept_done_tx.send(());
    });

    Ok(McpBridgeServerHandle {
        listen_addr,
        shared,
        shutdown_tx: Some(shutdown_tx),
        accept_done_rx: Some(accept_done_rx),
        event_bridge,
    })
}

struct HttpRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

async fn handle_http_connection(
    mut stream: TcpStream,
    shared: Arc<McpBridgeSharedState>,
    control: ControlClient,
) {
    let req = match tokio::time::timeout(HTTP_READ_TIMEOUT, read_http_request(&mut stream)).await {
        Ok(Ok(req)) => req,
        Ok(Err((status, reason, msg))) => {
            let _ = write_json_response(&mut stream, status, reason, &json!({ "error": msg })).await;
            return;
        }
        Err(_) => {
            let _ = write_json_response(
                &mut stream,
                408,
                "Request Timeout",
                &json!({ "error": "request read timed out" }),
            )
            .await;
            return;
        }
    };

    let path_only = req.path.split('?').next().unwrap_or(req.path.as_str());
    match (req.method.as_str(), path_only) {
        ("GET", "/health") => {
            let _ = write_json_response(&mut stream, 200, "OK", &json!({ "ok": true })).await;
        }
        ("POST", "/mcp") => {
            let auth = req.headers.get("authorization").map(String::as_str);
            if !shared.verify_bearer_header(auth) {
                let _ = write_unauthorized_response(&mut stream).await;
                return;
            }
            handle_mcp_post(&mut stream, &req.body, &shared, &control).await;
        }
        (_, "/health") | (_, "/mcp") => {
            let _ = write_json_response(
                &mut stream,
                405,
                "Method Not Allowed",
                &json!({ "error": "method not allowed" }),
            )
            .await;
        }
        _ => {
            let _ = write_json_response(
                &mut stream,
                404,
                "Not Found",
                &json!({ "error": "not found" }),
            )
            .await;
        }
    }
}

enum BoundedLineError {
    TooLong,
    InvalidUtf8,
    Io(std::io::Error),
}

/// Reads a single `\n`-terminated line while strictly enforcing `max_bytes` during reading so an
/// unauthenticated client sending an unbounded line without `\n` cannot exhaust memory.
async fn read_line_bounded<R: AsyncBufReadExt + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<(String, usize)>, BoundedLineError> {
    if max_bytes == 0 {
        return Err(BoundedLineError::TooLong);
    }
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf().await.map_err(BoundedLineError::Io)?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            let len = buf.len();
            let text = String::from_utf8(buf).map_err(|_| BoundedLineError::InvalidUtf8)?;
            return Ok(Some((text, len)));
        }

        let remaining = max_bytes.saturating_sub(buf.len());
        let scan_len = available.len().min(remaining);
        if let Some(rel_nl) = available[..scan_len].iter().position(|&b| b == b'\n') {
            let take = rel_nl + 1;
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            let len = buf.len();
            let text = String::from_utf8(buf).map_err(|_| BoundedLineError::InvalidUtf8)?;
            return Ok(Some((text, len)));
        }

        buf.extend_from_slice(&available[..scan_len]);
        reader.consume(scan_len);
        if buf.len() >= max_bytes {
            return Err(BoundedLineError::TooLong);
        }
    }
}

async fn read_http_request(
    stream: &mut TcpStream,
) -> Result<HttpRequest, (u16, &'static str, String)> {
    let mut reader = BufReader::new(stream);
    let (req_line, req_line_bytes) =
        match read_line_bounded(&mut reader, MAX_HTTP_REQUEST_LINE_BYTES).await {
            Ok(Some(pair)) => pair,
            Ok(None) => return Err((400, "Bad Request", "empty request".into())),
            Err(BoundedLineError::TooLong) => {
                return Err((
                    431,
                    "Request Header Fields Too Large",
                    "request line exceeds 8 KiB limit".into(),
                ));
            }
            Err(BoundedLineError::InvalidUtf8) => {
                return Err((400, "Bad Request", "request line is not valid UTF-8".into()));
            }
            Err(BoundedLineError::Io(err)) => {
                return Err((400, "Bad Request", format!("read error: {err}")));
            }
        };

    let mut parts = req_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| (400, "Bad Request", "missing HTTP method".into()))?
        .to_ascii_uppercase();
    let path = parts
        .next()
        .ok_or_else(|| (400, "Bad Request", "missing HTTP path".into()))?
        .to_string();

    let mut headers = HashMap::new();
    let mut total_header_bytes = req_line_bytes;
    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;

    loop {
        let remaining = MAX_HTTP_HEADER_BYTES.saturating_sub(total_header_bytes);
        if remaining == 0 {
            return Err((
                431,
                "Request Header Fields Too Large",
                "headers exceed 32 KiB limit".into(),
            ));
        }
        let (line, read) = match read_line_bounded(&mut reader, remaining).await {
            Ok(Some(pair)) => pair,
            Ok(None) => break,
            Err(BoundedLineError::TooLong) => {
                return Err((
                    431,
                    "Request Header Fields Too Large",
                    "headers exceed 32 KiB limit".into(),
                ));
            }
            Err(BoundedLineError::InvalidUtf8) => {
                return Err((400, "Bad Request", "header line is not valid UTF-8".into()));
            }
            Err(BoundedLineError::Io(err)) => {
                return Err((400, "Bad Request", format!("header read error: {err}")));
            }
        };
        total_header_bytes += read;
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, val)) = trimmed.split_once(':') {
            let key = name.trim().to_ascii_lowercase();
            let val = val.trim().to_string();
            if key == "content-length" {
                content_length = Some(
                    val.parse::<usize>()
                        .map_err(|_| (400, "Bad Request", "invalid Content-Length".into()))?,
                );
            } else if key == "transfer-encoding" && val.to_ascii_lowercase().contains("chunked") {
                is_chunked = true;
            }
            headers.insert(key, val);
        }
    }

    let body = if is_chunked {
        read_chunked_request_body(&mut reader).await?
    } else if let Some(len) = content_length {
        if len > MAX_HTTP_BODY_BYTES {
            return Err((413, "Payload Too Large", "request body exceeds 2 MiB limit".into()));
        }
        let mut buf = vec![0u8; len];
        reader
            .read_exact(&mut buf)
            .await
            .map_err(|err| (400, "Bad Request", format!("incomplete request body: {err}")))?;
        buf
    } else {
        Vec::new()
    };

    Ok(HttpRequest {
        method,
        path,
        headers,
        body,
    })
}

async fn read_chunked_request_body<R: AsyncBufReadExt + Unpin>(
    reader: &mut R,
) -> Result<Vec<u8>, (u16, &'static str, String)> {
    let mut out = Vec::new();
    loop {
        let (line, _) = match read_line_bounded(reader, MAX_HTTP_CHUNK_LINE_BYTES).await {
            Ok(Some(pair)) => pair,
            Ok(None) => break,
            Err(BoundedLineError::TooLong) => {
                return Err((
                    400,
                    "Bad Request",
                    "chunk size line exceeds 256 bytes limit".into(),
                ));
            }
            Err(BoundedLineError::InvalidUtf8) => {
                return Err((400, "Bad Request", "chunk size line is not valid UTF-8".into()));
            }
            Err(BoundedLineError::Io(err)) => {
                return Err((400, "Bad Request", format!("chunk size read error: {err}")));
            }
        };
        let hex = line.trim().split(';').next().unwrap_or("").trim();
        let len = usize::from_str_radix(hex, 16)
            .map_err(|_| (400, "Bad Request", format!("invalid chunk size '{hex}'")))?;
        if len == 0 {
            break;
        }
        if out.len().saturating_add(len) > MAX_HTTP_BODY_BYTES {
            return Err((413, "Payload Too Large", "chunked body exceeds 2 MiB limit".into()));
        }
        let start = out.len();
        out.resize(start + len, 0);
        reader
            .read_exact(&mut out[start..])
            .await
            .map_err(|err| (400, "Bad Request", format!("chunk payload read error: {err}")))?;
        let mut crlf = [0u8; 2];
        reader
            .read_exact(&mut crlf)
            .await
            .map_err(|err| (400, "Bad Request", format!("chunk CRLF read error: {err}")))?;
    }
    Ok(out)
}

async fn write_unauthorized_response(stream: &mut TcpStream) -> std::io::Result<()> {
    let body = br#"{"error":"unauthorized"}"#;
    let resp = format!(
        "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nWWW-Authenticate: Bearer\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(resp.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await
}

async fn write_empty_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
) -> std::io::Result<()> {
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(resp.as_bytes()).await?;
    stream.flush().await
}

async fn write_json_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    payload: &Value,
) -> std::io::Result<()> {
    let body = serde_json::to_vec(payload).unwrap_or_else(|_| b"{}".to_vec());
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(resp.as_bytes()).await?;
    stream.write_all(&body).await?;
    stream.flush().await
}

fn jsonrpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn jsonrpc_err(id: Value, code: i32, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into(),
        }
    })
}

async fn handle_mcp_post(
    stream: &mut TcpStream,
    body: &[u8],
    shared: &Arc<McpBridgeSharedState>,
    control: &ControlClient,
) {
    let payload: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(err) => {
            let resp = jsonrpc_err(Value::Null, -32700, format!("parse error: {err}"));
            let _ = write_json_response(stream, 400, "Bad Request", &resp).await;
            return;
        }
    };

    let Some(obj) = payload.as_object() else {
        let resp = jsonrpc_err(Value::Null, -32600, "invalid JSON-RPC request object");
        let _ = write_json_response(stream, 400, "Bad Request", &resp).await;
        return;
    };

    let method = match obj.get("method").and_then(Value::as_str) {
        Some(m) if !m.trim().is_empty() => m.trim(),
        _ => {
            let id = obj.get("id").cloned().unwrap_or(Value::Null);
            let resp = jsonrpc_err(id, -32600, "missing JSON-RPC method");
            let _ = write_json_response(stream, 400, "Bad Request", &resp).await;
            return;
        }
    };

    let id_opt = obj.get("id").cloned();
    let params = obj
        .get("params")
        .cloned()
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));

    // JSON-RPC notifications (no `id`, or `notifications/*`) return 202 Accepted with empty body.
    if id_opt.is_none() || method.starts_with("notifications/") {
        let _ = write_empty_response(stream, 202, "Accepted").await;
        return;
    }

    let id = id_opt.unwrap_or(Value::Null);
    let response = dispatch_jsonrpc_method(id, method, params, shared, control).await;
    let _ = write_json_response(stream, 200, "OK", &response).await;
}

async fn dispatch_jsonrpc_method(
    id: Value,
    method: &str,
    params: Value,
    shared: &Arc<McpBridgeSharedState>,
    control: &ControlClient,
) -> Value {
    match method {
        "initialize" => {
            let requested = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty() && v.len() <= 32);
            let protocol_version = match requested {
                Some(v) if v.starts_with("2024-") || v.starts_with("2025-") || v.starts_with("2026-") => {
                    v
                }
                _ => DEFAULT_MCP_PROTOCOL_VERSION,
            };
            jsonrpc_ok(
                id,
                json!({
                    "protocolVersion": protocol_version,
                    "serverInfo": {
                        "name": "Pocket4D MCP Gateway",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "capabilities": {
                        "tools": {},
                        "events": {},
                    }
                }),
            )
        }
        "ping" => jsonrpc_ok(id, json!({})),
        "tools/list" => jsonrpc_ok(id, json!({ "tools": mcp_tools_catalog() })),
        "tools/call" => handle_tools_call(id, params, shared, control).await,
        "events/list" => jsonrpc_ok(id, json!({ "events": mcp_events_catalog() })),
        "events/subscribe" => handle_events_subscribe(id, params, shared, control).await,
        "events/unsubscribe" => handle_events_unsubscribe(id, params, shared, control).await,
        other => jsonrpc_err(id, -32601, format!("method not found: {other}")),
    }
}

fn mcp_tools_catalog() -> Value {
    json!([
        {
            "name": "p4d_list_workspaces",
            "description": "List local workspaces registered in Pocket4D.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "p4d_list_threads",
            "description": "List active threads in Pocket4D, optionally filtered by workspace_id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace_id": { "type": "string", "description": "Optional workspace ID filter." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "default": 50 }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "p4d_read_thread",
            "description": "Read finalized messages and latest cursor_seq from a thread.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "thread_id": { "type": "string", "description": "Target thread ID." },
                    "after_seq": { "type": "integer", "description": "Only return messages with item_seq > after_seq." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "default": 50 },
                    "max_bytes": { "type": "integer", "minimum": 256, "maximum": 131072 }
                },
                "required": ["thread_id"],
                "additionalProperties": false
            }
        },
        {
            "name": "p4d_reply_thread",
            "description": "Write an external reply into a thread (default external_reply does not trigger local harness execution) or trigger a user turn when explicitly enabled.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "thread_id": { "type": "string", "description": "Target thread ID." },
                    "text": { "type": "string", "description": "Reply text content." },
                    "source_label": { "type": "string", "description": "Optional source badge label (default: MCP)." },
                    "mode": {
                        "type": "string",
                        "enum": ["external_reply", "send_user_turn"],
                        "default": "external_reply"
                    }
                },
                "required": ["thread_id", "text"],
                "additionalProperties": false
            }
        }
    ])
}

fn mcp_events_catalog() -> Value {
    json!([
        {
            "name": MCP_EVENT_MESSAGE_CREATED,
            "description": "Emitted when a new user or finalized assistant message is persisted in a thread.",
            "deliveryModes": ["webhook"],
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace_id": { "type": "string" },
                    "thread_id": { "type": "string" },
                    "mention": { "type": "string", "description": "Case-insensitive substring match against message content." },
                    "role": { "type": "string", "enum": ["user", "assistant"] }
                },
                "additionalProperties": false
            },
            "payloadSchema": {
                "type": "object",
                "properties": {
                    "workspace_id": { "type": "string" },
                    "thread_id": { "type": "string" },
                    "item_id": { "type": "string" },
                    "item_seq": { "type": "integer" },
                    "role": { "type": "string" },
                    "content": { "type": "string" }
                },
                "required": ["workspace_id", "thread_id", "item_id", "item_seq", "role", "content"]
            }
        },
        {
            "name": MCP_EVENT_THREAD_COMPLETED,
            "description": "Emitted when a thread reaches the Completed run state.",
            "deliveryModes": ["webhook"],
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace_id": { "type": "string" },
                    "thread_id": { "type": "string" }
                },
                "additionalProperties": false
            },
            "payloadSchema": {
                "type": "object",
                "properties": {
                    "workspace_id": { "type": "string" },
                    "thread_id": { "type": "string" },
                    "run_state": { "type": "string" }
                },
                "required": ["workspace_id", "thread_id", "run_state"]
            }
        },
        {
            "name": MCP_EVENT_APPROVAL_REQUIRED,
            "description": "Emitted when a thread requests a user approval or structured question interaction.",
            "deliveryModes": ["webhook"],
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace_id": { "type": "string" },
                    "thread_id": { "type": "string" }
                },
                "additionalProperties": false
            },
            "payloadSchema": {
                "type": "object",
                "properties": {
                    "workspace_id": { "type": "string" },
                    "thread_id": { "type": "string" },
                    "interaction_id": { "type": "string" },
                    "kind": { "type": "string" },
                    "summary": { "type": "string" },
                    "item_seq": { "type": "integer" }
                },
                "required": ["workspace_id", "thread_id", "interaction_id", "kind", "summary"]
            }
        }
    ])
}

async fn handle_tools_call(
    id: Value,
    params: Value,
    shared: &Arc<McpBridgeSharedState>,
    control: &ControlClient,
) -> Value {
    let Some(tool_name) = params.get("name").and_then(Value::as_str).map(str::trim) else {
        return jsonrpc_err(id, -32602, "missing tool 'name'");
    };
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));

    let action = match tool_name {
        "p4d_list_workspaces" | "sb_list_workspaces" => McpBridgeAction::ListWorkspaces,
        "p4d_list_threads" | "sb_list_threads" => {
            let workspace_id = args
                .get("workspace_id")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(50)
                .clamp(1, 200);
            McpBridgeAction::ListThreads {
                workspace_id,
                limit,
            }
        }
        "p4d_read_thread" | "sb_read_thread" => {
            let Some(thread_id) = args
                .get("thread_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return jsonrpc_err(id, -32602, "missing required parameter 'thread_id'");
            };
            let after_seq = args.get("after_seq").and_then(Value::as_i64);
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(50)
                .clamp(1, 200);
            let max_bytes = args
                .get("max_bytes")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(DEFAULT_THREAD_READ_MESSAGES_MAX_BYTES)
                .clamp(256, MAX_THREAD_READ_MESSAGES_MAX_BYTES);
            McpBridgeAction::ReadThread {
                thread_id: thread_id.to_string(),
                after_seq,
                limit,
                max_bytes,
            }
        }
        "p4d_reply_thread" | "sb_reply_thread" => {
            let Some(thread_id) = args
                .get("thread_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return jsonrpc_err(id, -32602, "missing required parameter 'thread_id'");
            };
            let Some(text) = args
                .get("text")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            else {
                return jsonrpc_err(id, -32602, "missing required non-empty parameter 'text'");
            };
            let source_label = args
                .get("source_label")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("MCP")
                .to_string();
            let mode = match McpReplyMode::parse(args.get("mode").and_then(Value::as_str)) {
                Ok(m) => m,
                Err(err) => return jsonrpc_err(id, -32602, err),
            };
            if mode == McpReplyMode::SendUserTurn && !shared.allow_user_turn_trigger() {
                return jsonrpc_err(
                    id,
                    -32003,
                    "permission denied: mode 'send_user_turn' is disabled by gateway configuration (allow_user_turn_trigger=false)",
                );
            }
            McpBridgeAction::ReplyThread {
                thread_id: thread_id.to_string(),
                text: text.to_string(),
                source_label,
                mode,
            }
        }
        other => {
            return jsonrpc_err(id, -32602, format!("unknown tool: {other}"));
        }
    };

    match control.call_async(ControlRequest::McpBridgeCall(action)).await {
        Ok(ControlResponse::McpBridgeResult(reply)) => {
            if reply.ok {
                let structured = reply.result.unwrap_or_else(|| json!({}));
                let text = serde_json::to_string(&structured).unwrap_or_else(|_| "{}".into());
                jsonrpc_ok(
                    id,
                    json!({
                        "content": [{ "type": "text", "text": text }],
                        "structuredContent": structured,
                        "isError": false,
                    }),
                )
            } else {
                let code = reply.error_code.unwrap_or(-32000);
                let msg = reply
                    .error_message
                    .unwrap_or_else(|| "tool execution failed".into());
                jsonrpc_err(id, code, msg)
            }
        }
        Ok(_) => jsonrpc_err(id, -32603, "unexpected control response from CoreWorker"),
        Err(err) => jsonrpc_err(id, -32603, format!("core control error: {err}")),
    }
}

async fn handle_events_subscribe(
    id: Value,
    params: Value,
    shared: &Arc<McpBridgeSharedState>,
    control: &ControlClient,
) -> Value {
    let raw_event_name = params
        .get("name")
        .or_else(|| params.get("event"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let Some(event_name) = super::canonical_mcp_event_name(raw_event_name) else {
        return jsonrpc_err(
            id,
            -32602,
            format!("unsupported event name '{raw_event_name}'"),
        );
    };

    let Some(callback_url) = params
        .get("callbackUrl")
        .or_else(|| params.get("callback_url"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return jsonrpc_err(id, -32602, "missing required parameter 'callbackUrl'");
    };

    let ttl_ms = match params
        .get("ttlMs")
        .or_else(|| params.get("ttl_ms"))
        .and_then(Value::as_i64)
    {
        Some(ttl) if ttl < MIN_MCP_SUBSCRIPTION_TTL_MS => {
            return jsonrpc_err(
                id,
                -32602,
                format!("ttlMs must be at least {MIN_MCP_SUBSCRIPTION_TTL_MS}ms"),
            );
        }
        Some(ttl) if ttl > MAX_MCP_SUBSCRIPTION_TTL_MS => {
            return jsonrpc_err(
                id,
                -32602,
                format!("ttlMs exceeds maximum allowed {MAX_MCP_SUBSCRIPTION_TTL_MS}ms (7 days)"),
            );
        }
        Some(ttl) => ttl,
        None => DEFAULT_MCP_SUBSCRIPTION_TTL_MS,
    };

    let filter: McpEventFilter = match params.get("filter") {
        Some(val) if !val.is_null() => match serde_json::from_value(val.clone()) {
            Ok(f) => f,
            Err(err) => return jsonrpc_err(id, -32602, format!("invalid filter object: {err}")),
        },
        _ => McpEventFilter::default(),
    };

    let webhook_client = shared.webhook_client();
    if let Err(err) = webhook_client.validate_url(callback_url).await {
        return jsonrpc_err(id, -32602, err);
    }

    // Standard callback verification challenge handshake (10s timeout).
    let challenge = generate_verification_challenge();
    let verify_body = match serde_json::to_vec(&json!({
        "type": "verification",
        "challenge": challenge,
    })) {
        Ok(b) => b,
        Err(err) => return jsonrpc_err(id, -32603, format!("serialization error: {err}")),
    };

    let verify_resp = match webhook_client
        .post_json(
            callback_url,
            vec![("Content-Type".to_string(), "application/json".to_string())],
            verify_body,
            CHALLENGE_VERIFY_TIMEOUT,
        )
        .await
    {
        Ok(resp) => resp,
        Err(err) => {
            return jsonrpc_err(
                id,
                -32001,
                format!("webhook callback verification request failed: {err}"),
            );
        }
    };

    if !(200..300).contains(&verify_resp.status_code) {
        return jsonrpc_err(
            id,
            -32001,
            format!(
                "webhook callback verification rejected with HTTP {}",
                verify_resp.status_code
            ),
        );
    }

    let echoed = serde_json::from_slice::<Value>(&verify_resp.body)
        .ok()
        .and_then(|v| v.get("challenge").and_then(Value::as_str).map(str::to_string));
    let challenge_ok = echoed
        .as_deref()
        .is_some_and(|c| constant_time_eq(c.as_bytes(), challenge.as_bytes()));
    if !challenge_ok {
        return jsonrpc_err(
            id,
            -32001,
            "webhook callback verification failed: challenge mismatch",
        );
    }

    let now_ms = unix_epoch_ms();
    let expires_at_ms = now_ms.saturating_add(ttl_ms);
    let subscription_id = generate_subscription_id();
    let secret = generate_webhook_secret();
    let filter_json = serde_json::to_string(&filter).unwrap_or_else(|_| "{}".into());

    let record = McpEventSubscriptionRecord {
        subscription_id: subscription_id.clone(),
        event_name: event_name.to_string(),
        filter_json,
        callback_url: callback_url.to_string(),
        secret: secret.clone(),
        created_at_ms: now_ms,
        expires_at_ms,
    };

    match control
        .call_async(ControlRequest::McpBridgeCall(
            McpBridgeAction::SaveSubscription(record.clone()),
        ))
        .await
    {
        Ok(ControlResponse::McpBridgeResult(reply)) if reply.ok => {
            shared.upsert_subscription(record);
            jsonrpc_ok(
                id,
                json!({
                    "subscriptionId": subscription_id,
                    "secret": secret,
                    "expiresAt": format_rfc3339_utc_ms(expires_at_ms),
                }),
            )
        }
        Ok(ControlResponse::McpBridgeResult(reply)) => jsonrpc_err(
            id,
            reply.error_code.unwrap_or(-32603),
            reply
                .error_message
                .unwrap_or_else(|| "failed to persist subscription".into()),
        ),
        Ok(_) => jsonrpc_err(id, -32603, "unexpected control response while saving subscription"),
        Err(err) => jsonrpc_err(id, -32603, format!("core control error: {err}")),
    }
}

async fn handle_events_unsubscribe(
    id: Value,
    params: Value,
    shared: &Arc<McpBridgeSharedState>,
    control: &ControlClient,
) -> Value {
    let Some(subscription_id) = params
        .get("subscriptionId")
        .or_else(|| params.get("subscription_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return jsonrpc_err(id, -32602, "missing required parameter 'subscriptionId'");
    };

    match control
        .call_async(ControlRequest::McpBridgeCall(
            McpBridgeAction::RemoveSubscription {
                subscription_id: subscription_id.to_string(),
            },
        ))
        .await
    {
        Ok(ControlResponse::McpBridgeResult(reply)) if reply.ok => {
            shared.remove_subscription(subscription_id);
            let unsubscribed = reply
                .result
                .as_ref()
                .and_then(|v| v.get("unsubscribed"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            jsonrpc_ok(id, json!({ "unsubscribed": unsubscribed }))
        }
        Ok(ControlResponse::McpBridgeResult(reply)) => jsonrpc_err(
            id,
            reply.error_code.unwrap_or(-32603),
            reply
                .error_message
                .unwrap_or_else(|| "failed to remove subscription".into()),
        ),
        Ok(_) => jsonrpc_err(id, -32603, "unexpected control response while removing subscription"),
        Err(err) => jsonrpc_err(id, -32603, format!("core control error: {err}")),
    }
}
