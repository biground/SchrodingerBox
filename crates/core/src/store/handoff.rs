//! SQLite persistence for cross-engine in-place handoff chains (`Schema v20`, `WO-154`).
//!
//! Guarantees:
//! - Every physical `Thread` stays `1:1` bound to a single `HarnessKind` and native session;
//!   `threads.harness` is NEVER mutated in place.
//! - `threads.parent_thread_id` is NEVER abused for handoff hops (reserved strictly for delegated
//!   sub-agent threads).
//! - Worktree metadata is inherited and `armed` `delegation_watches` are migrated atomically
//!   inside the same SQLite transaction as `thread_handoffs` insertion.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{OptionalExtension, params};

use super::{
    StoreError, WorkbenchDb, format_transcript_timestamp_label, insert_transcript_item_in_tx,
    next_unique_id, parse_transcript_item_with_timestamp,
};
use crate::model::{
    DEFAULT_TRANSCRIPT_PAGE_SIZE, DraftAnnotation, HandoffChainSnapshot, HandoffEpisodeSlice,
    HandoffMode, HandoffSegmentSummary, HandoffToolSummaryInput, HandoffTriggerKind,
    HandoffTurnInput, HarnessDefaultConfig, HarnessKind, ImageAttachment, PayloadBlobMeta,
    SequencedTranscriptItem, StitchedEpisodeData, SubmitOrigin, ThinkingLevel, ThreadHandoffEdge,
    ThreadReference, ThreadSummary, ThreadWorktreeInfo, ToolPayload, TranscriptItem,
    TranscriptPage, UnifiedDiffFile, compute_chain_episodes, is_watch_wake_prompt_text,
};

/// Optional new user prompt appended inside the handoff transaction (omitted for rate-limit
/// retry/continue hops so no duplicate user bubble is ever inserted).
#[derive(Debug, Clone)]
pub struct HandoffUserPromptAppend {
    pub content: String,
    pub origin: SubmitOrigin,
    pub references: Vec<ThreadReference>,
    pub annotations: Vec<DraftAnnotation>,
    pub images: Vec<ImageAttachment>,
}

/// Atomic handoff commit parameters executed by [`WorkbenchDb::commit_cross_harness_handoff`].
#[derive(Debug, Clone)]
pub struct CommitHandoffParams {
    pub source_thread_id: String,
    pub target_harness: HarnessKind,
    pub target_model_id: Option<String>,
    pub target_thinking_level: Option<ThinkingLevel>,
    pub trigger_kind: HandoffTriggerKind,
    pub handoff_mode: HandoffMode,
    /// Required when `handoff_mode == HandoffMode::ResumeExisting`.
    pub resume_target_thread_id: Option<String>,
    /// Referenced user message ID on the source thread for clean rate-limit replay.
    pub source_user_item_id: Option<String>,
    pub from_cwd: Option<String>,
    pub from_git_branch: Option<String>,
    pub from_git_head_sha: Option<String>,
    pub carried_bytes: usize,
    pub omitted_turns: usize,
    pub drift_summary: Option<String>,
    pub carried_preview: Option<String>,
    pub append_user_message: Option<HandoffUserPromptAppend>,
}

/// Authoritative SQLite result returned after committing a cross-harness handoff transaction.
#[derive(Debug, Clone)]
pub struct CommittedHandoffResult {
    pub chain: HandoffChainSnapshot,
    pub edge: ThreadHandoffEdge,
    pub new_head_thread: ThreadSummary,
    pub user_item: Option<SequencedTranscriptItem>,
    pub migrated_watch_count: usize,
    pub inherited_worktree: Option<ThreadWorktreeInfo>,
    pub stitched_prefix_episodes: Vec<StitchedEpisodeData>,
    pub tail_page: TranscriptPage,
}

/// Truthful SQLite evidence collected on the latest user turn of a thread for rate-limit
/// `ReplayCleanTurn` vs `ContinueFromPartial` classification.
#[derive(Debug, Clone, Default)]
pub struct TurnRateLimitEvidence {
    pub latest_user_item_id: Option<String>,
    pub latest_user_item_seq: Option<i64>,
    pub latest_user_content: String,
    pub latest_user_references: Vec<ThreadReference>,
    pub latest_user_annotations: Vec<DraftAnnotation>,
    pub latest_user_images: Vec<ImageAttachment>,
    pub has_assistant_text: bool,
    pub has_tool_or_interaction: bool,
    pub confirmed_changed_files: Vec<String>,
}

impl TurnRateLimitEvidence {
    pub fn has_any_activity(&self) -> bool {
        self.has_assistant_text
            || self.has_tool_or_interaction
            || !self.confirmed_changed_files.is_empty()
    }
}

impl WorkbenchDb {
    /// Returns the persisted `handoff_chain_id` for `thread_id`, or `None` for ordinary threads.
    pub fn get_thread_handoff_chain_id(&self, thread_id: &str) -> Result<Option<String>, StoreError> {
        let raw: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT handoff_chain_id FROM threads WHERE id = ?1",
                params![thread_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(raw
            .flatten()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()))
    }

    /// Returns all physical thread IDs sharing the same `handoff_chain_id` as `thread_id`
    /// (or just `[thread_id]` for an ordinary single-engine thread).
    pub fn list_chain_member_thread_ids(&self, thread_id: &str) -> Result<Vec<String>, StoreError> {
        let Some(chain_id) = self.get_thread_handoff_chain_id(thread_id)? else {
            return Ok(vec![thread_id.to_string()]);
        };
        let mut stmt = self.conn.prepare(
            "SELECT id
             FROM threads
             WHERE handoff_chain_id = ?1
             ORDER BY created_at_ms ASC, id ASC",
        )?;
        let rows = stmt.query_map(params![chain_id], |row| row.get::<_, String>(0))?;
        let mut ids = Vec::new();
        for row in rows {
            ids.push(row?);
        }
        if ids.is_empty() {
            ids.push(thread_id.to_string());
        }
        Ok(ids)
    }

    /// Returns all unique [`HarnessKind`]s that participated in `thread_id`'s handoff chain up to
    /// and including `thread_id` (Peer infectious least-privilege invariant).
    ///
    /// For ordinary non-chain threads, returns `[thread.harness]` (or empty if unknown/missing).
    pub fn list_chain_harnesses_up_to(&self, thread_id: &str) -> Result<Vec<HarnessKind>, StoreError> {
        let row_meta: Option<(String, Option<String>)> = self
            .conn
            .query_row(
                "SELECT harness, handoff_chain_id FROM threads WHERE id = ?1",
                params![thread_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((harness_code, chain_opt)) = row_meta else {
            return Ok(Vec::new());
        };
        let Some(own_harness) = HarnessKind::from_code(&harness_code) else {
            return Ok(Vec::new());
        };
        let Some(chain_id) = chain_opt
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        else {
            return Ok(vec![own_harness]);
        };

        // Determine the latest ordinal touching `thread_id` so earlier segments don't inherit
        // future hops, while any target segment inherits EVERY harness from earlier episodes.
        let max_ordinal: Option<i64> = self
            .conn
            .query_row(
                "SELECT MAX(ordinal)
                 FROM thread_handoffs
                 WHERE chain_id = ?1 AND to_thread_id = ?2",
                params![&chain_id, thread_id],
                |row| row.get::<_, Option<i64>>(0),
            )
            .optional()?
            .flatten();

        let mut seen = BTreeSet::new();
        seen.insert(own_harness);

        if let Some(limit_ord) = max_ordinal {
            let mut stmt = self.conn.prepare(
                "SELECT tf.harness, tt.harness
                 FROM thread_handoffs h
                 JOIN threads tf ON tf.id = h.from_thread_id
                 JOIN threads tt ON tt.id = h.to_thread_id
                 WHERE h.chain_id = ?1 AND h.ordinal <= ?2
                 ORDER BY h.ordinal ASC",
            )?;
            let rows = stmt.query_map(params![&chain_id, limit_ord], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (fh, th) = row?;
                if let Some(h) = HarnessKind::from_code(&fh) {
                    seen.insert(h);
                }
                if let Some(h) = HarnessKind::from_code(&th) {
                    seen.insert(h);
                }
            }
        }
        Ok(seen.into_iter().collect())
    }

    /// Loads the complete [`HandoffChainSnapshot`] for any member `thread_id` (or `chain_id`),
    /// returning `Ok(None)` when the thread does not belong to a handoff chain.
    pub fn load_handoff_chain_snapshot(
        &self,
        thread_or_chain_id: &str,
    ) -> Result<Option<HandoffChainSnapshot>, StoreError> {
        let resolved_chain_id: Option<String> = self
            .conn
            .query_row(
                "SELECT handoff_chain_id
                 FROM threads
                 WHERE id = ?1 OR handoff_chain_id = ?1
                 LIMIT 1",
                params![thread_or_chain_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let Some(chain_id) = resolved_chain_id else {
            return Ok(None);
        };

        let mut seg_stmt = self.conn.prepare(
            "SELECT
                t.id,
                t.harness,
                t.model_id,
                t.thinking_level,
                t.native_session_id,
                t.is_handoff_head,
                t.title,
                t.updated_at_ms,
                (SELECT COUNT(*)
                 FROM transcript_items ti
                 WHERE ti.thread_id = t.id AND ti.item_kind = 'user')
             FROM threads t
             WHERE t.handoff_chain_id = ?1
             ORDER BY t.created_at_ms ASC, t.id ASC",
        )?;
        let seg_rows = seg_stmt.query_map(params![&chain_id], |row| {
            let id: String = row.get(0)?;
            let harness_code: String = row.get(1)?;
            let model_id: Option<String> = row.get(2)?;
            let thinking_code: Option<String> = row.get(3)?;
            let native_sid: Option<String> = row.get(4)?;
            let is_head: i64 = row.get(5)?;
            let title: String = row.get(6)?;
            let updated_at_ms: i64 = row.get(7)?;
            let turn_count = row.get::<_, i64>(8)?.max(0) as usize;
            Ok((
                HandoffSegmentSummary {
                    thread_id: id,
                    harness: HarnessKind::from_code(&harness_code).unwrap_or_default(),
                    model_id,
                    thinking_level: thinking_code.as_deref().and_then(ThinkingLevel::from_code),
                    has_native_session: native_sid
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty()),
                    is_head: is_head != 0,
                    turn_count,
                    updated_at_ms,
                },
                title,
            ))
        })?;

        let mut segments = Vec::new();
        let mut head_thread_id = chain_id.clone();
        let mut shared_title = String::new();
        for row in seg_rows {
            let (seg, title) = row?;
            if seg.is_head {
                head_thread_id = seg.thread_id.clone();
                shared_title = title;
            } else if shared_title.is_empty() {
                shared_title = title;
            }
            segments.push(seg);
        }
        if segments.is_empty() {
            return Ok(None);
        }

        let mut edge_stmt = self.conn.prepare(
            "SELECT
                h.id, h.chain_id, h.ordinal,
                h.from_thread_id, tf.harness, tf.model_id, h.from_item_seq,
                h.to_thread_id, tt.harness, tt.model_id, tt.thinking_level, h.to_start_item_seq,
                h.trigger_kind, h.handoff_mode, h.source_user_item_id,
                h.from_cwd, h.from_git_branch, h.from_git_head_sha,
                h.carried_bytes, h.omitted_turns, h.drift_summary, h.carried_preview,
                h.created_at_ms
             FROM thread_handoffs h
             JOIN threads tf ON tf.id = h.from_thread_id
             JOIN threads tt ON tt.id = h.to_thread_id
             WHERE h.chain_id = ?1
             ORDER BY h.ordinal ASC",
        )?;
        let edge_rows = edge_stmt.query_map(params![&chain_id], |row| {
            let from_h_code: String = row.get(4)?;
            let to_h_code: String = row.get(8)?;
            let to_th_code: Option<String> = row.get(10)?;
            let trigger_code: String = row.get(12)?;
            let mode_code: String = row.get(13)?;
            Ok(ThreadHandoffEdge {
                id: row.get(0)?,
                chain_id: row.get(1)?,
                ordinal: row.get(2)?,
                from_thread_id: row.get(3)?,
                from_harness: HarnessKind::from_code(&from_h_code).unwrap_or_default(),
                from_model_id: row.get(5)?,
                from_item_seq: row.get(6)?,
                to_thread_id: row.get(7)?,
                to_harness: HarnessKind::from_code(&to_h_code).unwrap_or_default(),
                to_model_id: row.get(9)?,
                to_thinking_level: to_th_code.as_deref().and_then(ThinkingLevel::from_code),
                to_start_item_seq: row.get(11)?,
                trigger_kind: HandoffTriggerKind::from_code(&trigger_code),
                handoff_mode: HandoffMode::from_code(&mode_code),
                source_user_item_id: row.get(14)?,
                from_cwd: row.get(15)?,
                from_git_branch: row.get(16)?,
                from_git_head_sha: row.get(17)?,
                carried_bytes: row.get::<_, i64>(18)?.max(0) as usize,
                omitted_turns: row.get::<_, i64>(19)?.max(0) as usize,
                drift_summary: row.get(20)?,
                carried_preview: row.get(21)?,
                created_at_ms: row.get(22)?,
            })
        })?;
        let mut edges = Vec::new();
        for row in edge_rows {
            edges.push(row?);
        }

        let episodes = compute_chain_episodes(&chain_id, &segments, &edges);
        Ok(Some(HandoffChainSnapshot {
            chain_id,
            head_thread_id,
            title: shared_title,
            segments,
            edges,
            episodes,
        }))
    }

    /// Loads all active (non-archived) handoff chains keyed by `chain_id` for cold-start snapshot.
    pub fn list_all_active_handoff_chains(
        &self,
    ) -> Result<BTreeMap<String, HandoffChainSnapshot>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT handoff_chain_id
             FROM threads
             WHERE archived_at_ms IS NULL AND handoff_chain_id IS NOT NULL",
        )?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut out = BTreeMap::new();
        for row in rows {
            let cid = row?;
            if let Some(snap) = self.load_handoff_chain_snapshot(&cid)? {
                out.insert(cid, snap);
            }
        }
        Ok(out)
    }

    /// Finds the most recent outgoing `thread_handoffs` edge where `thread_id` was left behind
    /// (used for Git/cwd drift comparison when returning to `thread_id`).
    pub fn find_latest_leave_edge_for_thread(
        &self,
        chain_id: &str,
        thread_id: &str,
    ) -> Result<Option<ThreadHandoffEdge>, StoreError> {
        let Some(snap) = self.load_handoff_chain_snapshot(chain_id)? else {
            return Ok(None);
        };
        Ok(snap
            .edges
            .into_iter()
            .rev()
            .find(|e| e.from_thread_id == thread_id))
    }

    /// Loads all historical (strictly non-tail) episodes for a handoff chain in chronological
    /// order so the UI renders a continuous, seamless single-column timeline without extra episode
    /// headers.
    pub fn load_stitched_prefix_episodes(
        &self,
        chain: &HandoffChainSnapshot,
        now_ms: i64,
    ) -> Result<Vec<StitchedEpisodeData>, StoreError> {
        if chain.episodes.len() <= 1 {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(chain.episodes.len().saturating_sub(1));
        for ep in &chain.episodes[..chain.episodes.len() - 1] {
            let end_seq = ep.seq_end_inclusive.unwrap_or(i64::MAX);
            let mut stmt = self.conn.prepare(
                "SELECT item_seq, payload_json, created_at_ms
                 FROM transcript_items
                 WHERE thread_id = ?1 AND item_seq >= ?2 AND item_seq <= ?3
                 ORDER BY item_seq ASC",
            )?;
            let rows = stmt.query_map(params![&ep.thread_id, ep.seq_start, end_seq], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })?;
            let mut items = Vec::new();
            let mut payload_blobs: Vec<PayloadBlobMeta> = Vec::new();
            for row in rows {
                let (item_seq, json, created_at_ms) = row?;
                let item = parse_transcript_item_with_timestamp(&json, created_at_ms, now_ms)?;
                if let Some(meta) = self.get_payload_blob_meta(&ep.thread_id, item.id())? {
                    payload_blobs.push(meta);
                }
                items.push(SequencedTranscriptItem { item_seq, item });
            }
            out.push(StitchedEpisodeData {
                episode: ep.clone(),
                items,
                payload_blobs,
            });
        }
        Ok(out)
    }

    /// Loads only the active tail episode's transcript slice for a chain head (respecting
    /// `to_start_item_seq` so returning `T1 -> T2 -> T1` never duplicates Episode 0 items inside
    /// Episode 2's live tail!).
    pub fn load_active_tail_episode_page(
        &self,
        chain: &HandoffChainSnapshot,
        limit: usize,
        now_ms: i64,
    ) -> Result<TranscriptPage, StoreError> {
        let Some(tail_ep) = chain.episodes.last() else {
            return self.load_transcript_tail(&chain.head_thread_id, limit);
        };
        let min_seq = tail_ep.seq_start.max(1);
        let limit = limit.max(1);
        let total_items: usize = self.conn.query_row(
            "SELECT COUNT(*) FROM transcript_items WHERE thread_id = ?1 AND item_seq >= ?2",
            params![&tail_ep.thread_id, min_seq],
            |r| Ok(r.get::<_, i64>(0)?.max(0) as usize),
        )?;
        let mut stmt = self.conn.prepare(
            "SELECT item_seq, payload_json, created_at_ms
             FROM transcript_items
             WHERE thread_id = ?1 AND item_seq >= ?2
             ORDER BY item_seq DESC
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![&tail_ep.thread_id, min_seq, limit as i64], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?;
        let mut items = Vec::new();
        for row in rows {
            let (item_seq, json, created_at_ms) = row?;
            let item = parse_transcript_item_with_timestamp(&json, created_at_ms, now_ms)?;
            items.push(SequencedTranscriptItem { item_seq, item });
        }
        items.reverse();

        let earliest_seq = items.first().map(|s| s.item_seq);
        let latest_seq = items.last().map(|s| s.item_seq);
        let has_more = earliest_seq.is_some_and(|e| e > min_seq);
        let mut payload_blobs = Vec::new();
        for seq_item in &items {
            if let Some(meta) = self.get_payload_blob_meta(&tail_ep.thread_id, seq_item.item.id())? {
                payload_blobs.push(meta);
            }
        }
        Ok(TranscriptPage {
            thread_id: tail_ep.thread_id.clone(),
            items,
            earliest_seq,
            latest_seq,
            total_items,
            has_more,
            has_newer: false,
            payload_blobs,
        })
    }

    /// Loads an older page strictly within the active tail episode's sequence window
    /// (`[tail_ep.seq_start, before_seq)`) so paging upward on a chain head with >40 tail items
    /// never crosses backward into an earlier resumed episode of the same physical thread (`WO-154`).
    pub fn load_active_tail_episode_page_before(
        &self,
        chain: &HandoffChainSnapshot,
        before_seq: i64,
        limit: usize,
        now_ms: i64,
    ) -> Result<TranscriptPage, StoreError> {
        let Some(tail_ep) = chain.episodes.last() else {
            return self.load_transcript_before(&chain.head_thread_id, before_seq, limit);
        };
        let min_seq = tail_ep.seq_start.max(1);
        let limit = limit.max(1);
        let total_items: usize = self.conn.query_row(
            "SELECT COUNT(*) FROM transcript_items WHERE thread_id = ?1 AND item_seq >= ?2",
            params![&tail_ep.thread_id, min_seq],
            |r| Ok(r.get::<_, i64>(0)?.max(0) as usize),
        )?;
        let mut stmt = self.conn.prepare(
            "SELECT item_seq, payload_json, created_at_ms
             FROM transcript_items
             WHERE thread_id = ?1 AND item_seq >= ?2 AND item_seq < ?3
             ORDER BY item_seq DESC
             LIMIT ?4",
        )?;
        let rows = stmt.query_map(
            params![&tail_ep.thread_id, min_seq, before_seq, limit as i64],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        )?;
        let mut items = Vec::new();
        for row in rows {
            let (item_seq, json, created_at_ms) = row?;
            let item = parse_transcript_item_with_timestamp(&json, created_at_ms, now_ms)?;
            items.push(SequencedTranscriptItem { item_seq, item });
        }
        items.reverse();

        let earliest_seq = items.first().map(|s| s.item_seq);
        let latest_seq = items.last().map(|s| s.item_seq);
        let has_more = earliest_seq.is_some_and(|e| e > min_seq);
        let mut payload_blobs = Vec::new();
        for seq_item in &items {
            if let Some(meta) = self.get_payload_blob_meta(&tail_ep.thread_id, seq_item.item.id())? {
                payload_blobs.push(meta);
            }
        }
        Ok(TranscriptPage {
            thread_id: tail_ep.thread_id.clone(),
            items,
            earliest_seq,
            latest_seq,
            total_items,
            has_more,
            has_newer: false,
            payload_blobs,
        })
    }

    /// Collects confirmed modified file paths from `threads.turn_changes_json` for all episodes
    /// strictly following `since_thread_id`'s most recent appearance in `chain`.
    pub fn collect_intervening_changed_files(
        &self,
        chain: &HandoffChainSnapshot,
        since_thread_id: &str,
    ) -> Result<Vec<String>, StoreError> {
        let Some(last_idx) = chain
            .episodes
            .iter()
            .rposition(|ep| ep.thread_id == since_thread_id)
        else {
            return Ok(Vec::new());
        };
        let mut files = BTreeSet::new();
        let mut seen_tids = BTreeSet::new();
        for ep in chain.episodes.iter().skip(last_idx + 1) {
            if !seen_tids.insert(ep.thread_id.as_str()) {
                continue;
            }
            let raw_json: Option<String> = self
                .conn
                .query_row(
                    "SELECT turn_changes_json FROM threads WHERE id = ?1",
                    params![&ep.thread_id],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(json) = raw_json
                && let Ok(diffs) = serde_json::from_str::<Vec<UnifiedDiffFile>>(&json)
            {
                for diff in diffs {
                    if diff.confirmed && !diff.path.trim().is_empty() {
                        files.insert(diff.path.trim().to_string());
                    }
                }
            }
        }
        Ok(files.into_iter().collect())
    }

    /// Reads cleaned chronological turns across `episodes` directly from SQLite `transcript_items`
    /// (never reading previous wire prompts) for the deterministic 12/16 KiB handover packer.
    pub fn extract_handoff_turns_for_episodes(
        &self,
        episodes: &[HandoffEpisodeSlice],
        exclude_user_item_id: Option<&str>,
        mark_last_partial: bool,
        now_ms: i64,
    ) -> Result<Vec<HandoffTurnInput>, StoreError> {
        let mut turns: Vec<HandoffTurnInput> = Vec::new();
        for ep in episodes {
            let end_seq = ep.seq_end_inclusive.unwrap_or(i64::MAX);
            let mut stmt = self.conn.prepare(
                "SELECT item_seq, payload_json, created_at_ms
                 FROM transcript_items
                 WHERE thread_id = ?1 AND item_seq >= ?2 AND item_seq <= ?3
                 ORDER BY item_seq ASC",
            )?;
            let rows = stmt.query_map(params![&ep.thread_id, ep.seq_start, end_seq], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })?;

            let mut current_turn: Option<HandoffTurnInput> = None;
            for row in rows {
                let (_seq, json, created_at_ms) = row?;
                let item = parse_transcript_item_with_timestamp(&json, created_at_ms, now_ms)?;
                match item {
                    TranscriptItem::UserMessage { id, content, .. } => {
                        if is_watch_wake_prompt_text(&content) {
                            continue;
                        }
                        if exclude_user_item_id.is_some_and(|ex| ex == id) {
                            if let Some(prev) = current_turn.take() {
                                turns.push(prev);
                            }
                            break;
                        }
                        if let Some(prev) = current_turn.take() {
                            turns.push(prev);
                        }
                        current_turn = Some(HandoffTurnInput {
                            physical_thread_id: ep.thread_id.clone(),
                            harness: ep.harness,
                            user_item_id: Some(id),
                            user_text: content,
                            assistant_text: String::new(),
                            tools: Vec::new(),
                            changed_files: Vec::new(),
                            is_partial_interrupted: false,
                        });
                    }
                    TranscriptItem::AssistantMessage { content, .. } => {
                        let turn = current_turn.get_or_insert_with(|| HandoffTurnInput {
                            physical_thread_id: ep.thread_id.clone(),
                            harness: ep.harness,
                            user_item_id: None,
                            user_text: String::new(),
                            assistant_text: String::new(),
                            tools: Vec::new(),
                            changed_files: Vec::new(),
                            is_partial_interrupted: false,
                        });
                        if !content.trim().is_empty() {
                            if !turn.assistant_text.is_empty() {
                                turn.assistant_text.push_str("\n\n");
                            }
                            turn.assistant_text.push_str(content.trim());
                        }
                    }
                    TranscriptItem::ToolCall(rec) => {
                        let turn = current_turn.get_or_insert_with(|| HandoffTurnInput {
                            physical_thread_id: ep.thread_id.clone(),
                            harness: ep.harness,
                            user_item_id: None,
                            user_text: String::new(),
                            assistant_text: String::new(),
                            tools: Vec::new(),
                            changed_files: Vec::new(),
                            is_partial_interrupted: false,
                        });
                        let (preview, touched_files) = match &rec.payload {
                            ToolPayload::Command {
                                command, output, ..
                            } => {
                                let p = if output.trim().is_empty() {
                                    command.clone()
                                } else {
                                    output.clone()
                                };
                                (p, Vec::new())
                            }
                            ToolPayload::Diff { files } => {
                                let paths: Vec<String> = files
                                    .iter()
                                    .filter(|f| !f.path.trim().is_empty())
                                    .map(|f| f.path.clone())
                                    .collect();
                                for f in files.iter().filter(|f| f.confirmed) {
                                    if !turn.changed_files.contains(&f.path) {
                                        turn.changed_files.push(f.path.clone());
                                    }
                                }
                                (String::new(), paths)
                            }
                            ToolPayload::ReadResult { path, preview, .. } => {
                                (preview.clone(), vec![path.clone()])
                            }
                            ToolPayload::Text { detail } => (detail.clone(), Vec::new()),
                        };
                        let title = if rec.summary.trim().is_empty() {
                            rec.tool_name.clone()
                        } else {
                            rec.summary.clone()
                        };
                        turn.tools.push(HandoffToolSummaryInput {
                            title,
                            status: rec.status.label().to_string(),
                            preview,
                            touched_files,
                        });
                    }
                    TranscriptItem::Interaction { .. } | TranscriptItem::SystemNotice { .. } => {}
                }
            }
            if let Some(last) = current_turn.take() {
                turns.push(last);
            }
        }

        if mark_last_partial
            && let Some(last) = turns.last_mut()
        {
            last.is_partial_interrupted = true;
        }
        Ok(turns)
    }

    /// Inspects SQLite persisted rows after the latest real user prompt on `thread_id` to prove
    /// whether the failed turn had zero side-effects (`ReplayCleanTurn`) or partial activity
    /// (`ContinueFromPartial`).
    pub fn inspect_turn_rate_limit_evidence(
        &self,
        thread_id: &str,
        now_ms: i64,
    ) -> Result<TurnRateLimitEvidence, StoreError> {
        let mut evidence = TurnRateLimitEvidence::default();
        let mut stmt = self.conn.prepare(
            "SELECT item_seq, payload_json, created_at_ms
             FROM transcript_items
             WHERE thread_id = ?1
             ORDER BY item_seq DESC
             LIMIT 64",
        )?;
        let rows = stmt.query_map(params![thread_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?;
        let mut tail = Vec::new();
        for row in rows {
            let (seq, json, created_at_ms) = row?;
            let item = parse_transcript_item_with_timestamp(&json, created_at_ms, now_ms)?;
            tail.push((seq, item));
        }
        tail.reverse();

        let latest_user_pos = tail.iter().rposition(|(_, item)| {
            matches!(
                item,
                TranscriptItem::UserMessage { content, .. } if !is_watch_wake_prompt_text(content)
            )
        });
        let Some(pos) = latest_user_pos else {
            return Ok(evidence);
        };
        if let (
            seq,
            TranscriptItem::UserMessage {
                id,
                content,
                references,
                annotations,
                images,
                ..
            },
        ) = &tail[pos]
        {
            evidence.latest_user_item_id = Some(id.clone());
            evidence.latest_user_item_seq = Some(*seq);
            evidence.latest_user_content = content.clone();
            evidence.latest_user_references = references.clone();
            evidence.latest_user_annotations = annotations.clone();
            evidence.latest_user_images = images.clone();
        }

        let mut files = BTreeSet::new();
        for (_, item) in tail.iter().skip(pos + 1) {
            match item {
                TranscriptItem::AssistantMessage { content, .. } => {
                    if !content.trim().is_empty() {
                        evidence.has_assistant_text = true;
                    }
                }
                TranscriptItem::ToolCall(rec) => {
                    evidence.has_tool_or_interaction = true;
                    if let ToolPayload::Diff { files: diffs } = &rec.payload {
                        for d in diffs {
                            if d.confirmed && !d.path.trim().is_empty() {
                                files.insert(d.path.trim().to_string());
                            }
                        }
                    }
                }
                TranscriptItem::Interaction { .. } => {
                    evidence.has_tool_or_interaction = true;
                }
                TranscriptItem::UserMessage { .. } | TranscriptItem::SystemNotice { .. } => {}
            }
        }
        evidence.confirmed_changed_files = files.into_iter().collect();
        Ok(evidence)
    }

    /// Atomically commits a cross-engine handoff edge, creates or re-activates the target physical
    /// thread, inherits Worktree metadata, migrates `armed` `delegation_watches`, and optionally
    /// appends the triggering user message inside a single SQLite transaction (`WO-154`).
    pub fn commit_cross_harness_handoff(
        &mut self,
        p: &CommitHandoffParams,
        now_ms: i64,
    ) -> Result<CommittedHandoffResult, StoreError> {
        let source_meta = self
            .get_thread_metadata(&p.source_thread_id, now_ms)?
            .ok_or_else(|| StoreError::NotFound(format!("thread '{}' not found", p.source_thread_id)))?;
        if self.get_thread_archived_at_ms(&p.source_thread_id)?.is_some() {
            return Err(StoreError::InvalidInput("已归档会话不支持跨引擎接力".into()));
        }

        let inherited_worktree = self.get_thread_worktree(&p.source_thread_id)?;
        let source_title_locked = self.is_thread_title_locked(&p.source_thread_id)?;
        let from_item_seq = self
            .get_latest_transcript_seq(&p.source_thread_id)?
            .unwrap_or(0);
        let chain_id = self
            .get_thread_handoff_chain_id(&p.source_thread_id)?
            .unwrap_or_else(|| p.source_thread_id.clone());

        let explicit_model = p
            .target_model_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let defaults = if explicit_model.is_none() || p.target_thinking_level.is_none() {
            self.get_harness_default_config(p.target_harness)?
        } else {
            HarnessDefaultConfig::default()
        };
        let effective_model = explicit_model.or(defaults.model_id);
        let effective_thinking = p.target_thinking_level.or(defaults.thinking_level);

        if let Some(ref append) = p.append_user_message
            && !append.images.is_empty()
        {
            crate::model::validate_image_attachments_batch(&append.images, None)
                .map_err(StoreError::InvalidInput)?;
        }

        let tx = self.conn.transaction()?;

        // Ensure source thread participates in `chain_id` and step down as non-head.
        tx.execute(
            "UPDATE threads
             SET handoff_chain_id = COALESCE(handoff_chain_id, ?1),
                 is_handoff_head = 0
             WHERE id = ?2 OR handoff_chain_id = ?1",
            params![&chain_id, &p.source_thread_id],
        )?;

        let (target_thread_id, effective_mode) = match p.handoff_mode {
            HandoffMode::ResumeExisting => {
                let resume_tid = p
                    .resume_target_thread_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        StoreError::InvalidInput("恢复原会话模式缺少目标线程 ID".into())
                    })?;
                let existing: Option<(String, Option<String>, Option<i64>)> = tx
                    .query_row(
                        "SELECT harness, handoff_chain_id, archived_at_ms
                         FROM threads
                         WHERE id = ?1",
                        params![resume_tid],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                    )
                    .optional()?;
                let Some((existing_harness, existing_chain, archived_at)) = existing else {
                    return Err(StoreError::NotFound(format!(
                        "resume target thread '{resume_tid}' not found"
                    )));
                };
                if archived_at.is_some()
                    || HarnessKind::from_code(&existing_harness) != Some(p.target_harness)
                    || existing_chain.as_deref() != Some(chain_id.as_str())
                {
                    return Err(StoreError::InvalidInput(
                        "目标物理线程不属于当前接力链或引擎不匹配，无法原地恢复".into(),
                    ));
                }
                tx.execute(
                    "UPDATE threads
                     SET is_handoff_head = 1,
                         title = ?1,
                         title_locked = CASE WHEN ?2 != 0 THEN 1 ELSE title_locked END,
                         model_id = COALESCE(?3, model_id),
                         thinking_level = COALESCE(?4, thinking_level),
                         worktree_path = COALESCE(worktree_path, ?5),
                         worktree_branch = COALESCE(worktree_branch, ?6),
                         worktree_base_ref = COALESCE(worktree_base_ref, ?7),
                         status_kind = 'running',
                         status_summary = ?8,
                         elapsed_secs = 0,
                         updated_at_ms = ?9
                     WHERE id = ?10",
                    params![
                        source_meta.title,
                        if source_title_locked { 1_i64 } else { 0_i64 },
                        effective_model.as_deref(),
                        effective_thinking.map(ThinkingLevel::code),
                        inherited_worktree.as_ref().map(|w| w.path.as_str()),
                        inherited_worktree.as_ref().map(|w| w.branch.as_str()),
                        inherited_worktree.as_ref().and_then(|w| w.base_ref.as_deref()),
                        format!("正在由 {} 恢复会话…", p.target_harness.label()),
                        now_ms,
                        resume_tid,
                    ],
                )?;
                (resume_tid.to_string(), HandoffMode::ResumeExisting)
            }
            HandoffMode::FreshThread => {
                let new_tid = next_unique_id("thr", now_ms);
                let status_summary = format!("正在由 {} 接力执行…", p.target_harness.label());
                tx.execute(
                    "INSERT INTO threads (
                        id, project_id, title, harness, native_session_id,
                        model_id, thinking_level, status_kind, status_summary,
                        pending_interactions_json, pending_count,
                        elapsed_secs, context_used_tokens, context_window_tokens,
                        created_at_ms, updated_at_ms,
                        turn_changes_json, has_unread_changes,
                        native_session_file,
                        parent_thread_id, delegation_request_id,
                        worktree_path, worktree_branch, worktree_base_ref,
                        title_locked, creation_origin,
                        handoff_chain_id, is_handoff_head
                     ) VALUES (
                        ?1, ?2, ?3, ?4, NULL,
                        ?5, ?6, 'running', ?7,
                        '[]', 0,
                        0, NULL, NULL,
                        ?8, ?8,
                        '[]', 0,
                        NULL,
                        NULL, NULL,
                        ?9, ?10, ?11,
                        ?12, 'user_local',
                        ?13, 1
                     )",
                    params![
                        new_tid,
                        source_meta.workspace_id,
                        source_meta.title,
                        p.target_harness.code(),
                        effective_model.as_deref(),
                        effective_thinking.map(ThinkingLevel::code),
                        status_summary,
                        now_ms,
                        inherited_worktree.as_ref().map(|w| w.path.as_str()),
                        inherited_worktree.as_ref().map(|w| w.branch.as_str()),
                        inherited_worktree.as_ref().and_then(|w| w.base_ref.as_deref()),
                        if source_title_locked { 1_i64 } else { 0_i64 },
                        &chain_id,
                    ],
                )?;
                (new_tid, HandoffMode::FreshThread)
            }
        };

        // Atomically migrate all armed delegation_watches targeting the previous head to the new head.
        let migrated_watch_count = tx.execute(
            "UPDATE delegation_watches
             SET notify_thread_id = ?1, updated_at_ms = ?2
             WHERE notify_thread_id = ?3 AND state = 'armed'",
            params![&target_thread_id, now_ms, &p.source_thread_id],
        )?;

        let to_start_item_seq: i64 = tx.query_row(
            "SELECT COALESCE(MAX(item_seq), 0) + 1
             FROM transcript_items
             WHERE thread_id = ?1",
            params![&target_thread_id],
            |row| row.get(0),
        )?;

        let mut appended_user_item = None;
        if let Some(ref append) = p.append_user_message {
            if let Some((draft_key, draft_version)) = append.origin.user_draft_key_and_version() {
                tx.execute(
                    "DELETE FROM drafts WHERE draft_key = ?1 AND version <= ?2",
                    params![draft_key, draft_version as i64],
                )?;
            }
            let msg_id = next_unique_id("msg-u", now_ms);
            let ts = format_transcript_timestamp_label(now_ms, now_ms);
            let user_item = TranscriptItem::user_with_media(
                msg_id.clone(),
                append.content.trim(),
                ts,
                append.references.clone(),
                append.annotations.clone(),
                append.images.clone(),
            );
            let item_seq =
                insert_transcript_item_in_tx(&tx, &target_thread_id, &user_item, now_ms)?;
            for (ordinal, img) in append.images.iter().enumerate() {
                tx.execute(
                    "INSERT INTO message_attachments (
                        thread_id, item_id, ordinal, attachment_id, rel_path, mime_type,
                        byte_len, width, height, sha256, file_name, created_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                    params![
                        &target_thread_id,
                        &msg_id,
                        ordinal as i64,
                        img.id,
                        img.rel_path,
                        img.mime_type,
                        img.byte_len as i64,
                        img.width as i64,
                        img.height as i64,
                        img.sha256,
                        img.file_name,
                        now_ms,
                    ],
                )?;
            }
            appended_user_item = Some(SequencedTranscriptItem {
                item_seq,
                item: user_item,
            });
        }

        let next_ordinal: i64 = tx.query_row(
            "SELECT COALESCE(MAX(ordinal), 0) + 1
             FROM thread_handoffs
             WHERE chain_id = ?1",
            params![&chain_id],
            |row| row.get(0),
        )?;
        let edge_id = next_unique_id("hoff", now_ms);
        tx.execute(
            "INSERT INTO thread_handoffs (
                id, chain_id, ordinal,
                from_thread_id, from_item_seq,
                to_thread_id, to_start_item_seq,
                trigger_kind, handoff_mode, source_user_item_id,
                from_cwd, from_git_branch, from_git_head_sha,
                carried_bytes, omitted_turns, drift_summary, carried_preview,
                created_at_ms
             ) VALUES (
                ?1, ?2, ?3,
                ?4, ?5,
                ?6, ?7,
                ?8, ?9, ?10,
                ?11, ?12, ?13,
                ?14, ?15, ?16, ?17,
                ?18
             )",
            params![
                &edge_id,
                &chain_id,
                next_ordinal,
                &p.source_thread_id,
                from_item_seq,
                &target_thread_id,
                to_start_item_seq,
                p.trigger_kind.code(),
                effective_mode.code(),
                p.source_user_item_id.as_deref(),
                p.from_cwd.as_deref(),
                p.from_git_branch.as_deref(),
                p.from_git_head_sha.as_deref(),
                p.carried_bytes as i64,
                p.omitted_turns as i64,
                p.drift_summary.as_deref(),
                p.carried_preview.as_deref(),
                now_ms,
            ],
        )?;

        tx.execute(
            "INSERT INTO event_journal (thread_id, event_type, payload_json, created_at_ms)
             VALUES (?1, 'thread.handoff.committed', ?2, ?3)",
            params![
                &target_thread_id,
                serde_json::json!({
                    "edge_id": edge_id,
                    "chain_id": chain_id,
                    "ordinal": next_ordinal,
                    "from_thread_id": p.source_thread_id,
                    "to_thread_id": target_thread_id,
                    "trigger_kind": p.trigger_kind.code(),
                    "handoff_mode": effective_mode.code(),
                    "migrated_watch_count": migrated_watch_count,
                    "carried_bytes": p.carried_bytes,
                    "omitted_turns": p.omitted_turns,
                })
                .to_string(),
                now_ms,
            ],
        )?;
        tx.execute(
            "UPDATE projects SET last_active_at_ms = ?1 WHERE id = ?2",
            params![now_ms, &source_meta.workspace_id],
        )?;
        tx.commit()?;

        let chain = self
            .load_handoff_chain_snapshot(&chain_id)?
            .ok_or_else(|| StoreError::NotFound(format!("handoff chain '{chain_id}'")))?;
        let edge = chain
            .edges
            .iter()
            .find(|e| e.id == edge_id)
            .cloned()
            .ok_or_else(|| StoreError::NotFound(format!("handoff edge '{edge_id}'")))?;
        let new_head_thread = self
            .get_thread_metadata(&target_thread_id, now_ms)?
            .ok_or_else(|| StoreError::NotFound(target_thread_id.clone()))?;
        let stitched_prefix_episodes = self.load_stitched_prefix_episodes(&chain, now_ms)?;
        let tail_page =
            self.load_active_tail_episode_page(&chain, DEFAULT_TRANSCRIPT_PAGE_SIZE, now_ms)?;

        Ok(CommittedHandoffResult {
            chain,
            edge,
            new_head_thread,
            user_item: appended_user_item,
            migrated_watch_count,
            inherited_worktree,
            stitched_prefix_episodes,
            tail_page,
        })
    }
}
