//! End-to-end integration tests for the Pocket4D external MCP Streamable HTTP + Events
//! Webhook Gateway (`WO-137A`).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

use workbench_core::command::{CoreEvent, CoreRuntime, CoreRuntimeConfig, UiCommand};
use workbench_core::mcp_bridge::{
    LoopbackTestWebhookClient, MCP_EVENT_APPROVAL_REQUIRED, MCP_EVENT_MESSAGE_CREATED,
    MCP_EVENT_THREAD_COMPLETED, McpBridgeStatusSnapshot, McpEventSubscriptionRecord,
    validate_webhook_url, verify_standard_webhook_signature,
};
use workbench_core::model::{HarnessKind, SubmitOrigin, TranscriptItem};
use workbench_core::store::{WorkbenchDb, unix_epoch_ms};

/// Minimal HTTP/1.1 client helper for tests talking to the local MCP gateway.
struct TestHttpResponse {
    status_code: u16,
    body: Vec<u8>,
}

async fn send_http_request(
    addr: &str,
    method: &str,
    path: &str,
    bearer_token: Option<&str>,
    body: Option<&[u8]>,
) -> TestHttpResponse {
    let mut stream = TcpStream::connect(addr)
        .await
        .expect("failed to connect to MCP gateway");
    let body_bytes = body.unwrap_or(&[]);
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body_bytes.len()
    );
    if body.is_some() {
        req.push_str("Content-Type: application/json\r\n");
    }
    if let Some(tok) = bearer_token {
        req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
    }
    req.push_str("\r\n");
    stream
        .write_all(req.as_bytes())
        .await
        .expect("write request headers");
    if !body_bytes.is_empty() {
        stream
            .write_all(body_bytes)
            .await
            .expect("write request body");
    }
    stream.flush().await.expect("flush request");

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader
        .read_line(&mut status_line)
        .await
        .expect("read status line");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .expect("parse HTTP status code");

    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await.expect("read header");
        if n == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            content_length = v.trim().parse::<usize>().unwrap_or(0);
        }
    }

    let mut resp_body = vec![0u8; content_length];
    if content_length > 0 {
        reader
            .read_exact(&mut resp_body)
            .await
            .expect("read response body");
    }
    TestHttpResponse {
        status_code,
        body: resp_body,
    }
}

async fn post_mcp_json(addr: &str, token: &str, payload: &Value) -> (u16, Value) {
    let raw = serde_json::to_vec(payload).expect("serialize jsonrpc");
    let resp = send_http_request(addr, "POST", "/mcp", Some(token), Some(&raw)).await;
    let json_val = if resp.body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&resp.body).expect("parse jsonrpc response")
    };
    (resp.status_code, json_val)
}

fn wait_for_event<T>(
    handle: &workbench_core::command::CoreHandle,
    timeout: Duration,
    mut predicate: impl FnMut(&CoreEvent) -> Option<T>,
) -> T {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Some(ev) = handle.recv_event_timeout(Duration::from_millis(50))
            && let Some(matched) = predicate(&ev.event)
        {
            return matched;
        }
    }
    panic!("timed out waiting for expected CoreEvent");
}

#[derive(Debug, Clone)]
struct RecordedWebhookRequest {
    headers: HashMap<String, String>,
    raw_body: Vec<u8>,
}

#[derive(Clone, Copy)]
enum MockCallbackMode {
    EchoChallenge,
    WrongChallenge,
    RejectStatus,
}

async fn spawn_mock_webhook_server(
    mode: MockCallbackMode,
) -> (SocketAddr, mpsc::UnboundedReceiver<RecordedWebhookRequest>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock webhook server");
    let addr = listener.local_addr().expect("mock webhook local_addr");
    let (tx, rx) = mpsc::unbounded_channel();

    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let tx = tx.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(&mut stream);
                let mut req_line = String::new();
                if reader.read_line(&mut req_line).await.unwrap_or(0) == 0 {
                    return;
                }
                let mut headers = HashMap::new();
                let mut content_length = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                        break;
                    }
                    let trimmed = line.trim_end_matches(['\r', '\n']);
                    if trimmed.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = trimmed.split_once(':') {
                        let key = k.trim().to_ascii_lowercase();
                        let val = v.trim().to_string();
                        if key == "content-length" {
                            content_length = val.parse::<usize>().unwrap_or(0);
                        }
                        headers.insert(key, val);
                    }
                }
                let mut raw_body = vec![0u8; content_length];
                if content_length > 0 && reader.read_exact(&mut raw_body).await.is_err() {
                    return;
                }

                // Check if this is a verification handshake payload.
                if let Ok(parsed) = serde_json::from_slice::<Value>(&raw_body)
                    && parsed.get("type").and_then(Value::as_str) == Some("verification")
                {
                    let challenge = parsed
                        .get("challenge")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let (status, reason, resp_body) = match mode {
                        MockCallbackMode::EchoChallenge => (
                            200,
                            "OK",
                            serde_json::to_vec(&json!({ "challenge": challenge })).unwrap(),
                        ),
                        MockCallbackMode::WrongChallenge => (
                            200,
                            "OK",
                            serde_json::to_vec(&json!({ "challenge": "wrong-challenge" })).unwrap(),
                        ),
                        MockCallbackMode::RejectStatus => (
                            403,
                            "Forbidden",
                            br#"{"error":"forbidden"}"#.to_vec(),
                        ),
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        resp_body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.write_all(&resp_body).await;
                    let _ = stream.flush().await;
                    return;
                }

                let _ = tx.send(RecordedWebhookRequest { headers, raw_body });
                let ok_body = br#"{"received":true}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    ok_body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.write_all(ok_body).await;
                let _ = stream.flush().await;
            });
        }
    });

    (addr, rx)
}

#[test]
fn mcp_bridge_ssrf_validation_blocks_insecure_and_restricted_targets() {
    let blocked_urls = [
        "http://example.com/webhook",
        "https://127.0.0.1/hook",
        "https://127.0.0.2:8443/hook",
        "https://10.0.0.1/hook",
        "https://172.16.0.1/hook",
        "https://192.168.1.10/hook",
        "https://169.254.169.254/latest/meta-data",
        "https://0.0.0.0/hook",
        "https://198.18.0.1/hook",
        "https://192.0.0.1/hook",
        "https://192.0.2.1/hook",
        "https://198.51.100.1/hook",
        "https://203.0.113.1/hook",
        "https://192.88.99.1/hook",
        "https://[::1]/hook",
        "https://[::]/hook",
        "https://[fc00::1]/hook",
        "https://[fd12:3456::1]/hook",
        "https://[fe80::1]/hook",
        "https://[fec0::1]/hook",
        "https://[::127.0.0.1]/hook",
        "https://[64:ff9b::1.2.3.4]/hook",
        "https://[2002:c000:0201::1]/hook",
        "https://[2001::1]/hook",
        "https://[2001:db8::1]/hook",
        "https://[::ffff:127.0.0.1]/hook",
        "https://[::ffff:192.168.1.1]/hook",
        "https://localhost/hook",
        "https://sub.localhost/hook",
        "https://printer.local/hook",
        "https://user:pass@example.com/hook",
    ];
    for url in blocked_urls {
        let res = validate_webhook_url(url);
        assert!(
            res.is_err(),
            "expected SSRF validator to reject '{url}', but got Ok({res:?})"
        );
    }

    let ok = validate_webhook_url("https://hooks.example.com/mcp/events?v=1")
        .expect("public https URL should pass syntax & literal-IP SSRF validation");
    assert!(ok.is_https);
    assert_eq!(ok.host, "hooks.example.com");
    assert_eq!(ok.port, 443);
    assert_eq!(ok.path_and_query, "/mcp/events?v=1");
}

#[test]
fn mcp_bridge_db_persists_config_and_prunes_expired_subscriptions() {
    let mut db = WorkbenchDb::open_in_memory().expect("open in-memory db");
    let now = unix_epoch_ms();

    let cfg = db
        .get_or_init_mcp_bridge_config(now)
        .expect("init default mcp bridge config");
    assert!(!cfg.enabled);
    assert_eq!(cfg.port, 41235);
    assert!(!cfg.allow_user_turn_trigger);
    assert!(
        cfg.bearer_token.len() >= 32,
        "bearer token must be high-entropy 32-byte random string"
    );

    // Second read returns the exact same persisted token.
    let cfg2 = db
        .get_or_init_mcp_bridge_config(now + 10)
        .expect("reload mcp bridge config");
    assert_eq!(cfg.bearer_token, cfg2.bearer_token);

    let expired = McpEventSubscriptionRecord {
        subscription_id: "sub_expired".into(),
        event_name: MCP_EVENT_MESSAGE_CREATED.into(),
        filter_json: "{}".into(),
        callback_url: "https://hooks.example.com/expired".into(),
        secret: "whsec_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".into(),
        created_at_ms: now - 10_000,
        expires_at_ms: now - 1,
    };
    let active = McpEventSubscriptionRecord {
        subscription_id: "sub_active".into(),
        event_name: MCP_EVENT_MESSAGE_CREATED.into(),
        filter_json: r#"{"mention":"@dot"}"#.into(),
        callback_url: "https://hooks.example.com/active".into(),
        secret: "whsec_BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=".into(),
        created_at_ms: now,
        expires_at_ms: now + 60_000,
    };
    db.insert_mcp_event_subscription(&expired).unwrap();
    db.insert_mcp_event_subscription(&active).unwrap();

    let pruned = db.prune_expired_mcp_event_subscriptions(now).unwrap();
    assert_eq!(pruned, 1);

    let remaining = db.list_mcp_event_subscriptions(now).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].subscription_id, "sub_active");
}

#[test]
fn mcp_bridge_end_to_end_http_tools_auth_reply_modes_and_webhooks() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build test tokio runtime");

    let handle = CoreRuntime::spawn_in_memory(
        CoreRuntimeConfig::default().with_control_pipe(false),
    );

    // 1. Default state on cold start: disabled, not running, high-entropy token pre-generated.
    handle
        .try_send(UiCommand::LoadInitialState {
            thread_page_size: 20,
        })
        .unwrap();
    let initial = wait_for_event(&handle, Duration::from_secs(5), |ev| match ev {
        CoreEvent::InitialStateLoaded(snap) => Some(snap.mcp_bridge.clone()),
        _ => None,
    });
    assert!(!initial.enabled);
    assert!(!initial.running);
    assert!(initial.listen_addr.is_none());
    assert!(!initial.bearer_token.is_empty());
    assert!(!initial.allow_user_turn_trigger);

    // Seed workspace and two threads with messages.
    handle
        .try_send(UiCommand::OpenWorkspace {
            path: "C:\\demo\\mcp-ws".into(),
        })
        .unwrap();
    let ws_id = wait_for_event(&handle, Duration::from_secs(5), |ev| match ev {
        CoreEvent::WorkspaceOpened { project, .. } => Some(project.id.clone()),
        _ => None,
    });

    handle
        .try_send(UiCommand::CreateThread {
            workspace_id: ws_id.clone(),
            title: "Alpha Thread".into(),
            harness: HarnessKind::Codex,
            model_id: None,
            thinking_level: None,
            native_session_id: None,
        })
        .unwrap();
    let thread_a = wait_for_event(&handle, Duration::from_secs(5), |ev| match ev {
        CoreEvent::ThreadCreated { thread, .. } => Some(thread.id.clone()),
        _ => None,
    });

    handle
        .try_send(UiCommand::CreateThread {
            workspace_id: ws_id.clone(),
            title: "Beta Thread".into(),
            harness: HarnessKind::Pi,
            model_id: None,
            thinking_level: None,
            native_session_id: None,
        })
        .unwrap();
    let _thread_b = wait_for_event(&handle, Duration::from_secs(5), |ev| match ev {
        CoreEvent::ThreadCreated { thread, .. } => Some(thread.id.clone()),
        _ => None,
    });

    handle
        .try_send(UiCommand::AppendTranscriptItem {
            thread_id: thread_a.clone(),
            item: Box::new(TranscriptItem::user("u-1", "first user message", "刚刚")),
        })
        .unwrap();
    let first_seq = wait_for_event(&handle, Duration::from_secs(5), |ev| match ev {
        CoreEvent::TranscriptItemAppended { item, .. } => Some(item.item_seq),
        _ => None,
    });

    handle
        .try_send(UiCommand::AppendTranscriptItem {
            thread_id: thread_a.clone(),
            item: Box::new(TranscriptItem::assistant(
                "a-1",
                "first assistant answer",
                "刚刚",
                false,
            )),
        })
        .unwrap();
    let _ = wait_for_event(&handle, Duration::from_secs(5), |ev| match ev {
        CoreEvent::TranscriptItemAppended { .. } => Some(()),
        _ => None,
    });

    // 2. Enable MCP gateway on ephemeral port 0 (bound strictly to 127.0.0.1).
    handle
        .try_send(UiCommand::ConfigureMcpBridge {
            enabled: Some(true),
            port: Some(0),
            allow_user_turn_trigger: Some(false),
        })
        .unwrap();
    let status: McpBridgeStatusSnapshot =
        wait_for_event(&handle, Duration::from_secs(5), |ev| match ev {
            CoreEvent::McpBridgeStatusUpdated(snap) if snap.running => Some(snap.clone()),
            _ => None,
        });
    let listen_addr = status
        .listen_addr
        .clone()
        .expect("running MCP bridge must report listen_addr");
    assert!(listen_addr.starts_with("127.0.0.1:"));
    let token = status.bearer_token.clone();

    rt.block_on(async {
        // 3. GET /health returns 200 {"ok":true} without leaking token or thread info.
        let health = send_http_request(&listen_addr, "GET", "/health", None, None).await;
        assert_eq!(health.status_code, 200);
        let health_text = String::from_utf8(health.body).unwrap();
        let health_json: Value = serde_json::from_str(&health_text).unwrap();
        assert_eq!(health_json, json!({ "ok": true }));
        assert!(!health_text.contains(&token));
        assert!(!health_text.contains(&thread_a));

        // 4. POST /mcp without token or with wrong token returns 401 Unauthorized.
        let init_req = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2026-07-28" }
        }))
        .unwrap();
        let no_auth = send_http_request(&listen_addr, "POST", "/mcp", None, Some(&init_req)).await;
        assert_eq!(no_auth.status_code, 401);
        let bad_auth = send_http_request(
            &listen_addr,
            "POST",
            "/mcp",
            Some("wrong-token"),
            Some(&init_req),
        )
        .await;
        assert_eq!(bad_auth.status_code, 401);

        // 5. initialize / ping / notifications/initialized / tools/list / events/list
        let (code, init_resp) = post_mcp_json(
            &listen_addr,
            &token,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": "2026-07-28" }
            }),
        )
        .await;
        assert_eq!(code, 200);
        assert_eq!(init_resp["result"]["protocolVersion"], "2026-07-28");
        assert_eq!(
            init_resp["result"]["serverInfo"]["name"],
            "Pocket4D MCP Gateway"
        );
        assert!(init_resp["result"]["capabilities"]["tools"].is_object());
        assert!(init_resp["result"]["capabilities"]["events"].is_object());

        let (code, ping_resp) = post_mcp_json(
            &listen_addr,
            &token,
            &json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }),
        )
        .await;
        assert_eq!(code, 200);
        assert_eq!(ping_resp["result"], json!({}));

        let (code, notif_resp) = post_mcp_json(
            &listen_addr,
            &token,
            &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        )
        .await;
        assert_eq!(code, 202);
        assert!(notif_resp.is_null());

        let (code, tools_resp) = post_mcp_json(
            &listen_addr,
            &token,
            &json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }),
        )
        .await;
        assert_eq!(code, 200);
        let tool_names: Vec<&str> = tools_resp["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert_eq!(
            tool_names,
            vec![
                "p4d_list_workspaces",
                "p4d_list_threads",
                "p4d_read_thread",
                "p4d_reply_thread"
            ]
        );

        let (code, events_resp) = post_mcp_json(
            &listen_addr,
            &token,
            &json!({ "jsonrpc": "2.0", "id": 4, "method": "events/list" }),
        )
        .await;
        assert_eq!(code, 200);
        let event_names: Vec<&str> = events_resp["result"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["name"].as_str())
            .collect();
        assert_eq!(
            event_names,
            vec![
                MCP_EVENT_MESSAGE_CREATED,
                MCP_EVENT_THREAD_COMPLETED,
                MCP_EVENT_APPROVAL_REQUIRED
            ]
        );

        // 6. p4d_list_workspaces (plus legacy sb_list_workspaces alias) / p4d_list_threads / p4d_read_thread
        let (_, ws_resp) = post_mcp_json(
            &listen_addr,
            &token,
            &json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": { "name": "p4d_list_workspaces", "arguments": {} }
            }),
        )
        .await;
        let workspaces = ws_resp["result"]["structuredContent"]["workspaces"]
            .as_array()
            .unwrap();
        assert!(workspaces.iter().any(|w| w["id"] == ws_id));

        let (_, legacy_ws_resp) = post_mcp_json(
            &listen_addr,
            &token,
            &json!({
                "jsonrpc": "2.0",
                "id": 51,
                "method": "tools/call",
                "params": { "name": "sb_list_workspaces", "arguments": {} }
            }),
        )
        .await;
        let legacy_workspaces = legacy_ws_resp["result"]["structuredContent"]["workspaces"]
            .as_array()
            .unwrap();
        assert!(legacy_workspaces.iter().any(|w| w["id"] == ws_id));

        let (_, threads_resp) = post_mcp_json(
            &listen_addr,
            &token,
            &json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": {
                    "name": "p4d_list_threads",
                    "arguments": { "workspace_id": ws_id, "limit": 1 }
                }
            }),
        )
        .await;
        let threads = threads_resp["result"]["structuredContent"]["threads"]
            .as_array()
            .unwrap();
        assert_eq!(threads.len(), 1);

        let (_, read_resp) = post_mcp_json(
            &listen_addr,
            &token,
            &json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {
                    "name": "p4d_read_thread",
                    "arguments": { "thread_id": thread_a, "after_seq": first_seq, "limit": 10 }
                }
            }),
        )
        .await;
        let read_sc = &read_resp["result"]["structuredContent"];
        assert!(read_sc["cursor_seq"].as_i64().unwrap() > first_seq);
        let read_msgs = read_sc["messages"].as_array().unwrap();
        assert_eq!(read_msgs.len(), 1);
        assert_eq!(read_msgs[0]["role"], "assistant");
        assert_eq!(read_msgs[0]["content"], "first assistant answer");

        // 7. p4d_reply_thread (send_user_turn denied while allow_user_turn_trigger == false).
        let (_, denied_resp) = post_mcp_json(
            &listen_addr,
            &token,
            &json!({
                "jsonrpc": "2.0",
                "id": 8,
                "method": "tools/call",
                "params": {
                    "name": "p4d_reply_thread",
                    "arguments": {
                        "thread_id": thread_a,
                        "text": "should be blocked",
                        "mode": "send_user_turn"
                    }
                }
            }),
        )
        .await;
        assert_eq!(denied_resp["error"]["code"], -32003);

        // 8. Production SSRF enforcement on events/subscribe before injecting test loopback client.
        let (_, ssrf_resp) = post_mcp_json(
            &listen_addr,
            &token,
            &json!({
                "jsonrpc": "2.0",
                "id": 9,
                "method": "events/subscribe",
                "params": {
                    "name": MCP_EVENT_MESSAGE_CREATED,
                    "callbackUrl": "http://127.0.0.1:9999/hook"
                }
            }),
        )
        .await;
        assert!(ssrf_resp["error"].is_object());

        // Inject loopback test webhook client to test challenge handshake + HMAC-SHA256 delivery.
        handle.set_mcp_bridge_webhook_client(Arc::new(LoopbackTestWebhookClient));

        // 9. events/subscribe rejects wrong challenge & non-2xx callback responses.
        let (bad_challenge_addr, _bad_rx) =
            spawn_mock_webhook_server(MockCallbackMode::WrongChallenge).await;
        let (_, wrong_ch_resp) = post_mcp_json(
            &listen_addr,
            &token,
            &json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "events/subscribe",
                "params": {
                    "name": MCP_EVENT_MESSAGE_CREATED,
                    "callbackUrl": format!("http://{bad_challenge_addr}/hook")
                }
            }),
        )
        .await;
        assert_eq!(wrong_ch_resp["error"]["code"], -32001);

        let (reject_status_addr, _rej_rx) =
            spawn_mock_webhook_server(MockCallbackMode::RejectStatus).await;
        let (_, rej_resp) = post_mcp_json(
            &listen_addr,
            &token,
            &json!({
                "jsonrpc": "2.0",
                "id": 11,
                "method": "events/subscribe",
                "params": {
                    "name": MCP_EVENT_MESSAGE_CREATED,
                    "callbackUrl": format!("http://{reject_status_addr}/hook")
                }
            }),
        )
        .await;
        assert_eq!(rej_resp["error"]["code"], -32001);

        // 10. Successful events/subscribe with `@dot` mention filter + HMAC-SHA256 verification.
        let (ok_hook_addr, mut hook_rx) =
            spawn_mock_webhook_server(MockCallbackMode::EchoChallenge).await;
        let (_, sub_resp) = post_mcp_json(
            &listen_addr,
            &token,
            &json!({
                "jsonrpc": "2.0",
                "id": 12,
                "method": "events/subscribe",
                "params": {
                    "name": MCP_EVENT_MESSAGE_CREATED,
                    "callbackUrl": format!("http://{ok_hook_addr}/events"),
                    "ttlMs": 3600_000,
                    "filter": {
                        "workspace_id": ws_id,
                        "mention": "@dot"
                    }
                }
            }),
        )
        .await;
        let sub_id = sub_resp["result"]["subscriptionId"]
            .as_str()
            .expect("subscriptionId")
            .to_string();
        let secret = sub_resp["result"]["secret"]
            .as_str()
            .expect("webhook secret")
            .to_string();
        assert!(secret.starts_with("whsec_"));
        assert!(sub_resp["result"]["expiresAt"].as_str().unwrap().ends_with('Z'));

        // Verify UI status snapshot lists redacted subscription and NEVER leaks `secret`.
        let sub_snap = wait_for_event(&handle, Duration::from_secs(5), |ev| match ev {
            CoreEvent::McpBridgeStatusUpdated(snap)
                if snap.subscriptions.iter().any(|s| s.subscription_id == sub_id) =>
            {
                Some(snap.clone())
            }
            _ => None,
        });
        let snap_serialized = serde_json::to_string(&sub_snap).unwrap();
        assert!(!snap_serialized.contains(&secret));

        // 11. p4d_reply_thread (external_reply) writes assistant reply with source label,
        // emits UI TranscriptItemAppended, does NOT trigger harness, and does NOT self-trigger
        // p4d.message.created even when containing `@dot`!
        let (_, ext_resp) = post_mcp_json(
            &listen_addr,
            &token,
            &json!({
                "jsonrpc": "2.0",
                "id": 13,
                "method": "tools/call",
                "params": {
                    "name": "p4d_reply_thread",
                    "arguments": {
                        "thread_id": thread_a,
                        "text": "External reply mentioning @dot should not loop",
                        "source_label": "ChatGPT Dot"
                    }
                }
            }),
        )
        .await;
        assert_eq!(ext_resp["result"]["structuredContent"]["mode"], "external_reply");
        assert_eq!(
            ext_resp["result"]["structuredContent"]["triggered_harness"],
            false
        );

        let appended_content = wait_for_event(&handle, Duration::from_secs(5), |ev| match ev {
            CoreEvent::TranscriptItemAppended { item, .. } => match &item.item {
                TranscriptItem::AssistantMessage { content, .. }
                    if content.contains("[ChatGPT Dot]") =>
                {
                    Some(content.clone())
                }
                _ => None,
            },
            _ => None,
        });
        assert!(appended_content.contains("External reply mentioning @dot should not loop"));

        // Confirm NO webhook fired for external_reply (loop prevention).
        let loop_check = tokio::time::timeout(Duration::from_millis(250), hook_rx.recv()).await;
        assert!(
            loop_check.is_err(),
            "external_reply must never trigger p4d.message.created webhook"
        );

        // 12. Message WITHOUT `@dot` must be filtered out; message WITH `@Dot` (case-insensitive)
        // triggers webhook with valid Standard Webhooks HMAC-SHA256 signature.
        handle
            .try_send(UiCommand::SubmitPrompt {
                request_next_prompts: false,
                workspace_id: ws_id.clone(),
                thread_id: Some(thread_a.clone()),
                content: "ordinary message without mention".into(),
                harness: HarnessKind::Codex,
                model_id: None,
                thinking_level: None,
                origin: SubmitOrigin::user(Some(&thread_a), 0),
                references: Vec::new(),
            })
            .unwrap();
        let no_match = tokio::time::timeout(Duration::from_millis(250), hook_rx.recv()).await;
        assert!(no_match.is_err(), "non-matching mention must not deliver webhook");

        handle
            .try_send(UiCommand::SubmitPrompt {
                request_next_prompts: false,
                workspace_id: ws_id.clone(),
                thread_id: Some(thread_a.clone()),
                content: "Hey @Dot please review this patch".into(),
                harness: HarnessKind::Codex,
                model_id: None,
                thinking_level: None,
                origin: SubmitOrigin::user(Some(&thread_a), 0),
                references: Vec::new(),
            })
            .unwrap();

        let delivered = tokio::time::timeout(Duration::from_secs(5), hook_rx.recv())
            .await
            .expect("webhook delivery timeout")
            .expect("webhook channel open");

        let wh_id = delivered
            .headers
            .get("webhook-id")
            .expect("webhook-id header");
        let wh_ts: i64 = delivered
            .headers
            .get("webhook-timestamp")
            .expect("webhook-timestamp header")
            .parse()
            .expect("unix seconds timestamp");
        let wh_sig = delivered
            .headers
            .get("webhook-signature")
            .expect("webhook-signature header");
        let wh_sub_id = delivered
            .headers
            .get("x-mcp-subscription-id")
            .expect("X-MCP-Subscription-Id header");
        assert_eq!(wh_sub_id, &sub_id);
        assert!(wh_sig.starts_with("v1,"));
        assert!(
            verify_standard_webhook_signature(&secret, wh_id, wh_ts, &delivered.raw_body, wh_sig),
            "Standard Webhooks HMAC-SHA256 signature must verify"
        );
        let body_json: Value = serde_json::from_slice(&delivered.raw_body).unwrap();
        assert_eq!(body_json["eventId"], wh_id.as_str());
        assert_eq!(body_json["name"], MCP_EVENT_MESSAGE_CREATED);
        assert_eq!(body_json["data"]["thread_id"], thread_a);
        assert_eq!(body_json["data"]["role"], "user");
        assert_eq!(
            body_json["data"]["content"],
            "Hey @Dot please review this patch"
        );

        // 13. Enable allow_user_turn_trigger and verify send_user_turn succeeds and triggers PromptSubmitted.
        handle
            .try_send(UiCommand::ConfigureMcpBridge {
                enabled: None,
                port: None,
                allow_user_turn_trigger: Some(true),
            })
            .unwrap();
        let _ = wait_for_event(&handle, Duration::from_secs(5), |ev| match ev {
            CoreEvent::McpBridgeStatusUpdated(snap) if snap.allow_user_turn_trigger => Some(()),
            _ => None,
        });

        let (_, turn_resp) = post_mcp_json(
            &listen_addr,
            &token,
            &json!({
                "jsonrpc": "2.0",
                "id": 14,
                "method": "tools/call",
                "params": {
                    "name": "p4d_reply_thread",
                    "arguments": {
                        "thread_id": thread_a,
                        "text": "Trigger user turn via @dot",
                        "mode": "send_user_turn"
                    }
                }
            }),
        )
        .await;
        assert_eq!(turn_resp["result"]["structuredContent"]["mode"], "send_user_turn");
        assert_eq!(
            turn_resp["result"]["structuredContent"]["triggered_harness"],
            true
        );

        let submitted_ok = wait_for_event(&handle, Duration::from_secs(5), |ev| match ev {
            CoreEvent::PromptSubmitted { user_item, .. } => match &user_item.item {
                TranscriptItem::UserMessage { content, .. }
                    if content == "Trigger user turn via @dot" =>
                {
                    Some(true)
                }
                _ => None,
            },
            _ => None,
        });
        assert!(submitted_ok);

        // Drain the webhook delivered by the send_user_turn message containing `@dot`.
        let _ = tokio::time::timeout(Duration::from_secs(5), hook_rx.recv())
            .await
            .expect("send_user_turn webhook timeout");

        // 14. Unsubscribe and verify no further webhooks are delivered.
        let (_, unsub_resp) = post_mcp_json(
            &listen_addr,
            &token,
            &json!({
                "jsonrpc": "2.0",
                "id": 15,
                "method": "events/unsubscribe",
                "params": { "subscriptionId": sub_id }
            }),
        )
        .await;
        assert_eq!(unsub_resp["result"]["unsubscribed"], true);

        handle
            .try_send(UiCommand::SubmitPrompt {
                request_next_prompts: false,
                workspace_id: ws_id.clone(),
                thread_id: Some(thread_a.clone()),
                content: "After unsubscribe @dot should not fire".into(),
                harness: HarnessKind::Codex,
                model_id: None,
                thinking_level: None,
                origin: SubmitOrigin::user(Some(&thread_a), 0),
                references: Vec::new(),
            })
            .unwrap();
        let after_unsub = tokio::time::timeout(Duration::from_millis(250), hook_rx.recv()).await;
        assert!(
            after_unsub.is_err(),
            "unsubscribed webhook must not receive further events"
        );

        // 15. Token rotation immediately invalidates old token and activates new token.
        handle.try_send(UiCommand::RotateMcpBridgeToken).unwrap();
        let new_token = wait_for_event(&handle, Duration::from_secs(5), |ev| match ev {
            CoreEvent::McpBridgeStatusUpdated(snap) if snap.bearer_token != token => {
                Some(snap.bearer_token.clone())
            }
            _ => None,
        });
        let (old_code, _) = post_mcp_json(
            &listen_addr,
            &token,
            &json!({ "jsonrpc": "2.0", "id": 16, "method": "ping" }),
        )
        .await;
        assert_eq!(old_code, 401);
        let (new_code, _) = post_mcp_json(
            &listen_addr,
            &new_token,
            &json!({ "jsonrpc": "2.0", "id": 17, "method": "ping" }),
        )
        .await;
        assert_eq!(new_code, 200);

        // 16. Case-insensitive Bearer scheme (RFC 9110).
        for scheme in ["BEARER", "bEaReR", "bearer"] {
            let mut stream = TcpStream::connect(&listen_addr).await.unwrap();
            let body = serde_json::to_vec(&json!({ "jsonrpc": "2.0", "id": 18, "method": "ping" })).unwrap();
            let req = format!(
                "POST /mcp HTTP/1.1\r\nHost: {listen_addr}\r\nAuthorization: {scheme} {new_token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(req.as_bytes()).await.unwrap();
            stream.write_all(&body).await.unwrap();
            stream.flush().await.unwrap();
            let mut reader = BufReader::new(stream);
            let mut status_line = String::new();
            reader.read_line(&mut status_line).await.unwrap();
            assert!(
                status_line.contains("200"),
                "expected 200 for scheme '{scheme}', got '{status_line}'"
            );
        }

        // 17. Bounded line reading rejects oversized newline-free request line & header line with 431.
        {
            let mut stream = TcpStream::connect(&listen_addr).await.unwrap();
            let oversized_req_line = "A".repeat(16 * 1024);
            let _ = stream.write_all(oversized_req_line.as_bytes()).await;
            let _ = stream.flush().await;
            let mut reader = BufReader::new(stream);
            let mut status_line = String::new();
            reader.read_line(&mut status_line).await.unwrap();
            assert!(
                status_line.contains("431"),
                "expected 431 for oversized request line without newline, got '{status_line}'"
            );
        }
        {
            let mut stream = TcpStream::connect(&listen_addr).await.unwrap();
            let req_head = format!(
                "POST /mcp HTTP/1.1\r\nHost: {listen_addr}\r\nX-Huge: {}",
                "B".repeat(36 * 1024)
            );
            let _ = stream.write_all(req_head.as_bytes()).await;
            let _ = stream.flush().await;
            let mut reader = BufReader::new(stream);
            let mut status_line = String::new();
            reader.read_line(&mut status_line).await.unwrap();
            assert!(
                status_line.contains("431"),
                "expected 431 for oversized header line without newline, got '{status_line}'"
            );
        }
        {
            let mut stream = TcpStream::connect(&listen_addr).await.unwrap();
            let req_head = format!(
                "POST /mcp HTTP/1.1\r\nHost: {listen_addr}\r\nAuthorization: Bearer {new_token}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{}",
                "F".repeat(300)
            );
            let _ = stream.write_all(req_head.as_bytes()).await;
            let _ = stream.flush().await;
            let mut reader = BufReader::new(stream);
            let mut status_line = String::new();
            reader.read_line(&mut status_line).await.unwrap();
            assert!(
                status_line.contains("400"),
                "expected 400 for oversized chunk-size line without newline, got '{status_line}'"
            );
        }
    });

    handle.shutdown();
}
