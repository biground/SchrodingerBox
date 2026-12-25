//! Cross-engine in-place handoff orchestration, Commit-on-Send atomic execution,
//! deterministic 12/16 KiB carried-context packing, workspace drift detection,
//! and three-engine six-gate rate-limit / quota-recovery coordination (`WO-154`).

use std::path::Path;
use std::process::Command;

use super::*;
use crate::model::{
    HandoffChainSnapshot, HandoffEpisodeSlice, HandoffMode, HandoffTriggerKind,
    HarnessFailureKind, QuotaRecoveredBannerState, QuotaRecoverySource, RateLimitActionMode,
    RateLimitGateInput, RateLimitNoticeState, WorkspaceDriftReport, WorkspaceGitSnapshot,
    classify_agy_failure, classify_codex_failure, classify_pi_failure, display_harness_name,
    evaluate_rate_limit_six_gates, evaluate_workspace_drift, pack_cross_harness_handover,
};
use crate::store::{CommitHandoffParams, HandoffUserPromptAppend};

#[derive(Debug, Clone)]
pub(super) struct PendingCodexRateLimitCandidate {
    pub turn_id: Option<String>,
    pub failure_kind: HarnessFailureKind,
    pub diagnostic: String,
    pub resets_at_ms: Option<i64>,
}

#[derive(Debug, Clone)]
pub(super) struct LimitedChainOrigin {
    pub chain_id: String,
    pub limited_harness: HarnessKind,
    pub earlier_thread_id: String,
    pub resets_at_ms: Option<i64>,
    pub cycle_key: String,
}

/// Runtime-local state tracked inside [`CoreWorker`] for rate-limit cards & quota-recovery banners.
#[derive(Debug, Default)]
pub(super) struct HandoffRuntimeState {
    pub codex_pending_rate_limits: HashMap<String, PendingCodexRateLimitCandidate>,
    pub active_rate_limit_notices: HashMap<String, RateLimitNoticeState>,
    pub limited_chain_origins: HashMap<String, LimitedChainOrigin>,
    pub dismissed_quota_recovery_cycles: HashSet<String>,
    pub active_quota_banners: HashMap<String, QuotaRecoveredBannerState>,
}

fn run_git_readonly(cwd: &Path, args: &[&str]) -> Option<String> {
    let mut cmd = Command::new("git");
    cmd.args(args).current_dir(cwd);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// Captures a read-only workspace + Git status snapshot for leave/return drift detection.
pub(super) fn probe_workspace_git_snapshot(cwd: Option<&str>) -> WorkspaceGitSnapshot {
    let Some(raw_cwd) = cwd.map(str::trim).filter(|s| !s.is_empty()) else {
        return WorkspaceGitSnapshot::default();
    };
    let path = Path::new(raw_cwd);
    if !path.is_dir() {
        return WorkspaceGitSnapshot {
            cwd: raw_cwd.to_string(),
            ..WorkspaceGitSnapshot::default()
        };
    }
    let branch = run_git_readonly(path, &["rev-parse", "--abbrev-ref", "HEAD"]);
    let head_sha = run_git_readonly(path, &["rev-parse", "HEAD"]);
    let dirty_files = run_git_readonly(path, &["status", "--porcelain"])
        .map(|raw| {
            raw.lines()
                .filter_map(|line| {
                    let trimmed = line.get(3..).unwrap_or(line).trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        // Handle rename syntax `old -> new` by keeping the destination path.
                        let target = trimmed.rsplit(" -> ").next().unwrap_or(trimmed).trim();
                        Some(target.trim_matches('"').to_string())
                    }
                })
                .take(48)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    WorkspaceGitSnapshot {
        cwd: raw_cwd.to_string(),
        branch,
        head_sha,
        dirty_files,
    }
}

fn parse_iso8601_utc_to_epoch_ms(raw: &str) -> Option<i64> {
    // Minimal RFC-3339 / ISO-8601 UTC parser (`YYYY-MM-DDTHH:MM:SS[.fff]Z`).
    let s = raw.trim();
    let core = s.strip_suffix('Z').or_else(|| s.strip_suffix('z'))?;
    let (date_part, time_part) = core.split_once('T').or_else(|| core.split_once('t'))?;
    let mut dp = date_part.split('-');
    let year: i64 = dp.next()?.parse().ok()?;
    let month: i64 = dp.next()?.parse().ok()?;
    let day: i64 = dp.next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let time_no_frac = time_part.split('.').next()?;
    let mut tp = time_no_frac.split(':');
    let hour: i64 = tp.next()?.parse().ok()?;
    let minute: i64 = tp.next()?.parse().ok()?;
    let second: i64 = tp.next().unwrap_or("0").parse().ok()?;
    if !(0..=23).contains(&hour) || !(0..=59).contains(&minute) || !(0..=60).contains(&second) {
        return None;
    }
    // Howard Hinnant civil-from-days inverse algorithm.
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + hour * 3600 + minute * 60 + second;
    Some(secs.saturating_mul(1000))
}

fn format_rate_limit_title(harness: HarnessKind, kind: crate::model::RateLimitKind) -> String {
    let name = display_harness_name(harness);
    match kind {
        crate::model::RateLimitKind::QuotaExhausted => format!("{name} 额度已达上限"),
        crate::model::RateLimitKind::RateLimited => format!("{name} 触发速率限制"),
    }
}

impl CoreWorker {
    fn is_thread_busy_for_handoff(&self, thread_id: &str, harness: HarnessKind) -> bool {
        if self.active_turns.contains_key(thread_id)
            || self.active_pi_turns.contains_key(thread_id)
            || self.active_agy_turns.contains_key(thread_id)
            || self.pending_turn_launches.has_pending(thread_id)
            || self.compacting_threads.contains(thread_id)
            || self.pi_compacting_threads.contains(thread_id)
            || self.is_long_session_auto_compacting(thread_id)
        {
            return true;
        }
        if harness == HarnessKind::Agy {
            let has_bg = self
                .agy_background_trackers
                .get(thread_id)
                .is_some_and(AgyBackgroundTracker::has_active_work)
                || self
                    .agy_wake_observers
                    .get(thread_id)
                    .is_some_and(AgyWakeObserver::is_observing);
            if has_bg {
                return true;
            }
        }
        false
    }

    fn validate_images_for_handoff_target(
        &self,
        images: &[ImageAttachment],
        target_harness: HarnessKind,
        target_model: Option<&str>,
        target_thread_id: Option<&str>,
    ) -> Result<(), String> {
        if images.is_empty() {
            return Ok(());
        }
        crate::model::validate_image_attachments_batch(images, Some(self.db.attachments_dir()))?;
        let effective_model = target_model
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                self.db
                    .get_harness_default_config(target_harness)
                    .ok()
                    .and_then(|c| c.model_id)
            });
        let check = match target_harness {
            HarnessKind::Codex => crate::harness::validate_codex_model_supports_images(
                &self.codex_catalog,
                effective_model.as_deref(),
            ),
            HarnessKind::Pi => crate::harness::validate_pi_model_supports_images(
                &self.pi_catalog,
                effective_model.as_deref(),
            ),
            HarnessKind::Agy => {
                let lookup_tid = target_thread_id.unwrap_or("__agy-catalog-probe__");
                let prompt_cap = self
                    .agy_prompt_image_support
                    .get(lookup_tid)
                    .copied()
                    .flatten()
                    .or_else(|| {
                        self.agy_prompt_image_support
                            .get("__agy-catalog-probe__")
                            .copied()
                            .flatten()
                    });
                let cfg_opts = self
                    .agy_config_options
                    .get(lookup_tid)
                    .filter(|v| !v.is_empty())
                    .or_else(|| self.agy_config_options.get("__agy-catalog-probe__"))
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let avail = self
                    .agy_available_models
                    .get(lookup_tid)
                    .filter(|v| !v.is_empty())
                    .or_else(|| self.agy_available_models.get("__agy-catalog-probe__"))
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                crate::harness::validate_agy_supports_images(
                    prompt_cap,
                    cfg_opts,
                    avail,
                    effective_model.as_deref(),
                )
            }
        };
        check.map_err(|err| err.message)
    }

    fn is_earlier_native_session_viable(
        &self,
        earlier_thread_id: &str,
        harness: HarnessKind,
        cwd: Option<&str>,
        now: i64,
    ) -> bool {
        let Ok(Some(meta)) = self.db.get_thread_metadata(earlier_thread_id, now) else {
            return false;
        };
        if meta.harness != harness {
            return false;
        }
        let Some(ref native_sid) = meta
            .native_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return false;
        };
        match harness {
            HarnessKind::Codex | HarnessKind::Agy => true,
            HarnessKind::Pi => {
                let Some(file_str) = self
                    .db
                    .get_thread_native_session_file(earlier_thread_id)
                    .ok()
                    .flatten()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                else {
                    return false;
                };
                let path = PathBuf::from(&file_str);
                path.is_file()
                    && inspect_pi_session_file(&path, Some(native_sid), cwd).is_ok()
            }
        }
    }

    fn resolve_target_context_window(
        &self,
        harness: HarnessKind,
        model_id: Option<&str>,
    ) -> Option<u64> {
        let mid = model_id.map(str::trim).filter(|s| !s.is_empty())?;
        match harness {
            HarnessKind::Codex => self
                .codex_catalog
                .iter()
                .find(|m| m.id.eq_ignore_ascii_case(mid) || m.model.eq_ignore_ascii_case(mid))
                .and_then(|m| m.to_model_option().context_window_tokens),
            HarnessKind::Pi => self
                .pi_catalog
                .iter()
                .find(|m| {
                    m.id.eq_ignore_ascii_case(mid)
                        || format!("{}/{}", m.provider, m.id).eq_ignore_ascii_case(mid)
                })
                .and_then(|m| m.context_window),
            HarnessKind::Agy => None,
        }
    }

    fn resolve_handoff_episodes_and_drift(
        &self,
        source_meta: &ThreadSummary,
        existing_chain: Option<&HandoffChainSnapshot>,
        target_harness: HarnessKind,
        requested_mode: HandoffMode,
        current_git: &WorkspaceGitSnapshot,
        now: i64,
    ) -> (
        HandoffMode,
        Option<String>,
        bool,
        Vec<HandoffEpisodeSlice>,
        Option<(Option<String>, Option<String>, WorkspaceDriftReport)>,
    ) {
        let all_episodes = if let Some(chain) = existing_chain {
            chain.episodes.clone()
        } else {
            let latest_seq = self
                .db
                .get_latest_transcript_seq(&source_meta.id)
                .ok()
                .flatten()
                .unwrap_or(0);
            vec![HandoffEpisodeSlice {
                episode_index: 0,
                thread_id: source_meta.id.clone(),
                harness: source_meta.harness,
                model_id: source_meta.model_id.clone(),
                thinking_level: source_meta.thinking_level,
                seq_start: 1,
                seq_end_inclusive: Some(latest_seq),
                incoming_edge: None,
            }]
        };

        if requested_mode != HandoffMode::ResumeExisting {
            return (HandoffMode::FreshThread, None, false, all_episodes, None);
        }

        let Some(chain) = existing_chain else {
            return (HandoffMode::FreshThread, None, true, all_episodes, None);
        };
        let Some(earlier_seg) = chain.earlier_segment_for(target_harness) else {
            return (HandoffMode::FreshThread, None, true, all_episodes, None);
        };
        let earlier_tid = earlier_seg.thread_id.clone();
        let leave_edge = self
            .db
            .find_latest_leave_edge_for_thread(&chain.chain_id, &earlier_tid)
            .ok()
            .flatten();
        let intervening_files = self
            .db
            .collect_intervening_changed_files(chain, &earlier_tid)
            .unwrap_or_default();
        let native_viable = self.is_earlier_native_session_viable(
            &earlier_tid,
            target_harness,
            (!current_git.cwd.is_empty()).then_some(current_git.cwd.as_str()),
            now,
        );
        let drift = evaluate_workspace_drift(
            leave_edge.as_ref().and_then(|e| e.from_cwd.as_deref()),
            leave_edge.as_ref().and_then(|e| e.from_git_branch.as_deref()),
            leave_edge
                .as_ref()
                .and_then(|e| e.from_git_head_sha.as_deref()),
            current_git,
            &intervening_files,
            native_viable,
        );
        if drift.must_degrade_to_fresh {
            return (
                HandoffMode::FreshThread,
                None,
                true,
                all_episodes,
                Some((
                    leave_edge.as_ref().and_then(|e| e.from_git_branch.clone()),
                    leave_edge
                        .as_ref()
                        .and_then(|e| e.from_git_head_sha.clone()),
                    drift,
                )),
            );
        }

        // ResumeExisting: extract ONLY episodes strictly after `earlier_tid`'s previous leave!
        let incremental_episodes = match chain
            .episodes
            .iter()
            .rposition(|ep| ep.thread_id == earlier_tid)
        {
            Some(pos) => chain.episodes[pos + 1..].to_vec(),
            None => all_episodes,
        };
        (
            HandoffMode::ResumeExisting,
            Some(earlier_tid),
            false,
            incremental_episodes,
            Some((
                leave_edge.as_ref().and_then(|e| e.from_git_branch.clone()),
                leave_edge
                    .as_ref()
                    .and_then(|e| e.from_git_head_sha.clone()),
                drift,
            )),
        )
    }

    /// Handles [`UiCommand::HandoffAndSubmitPrompt`] (Commit-on-Send cross-engine handoff).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn handle_handoff_and_submit_prompt(
        &mut self,
        source_thread_id: String,
        target_harness: HarnessKind,
        model_id: Option<String>,
        thinking_level: Option<ThinkingLevel>,
        handoff_mode: HandoffMode,
        trigger_kind: HandoffTriggerKind,
        content: String,
        origin: SubmitOrigin,
        references: Vec<ThreadReference>,
        annotations: Vec<crate::model::DraftAnnotation>,
        images: Vec<ImageAttachment>,
        now: i64,
    ) {
        let op = "HandoffAndSubmitPrompt";
        if content.trim().is_empty() && annotations.is_empty() && images.is_empty() {
            self.emit(CoreEvent::Error {
                operation: op.into(),
                message: "跨引擎接力消息不能为空".into(),
            });
            return;
        }
        let Some(source_meta) = self.db.get_thread_metadata(&source_thread_id, now).ok().flatten()
        else {
            self.emit(CoreEvent::Error {
                operation: op.into(),
                message: format!("未找到源会话：{source_thread_id}"),
            });
            return;
        };
        if self
            .db
            .get_thread_archived_at_ms(&source_thread_id)
            .ok()
            .flatten()
            .is_some()
        {
            self.emit(CoreEvent::Error {
                operation: op.into(),
                message: "已归档会话不支持跨引擎接力".into(),
            });
            return;
        }
        if source_meta.has_pending_interactions()
            || self.is_thread_busy_for_handoff(&source_thread_id, source_meta.harness)
        {
            self.emit(CoreEvent::Error {
                operation: op.into(),
                message: "当前会话仍有运行中任务或待处理交互，请先完成或停止后再切换引擎".into(),
            });
            return;
        }
        if let Err(reason) = self.validate_images_for_handoff_target(
            &images,
            target_harness,
            model_id.as_deref(),
            None,
        ) {
            self.emit(CoreEvent::Error {
                operation: op.into(),
                message: reason,
            });
            return;
        }

        // Cancel any stale WO-146 prediction on the source thread before leaving it.
        self.cancel_prediction(&source_thread_id);
        self.clear_rate_limit_notice_for_thread(&source_thread_id);

        let cwd = self
            .db
            .get_thread_working_dir(&source_thread_id)
            .ok()
            .flatten()
            .or_else(|| {
                self.db
                    .get_project_path(&source_meta.workspace_id)
                    .ok()
                    .flatten()
            });
        let current_git = probe_workspace_git_snapshot(cwd.as_deref());
        let existing_chain = self
            .db
            .load_handoff_chain_snapshot(&source_thread_id)
            .ok()
            .flatten();

        let (effective_mode, resume_target_tid, degraded_to_fresh, pack_episodes, drift_tuple) =
            self.resolve_handoff_episodes_and_drift(
                &source_meta,
                existing_chain.as_ref(),
                target_harness,
                handoff_mode,
                &current_git,
                now,
            );

        let turns = self
            .db
            .extract_handoff_turns_for_episodes(&pack_episodes, None, false, now)
            .unwrap_or_default();
        let workspace_fact = cwd
            .as_deref()
            .map(Path::new)
            .and_then(long_session::build_workspace_fact_snapshot);
        let drift_ref = drift_tuple.as_ref().map(|(b, h, d)| {
            (b.as_deref(), h.as_deref(), &current_git, d)
        });
        let target_window = self.resolve_target_context_window(target_harness, model_id.as_deref());
        let packed = pack_cross_harness_handover(
            source_meta.harness,
            target_harness,
            effective_mode,
            trigger_kind,
            &turns,
            workspace_fact.as_deref(),
            drift_ref,
            target_window,
        );
        let drift_summary = drift_tuple.as_ref().and_then(|(_, _, d)| d.summary.clone());

        let commit_params = CommitHandoffParams {
            source_thread_id: source_thread_id.clone(),
            target_harness,
            target_model_id: model_id.clone(),
            target_thinking_level: thinking_level,
            trigger_kind,
            handoff_mode: effective_mode,
            resume_target_thread_id: resume_target_tid,
            source_user_item_id: None,
            from_cwd: (!current_git.cwd.is_empty()).then_some(current_git.cwd.clone()),
            from_git_branch: current_git.branch.clone(),
            from_git_head_sha: current_git.head_sha.clone(),
            carried_bytes: packed.carried_bytes,
            omitted_turns: packed.omitted_turns,
            drift_summary,
            carried_preview: Some(packed.audit_preview),
            append_user_message: Some(HandoffUserPromptAppend {
                content: content.clone(),
                origin: origin.clone(),
                references: references.clone(),
                annotations: annotations.clone(),
                images: images.clone(),
            }),
        };

        let committed = match self.db.commit_cross_harness_handoff(&commit_params, now) {
            Ok(res) => res,
            Err(err) => {
                self.emit(CoreEvent::Error {
                    operation: op.into(),
                    message: err.to_string(),
                });
                return;
            }
        };

        let chain_id = committed.chain.chain_id.clone();
        if let Some(banner) = self.handoff_state.active_quota_banners.get(&chain_id)
            && banner.recovered_harness == target_harness
        {
            self.handoff_state.active_quota_banners.remove(&chain_id);
            self.handoff_state.limited_chain_origins.remove(&chain_id);
            self.emit(CoreEvent::QuotaRecoveredBannerUpdated {
                chain_id: chain_id.clone(),
                banner: None,
            });
        }

        let dispatch_thread = committed.new_head_thread.clone();
        let migrated_watch_count = committed.migrated_watch_count;
        self.emit(CoreEvent::ThreadHandoffCommitted {
            previous_head_thread_id: source_thread_id.clone(),
            chain: committed.chain,
            edge: committed.edge,
            new_head_thread: committed.new_head_thread,
            user_item: committed.user_item,
            tail_page: committed.tail_page,
            stitched_prefix_episodes: committed.stitched_prefix_episodes,
            migrated_watch_count,
            worktree: committed.inherited_worktree,
            degraded_to_fresh,
            origin: Some(origin),
        });
        if migrated_watch_count > 0 && source_thread_id != dispatch_thread.id {
            self.emit_thread_watch_count_updated(&source_thread_id);
            self.emit_thread_watch_count_updated(&dispatch_thread.id);
        }

        let formatted_user =
            crate::delegation::tools::format_prompt_with_references_and_annotations(
                &content,
                &references,
                &annotations,
            );
        let wire_prompt = if formatted_user.trim().is_empty() {
            packed.wire_block
        } else {
            format!("{}\n\n{formatted_user}", packed.wire_block)
        };
        self.enqueue_and_dispatch_prompt_with_images(
            dispatch_thread,
            wire_prompt,
            images,
            model_id,
            thinking_level,
            None,
            now,
        );
    }

    /// Handles [`UiCommand::HandoffRateLimitTurn`] (one-click clean replay or partial continuation).
    /// Strictly never duplicates user bubbles and never executes `git reset / checkout`.
    pub(super) fn handle_handoff_rate_limit_turn(
        &mut self,
        source_thread_id: String,
        target_harness: HarnessKind,
        model_id: Option<String>,
        thinking_level: Option<ThinkingLevel>,
        handoff_mode: HandoffMode,
        now: i64,
    ) {
        let op = "HandoffRateLimitTurn";
        let Some(source_meta) = self.db.get_thread_metadata(&source_thread_id, now).ok().flatten()
        else {
            self.emit(CoreEvent::Error {
                operation: op.into(),
                message: format!("未找到源会话：{source_thread_id}"),
            });
            return;
        };
        if source_meta.has_pending_interactions()
            || self.is_thread_busy_for_handoff(&source_thread_id, source_meta.harness)
        {
            self.emit(CoreEvent::Error {
                operation: op.into(),
                message: "当前会话尚未结算完成，暂不可执行限流接力".into(),
            });
            return;
        }

        let evidence = self
            .db
            .inspect_turn_rate_limit_evidence(&source_thread_id, now)
            .unwrap_or_default();
        let active_notice = self
            .handoff_state
            .active_rate_limit_notices
            .get(&source_thread_id)
            .cloned();
        let action_mode = match active_notice.as_ref().map(|n| &n.action_mode) {
            Some(RateLimitActionMode::VerifyOnly) => {
                self.emit(CoreEvent::Error {
                    operation: op.into(),
                    message: "当前回合存在矛盾终态，请先核对上方输出后再手动切换引擎发送".into(),
                });
                return;
            }
            Some(mode) => mode.clone(),
            None => {
                if !evidence.has_any_activity()
                    && let Some(ref uid) = evidence.latest_user_item_id
                {
                    RateLimitActionMode::ReplayCleanTurn {
                        source_user_item_id: uid.clone(),
                    }
                } else {
                    RateLimitActionMode::ContinueFromPartial
                }
            }
        };

        let (trigger_kind, exclude_user_id, mark_last_partial, replay_images) = match &action_mode {
            RateLimitActionMode::ReplayCleanTurn {
                source_user_item_id,
            } => (
                HandoffTriggerKind::RateLimitRetry,
                Some(source_user_item_id.as_str()),
                false,
                evidence.latest_user_images.clone(),
            ),
            RateLimitActionMode::ContinueFromPartial | RateLimitActionMode::VerifyOnly => (
                HandoffTriggerKind::RateLimitContinue,
                None,
                true,
                Vec::new(),
            ),
        };

        if let Err(reason) = self.validate_images_for_handoff_target(
            &replay_images,
            target_harness,
            model_id.as_deref(),
            None,
        ) {
            self.emit(CoreEvent::Error {
                operation: op.into(),
                message: reason,
            });
            return;
        }

        self.cancel_prediction(&source_thread_id);
        let limited_resets_at_ms = active_notice.as_ref().and_then(|n| n.resets_at_ms);
        self.clear_rate_limit_notice_for_thread(&source_thread_id);

        let cwd = self
            .db
            .get_thread_working_dir(&source_thread_id)
            .ok()
            .flatten()
            .or_else(|| {
                self.db
                    .get_project_path(&source_meta.workspace_id)
                    .ok()
                    .flatten()
            });
        let current_git = probe_workspace_git_snapshot(cwd.as_deref());
        let existing_chain = self
            .db
            .load_handoff_chain_snapshot(&source_thread_id)
            .ok()
            .flatten();

        let (effective_mode, resume_target_tid, degraded_to_fresh, pack_episodes, drift_tuple) =
            self.resolve_handoff_episodes_and_drift(
                &source_meta,
                existing_chain.as_ref(),
                target_harness,
                handoff_mode,
                &current_git,
                now,
            );

        let turns = self
            .db
            .extract_handoff_turns_for_episodes(
                &pack_episodes,
                exclude_user_id,
                mark_last_partial,
                now,
            )
            .unwrap_or_default();
        let workspace_fact = cwd
            .as_deref()
            .map(Path::new)
            .and_then(long_session::build_workspace_fact_snapshot);
        let drift_ref = drift_tuple.as_ref().map(|(b, h, d)| {
            (b.as_deref(), h.as_deref(), &current_git, d)
        });
        let target_window = self.resolve_target_context_window(target_harness, model_id.as_deref());
        let packed = pack_cross_harness_handover(
            source_meta.harness,
            target_harness,
            effective_mode,
            trigger_kind,
            &turns,
            workspace_fact.as_deref(),
            drift_ref,
            target_window,
        );

        let mut drift_summary = drift_tuple.as_ref().and_then(|(_, _, d)| d.summary.clone());
        if trigger_kind == HandoffTriggerKind::RateLimitContinue
            && !evidence.confirmed_changed_files.is_empty()
            && drift_summary.is_none()
        {
            drift_summary = Some(format!(
                "承接中断轮次时已原样保留磁盘已改动文件：{}（绝未自动回滚）。",
                evidence.confirmed_changed_files.join("、")
            ));
        }

        let commit_params = CommitHandoffParams {
            source_thread_id: source_thread_id.clone(),
            target_harness,
            target_model_id: model_id.clone(),
            target_thinking_level: thinking_level,
            trigger_kind,
            handoff_mode: effective_mode,
            resume_target_thread_id: resume_target_tid,
            source_user_item_id: exclude_user_id.map(str::to_string),
            from_cwd: (!current_git.cwd.is_empty()).then_some(current_git.cwd.clone()),
            from_git_branch: current_git.branch.clone(),
            from_git_head_sha: current_git.head_sha.clone(),
            carried_bytes: packed.carried_bytes,
            omitted_turns: packed.omitted_turns,
            drift_summary,
            carried_preview: Some(packed.audit_preview),
            append_user_message: None,
        };

        let committed = match self.db.commit_cross_harness_handoff(&commit_params, now) {
            Ok(res) => res,
            Err(err) => {
                self.emit(CoreEvent::Error {
                    operation: op.into(),
                    message: err.to_string(),
                });
                return;
            }
        };

        // Record limited origin so when the original engine's quota resets we can show the
        // lightweight Composer top-cap `QuotaRecoveredBanner`.
        let cycle_key = format!(
            "{}:{}:{}",
            source_meta.harness.code(),
            limited_resets_at_ms.unwrap_or(now),
            committed.edge.ordinal
        );
        self.handoff_state.limited_chain_origins.insert(
            committed.chain.chain_id.clone(),
            LimitedChainOrigin {
                chain_id: committed.chain.chain_id.clone(),
                limited_harness: source_meta.harness,
                earlier_thread_id: source_thread_id.clone(),
                resets_at_ms: limited_resets_at_ms,
                cycle_key,
            },
        );

        let dispatch_thread = committed.new_head_thread.clone();
        let migrated_watch_count = committed.migrated_watch_count;
        self.emit(CoreEvent::ThreadHandoffCommitted {
            previous_head_thread_id: source_thread_id.clone(),
            chain: committed.chain,
            edge: committed.edge,
            new_head_thread: committed.new_head_thread,
            user_item: None,
            tail_page: committed.tail_page,
            stitched_prefix_episodes: committed.stitched_prefix_episodes,
            migrated_watch_count,
            worktree: committed.inherited_worktree,
            degraded_to_fresh,
            origin: None,
        });
        if migrated_watch_count > 0 && source_thread_id != dispatch_thread.id {
            self.emit_thread_watch_count_updated(&source_thread_id);
            self.emit_thread_watch_count_updated(&dispatch_thread.id);
        }

        let wire_prompt = match trigger_kind {
            HandoffTriggerKind::RateLimitRetry => {
                let orig = crate::delegation::tools::format_prompt_with_references_and_annotations(
                    &evidence.latest_user_content,
                    &evidence.latest_user_references,
                    &evidence.latest_user_annotations,
                );
                if orig.trim().is_empty() {
                    packed.wire_block
                } else {
                    format!("{}\n\n{orig}", packed.wire_block)
                }
            }
            _ => format!(
                "{}\n\n请先核对当前工作区实际文件状态与上一引擎中断位置，严禁盲目重复执行非幂等外部命令，仅继续完成剩余未竟工作。",
                packed.wire_block
            ),
        };

        self.enqueue_and_dispatch_prompt_with_images(
            dispatch_thread,
            wire_prompt,
            replay_images,
            model_id,
            thinking_level,
            None,
            now,
        );
    }

    /// Records a non-retrying Codex protocol error so Gate 4 can evaluate it once `turn/completed`
    /// settles (or immediately if rejected before a turn started).
    pub(super) fn record_codex_rate_limit_error(
        &mut self,
        local_tid: &str,
        turn_id: Option<&str>,
        codex_error_info: Option<&str>,
        message: &str,
        now: i64,
    ) {
        let failure_kind = classify_codex_failure(codex_error_info, message);
        if !failure_kind.is_rate_or_quota() {
            return;
        }
        let resets_at_ms = self.shared.current_codex_rate_limits().and_then(|snap| {
            snap.primary
                .as_ref()
                .and_then(|w| w.resets_at)
                .or_else(|| snap.secondary.as_ref().and_then(|w| w.resets_at))
                .map(|secs| secs.saturating_mul(1000))
        });

        if self.active_turns.contains_key(local_tid) {
            self.handoff_state.codex_pending_rate_limits.insert(
                local_tid.to_string(),
                PendingCodexRateLimitCandidate {
                    turn_id: turn_id.map(str::to_string),
                    failure_kind,
                    diagnostic: message.to_string(),
                    resets_at_ms,
                },
            );
        } else {
            // Rejected before a turn became active: evaluate all six gates immediately.
            self.evaluate_and_emit_rate_limit_card(
                local_tid,
                HarnessKind::Codex,
                failure_kind,
                message,
                resets_at_ms,
                true,
                false,
                now,
            );
        }
    }

    /// Finalizes Gate 4 when Codex `turn/completed` arrives:
    /// - `Failed` -> actionable `ReplayCleanTurn` or `ContinueFromPartial`.
    /// - `Completed` after an earlier `usageLimitExceeded` error (`tests/codex.rs:5331`) ->
    ///   contradictory terminal state downgraded to `VerifyOnly` (NO one-click replay button).
    pub(super) fn finalize_codex_turn_rate_limit(
        &mut self,
        local_tid: &str,
        turn_id: &str,
        status: CodexTurnStatus,
        error_message: Option<&str>,
        now: i64,
    ) {
        let pending = self
            .handoff_state
            .codex_pending_rate_limits
            .remove(local_tid)
            .filter(|cand| {
                cand.turn_id.as_deref().is_none_or(|tid| {
                    tid.trim().is_empty() || turn_id.trim().is_empty() || tid == turn_id
                })
            });

        match (status, pending) {
            (CodexTurnStatus::Failed, Some(cand)) => {
                self.evaluate_and_emit_rate_limit_card(
                    local_tid,
                    HarnessKind::Codex,
                    cand.failure_kind,
                    &cand.diagnostic,
                    cand.resets_at_ms,
                    true,
                    false,
                    now,
                );
            }
            (CodexTurnStatus::Failed, None) => {
                if let Some(msg) = error_message {
                    let kind = classify_codex_failure(None, msg);
                    if kind.is_rate_or_quota() {
                        let resets_at_ms =
                            self.shared.current_codex_rate_limits().and_then(|snap| {
                                snap.primary
                                    .as_ref()
                                    .and_then(|w| w.resets_at)
                                    .or_else(|| snap.secondary.as_ref().and_then(|w| w.resets_at))
                                    .map(|secs| secs.saturating_mul(1000))
                            });
                        self.evaluate_and_emit_rate_limit_card(
                            local_tid,
                            HarnessKind::Codex,
                            kind,
                            msg,
                            resets_at_ms,
                            true,
                            false,
                            now,
                        );
                    }
                }
            }
            (CodexTurnStatus::Completed, Some(cand)) => {
                // Contradictory terminal event (error followed by turn/completed=completed):
                // strictly downgrade to `VerifyOnly` so we never offer a blind one-click resend.
                self.evaluate_and_emit_rate_limit_card(
                    local_tid,
                    HarnessKind::Codex,
                    cand.failure_kind,
                    &cand.diagnostic,
                    cand.resets_at_ms,
                    false,
                    true,
                    now,
                );
            }
            _ => {}
        }
    }

    /// Evaluates Pi terminal rate-limit gates ONLY after `AgentEnd` + `PiIdleCheckOutcome::Idle`
    /// settles (when Pi's native `auto_retry` is completely finished).
    pub(super) fn evaluate_pi_turn_rate_limit(
        &mut self,
        local_tid: &str,
        stop_reason: Option<&str>,
        error_message: Option<&str>,
        now: i64,
    ) {
        let kind = classify_pi_failure(stop_reason, error_message);
        if !kind.is_rate_or_quota() {
            return;
        }
        let diag = error_message.unwrap_or("Pi 上游模型返回额度或速率限制");
        self.evaluate_and_emit_rate_limit_card(
            local_tid,
            HarnessKind::Pi,
            kind,
            diag,
            None,
            true,
            false,
            now,
        );
    }

    /// Evaluates `agy` ACP `session/prompt` terminal rate-limit gates strictly after
    /// `in_flight_prompt_ids.is_empty()` and separate from background `/usage` polling.
    pub(super) fn evaluate_agy_turn_rate_limit(
        &mut self,
        local_tid: &str,
        rpc_code: Option<i64>,
        message: &str,
        now: i64,
    ) {
        let kind = classify_agy_failure(rpc_code, message);
        if !kind.is_rate_or_quota() {
            return;
        }
        let model_id = self
            .db
            .get_thread_metadata(local_tid, now)
            .ok()
            .flatten()
            .and_then(|m| m.model_id);
        let resets_at_ms = self.agy_quota.as_ref().and_then(|snap| {
            snap.ordered_buckets_for_model(model_id.as_deref())
                .into_iter()
                .next()
                .and_then(|b| b.reset_time.as_deref())
                .and_then(parse_iso8601_utc_to_epoch_ms)
        });
        // Trigger a debounced `/usage` refresh to update model bucket reset time.
        self.trigger_agy_quota_refresh(false);
        self.evaluate_and_emit_rate_limit_card(
            local_tid,
            HarnessKind::Agy,
            kind,
            message,
            resets_at_ms,
            true,
            false,
            now,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate_and_emit_rate_limit_card(
        &mut self,
        local_tid: &str,
        harness: HarnessKind,
        failure_kind: HarnessFailureKind,
        diagnostic: &str,
        resets_at_ms: Option<i64>,
        turn_settled_failed: bool,
        contradictory_completed: bool,
        now: i64,
    ) {
        let Some(meta) = self.db.get_thread_metadata(local_tid, now).ok().flatten() else {
            return;
        };
        let evidence = self
            .db
            .inspect_turn_rate_limit_evidence(local_tid, now)
            .unwrap_or_default();
        let has_active_work = meta.has_pending_interactions()
            || self.is_thread_busy_for_handoff(local_tid, harness);

        let gate_input = RateLimitGateInput {
            belongs_to_latest_user_turn: evidence.latest_user_item_id.is_some(),
            failure_kind,
            native_retries_exhausted: true,
            turn_settled_failed,
            contradictory_completed,
            has_active_work_or_interactions: has_active_work,
            superseded_by_newer_user_message: false,
            had_any_turn_activity: evidence.has_any_activity(),
            source_user_item_id: evidence.latest_user_item_id.clone(),
        };
        let Some(action_mode) = evaluate_rate_limit_six_gates(&gate_input) else {
            return;
        };
        let Some(rl_kind) = failure_kind.to_rate_limit_kind() else {
            return;
        };
        let clean_diag = crate::model::compact_single_line(&clean_diagnostic(diagnostic), 180);
        let notice = RateLimitNoticeState {
            thread_id: local_tid.to_string(),
            limited_harness: harness,
            limited_model_id: meta.model_id,
            kind: rl_kind,
            title: format_rate_limit_title(harness, rl_kind),
            diagnostic_summary: clean_diag,
            resets_at_ms,
            action_mode,
            partial_changed_files: evidence.confirmed_changed_files,
            source_has_images: !evidence.latest_user_images.is_empty(),
            detected_at_ms: now,
        };
        self.handoff_state
            .active_rate_limit_notices
            .insert(local_tid.to_string(), notice.clone());
        self.emit(CoreEvent::RateLimitNoticeUpdated {
            thread_id: local_tid.to_string(),
            notice: Some(notice),
        });
    }

    pub(super) fn clear_rate_limit_notice_for_thread(&mut self, thread_id: &str) {
        self.handoff_state
            .codex_pending_rate_limits
            .remove(thread_id);
        if self
            .handoff_state
            .active_rate_limit_notices
            .remove(thread_id)
            .is_some()
        {
            self.emit(CoreEvent::RateLimitNoticeUpdated {
                thread_id: thread_id.to_string(),
                notice: None,
            });
        }
    }

    pub(super) fn handle_dismiss_quota_recovered_banner(
        &mut self,
        chain_id: String,
        cycle_key: String,
    ) {
        self.handoff_state
            .dismissed_quota_recovery_cycles
            .insert(format!("{chain_id}::{cycle_key}"));
        if self
            .handoff_state
            .active_quota_banners
            .remove(&chain_id)
            .is_some()
        {
            self.emit(CoreEvent::QuotaRecoveredBannerUpdated {
                chain_id,
                banner: None,
            });
        }
    }

    /// Evaluates whether any chain that left a rate-limited engine can now display the lightweight
    /// Composer top-cap `QuotaRecoveredBanner` (only while the current chain head is idle).
    pub(super) fn check_quota_recovery_banners(&mut self, now: i64) {
        if self.handoff_state.limited_chain_origins.is_empty() {
            return;
        }
        let origins: Vec<LimitedChainOrigin> = self
            .handoff_state
            .limited_chain_origins
            .values()
            .cloned()
            .collect();

        for origin in origins {
            let dismiss_token = format!("{}::{}", origin.chain_id, origin.cycle_key);
            if self
                .handoff_state
                .dismissed_quota_recovery_cycles
                .contains(&dismiss_token)
            {
                continue;
            }
            let Ok(Some(chain)) = self.db.load_handoff_chain_snapshot(&origin.chain_id) else {
                continue;
            };
            let Ok(Some(head_meta)) = self.db.get_thread_metadata(&chain.head_thread_id, now) else {
                continue;
            };
            if head_meta.harness == origin.limited_harness {
                continue;
            }
            let head_idle = matches!(head_meta.state, ThreadRunState::Idle | ThreadRunState::Completed)
                && !head_meta.has_pending_interactions()
                && !self.is_thread_busy_for_handoff(&head_meta.id, head_meta.harness);
            if !head_idle {
                continue;
            }

            let live_recovered = match origin.limited_harness {
                HarnessKind::Codex => self.shared.current_codex_rate_limits().is_some_and(|snap| {
                    let reached = snap.rate_limit_reached_type.is_some();
                    let primary_ok = snap
                        .primary
                        .as_ref()
                        .and_then(|w| w.used_percent)
                        .is_some_and(|u| u < 98);
                    !reached && primary_ok
                }),
                HarnessKind::Agy => self
                    .agy_quota
                    .as_ref()
                    .is_some_and(|snap| snap.buckets.iter().any(|b| b.remaining_permille > 0)),
                HarnessKind::Pi => false,
            };
            let timer_reached = origin.resets_at_ms.is_some_and(|ts| now >= ts);
            let source = if live_recovered {
                QuotaRecoverySource::LiveQuotaSnapshot
            } else if timer_reached {
                QuotaRecoverySource::TimerReached
            } else {
                continue;
            };

            let missed_turns = chain.missed_turns_since_thread(&origin.earlier_thread_id);
            let changed_files = self
                .db
                .collect_intervening_changed_files(&chain, &origin.earlier_thread_id)
                .unwrap_or_default();
            let workspace_drifted = !changed_files.is_empty();
            let recommended_mode = if workspace_drifted {
                HandoffMode::FreshThread
            } else {
                HandoffMode::ResumeExisting
            };
            let banner = QuotaRecoveredBannerState {
                chain_id: origin.chain_id.clone(),
                recovered_harness: origin.limited_harness,
                earlier_thread_id: origin.earlier_thread_id.clone(),
                missed_turns_count: missed_turns,
                changed_files_count: changed_files.len(),
                workspace_drifted,
                recommended_mode,
                reset_confirmed_by: source,
                cycle_key: origin.cycle_key.clone(),
            };
            if self
                .handoff_state
                .active_quota_banners
                .get(&origin.chain_id)
                != Some(&banner)
            {
                self.handoff_state
                    .active_quota_banners
                    .insert(origin.chain_id.clone(), banner.clone());
                self.emit(CoreEvent::QuotaRecoveredBannerUpdated {
                    chain_id: origin.chain_id,
                    banner: Some(banner),
                });
            }
        }
    }
}
