//! Asynchronous sidecar event bridge forwarding `CoreWorker` events to matching MCP webhook
//! subscriptions using Standard Webhooks HMAC-SHA256 signatures.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::oneshot;

use crate::command::{CoreEvent, SequencedEvent};
use crate::control::{
    ControlClient, ControlRequest, ControlResponse, EventSubscriptionRegistry, SubscriberFrame,
};
use crate::model::{InteractionPayload, ThreadRunState, TranscriptItem};
use crate::store::unix_epoch_ms;

use super::server::McpBridgeSharedState;
use super::types::{
    MCP_EVENT_APPROVAL_REQUIRED, MCP_EVENT_MESSAGE_CREATED, MCP_EVENT_THREAD_COMPLETED,
    MCP_EXTERNAL_REPLY_ID_PREFIX, McpBridgeAction, McpEventSubscriptionRecord,
};
use super::webhook::sign_standard_webhook;
use super::{format_rfc3339_utc_ms, generate_event_id};

const EVENT_SUBSCRIBER_QUEUE_CAPACITY: usize = 512;
const WEBHOOK_DELIVERY_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_DEDUP_IDS: usize = 2048;

/// Background event bridge handle; stops cleanly when shutdown is signaled.
pub struct McpBridgeEventBridge {
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl McpBridgeEventBridge {
    pub fn spawn(
        subscriptions: EventSubscriptionRegistry<SequencedEvent>,
        control: ControlClient,
        shared: Arc<McpBridgeSharedState>,
    ) -> Self {
        let sub = subscriptions.subscribe_filtered(EVENT_SUBSCRIBER_QUEUE_CAPACITY, |ev| {
            matches!(
                ev.event,
                CoreEvent::PromptSubmitted { .. }
                    | CoreEvent::TranscriptItemAppended { .. }
                    | CoreEvent::TranscriptItemUpserted { .. }
                    | CoreEvent::ThreadStateUpdated {
                        state: ThreadRunState::Completed,
                        ..
                    }
                    | CoreEvent::InteractionRequested { .. }
            )
        });
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();

        tokio::spawn(async move {
            let mut thread_workspace_cache: HashMap<String, String> = HashMap::new();
            let mut dedup_set: HashSet<String> = HashSet::new();
            let mut dedup_order: VecDeque<String> = VecDeque::new();

            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => {
                        break;
                    }
                    frame = sub.recv_async() => {
                        let Some(frame) = frame else {
                            break;
                        };
                        match frame {
                            SubscriberFrame::Lagged { .. } => {
                                sub.ack_resync();
                            }
                            SubscriberFrame::Event(sequenced) => {
                                handle_sequenced_event(
                                    sequenced,
                                    &control,
                                    &shared,
                                    &mut thread_workspace_cache,
                                    &mut dedup_set,
                                    &mut dedup_order,
                                )
                                .await;
                            }
                        }
                    }
                }
            }
        });

        Self {
            shutdown_tx: Some(shutdown_tx),
        }
    }

    pub fn stop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for McpBridgeEventBridge {
    fn drop(&mut self) {
        self.stop();
    }
}

struct OutboundMcpEvent {
    event_name: &'static str,
    workspace_id: String,
    thread_id: String,
    role: Option<String>,
    content: Option<String>,
    cursor: u64,
    data: Value,
}

async fn resolve_workspace_id(
    thread_id: &str,
    control: &ControlClient,
    cache: &mut HashMap<String, String>,
) -> String {
    if let Some(ws) = cache.get(thread_id) {
        return ws.clone();
    }
    let req = ControlRequest::McpBridgeCall(McpBridgeAction::LookupThreadWorkspace {
        thread_id: thread_id.to_string(),
    });
    if let Ok(ControlResponse::McpBridgeResult(reply)) = control.call_async(req).await
        && reply.ok
        && let Some(ws) = reply
            .result
            .as_ref()
            .and_then(|v| v.get("workspace_id"))
            .and_then(Value::as_str)
    {
        cache.insert(thread_id.to_string(), ws.to_string());
        return ws.to_string();
    }
    String::new()
}

fn mark_emitted_once(
    key: String,
    dedup_set: &mut HashSet<String>,
    dedup_order: &mut VecDeque<String>,
) -> bool {
    if !dedup_set.insert(key.clone()) {
        return false;
    }
    dedup_order.push_back(key);
    while dedup_order.len() > MAX_DEDUP_IDS {
        if let Some(oldest) = dedup_order.pop_front() {
            dedup_set.remove(&oldest);
        }
    }
    true
}

async fn handle_sequenced_event(
    sequenced: SequencedEvent,
    control: &ControlClient,
    shared: &Arc<McpBridgeSharedState>,
    workspace_cache: &mut HashMap<String, String>,
    dedup_set: &mut HashSet<String>,
    dedup_order: &mut VecDeque<String>,
) {
    let cursor = sequenced.seq;
    let outbound = match sequenced.event {
        CoreEvent::PromptSubmitted {
            thread, user_item, ..
        } => {
            workspace_cache.insert(thread.id.clone(), thread.workspace_id.clone());
            match user_item.item {
                TranscriptItem::UserMessage { id, content, .. } => {
                    if !mark_emitted_once(
                        format!("msg:{}:{id}", thread.id),
                        dedup_set,
                        dedup_order,
                    ) {
                        return;
                    }
                    Some(OutboundMcpEvent {
                        event_name: MCP_EVENT_MESSAGE_CREATED,
                        workspace_id: thread.workspace_id.clone(),
                        thread_id: thread.id.clone(),
                        role: Some("user".to_string()),
                        content: Some(content.clone()),
                        cursor,
                        data: json!({
                            "workspace_id": thread.workspace_id,
                            "thread_id": thread.id,
                            "item_id": id,
                            "item_seq": user_item.item_seq,
                            "role": "user",
                            "content": content,
                        }),
                    })
                }
                _ => None,
            }
        }
        CoreEvent::TranscriptItemAppended { thread_id, item }
        | CoreEvent::TranscriptItemUpserted { thread_id, item } => match item.item {
            TranscriptItem::UserMessage { id, content, .. } => {
                if !mark_emitted_once(
                    format!("msg:{thread_id}:{id}"),
                    dedup_set,
                    dedup_order,
                ) {
                    return;
                }
                let workspace_id =
                    resolve_workspace_id(&thread_id, control, workspace_cache).await;
                Some(OutboundMcpEvent {
                    event_name: MCP_EVENT_MESSAGE_CREATED,
                    workspace_id: workspace_id.clone(),
                    thread_id: thread_id.clone(),
                    role: Some("user".to_string()),
                    content: Some(content.clone()),
                    cursor,
                    data: json!({
                        "workspace_id": workspace_id,
                        "thread_id": thread_id,
                        "item_id": id,
                        "item_seq": item.item_seq,
                        "role": "user",
                        "content": content,
                    }),
                })
            }
            TranscriptItem::AssistantMessage {
                id,
                content,
                is_streaming: false,
                ..
            } => {
                // Loop-prevention guard: never emit `p4d.message.created` for replies written by
                // `p4d_reply_thread` (`external_reply` mode).
                if id.starts_with(MCP_EXTERNAL_REPLY_ID_PREFIX) {
                    return;
                }
                if !mark_emitted_once(
                    format!("msg:{thread_id}:{id}"),
                    dedup_set,
                    dedup_order,
                ) {
                    return;
                }
                let workspace_id =
                    resolve_workspace_id(&thread_id, control, workspace_cache).await;
                Some(OutboundMcpEvent {
                    event_name: MCP_EVENT_MESSAGE_CREATED,
                    workspace_id: workspace_id.clone(),
                    thread_id: thread_id.clone(),
                    role: Some("assistant".to_string()),
                    content: Some(content.clone()),
                    cursor,
                    data: json!({
                        "workspace_id": workspace_id,
                        "thread_id": thread_id,
                        "item_id": id,
                        "item_seq": item.item_seq,
                        "role": "assistant",
                        "content": content,
                    }),
                })
            }
            _ => None,
        },
        CoreEvent::ThreadStateUpdated {
            thread_id,
            state: ThreadRunState::Completed,
            ..
        } => {
            let workspace_id = resolve_workspace_id(&thread_id, control, workspace_cache).await;
            Some(OutboundMcpEvent {
                event_name: MCP_EVENT_THREAD_COMPLETED,
                workspace_id: workspace_id.clone(),
                thread_id: thread_id.clone(),
                role: None,
                content: None,
                cursor,
                data: json!({
                    "workspace_id": workspace_id,
                    "thread_id": thread_id,
                    "run_state": "completed",
                }),
            })
        }
        CoreEvent::InteractionRequested {
            updated_thread,
            item,
        } => {
            workspace_cache.insert(updated_thread.id.clone(), updated_thread.workspace_id.clone());
            let (interaction_id, kind, summary) = match &item.item {
                TranscriptItem::Interaction { card, .. } => {
                    let (kind, summary) = match &card.payload {
                        InteractionPayload::Approval(_) => ("approval", card.summary.clone()),
                        InteractionPayload::Question(q) => {
                            let text = if !q.prompt.trim().is_empty() {
                                q.prompt.clone()
                            } else {
                                card.summary.clone()
                            };
                            ("question", text)
                        }
                    };
                    (card.id.clone(), kind, summary)
                }
                _ => (item.item.id().to_string(), "interaction", String::new()),
            };
            Some(OutboundMcpEvent {
                event_name: MCP_EVENT_APPROVAL_REQUIRED,
                workspace_id: updated_thread.workspace_id.clone(),
                thread_id: updated_thread.id.clone(),
                role: None,
                content: None,
                cursor,
                data: json!({
                    "workspace_id": updated_thread.workspace_id,
                    "thread_id": updated_thread.id,
                    "interaction_id": interaction_id,
                    "kind": kind,
                    "summary": summary,
                    "item_seq": item.item_seq,
                }),
            })
        }
        _ => None,
    };

    let Some(ev) = outbound else {
        return;
    };

    let now_ms = unix_epoch_ms();
    let matching: Vec<McpEventSubscriptionRecord> = shared
        .list_active_subscriptions(now_ms)
        .into_iter()
        .filter(|sub| subscription_matches(sub, &ev))
        .collect();

    if matching.is_empty() {
        return;
    }

    let event_id = generate_event_id();
    let timestamp_rfc3339 = format_rfc3339_utc_ms(now_ms);
    let webhook_timestamp = now_ms.div_euclid(1000);
    let payload = json!({
        "eventId": event_id,
        "name": ev.event_name,
        "timestamp": timestamp_rfc3339,
        "data": ev.data,
        "cursor": ev.cursor,
    });
    let Ok(raw_body) = serde_json::to_vec(&payload) else {
        return;
    };

    let webhook_client = shared.webhook_client();
    for sub in matching {
        let client = Arc::clone(&webhook_client);
        let body = raw_body.clone();
        let webhook_id = event_id.clone();
        tokio::spawn(async move {
            let signature = match sign_standard_webhook(
                &sub.secret,
                &webhook_id,
                webhook_timestamp,
                &body,
            ) {
                Ok(sig) => sig,
                Err(err) => {
                    eprintln!(
                        "[mcp_bridge] failed to sign webhook for subscription {}: {err}",
                        sub.subscription_id
                    );
                    return;
                }
            };
            let headers = vec![
                ("Content-Type".to_string(), "application/json".to_string()),
                ("webhook-id".to_string(), webhook_id),
                ("webhook-timestamp".to_string(), webhook_timestamp.to_string()),
                ("webhook-signature".to_string(), signature),
                (
                    "X-MCP-Subscription-Id".to_string(),
                    sub.subscription_id.clone(),
                ),
            ];
            match client
                .post_json(&sub.callback_url, headers, body, WEBHOOK_DELIVERY_TIMEOUT)
                .await
            {
                Ok(resp) if (200..300).contains(&resp.status_code) => {}
                Ok(resp) => {
                    eprintln!(
                        "[mcp_bridge] webhook delivery for subscription {} returned HTTP {}",
                        sub.subscription_id, resp.status_code
                    );
                }
                Err(err) => {
                    eprintln!(
                        "[mcp_bridge] webhook delivery failed for subscription {}: {err}",
                        sub.subscription_id
                    );
                }
            }
        });
    }
}

fn subscription_matches(sub: &McpEventSubscriptionRecord, ev: &OutboundMcpEvent) -> bool {
    if super::canonical_mcp_event_name(&sub.event_name)
        != super::canonical_mcp_event_name(ev.event_name)
    {
        return false;
    }
    let filter = sub.parsed_filter();
    if let Some(ws) = filter.workspace_id.as_deref().filter(|s| !s.trim().is_empty())
        && ws.trim() != ev.workspace_id
    {
        return false;
    }
    if let Some(tid) = filter.thread_id.as_deref().filter(|s| !s.trim().is_empty())
        && tid.trim() != ev.thread_id
    {
        return false;
    }
    if ev.event_name == MCP_EVENT_MESSAGE_CREATED {
        if let Some(role) = filter.role.as_deref().filter(|s| !s.trim().is_empty())
            && !ev
                .role
                .as_deref()
                .is_some_and(|r| r.eq_ignore_ascii_case(role.trim()))
        {
            return false;
        }
        if let Some(mention) = filter.mention.as_deref().filter(|s| !s.trim().is_empty()) {
            let needle = mention.trim().to_ascii_lowercase();
            let hay = ev.content.as_deref().unwrap_or("").to_ascii_lowercase();
            if !hay.contains(&needle) {
                return false;
            }
        }
    }
    true
}
