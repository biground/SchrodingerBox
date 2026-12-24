//! CoreWorker lifecycle, control-plane dispatch, and MCP tool/subscription handlers (`WO-137A`).

use serde_json::json;

use super::*;
use crate::mcp_bridge::{
    MCP_EXTERNAL_REPLY_ID_PREFIX, McpBridgeAction, McpBridgeActionReply, McpBridgeStatusSnapshot,
    McpReplyMode, generate_mcp_bearer_token, start_mcp_bridge_server,
};
use crate::store::format_transcript_timestamp_label;

impl CoreWorker {
    /// Builds a redacted [`McpBridgeStatusSnapshot`] (never leaks webhook signing secrets).
    pub(super) fn mcp_bridge_status_snapshot(&self, now: i64) -> McpBridgeStatusSnapshot {
        let subscriptions = self
            .db
            .list_mcp_event_subscriptions(now)
            .unwrap_or_default()
            .into_iter()
            .map(|rec| rec.to_redacted_summary())
            .collect();
        let listen_addr = self
            .mcp_bridge_handle
            .as_ref()
            .map(|h| h.listen_addr.to_string());
        McpBridgeStatusSnapshot {
            enabled: self.mcp_bridge_config.enabled,
            running: self.mcp_bridge_handle.is_some(),
            listen_addr,
            port: self
                .mcp_bridge_handle
                .as_ref()
                .map(|h| h.listen_addr.port())
                .unwrap_or(self.mcp_bridge_config.port),
            bearer_token: self.mcp_bridge_config.bearer_token.clone(),
            allow_user_turn_trigger: self.mcp_bridge_config.allow_user_turn_trigger,
            last_error: self.mcp_bridge_last_error.clone(),
            subscriptions,
        }
    }

    pub(super) fn emit_mcp_bridge_status(&self, now: i64) {
        self.emit(CoreEvent::McpBridgeStatusUpdated(
            self.mcp_bridge_status_snapshot(now),
        ));
    }

    /// Reconciles the running MCP gateway listener against `self.mcp_bridge_config`.
    ///
    /// - When `enabled == false`, stops any running server cleanly (zero side effects on boot).
    /// - When `enabled == true`, keeps the existing listener if bound to the same port (hot-updating
    ///   bearer token and `allow_user_turn_trigger` in memory), or rebinds when starting / port changed.
    pub(super) fn sync_mcp_bridge_server(&mut self, now: i64, force_rebind: bool) {
        self.mcp_bridge_shared
            .set_bearer_token(self.mcp_bridge_config.bearer_token.clone());
        self.mcp_bridge_shared
            .set_allow_user_turn_trigger(self.mcp_bridge_config.allow_user_turn_trigger);

        if let Ok(active_subs) = self.db.list_mcp_event_subscriptions(now) {
            self.mcp_bridge_shared.replace_subscriptions(active_subs);
        }

        if !self.mcp_bridge_config.enabled {
            self.stop_mcp_bridge_server();
            self.mcp_bridge_last_error = None;
            return;
        }

        let needs_restart = match self.mcp_bridge_handle.as_ref() {
            None => true,
            Some(handle) => {
                force_rebind
                    || (self.mcp_bridge_config.port != 0
                        && handle.listen_addr.port() != self.mcp_bridge_config.port)
            }
        };

        if !needs_restart {
            self.mcp_bridge_last_error = None;
            return;
        }

        self.stop_mcp_bridge_server();

        let rt_handle = self.peer_net.handle();
        let port = self.mcp_bridge_config.port;
        let shared = Arc::clone(&self.mcp_bridge_shared);
        let control = self.peer_control_client.clone();
        let subscriptions = self.subscriptions.clone();

        match rt_handle.block_on(start_mcp_bridge_server(port, shared, control, subscriptions)) {
            Ok(handle) => {
                self.mcp_bridge_handle = Some(handle);
                self.mcp_bridge_last_error = None;
            }
            Err(err) => {
                self.mcp_bridge_handle = None;
                self.mcp_bridge_last_error = Some(err);
            }
        }
    }

    pub(super) fn stop_mcp_bridge_server(&mut self) {
        if let Some(mut handle) = self.mcp_bridge_handle.take() {
            handle.stop();
        }
    }

    pub(super) fn handle_configure_mcp_bridge(
        &mut self,
        enabled: Option<bool>,
        port: Option<u16>,
        allow_user_turn_trigger: Option<bool>,
        now: i64,
    ) {
        let mut port_changed = false;
        if let Some(en) = enabled {
            self.mcp_bridge_config.enabled = en;
        }
        if let Some(p) = port {
            if self.mcp_bridge_config.port != p {
                self.mcp_bridge_config.port = p;
                port_changed = true;
            }
        }
        if let Some(allow) = allow_user_turn_trigger {
            self.mcp_bridge_config.allow_user_turn_trigger = allow;
        }
        if self.mcp_bridge_config.bearer_token.trim().is_empty() {
            self.mcp_bridge_config.bearer_token = generate_mcp_bearer_token();
        }

        if let Err(err) = self.db.save_mcp_bridge_config(&self.mcp_bridge_config, now) {
            self.mcp_bridge_last_error = Some(err.to_string());
            self.emit(CoreEvent::Error {
                operation: "ConfigureMcpBridge".into(),
                message: err.to_string(),
            });
            self.emit_mcp_bridge_status(now);
            return;
        }

        self.sync_mcp_bridge_server(now, port_changed);
        self.emit_mcp_bridge_status(now);
    }

    pub(super) fn handle_rotate_mcp_bridge_token(&mut self, now: i64) {
        self.mcp_bridge_config.bearer_token = generate_mcp_bearer_token();
        self.mcp_bridge_shared
            .set_bearer_token(self.mcp_bridge_config.bearer_token.clone());
        if let Err(err) = self.db.save_mcp_bridge_config(&self.mcp_bridge_config, now) {
            self.mcp_bridge_last_error = Some(err.to_string());
            self.emit(CoreEvent::Error {
                operation: "RotateMcpBridgeToken".into(),
                message: err.to_string(),
            });
        }
        self.emit_mcp_bridge_status(now);
    }

    pub(super) fn handle_remove_mcp_bridge_subscription(&mut self, subscription_id: &str, now: i64) {
        let trimmed = subscription_id.trim();
        match self.db.delete_mcp_event_subscription(trimmed) {
            Ok(_) => {
                self.mcp_bridge_shared.remove_subscription(trimmed);
                self.emit_mcp_bridge_status(now);
            }
            Err(err) => {
                self.emit(CoreEvent::Error {
                    operation: "RemoveMcpBridgeSubscription".into(),
                    message: err.to_string(),
                });
            }
        }
    }

    /// Executes an internal [`McpBridgeAction`] sent from the async MCP HTTP server.
    pub(super) fn handle_mcp_bridge_action(
        &mut self,
        action: McpBridgeAction,
        now: i64,
    ) -> McpBridgeActionReply {
        match action {
            McpBridgeAction::ListWorkspaces => match self.db.list_projects(now) {
                Ok(projects) => {
                    let list: Vec<serde_json::Value> = projects
                        .into_iter()
                        .map(|p| {
                            json!({
                                "id": p.id,
                                "name": p.name,
                                "root_path": p.path,
                                "short_badge": p.short_badge,
                                "worktree_policy": p.worktree_policy.code(),
                                "is_unity_project": p.is_unity_project,
                            })
                        })
                        .collect();
                    McpBridgeActionReply::ok(json!({ "workspaces": list }))
                }
                Err(err) => McpBridgeActionReply::err(-32603, err.to_string()),
            },
            McpBridgeAction::ListThreads {
                workspace_id,
                limit,
            } => match self.db.list_mcp_threads(workspace_id.as_deref(), limit) {
                Ok(threads) => McpBridgeActionReply::ok(json!({ "threads": threads })),
                Err(err) => McpBridgeActionReply::err(-32603, err.to_string()),
            },
            McpBridgeAction::ReadThread {
                thread_id,
                after_seq,
                limit,
                max_bytes,
            } => {
                match self.db.get_thread_metadata(&thread_id, now) {
                    Ok(Some(_)) => {}
                    Ok(None) => {
                        return McpBridgeActionReply::err(
                            -32004,
                            format!("thread '{thread_id}' not found"),
                        );
                    }
                    Err(err) => return McpBridgeActionReply::err(-32603, err.to_string()),
                }
                match self
                    .db
                    .read_thread_messages(&thread_id, None, after_seq, limit, max_bytes)
                {
                    Ok(view) => McpBridgeActionReply::ok(json!({
                        "thread_id": thread_id,
                        "cursor_seq": view.latest_seq,
                        "earliest_seq": view.earliest_seq,
                        "next_after_seq": view.next_after_seq,
                        "has_more": view.has_more,
                        "total_bytes": view.total_bytes,
                        "max_bytes": view.max_bytes,
                        "truncated": view.truncated,
                        "messages": view.messages,
                    })),
                    Err(err) => McpBridgeActionReply::err(-32603, err.to_string()),
                }
            }
            McpBridgeAction::ReplyThread {
                thread_id,
                text,
                source_label,
                mode,
            } => {
                let meta = match self.db.get_thread_metadata(&thread_id, now) {
                    Ok(Some(m)) => m,
                    Ok(None) => {
                        return McpBridgeActionReply::err(
                            -32004,
                            format!("thread '{thread_id}' not found"),
                        );
                    }
                    Err(err) => return McpBridgeActionReply::err(-32603, err.to_string()),
                };

                if self
                    .db
                    .get_thread_archived_at_ms(&thread_id)
                    .ok()
                    .flatten()
                    .is_some()
                {
                    return McpBridgeActionReply::err(
                        -32003,
                        format!("thread '{thread_id}' is archived and read-only"),
                    );
                }

                match mode {
                    McpReplyMode::ExternalReply => {
                        let item_id = self.next_notice_id(MCP_EXTERNAL_REPLY_ID_PREFIX.trim_end_matches('-'));
                        let formatted_content = if source_label.trim().is_empty() {
                            text
                        } else {
                            format!("[{}] {}", source_label.trim(), text)
                        };
                        let ts = format_transcript_timestamp_label(now, now);
                        let item = TranscriptItem::assistant(item_id.clone(), formatted_content, ts, false);
                        match self.db.append_transcript_item(&thread_id, &item, now) {
                            Ok(item_seq) => {
                                self.emit(CoreEvent::TranscriptItemAppended {
                                    thread_id: thread_id.clone(),
                                    item: SequencedTranscriptItem { item_seq, item },
                                });
                                McpBridgeActionReply::ok(json!({
                                    "ok": true,
                                    "mode": "external_reply",
                                    "thread_id": thread_id,
                                    "item_id": item_id,
                                    "item_seq": item_seq,
                                    "triggered_harness": false,
                                }))
                            }
                            Err(err) => McpBridgeActionReply::err(-32603, err.to_string()),
                        }
                    }
                    McpReplyMode::SendUserTurn => {
                        if !self.mcp_bridge_config.allow_user_turn_trigger {
                            return McpBridgeActionReply::err(
                                -32003,
                                "permission denied: mode 'send_user_turn' is disabled by gateway configuration (allow_user_turn_trigger=false)",
                            );
                        }
                        self.handle_submit_prompt_inner(
                            "McpReplyThread",
                            meta.workspace_id.clone(),
                            Some(thread_id.clone()),
                            text,
                            meta.harness,
                            meta.model_id.clone(),
                            meta.thinking_level,
                            SubmitOrigin::User {
                                draft_key: thread_id.clone(),
                                draft_version: 0,
                            },
                            Vec::new(),
                            Vec::new(),
                            Vec::new(),
                            false,
                            now,
                        );
                        McpBridgeActionReply::ok(json!({
                            "ok": true,
                            "mode": "send_user_turn",
                            "thread_id": thread_id,
                            "triggered_harness": true,
                        }))
                    }
                }
            }
            McpBridgeAction::SaveSubscription(record) => {
                match self.db.insert_mcp_event_subscription(&record) {
                    Ok(()) => {
                        self.mcp_bridge_shared.upsert_subscription(record);
                        self.emit_mcp_bridge_status(now);
                        McpBridgeActionReply::ok(json!({ "saved": true }))
                    }
                    Err(err) => McpBridgeActionReply::err(-32603, err.to_string()),
                }
            }
            McpBridgeAction::RemoveSubscription { subscription_id } => {
                match self.db.delete_mcp_event_subscription(&subscription_id) {
                    Ok(removed) => {
                        self.mcp_bridge_shared.remove_subscription(&subscription_id);
                        self.emit_mcp_bridge_status(now);
                        McpBridgeActionReply::ok(json!({ "unsubscribed": removed }))
                    }
                    Err(err) => McpBridgeActionReply::err(-32603, err.to_string()),
                }
            }
            McpBridgeAction::LookupThreadWorkspace { thread_id } => {
                match self.db.get_thread_metadata(&thread_id, now) {
                    Ok(Some(meta)) => McpBridgeActionReply::ok(json!({
                        "thread_id": thread_id,
                        "workspace_id": meta.workspace_id,
                    })),
                    Ok(None) => McpBridgeActionReply::err(-32004, "thread not found"),
                    Err(err) => McpBridgeActionReply::err(-32603, err.to_string()),
                }
            }
        }
    }
}
