//! Native thread forking orchestration across Codex (`thread/fork` with `lastTurnId` +
//! `thread/revert`/`thread/rollback` verification), Pi (active-branch `fork` + read-only JSONL v3
//! truncation), and `agy` (ACP `session/fork` with persisted `native_message_id`), with explicit
//! `ExcerptFallback`（「摘录新建」）degradation and strict remote-thread / state-isolation
//! boundaries (`V3-19`, `WO-153`).

use std::path::Path;

use super::*;

enum NativeForkAttempt {
    Native {
        native_session_id: String,
        native_session_file: Option<String>,
    },
    Fallback {
        reason: String,
    },
}

struct PiForkTargetResolution {
    target_entry_id: String,
    direct_next_user_entry_id: Option<String>,
    dropped_entry_ids: Vec<String>,
}

fn is_substantive_transcript_item(item: &TranscriptItem) -> bool {
    !matches!(item, TranscriptItem::SystemNotice { .. })
}

fn is_non_empty_user_message(item: &TranscriptItem) -> bool {
    matches!(
        item,
        TranscriptItem::UserMessage {
            content,
            annotations,
            images,
            ..
        } if !content.trim().is_empty() || !annotations.is_empty() || !images.is_empty()
    )
}

fn has_subsequent_same_turn_items(
    source_items: &[StoredTranscriptForkRow],
    cutoff_seq: i64,
) -> bool {
    source_items
        .iter()
        .find(|row| row.item_seq > cutoff_seq && is_substantive_transcript_item(&row.item))
        .is_some_and(|first_after| !matches!(first_after.item, TranscriptItem::UserMessage { .. }))
}

fn extract_codex_response_turns(raw: &serde_json::Value) -> Option<Vec<NativeTurnRecord>> {
    let has_turns = raw
        .get("thread")
        .and_then(|t| t.get("turns"))
        .or_else(|| raw.get("turns"))
        .and_then(serde_json::Value::as_array)
        .is_some_and(|arr| !arr.is_empty());
    if !has_turns {
        return None;
    }
    let turns = parse_codex_thread_read_turns(raw);
    (!turns.is_empty()).then_some(turns)
}

fn codex_turns_strictly_truncated(
    forked_turns: &[NativeTurnRecord],
    expected_kept_count: usize,
    kept_turn_ids: &[String],
    target_turn_id: &str,
    dropped_turn_ids: &[String],
) -> bool {
    if forked_turns.is_empty() || forked_turns.len() != expected_kept_count {
        return false;
    }
    if forked_turns
        .iter()
        .any(|t| dropped_turn_ids.iter().any(|dropped| dropped == &t.turn_id))
    {
        return false;
    }
    let preserves_source_ids = forked_turns
        .iter()
        .any(|t| kept_turn_ids.iter().any(|kept| kept == &t.turn_id));
    if preserves_source_ids
        && forked_turns.last().map(|t| t.turn_id.as_str()) != Some(target_turn_id)
    {
        return false;
    }
    true
}

fn normalize_native_user_prompt(raw: &str) -> String {
    let stripped = strip_prediction_instruction(raw);
    let trimmed = stripped.trim();
    if trimmed.starts_with("[WORKTREE POLICY FORBID]")
        && let Some((_, rest)) = trimmed.split_once("\n\n")
    {
        return rest.trim().to_string();
    }
    trimmed.to_string()
}

fn codex_turn_matches_target(
    cand: &NativeTurnRecord,
    target_user_text: Option<&str>,
    target_assistant_text: Option<&str>,
    allow_empty_text_positional: bool,
) -> bool {
    let user_ok = target_user_text.is_some_and(|txt| {
        cand.matches_user_prompt(txt)
            || cand
                .user_prompt_texts
                .iter()
                .any(|p| normalize_native_user_prompt(p) == txt)
    });
    if target_user_text.is_some() && !cand.user_prompt_texts.is_empty() && !user_ok {
        return false;
    }

    let cand_has_assistant = cand.items.iter().any(|it| match it {
        CodexThreadItem::AgentMessage { text, .. } => !text.trim().is_empty(),
        _ => false,
    });
    let assistant_ok = target_assistant_text.is_some_and(|txt| {
        cand.items.iter().any(|it| match it {
            CodexThreadItem::AgentMessage { text, .. } => text.trim() == txt,
            _ => false,
        })
    });
    if target_assistant_text.is_some() && cand_has_assistant && !assistant_ok {
        return false;
    }

    if target_user_text.is_some() || target_assistant_text.is_some() {
        user_ok || assistant_ok
    } else {
        allow_empty_text_positional
    }
}

fn resolve_codex_fork_turn_index(
    source_items: &[StoredTranscriptForkRow],
    cutoff_seq: i64,
    native_turns: &[NativeTurnRecord],
) -> Option<usize> {
    if native_turns.is_empty() {
        return None;
    }
    let kept_rows: Vec<&StoredTranscriptForkRow> = source_items
        .iter()
        .filter(|row| row.item_seq <= cutoff_seq && is_substantive_transcript_item(&row.item))
        .collect();
    if kept_rows.is_empty() {
        return None;
    }

    let last_user_pos = kept_rows
        .iter()
        .rposition(|row| is_non_empty_user_message(&row.item));
    let target_turn_rows = match last_user_pos {
        Some(pos) => &kept_rows[pos..],
        None => &kept_rows[..],
    };

    // Tier 1: persisted Codex `turn_id` stored in `transcript_items.native_message_id`.
    for row in target_turn_rows.iter().rev() {
        if let Some(ref persisted_turn_id) = row.native_message_id
            && let Some(idx) = native_turns
                .iter()
                .position(|t| t.turn_id == *persisted_turn_id)
        {
            return Some(idx);
        }
    }

    // Tier 2: exact Codex native `item.id` match against `thread/read` turn items.
    for row in target_turn_rows.iter().rev() {
        if matches!(row.item, TranscriptItem::UserMessage { .. }) {
            continue;
        }
        if let Some(idx) = native_turns
            .iter()
            .position(|t| t.items.iter().any(|it| it.id() == row.item_id))
        {
            return Some(idx);
        }
    }

    // Tier 3: strict exact-text user/assistant verification (fail-closed on text mismatch,
    // substring-only similarity, or ambiguous turn-count drift).
    let kept_user_texts: Vec<Option<&str>> = kept_rows
        .iter()
        .filter(|row| is_non_empty_user_message(&row.item))
        .map(|row| match &row.item {
            TranscriptItem::UserMessage { content, .. } => {
                let t = content.trim();
                (!t.is_empty()).then_some(t)
            }
            _ => None,
        })
        .collect();
    let kept_user_turns = kept_user_texts.len();
    let total_user_turns = source_items
        .iter()
        .filter(|row| is_non_empty_user_message(&row.item))
        .count();
    if kept_user_turns == 0 {
        return None;
    }

    let target_user_text = kept_user_texts.last().copied().flatten();
    let target_assistant_text =
        target_turn_rows
            .iter()
            .rev()
            .find_map(|row| match &row.item {
                TranscriptItem::AssistantMessage {
                    content,
                    is_streaming: false,
                    ..
                } if !content.trim().is_empty() => Some(content.trim()),
                _ => None,
            });

    if native_turns.len() == total_user_turns && kept_user_turns <= native_turns.len() {
        let cand_idx = kept_user_turns - 1;
        return codex_turn_matches_target(
            &native_turns[cand_idx],
            target_user_text,
            target_assistant_text,
            true,
        )
        .then_some(cand_idx);
    }

    // Count drift (e.g. a failed dispatch left an extra UserMessage in SQLite): only accept a
    // unique exact text match within `0..kept_user_turns` so a later turn can never be selected.
    let upper = native_turns.len().min(kept_user_turns);
    let matches: Vec<usize> = (0..upper)
        .filter(|&idx| {
            codex_turn_matches_target(
                &native_turns[idx],
                target_user_text,
                target_assistant_text,
                false,
            )
        })
        .collect();
    if matches.len() != 1 {
        return None;
    }
    if target_assistant_text.is_none() {
        let Some(u_txt) = target_user_text else {
            return None;
        };
        let same_user_count = kept_user_texts
            .iter()
            .filter(|t| **t == Some(u_txt))
            .count();
        if same_user_count != 1 {
            return None;
        }
    }
    Some(matches[0])
}

fn extract_imported_pi_entry_id(item_id: &str) -> Option<&str> {
    let rest = item_id.strip_prefix("imp-pi-")?;
    let after_role = rest
        .split_once("-u-")
        .or_else(|| rest.split_once("-a-"))
        .map(|(_, tail)| tail)?;
    let (entry_id, suffix) = after_role.rsplit_once('-')?;
    if !entry_id.is_empty() && !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()) {
        Some(entry_id)
    } else {
        None
    }
}

fn resolve_pi_fork_target_entry(
    plan: &PiBranchPlan,
    source_items: &[StoredTranscriptForkRow],
    cutoff_seq: i64,
) -> Option<PiForkTargetResolution> {
    if plan.active_branch.is_empty() {
        return None;
    }
    let kept_rows: Vec<&StoredTranscriptForkRow> = source_items
        .iter()
        .filter(|row| row.item_seq <= cutoff_seq && is_substantive_transcript_item(&row.item))
        .collect();
    let target_row = *kept_rows.last()?;

    // Tier 1: persisted native entry id.
    let mut target_branch_idx = target_row
        .native_message_id
        .as_deref()
        .and_then(|nid| plan.active_branch.iter().position(|e| e.id == nid));

    // Tier 2: direct item_id or imported Pi `imp-pi-...-{entry_id}-{idx}` match.
    if target_branch_idx.is_none() {
        target_branch_idx = plan
            .active_branch
            .iter()
            .position(|e| e.id == target_row.item_id)
            .or_else(|| {
                extract_imported_pi_entry_id(&target_row.item_id)
                    .and_then(|eid| plan.active_branch.iter().position(|e| e.id == eid))
            });
    }

    // Tier 3: non-reasoning ToolCall matched by exact `toolCallId` (preferring its `toolResult`
    // entry so the call/result pair stays intact and subsequent turns/steps are cut off).
    if target_branch_idx.is_none()
        && let TranscriptItem::ToolCall(ref tool) = target_row.item
        && tool.tool_name != "reasoning"
    {
        target_branch_idx = plan
            .active_branch
            .iter()
            .position(|e| e.tool_result_call_id.as_deref() == Some(tool.id.as_str()))
            .or_else(|| {
                plan.active_branch
                    .iter()
                    .position(|e| e.tool_call_ids.iter().any(|cid| cid == &tool.id))
            });
    }

    // Tier 4: align by user-turn slice with strict user + assistant/thinking text verification
    // (fail-closed on count drift, text mismatch, or ambiguous duplicate prompts).
    if target_branch_idx.is_none() {
        let branch_users: Vec<(usize, Option<String>)> = plan
            .active_branch
            .iter()
            .enumerate()
            .filter_map(|(idx, e)| {
                (e.entry_type == "message" && e.role.as_deref() == Some("user")).then(|| {
                    let normalized = e.visible_text.as_deref().map(normalize_native_user_prompt);
                    (idx, normalized)
                })
            })
            .collect();
        let kept_user_texts: Vec<Option<&str>> = kept_rows
            .iter()
            .filter(|row| is_non_empty_user_message(&row.item))
            .map(|row| match &row.item {
                TranscriptItem::UserMessage { content, .. } => {
                    let t = content.trim();
                    (!t.is_empty()).then_some(t)
                }
                _ => None,
            })
            .collect();
        let kept_user_turns = kept_user_texts.len();
        let total_sqlite_users = source_items
            .iter()
            .filter(|row| is_non_empty_user_message(&row.item))
            .count();

        if kept_user_turns >= 1 && !branch_users.is_empty() {
            let target_user_text = kept_user_texts.last().copied().flatten();
            let last_user_pos = kept_rows
                .iter()
                .rposition(|row| is_non_empty_user_message(&row.item))
                .unwrap_or(0);
            let turn_kept_rows = &kept_rows[last_user_pos..];
            let counts_aligned = total_sqlite_users == branch_users.len();

            let match_in_turn = |turn_idx: usize| -> Option<usize> {
                let (turn_start, ref branch_user_text) = branch_users[turn_idx];
                let user_text_ok = match target_user_text {
                    Some(expected) => branch_user_text.as_deref() == Some(expected),
                    None => branch_user_text.is_none() && counts_aligned,
                };
                if !user_text_ok {
                    return None;
                }
                let turn_end = branch_users
                    .get(turn_idx + 1)
                    .map(|(idx, _)| *idx)
                    .unwrap_or(plan.active_branch.len());

                match &target_row.item {
                    TranscriptItem::UserMessage { .. } => Some(turn_start),
                    TranscriptItem::AssistantMessage { content, .. } => {
                        let visible_assts: Vec<(usize, &str)> = (turn_start..turn_end)
                            .filter_map(|idx| {
                                let entry = &plan.active_branch[idx];
                                if entry.entry_type == "message"
                                    && entry.role.as_deref() == Some("assistant")
                                    && let Some(ref text) = entry.visible_text
                                {
                                    Some((idx, text.as_str()))
                                } else {
                                    None
                                }
                            })
                            .collect();
                        let asst_ord = turn_kept_rows
                            .iter()
                            .filter(|row| {
                                matches!(
                                    row.item,
                                    TranscriptItem::AssistantMessage {
                                        is_streaming: false,
                                        ..
                                    }
                                )
                            })
                            .count();
                        let needle = content.trim();
                        if !needle.is_empty() {
                            let ordinal_exact = asst_ord
                                .checked_sub(1)
                                .and_then(|pos| visible_assts.get(pos))
                                .filter(|(_, txt)| *txt == needle)
                                .map(|(idx, _)| *idx);
                            let unique_text = {
                                let matches: Vec<usize> = visible_assts
                                    .iter()
                                    .filter(|(_, txt)| *txt == needle)
                                    .map(|(idx, _)| *idx)
                                    .collect();
                                (matches.len() == 1).then_some(matches[0])
                            };
                            ordinal_exact.or(unique_text)
                        } else if counts_aligned {
                            asst_ord
                                .checked_sub(1)
                                .and_then(|pos| visible_assts.get(pos))
                                .map(|(idx, _)| *idx)
                        } else {
                            None
                        }
                    }
                    TranscriptItem::ToolCall(tool) if tool.tool_name == "reasoning" => {
                        let detail = match &tool.payload {
                            ToolPayload::Text { detail } => detail.trim(),
                            _ => "",
                        };
                        if detail.is_empty() {
                            return None;
                        }
                        let reasoning_ord = turn_kept_rows
                            .iter()
                            .filter(|row| {
                                matches!(
                                    &row.item,
                                    TranscriptItem::ToolCall(t) if t.tool_name == "reasoning"
                                )
                            })
                            .count();
                        let thinking_assts: Vec<(usize, &str)> = (turn_start..turn_end)
                            .filter_map(|idx| {
                                let entry = &plan.active_branch[idx];
                                if entry.entry_type == "message"
                                    && entry.role.as_deref() == Some("assistant")
                                    && let Some(ref think) = entry.thinking_text
                                {
                                    Some((idx, think.as_str()))
                                } else {
                                    None
                                }
                            })
                            .collect();
                        let ordinal_exact = reasoning_ord
                            .checked_sub(1)
                            .and_then(|pos| thinking_assts.get(pos))
                            .filter(|(_, txt)| *txt == detail)
                            .map(|(idx, _)| *idx);
                        let unique_text = {
                            let matches: Vec<usize> = thinking_assts
                                .iter()
                                .filter(|(_, txt)| *txt == detail)
                                .map(|(idx, _)| *idx)
                                .collect();
                            (matches.len() == 1).then_some(matches[0])
                        };
                        ordinal_exact.or(unique_text)
                    }
                    _ => None,
                }
            };

            if counts_aligned && kept_user_turns <= branch_users.len() {
                target_branch_idx = match_in_turn(kept_user_turns - 1);
            } else {
                // Count drift (e.g. failed dispatch left an extra UserMessage in SQLite): search
                // only turns at ordinal `< kept_user_turns` and accept strictly a unique verified
                // match so we can never drift onto a later Pi turn and leak subsequent messages.
                let upper = branch_users.len().min(kept_user_turns);
                let matches: Vec<usize> = (0..upper).filter_map(match_in_turn).collect();
                if matches.len() == 1 {
                    let allow = match &target_row.item {
                        TranscriptItem::UserMessage { .. } => target_user_text.is_some_and(|u| {
                            kept_user_texts.iter().filter(|t| **t == Some(u)).count() == 1
                        }),
                        _ => true,
                    };
                    if allow {
                        target_branch_idx = Some(matches[0]);
                    }
                }
            }
        }
    }

    let target_idx = target_branch_idx?;
    let target_entry_id = plan.active_branch[target_idx].id.clone();
    let dropped_entry_ids: Vec<String> = plan.active_branch[(target_idx + 1)..]
        .iter()
        .map(|e| e.id.clone())
        .collect();
    let direct_next_user_entry_id = plan
        .active_branch
        .get(target_idx + 1)
        .filter(|next| {
            next.entry_type == "message"
                && next.role.as_deref() == Some("user")
                && next.parent_id.as_deref() == Some(target_entry_id.as_str())
        })
        .map(|next| next.id.clone());

    Some(PiForkTargetResolution {
        target_entry_id,
        direct_next_user_entry_id,
        dropped_entry_ids,
    })
}

impl CoreWorker {
    /// Handles [`UiCommand::ForkThread`]: branches a local thread at the current tip or a specific
    /// completed message (`item_seq` / `item_id`), attempting native harness fork first and
    /// explicitly degrading to `ForkMode::ExcerptFallback`（「摘录新建」）when unsupported.
    pub(super) fn handle_fork_thread(
        &mut self,
        source_thread_id: String,
        fork_from_item_seq: Option<i64>,
        fork_from_item_id: Option<String>,
        remote_host_id: Option<String>,
        now: i64,
    ) -> Result<Option<CoreEvent>, String> {
        if remote_host_id
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty())
        {
            return Err(REMOTE_FORK_UNSUPPORTED_MESSAGE.to_string());
        }

        let source_tid = source_thread_id.trim();
        if source_tid.is_empty() {
            return Err("分叉失败：缺少源会话 ID".to_string());
        }

        let source = self
            .db
            .get_thread_metadata(source_tid, now)
            .map_err(|e| format!("读取源会话元数据失败：{e}"))?
            .ok_or_else(|| format!("未找到源会话：{source_tid}"))?;

        let resolved_seq = if let Some(trimmed_id) = fork_from_item_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let found = self
                .db
                .get_transcript_item_seq_by_id(source_tid, trimmed_id)
                .map_err(|e| format!("解析分叉消息序号失败：{e}"))?;
            let Some(found_seq) = found else {
                return Err(format!("分叉失败：未在源会话中找到指定消息 {trimmed_id}"));
            };
            Some(found_seq)
        } else if let Some(seq) = fork_from_item_seq.filter(|&s| s > 0) {
            Some(seq)
        } else {
            self.db
                .get_latest_transcript_seq(source_tid)
                .map_err(|e| format!("读取源会话最新消息序号失败：{e}"))?
        };

        let source_items = self
            .db
            .list_transcript_items_for_fork(source_tid)
            .map_err(|e| format!("读取源会话消息列表失败：{e}"))?;
        let requires_truncation = resolved_seq.is_some_and(|seq| {
            source_items
                .iter()
                .any(|row| row.item_seq > seq && is_substantive_transcript_item(&row.item))
        });

        let inherited_worktree = self
            .db
            .get_thread_worktree(source_tid)
            .map_err(|e| format!("读取源会话 Worktree 元数据失败：{e}"))?;
        let cwd = self
            .db
            .get_thread_working_dir(source_tid)
            .ok()
            .flatten()
            .or_else(|| self.db.get_project_path(&source.workspace_id).ok().flatten())
            .filter(|s| !s.trim().is_empty());

        let attempt = match source.harness {
            HarnessKind::Codex => self.try_native_fork_codex(
                &source,
                resolved_seq,
                &source_items,
                requires_truncation,
                cwd.as_deref(),
            ),
            HarnessKind::Pi => self.try_native_fork_pi(
                &source,
                resolved_seq,
                &source_items,
                requires_truncation,
                cwd.as_deref(),
            ),
            HarnessKind::Agy => self.try_native_fork_agy(
                &source,
                resolved_seq,
                &source_items,
                requires_truncation,
                cwd.as_deref(),
            ),
        };

        let (fork_mode, native_session_id, native_session_file, fallback_reason) = match attempt {
            NativeForkAttempt::Native {
                native_session_id,
                native_session_file,
            } => (
                ForkMode::Native,
                Some(native_session_id),
                native_session_file,
                None,
            ),
            NativeForkAttempt::Fallback { reason } => {
                (ForkMode::ExcerptFallback, None, None, Some(reason))
            }
        };

        let fork_info = ThreadForkInfo {
            forked_from_thread_id: Some(source.id.clone()),
            forked_from_item_seq: resolved_seq,
            forked_from_title: source.title.clone(),
            fork_mode,
            fallback_reason: fallback_reason.clone(),
        };

        let excerpt_draft_text = if fork_mode == ForkMode::ExcerptFallback {
            let excerpt_msgs = self
                .db
                .read_fork_excerpt_messages(
                    source_tid,
                    resolved_seq,
                    DEFAULT_FORK_EXCERPT_MAX_MESSAGES,
                )
                .unwrap_or_default();
            Some(build_fork_excerpt_context_prefix(
                &source.title,
                resolved_seq,
                fallback_reason.as_deref(),
                &excerpt_msgs,
                DEFAULT_FORK_EXCERPT_MAX_BYTES,
            ))
        } else {
            None
        };

        let new_thread = self
            .db
            .create_forked_thread(
                &source,
                &fork_info,
                native_session_id.as_deref(),
                native_session_file.as_deref(),
                inherited_worktree.as_ref(),
                excerpt_draft_text.as_deref(),
                now,
            )
            .map_err(|e| format!("持久化分叉会话失败：{e}"))?;

        let journal_payload = serde_json::json!({
            "source_thread_id": source.id,
            "forked_from_item_seq": resolved_seq,
            "harness": source.harness.code(),
            "fork_mode": fork_mode.code(),
            "native_session_id": new_thread.native_session_id,
            "fallback_reason": fallback_reason,
        });
        let _ = self.db.append_journal_event(
            Some(&new_thread.id),
            "thread.forked",
            &journal_payload.to_string(),
            now,
        );

        Ok(Some(CoreEvent::ThreadForked {
            thread: new_thread,
            fork_info,
            excerpt_draft_text,
            worktree: inherited_worktree,
        }))
    }

    fn try_native_fork_codex(
        &mut self,
        source: &ThreadSummary,
        fork_item_seq: Option<i64>,
        source_items: &[StoredTranscriptForkRow],
        requires_truncation: bool,
        cwd: Option<&str>,
    ) -> NativeForkAttempt {
        let Some(source_native_sid) = source
            .native_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
        else {
            return NativeForkAttempt::Fallback {
                reason: "源 Codex 会话尚未建立原生会话 ID，已降级为摘录新建".to_string(),
            };
        };
        if self.codex_factory.is_none() {
            return NativeForkAttempt::Fallback {
                reason: "Codex 适配器未启用，已降级为摘录新建".to_string(),
            };
        }

        // Codex native truncation operates at turn granularity (`lastTurnId` / `thread/revert` /
        // `thread/rollback`). Refuse mid-turn cuts up front so intra-turn tool calls or replies
        // after `fork_item_seq` can never leak into the forked native session.
        if requires_truncation {
            let Some(cutoff_seq) = fork_item_seq else {
                return NativeForkAttempt::Fallback {
                    reason: "缺少有效的 Codex 分叉截断序号，已降级为摘录新建".to_string(),
                };
            };
            if has_subsequent_same_turn_items(source_items, cutoff_seq) {
                return NativeForkAttempt::Fallback {
                    reason: "所选分叉点位于 Codex 回合中间（同回合存在后续工具调用或回复），原生协议仅支持按完整回合截断，已降级为摘录新建"
                        .to_string(),
                };
            }
        }

        let mode = self
            .db
            .get_thread_permission_mode(&source.id)
            .ok()
            .flatten()
            .or_else(|| source.permission_mode.clone());
        let policy = crate::model::codex_permission_policy(mode.as_deref());
        let client = match self.ensure_codex_client() {
            Ok(c) => c,
            Err(err) => {
                return NativeForkAttempt::Fallback {
                    reason: format!("启动 Codex 进程失败（{err}），已降级为摘录新建"),
                };
            }
        };

        if !requires_truncation {
            let req = ThreadForkRequest {
                thread_id: source_native_sid,
                last_turn_id: None,
                cwd: cwd.map(str::to_string),
                model: source.model_id.clone(),
                approval_policy: policy.approval_policy_owned(),
                approvals_reviewer: policy.approvals_reviewer_owned(),
                sandbox: policy.sandbox_start_owned(),
                dynamic_tools: default_workbench_dynamic_tools(),
            };
            return match client.thread_fork(&req) {
                Ok(res) if !res.thread_id.trim().is_empty() => NativeForkAttempt::Native {
                    native_session_id: res.thread_id,
                    native_session_file: None,
                },
                Ok(_) => NativeForkAttempt::Fallback {
                    reason: "Codex thread/fork 返回空会话 ID，已降级为摘录新建".to_string(),
                },
                Err(err) if is_codex_fork_unsupported_error(&err) => NativeForkAttempt::Fallback {
                    reason: format!(
                        "当前 Codex 运行时不支持原生 thread/fork（{err}），已降级为摘录新建"
                    ),
                },
                Err(err) => NativeForkAttempt::Fallback {
                    reason: format!("Codex 原生 thread/fork 失败（{err}），已降级为摘录新建"),
                },
            };
        }

        let cutoff_seq = fork_item_seq.expect("requires_truncation implies Some(fork_item_seq)");
        let source_raw = match client.thread_read(&source_native_sid, true) {
            Ok(raw) => raw,
            Err(err) => {
                return NativeForkAttempt::Fallback {
                    reason: format!(
                        "读取源 Codex 原生回合历史失败（{err}），无法按分叉点截断，已降级为摘录新建"
                    ),
                };
            }
        };
        let native_turns = parse_codex_thread_read_turns(&source_raw);
        let Some(target_idx) =
            resolve_codex_fork_turn_index(source_items, cutoff_seq, &native_turns)
        else {
            return NativeForkAttempt::Fallback {
                reason: "未能将所选分叉节点精确对齐到 Codex 原生回合边界，已降级为摘录新建"
                    .to_string(),
            };
        };
        if native_turns[target_idx].status == CodexTurnStatus::InProgress {
            return NativeForkAttempt::Fallback {
                reason: "所选 Codex 分叉回合尚未完成，无法按该回合截断，已降级为摘录新建"
                    .to_string(),
            };
        }

        let expected_kept_count = target_idx + 1;
        let target_turn_id = native_turns[target_idx].turn_id.clone();
        let kept_turn_ids: Vec<String> = native_turns[..=target_idx]
            .iter()
            .map(|t| t.turn_id.clone())
            .collect();
        let dropped_turn_ids: Vec<String> = native_turns[(target_idx + 1)..]
            .iter()
            .map(|t| t.turn_id.clone())
            .collect();

        let base_req = ThreadForkRequest {
            thread_id: source_native_sid,
            last_turn_id: Some(target_turn_id.clone()),
            cwd: cwd.map(str::to_string),
            model: source.model_id.clone(),
            approval_policy: policy.approval_policy_owned(),
            approvals_reviewer: policy.approvals_reviewer_owned(),
            sandbox: policy.sandbox_start_owned(),
            dynamic_tools: default_workbench_dynamic_tools(),
        };

        let fork_res = match client.thread_fork(&base_req) {
            Ok(res) => Ok(res),
            Err(err) if is_codex_fork_param_rejected_error(&err) => {
                let mut fallback_req = base_req;
                fallback_req.last_turn_id = None;
                client.thread_fork(&fallback_req)
            }
            Err(err) => Err(err),
        };

        let res = match fork_res {
            Ok(res) if !res.thread_id.trim().is_empty() => res,
            Ok(_) => {
                return NativeForkAttempt::Fallback {
                    reason: "Codex thread/fork 返回空会话 ID，已降级为摘录新建".to_string(),
                };
            }
            Err(err) if is_codex_fork_unsupported_error(&err) => {
                return NativeForkAttempt::Fallback {
                    reason: format!(
                        "当前 Codex 运行时不支持原生 thread/fork（{err}），已降级为摘录新建"
                    ),
                };
            }
            Err(err) => {
                return NativeForkAttempt::Fallback {
                    reason: format!("Codex 原生 thread/fork 失败（{err}），已降级为摘录新建"),
                };
            }
        };

        let forked_tid = res.thread_id;
        let initial_turns = match extract_codex_response_turns(&res.raw) {
            Some(turns) => Some(turns),
            None => client
                .thread_read(&forked_tid, true)
                .ok()
                .map(|raw| parse_codex_thread_read_turns(&raw)),
        };

        if let Some(ref turns) = initial_turns
            && codex_turns_strictly_truncated(
                turns,
                expected_kept_count,
                &kept_turn_ids,
                &target_turn_id,
                &dropped_turn_ids,
            )
        {
            return NativeForkAttempt::Native {
                native_session_id: forked_tid,
                native_session_file: None,
            };
        }

        // If the Codex runtime ignored `lastTurnId` (or rejected it so we forked the full thread),
        // truncate the newly created isolated forked thread in place via `thread/revert` (0.167+)
        // or `thread/rollback` (legacy) and re-verify before accepting.
        let extra_turns = initial_turns
            .as_ref()
            .map(|turns| turns.len().saturating_sub(expected_kept_count))
            .unwrap_or(0);
        if extra_turns > 0 {
            let before_turn_id = initial_turns
                .as_ref()
                .and_then(|turns| turns.get(expected_kept_count))
                .map(|t| t.turn_id.clone())
                .or_else(|| dropped_turn_ids.first().cloned());

            if let Some(ref before_id) = before_turn_id
                && let Ok(revert_raw) = client.thread_revert(&forked_tid, before_id)
            {
                let verified_turns = match extract_codex_response_turns(&revert_raw) {
                    Some(turns) => Some(turns),
                    None => client
                        .thread_read(&forked_tid, true)
                        .ok()
                        .map(|raw| parse_codex_thread_read_turns(&raw)),
                };
                if let Some(ref turns) = verified_turns
                    && codex_turns_strictly_truncated(
                        turns,
                        expected_kept_count,
                        &kept_turn_ids,
                        &target_turn_id,
                        &dropped_turn_ids,
                    )
                {
                    return NativeForkAttempt::Native {
                        native_session_id: forked_tid,
                        native_session_file: None,
                    };
                }
            }

            if let Ok(extra_u32) = u32::try_from(extra_turns)
                && let Ok(rb_raw) = client.thread_rollback(&forked_tid, extra_u32)
            {
                let verified_turns = match extract_codex_response_turns(&rb_raw) {
                    Some(turns) => Some(turns),
                    None => client
                        .thread_read(&forked_tid, true)
                        .ok()
                        .map(|raw| parse_codex_thread_read_turns(&raw)),
                };
                if let Some(ref turns) = verified_turns
                    && codex_turns_strictly_truncated(
                        turns,
                        expected_kept_count,
                        &kept_turn_ids,
                        &target_turn_id,
                        &dropped_turn_ids,
                    )
                {
                    return NativeForkAttempt::Native {
                        native_session_id: forked_tid,
                        native_session_file: None,
                    };
                }
            }
        }

        let _ = client.thread_archive(&forked_tid);
        NativeForkAttempt::Fallback {
            reason: "当前 Codex 运行时不支持按分叉点截断后续回合，已降级为摘录新建".to_string(),
        }
    }

    fn try_native_fork_pi(
        &mut self,
        source: &ThreadSummary,
        fork_item_seq: Option<i64>,
        source_items: &[StoredTranscriptForkRow],
        requires_truncation: bool,
        cwd: Option<&str>,
    ) -> NativeForkAttempt {
        let Some(ref factory) = self.pi_factory else {
            return NativeForkAttempt::Fallback {
                reason: "Pi RPC 适配器未启用，已降级为摘录新建".to_string(),
            };
        };
        let source_session_file = self
            .db
            .get_thread_native_session_file(&source.id)
            .ok()
            .flatten()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let Some(source_file) = source_session_file else {
            return NativeForkAttempt::Fallback {
                reason: "源 Pi 会话缺少原生 JSONL v3 会话文件，已降级为摘录新建".to_string(),
            };
        };

        let source_path = PathBuf::from(&source_file);
        if let Err(err) = inspect_pi_session_file(
            &source_path,
            source.native_session_id.as_deref(),
            cwd,
        ) {
            return NativeForkAttempt::Fallback {
                reason: format!("校验源 Pi JSONL v3 会话文件失败（{err}），已降级为摘录新建"),
            };
        }

        if !requires_truncation {
            // Launch an isolated ephemeral Pi process against the source JSONL file so the source
            // thread's live Pi client (if any) and original JSONL file remain completely untouched.
            let temp_tid = format!("fork-probe-{}", source.id);
            let req = PiSessionLaunchRequest {
                local_thread_id: temp_tid,
                cwd: cwd.map(PathBuf::from),
                session_file: Some(source_path),
                append_system_prompt: Some(workbench_cli_system_instructions().to_string()),
                env: Vec::new(),
            };
            let mut client = match factory(&req) {
                Ok(c) => c,
                Err(err) => {
                    return NativeForkAttempt::Fallback {
                        reason: format!("启动 Pi 分叉进程失败（{err}），已降级为摘录新建"),
                    };
                }
            };

            let clone_res = client.clone_session();
            let _ = client.shutdown(Duration::from_secs(2));

            return match clone_res {
                Ok(res) if res.cancelled => NativeForkAttempt::Fallback {
                    reason: "Pi 原生 clone 被扩展取消，已降级为摘录新建".to_string(),
                },
                Ok(res) => {
                    let Some(new_sid) = res
                        .session_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                    else {
                        return NativeForkAttempt::Fallback {
                            reason: "Pi clone 未返回新的 sessionId，已降级为摘录新建".to_string(),
                        };
                    };
                    let new_file = res
                        .session_file
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    // Hard safety guard: never bind the fork to the original JSONL file path or ID.
                    if new_file
                        .as_deref()
                        .is_some_and(|nf| nf.eq_ignore_ascii_case(&source_file))
                    {
                        return NativeForkAttempt::Fallback {
                            reason: "Pi clone 未生成独立的新会话文件，已降级为摘录新建".to_string(),
                        };
                    }
                    NativeForkAttempt::Native {
                        native_session_id: new_sid,
                        native_session_file: new_file,
                    }
                }
                Err(err) if is_pi_fork_unsupported_error(&err) => NativeForkAttempt::Fallback {
                    reason: format!(
                        "当前 Pi 运行时或会话不支持原生 clone（{err}），已降级为摘录新建"
                    ),
                },
                Err(err) => NativeForkAttempt::Fallback {
                    reason: format!("Pi 原生 clone 失败（{err}），已降级为摘录新建"),
                },
            };
        }

        let Some(cutoff_seq) = fork_item_seq else {
            return NativeForkAttempt::Fallback {
                reason: "缺少有效的 Pi 分叉截断序号，已降级为摘录新建".to_string(),
            };
        };

        let branch_plan = match read_pi_active_branch(&source_path) {
            Ok(plan) => plan,
            Err(err) => {
                return NativeForkAttempt::Fallback {
                    reason: format!(
                        "解析源 Pi JSONL v3 活动分支失败（{err}），已降级为摘录新建"
                    ),
                };
            }
        };

        let Some(target) = resolve_pi_fork_target_entry(&branch_plan, source_items, cutoff_seq)
        else {
            return NativeForkAttempt::Fallback {
                reason: "未能在源 Pi JSONL v3 分支中定位指定分叉节点，已降级为摘录新建"
                    .to_string(),
            };
        };

        // When the entry immediately after `target_entry_id` is a `user` message directly parented
        // by `target_entry_id`, Pi's native RPC `fork(next_user_entry_id)` cuts strictly before
        // that user message (retaining up to `target_entry_id` inclusive). Verify the resulting
        // file contains zero dropped entries; otherwise fall back to deterministic read-only
        // JSONL v3 branch truncation without touching `source_path`.
        if let Some(ref next_user_eid) = target.direct_next_user_entry_id {
            let temp_tid = format!("fork-probe-{}", source.id);
            let req = PiSessionLaunchRequest {
                local_thread_id: temp_tid,
                cwd: cwd.map(PathBuf::from),
                session_file: Some(source_path.clone()),
                append_system_prompt: Some(workbench_cli_system_instructions().to_string()),
                env: Vec::new(),
            };
            if let Ok(mut client) = factory(&req) {
                let fork_res = client.fork_session(next_user_eid);
                let _ = client.shutdown(Duration::from_secs(2));
                if let Ok(res) = fork_res {
                    let new_file = res
                        .session_file
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let cleanup_if_distinct = |nf_opt: Option<&str>| {
                        if let Some(nf) = nf_opt
                            && !nf.eq_ignore_ascii_case(&source_file)
                        {
                            let _ = std::fs::remove_file(nf);
                        }
                    };
                    if res.cancelled {
                        cleanup_if_distinct(new_file.as_deref());
                        return NativeForkAttempt::Fallback {
                            reason: "Pi 原生 fork 被扩展取消，已降级为摘录新建".to_string(),
                        };
                    }
                    let new_sid = res
                        .session_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    if let (Some(sid), Some(nf)) = (new_sid, new_file.as_ref())
                        && !nf.eq_ignore_ascii_case(&source_file)
                        && verify_pi_session_file_truncated(
                            Path::new(nf),
                            Some(&sid),
                            cwd,
                            &target.target_entry_id,
                            &target.dropped_entry_ids,
                        )
                        .is_ok()
                    {
                        return NativeForkAttempt::Native {
                            native_session_id: sid,
                            native_session_file: Some(nf.clone()),
                        };
                    }
                    cleanup_if_distinct(new_file.as_deref());
                }
            }
        }

        match clone_and_truncate_pi_session_file(&source_path, &target.target_entry_id, cwd) {
            Ok(truncated) => NativeForkAttempt::Native {
                native_session_id: truncated.session_id,
                native_session_file: Some(truncated.session_file.to_string_lossy().into_owned()),
            },
            Err(err) => NativeForkAttempt::Fallback {
                reason: format!("裁剪重建 Pi JSONL v3 分叉会话失败（{err}），已降级为摘录新建"),
            },
        }
    }

    fn try_native_fork_agy(
        &mut self,
        source: &ThreadSummary,
        fork_item_seq: Option<i64>,
        source_items: &[StoredTranscriptForkRow],
        requires_truncation: bool,
        cwd: Option<&str>,
    ) -> NativeForkAttempt {
        let Some(source_native_sid) = source
            .native_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
        else {
            return NativeForkAttempt::Fallback {
                reason: "源 agy 会话尚未建立原生 sessionId，已降级为摘录新建".to_string(),
            };
        };
        let Some(ref factory) = self.agy_factory else {
            return NativeForkAttempt::Fallback {
                reason: "agy ACP 适配器未启用，已降级为摘录新建".to_string(),
            };
        };

        let cwd_str = cwd
            .map(str::to_string)
            .unwrap_or_else(|| {
                std::env::current_dir()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_else(|_| ".".to_string())
            });
        let resolved_native_msg: Option<(i64, String)> =
            source_items.iter().rev().find_map(|row| {
                if fork_item_seq.is_some_and(|seq| row.item_seq > seq) {
                    return None;
                }
                row.native_message_id
                    .as_ref()
                    .map(|id| (row.item_seq, id.clone()))
            });
        let native_message_id = if requires_truncation {
            let cutoff_seq = fork_item_seq.unwrap_or(0);
            let Some((owner_seq, msg_id)) = resolved_native_msg else {
                return NativeForkAttempt::Fallback {
                    reason: "所选分叉节点缺少 agy 原生消息标识，无法按指定位置精确截断，已降级为摘录新建"
                        .to_string(),
                };
            };
            let has_unanchored_substantive_items = source_items.iter().any(|row| {
                row.item_seq > owner_seq
                    && row.item_seq <= cutoff_seq
                    && is_substantive_transcript_item(&row.item)
            });
            if has_unanchored_substantive_items {
                return NativeForkAttempt::Fallback {
                    reason: "所选分叉节点缺少对应的 agy 原生消息标识，无法在不丢失当前节点内容的前提下精确截断，已降级为摘录新建"
                        .to_string(),
                };
            }
            Some(msg_id)
        } else {
            resolved_native_msg.map(|(_, id)| id)
        };

        // Spawn an isolated ephemeral agy ACP process for `session/fork` so the source thread's
        // live agy session, background tasks, and wake observers remain untouched & non-inherited.
        let req = AgySessionLaunchRequest {
            local_thread_id: format!("fork-probe-{}", source.id),
            cwd: Some(PathBuf::from(&cwd_str)),
            env: Vec::new(),
            require_skip_permissions: source
                .permission_mode
                .as_deref()
                .is_some_and(crate::model::AgyModeOption::is_dangerously_skip_permissions_mode_id),
        };
        let mut client = match factory(&req) {
            Ok(c) => c,
            Err(err) => {
                return NativeForkAttempt::Fallback {
                    reason: format!("启动 agy ACP 分叉进程失败（{err}），已降级为摘录新建"),
                };
            }
        };

        let init = match client.initialize() {
            Ok(res) => res,
            Err(err) => {
                let _ = client.shutdown(Duration::from_secs(2));
                return NativeForkAttempt::Fallback {
                    reason: format!("agy ACP 初始化失败（{err}），已降级为摘录新建"),
                };
            }
        };

        if init.supports_fork_session == Some(false) {
            let _ = client.shutdown(Duration::from_secs(2));
            return NativeForkAttempt::Fallback {
                reason: "当前 agy ACP 进程明确声明不支持 session/fork，已降级为摘录新建"
                    .to_string(),
            };
        }

        let fork_res = client.session_fork(
            &source_native_sid,
            &cwd_str,
            native_message_id.as_deref(),
            &[],
            Some(workbench_cli_system_instructions()),
        );
        let _ = client.shutdown(Duration::from_secs(2));

        match fork_res {
            Ok(opened) if !opened.session_id.trim().is_empty() => NativeForkAttempt::Native {
                native_session_id: opened.session_id,
                native_session_file: None,
            },
            Ok(_) => NativeForkAttempt::Fallback {
                reason: "agy session/fork 返回空 sessionId，已降级为摘录新建".to_string(),
            },
            Err(err) if is_agy_fork_unsupported_error(&err) => NativeForkAttempt::Fallback {
                reason: format!(
                    "当前 agy ACP 运行时不支持 session/fork（{err}），已降级为摘录新建"
                ),
            },
            Err(err) => NativeForkAttempt::Fallback {
                reason: format!("agy session/fork 失败（{err}），已降级为摘录新建"),
            },
        }
    }
}
