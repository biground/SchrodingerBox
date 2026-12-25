//! Watch wake parser and WO-024 v2 Scheme A collaboration deck for NSH (`WO-207`).
//!
//! Preserves the raw protocol message for audit while projecting settled & live child-thread
//! branches into a collapsible semantic rail with click-to-jump navigation.

use nsh_core::prelude::*;
use workbench_core::model::{
    InteractionResolution, PendingInteractionKind, ThreadSummary, TranscriptItem,
    WORKBENCH_CHILD_STALL_CHECK_PREFIX, WorkbenchStore, is_child_stall_check_user_message,
    is_watch_wake_user_message,
};

use crate::contracts::ports::{
    ACTION_DOMAIN_WORKSPACE, ACTION_INSPECT_APPROVAL, InspectApprovalPayload,
};
use crate::contracts::{FeatureCtx, ReviewSubTab, RightPanelRoute, UiIntent};
use crate::store::DirtyFlags;
use crate::theme::{NshTheme, TOAST_DEFAULT_DURATION, ToastTone};

use super::links::{dispatch_transcript_link, parse_notice_uri_target};

/// Terminal / notification outcome parsed from one `[workbench thread watch]` bullet line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WatchNoticeOutcome {
    Succeeded,
    Failed,
    Cancelled,
    TimedOut,
    NeedsInput,
    Completed,
}

impl WatchNoticeOutcome {
    pub fn from_code(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "succeeded" => Some(Self::Succeeded),
            "failed" => Some(Self::Failed),
            "cancelled" | "canceled" | "interrupted" => Some(Self::Cancelled),
            "timed_out" | "timeout" => Some(Self::TimedOut),
            "needs_input" => Some(Self::NeedsInput),
            "completed" => Some(Self::Completed),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Succeeded | Self::Completed => "已完成",
            Self::Failed => "失败",
            Self::TimedOut => "超时",
            Self::NeedsInput => "等待输入",
            Self::Cancelled => "已取消",
        }
    }

    pub const fn is_attention(self) -> bool {
        matches!(self, Self::Failed | Self::TimedOut | Self::NeedsInput)
    }
}

/// One child-thread entry parsed from a `[workbench thread watch]` wake notice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchNoticeEntry {
    pub label: String,
    pub uri: String,
    pub target_thread_id: Option<String>,
    pub remote_target: Option<(String, String)>,
    pub outcome: WatchNoticeOutcome,
    pub result_cursor_seq: Option<i64>,
    pub reason: Option<String>,
}

/// Structured top-line summary produced for a [`WatchWakeNotice`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchNoticeSummary {
    pub headline: String,
    pub attention_suffix: Option<String>,
}

impl WatchNoticeSummary {
    pub fn full_text(&self) -> String {
        match &self.attention_suffix {
            Some(suffix) => format!("{} {suffix}", self.headline),
            None => self.headline.clone(),
        }
    }
}

/// Parsed `[workbench thread watch]` wake message containing one or more settled child entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchWakeNotice {
    pub entries: Vec<WatchNoticeEntry>,
}

impl WatchWakeNotice {
    pub fn attention_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.outcome.is_attention())
            .count()
    }

    pub fn summary(&self) -> WatchNoticeSummary {
        if self.entries.len() == 1 {
            let headline = match self.entries[0].outcome {
                WatchNoticeOutcome::Succeeded | WatchNoticeOutcome::Completed => {
                    "子会话已完成".to_string()
                }
                WatchNoticeOutcome::Failed => "子会话执行失败".to_string(),
                WatchNoticeOutcome::TimedOut => "子会话监听超时".to_string(),
                WatchNoticeOutcome::NeedsInput => "子会话等待输入".to_string(),
                WatchNoticeOutcome::Cancelled => "子会话已取消".to_string(),
            };
            return WatchNoticeSummary {
                headline,
                attention_suffix: None,
            };
        }

        let total = self.entries.len();
        let attention = self.attention_count();
        WatchNoticeSummary {
            headline: format!("{total} 个子会话已回传"),
            attention_suffix: (attention > 0).then(|| format!("· {attention} 项异常")),
        }
    }
}

/// Parsed `[workbench child stall check]` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StallCheckEntry<'a> {
    pub title: &'a str,
    pub uri: &'a str,
    pub seconds: Option<u64>,
}

pub fn parse_child_stall_check(raw: &str) -> Vec<StallCheckEntry<'_>> {
    if !is_child_stall_check_user_message(raw) {
        return Vec::new();
    }
    raw.trim_start()[WORKBENCH_CHILD_STALL_CHECK_PREFIX.len()..]
        .lines()
        .filter_map(|line| {
            let (_, link) = line.split_once('[')?;
            let (title, target) = link.rsplit_once("](")?;
            let (uri, tail) = target.split_once(')')?;
            let uri = uri.trim();
            if !uri.starts_with("thread://")
                || uri.chars().any(char::is_whitespace)
                || parse_notice_uri_target(uri) == (None, None)
            {
                return None;
            }
            let seconds = tail
                .trim_start()
                .strip_prefix("已超过")
                .and_then(|text| text.trim_start().split_once('s'))
                .and_then(|(secs, _)| secs.parse().ok());
            Some(StallCheckEntry {
                title: title.trim(),
                uri,
                seconds,
            })
        })
        .collect()
}

/// Parses a `[workbench thread watch]` wake user message into structured entries.
pub fn parse_watch_wake_notice(raw: &str) -> Option<WatchWakeNotice> {
    if !is_watch_wake_user_message(raw) {
        return None;
    }

    let mut entries = Vec::new();
    let mut lines = raw.trim_start().lines();
    let _header = lines.next()?;

    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(entry) = parse_watch_notice_bullet(trimmed) {
            entries.push(entry);
        }
    }

    if entries.is_empty() {
        return None;
    }

    Some(WatchWakeNotice { entries })
}

fn parse_watch_notice_bullet(line: &str) -> Option<WatchNoticeEntry> {
    let after_dash = line.strip_prefix('-')?.trim_start();
    let after_open = after_dash.strip_prefix('[')?;

    let mut search_offset = 0usize;
    while let Some(rel_mid) = after_open[search_offset..].find("](") {
        let mid = search_offset + rel_mid;
        let label = after_open[..mid].trim();
        let after_mid = &after_open[mid + 2..];
        if let Some(close_pos) = after_mid.find("):") {
            let uri = after_mid[..close_pos].trim();
            let tail = after_mid[close_pos + 2..].trim();
            if !label.is_empty()
                && !uri.is_empty()
                && !uri.chars().any(char::is_whitespace)
                && let Some((outcome, result_cursor_seq, reason)) = parse_outcome_tail(tail)
            {
                let (target_thread_id, remote_target) = parse_notice_uri_target(uri);
                return Some(WatchNoticeEntry {
                    label: label.to_string(),
                    uri: uri.to_string(),
                    target_thread_id,
                    remote_target,
                    outcome,
                    result_cursor_seq,
                    reason,
                });
            }
        }
        search_offset = mid + 2;
    }

    None
}

fn parse_outcome_tail(tail: &str) -> Option<(WatchNoticeOutcome, Option<i64>, Option<String>)> {
    let token_len = tail
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
        .count();
    if token_len == 0 {
        return None;
    }

    let outcome = WatchNoticeOutcome::from_code(&tail[..token_len])?;
    let mut rest = tail[token_len..].trim_start();

    let mut result_cursor_seq = None;
    if let Some(after_seq_prefix) = rest.strip_prefix("(result_cursor_seq=") {
        let close_paren = after_seq_prefix.find(')')?;
        let seq_raw = after_seq_prefix[..close_paren].trim();
        let seq = seq_raw.parse::<i64>().ok()?;
        result_cursor_seq = Some(seq);
        rest = after_seq_prefix[close_paren + 1..].trim_start();
    }

    let reason = if rest.is_empty() {
        None
    } else if let Some(after_dot) = rest.strip_prefix('.') {
        let trimmed_reason = after_dot.trim();
        (!trimmed_reason.is_empty()).then(|| trimmed_reason.to_string())
    } else {
        return None;
    };

    Some((outcome, result_cursor_seq, reason))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BranchFact {
    Pending,
    Approved,
    Rejected,
    Delivered,
    Timeout,
    Waiting,
    Failed,
    Cancelled,
}

impl BranchFact {
    pub fn from_outcome(outcome: WatchNoticeOutcome) -> Self {
        match outcome {
            WatchNoticeOutcome::Succeeded | WatchNoticeOutcome::Completed => Self::Delivered,
            WatchNoticeOutcome::TimedOut => Self::Timeout,
            WatchNoticeOutcome::NeedsInput => Self::Waiting,
            WatchNoticeOutcome::Cancelled => Self::Cancelled,
            WatchNoticeOutcome::Failed => Self::Failed,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Pending => "待审批",
            Self::Approved => "已批准",
            Self::Rejected => "已拒绝",
            Self::Delivered => "已完成",
            Self::Timeout => "超时",
            Self::Waiting => "等待输入",
            Self::Failed => "失败",
            Self::Cancelled => "已取消",
        }
    }

    pub fn dot_color(self, theme: &NshTheme) -> Hsla {
        match self {
            Self::Delivered => theme.signal_success,
            Self::Failed | Self::Rejected => theme.signal_error,
            Self::Timeout | Self::Pending | Self::Waiting => theme.signal_pending,
            Self::Cancelled => theme.signal_idle,
            Self::Approved => theme.text_muted,
        }
    }

    pub fn ink_color(self, theme: &NshTheme) -> Hsla {
        match self {
            Self::Delivered => theme.signal_success_ink,
            Self::Failed | Self::Rejected => theme.signal_error_ink,
            Self::Timeout | Self::Pending | Self::Waiting => theme.signal_pending_ink,
            Self::Cancelled => theme.text_faint,
            Self::Approved => theme.text_muted,
        }
    }

    pub const fn is_attention(self) -> bool {
        matches!(
            self,
            Self::Failed | Self::Rejected | Self::Timeout | Self::Pending | Self::Waiting
        )
    }

    pub const fn sort_rank(self) -> u8 {
        match self {
            Self::Failed | Self::Rejected => 0,
            Self::Timeout => 1,
            Self::Pending | Self::Waiting => 2,
            Self::Cancelled => 3,
            Self::Approved | Self::Delivered => 4,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RailSeverity {
    Neutral,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchTarget {
    pub host: Option<String>,
    pub workspace: Option<String>,
    pub thread: String,
    pub interaction: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchBranch {
    pub number: usize,
    pub title: String,
    pub engine: String,
    pub fact: BranchFact,
    pub reason: Option<String>,
    pub target: Option<WatchTarget>,
    pub is_live: bool,
}

pub fn rail_severity(branches: &[WatchBranch]) -> RailSeverity {
    if branches
        .iter()
        .any(|b| matches!(b.fact, BranchFact::Failed | BranchFact::Rejected))
    {
        RailSeverity::Error
    } else if branches.iter().any(|b| {
        matches!(
            b.fact,
            BranchFact::Timeout | BranchFact::Pending | BranchFact::Waiting
        )
    }) {
        RailSeverity::Warning
    } else {
        RailSeverity::Neutral
    }
}

pub fn rail_line_color(severity: RailSeverity, theme: &NshTheme) -> Hsla {
    match severity {
        RailSeverity::Error => theme.signal_error.opacity(0.40),
        RailSeverity::Warning => theme.signal_pending.opacity(0.40),
        RailSeverity::Neutral => theme.line_strong,
    }
}

pub fn is_default_collapsed(branches: &[WatchBranch]) -> bool {
    branches.len() >= 3 && branches.iter().all(|b| b.fact == BranchFact::Delivered)
}

pub fn effective_entries_collapsed(branches: &[WatchBranch], toggled: bool) -> bool {
    if branches.len() <= 1 {
        return false;
    }
    is_default_collapsed(branches) ^ toggled
}

pub fn ordered_branch_indices(branches: &[WatchBranch]) -> Vec<usize> {
    let mut indices: Vec<usize> = (0..branches.len()).collect();
    indices.sort_by_key(|&idx| branches[idx].fact.sort_rank());
    indices
}

pub fn branches_summary(branches: &[WatchBranch]) -> WatchNoticeSummary {
    if branches.len() == 1 {
        let headline = match branches[0].fact {
            BranchFact::Delivered => "子会话已完成",
            BranchFact::Failed => "子会话执行失败",
            BranchFact::Timeout => "子会话监听超时",
            BranchFact::Pending => "子会话待审批",
            BranchFact::Waiting => "子会话等待输入",
            BranchFact::Cancelled => "子会话已取消",
            BranchFact::Approved => "子会话已批准",
            BranchFact::Rejected => "子会话已拒绝",
        };
        return WatchNoticeSummary {
            headline: headline.to_string(),
            attention_suffix: None,
        };
    }

    let total = branches.len();
    if total > 0 && branches.iter().all(|b| b.fact == BranchFact::Delivered) {
        return WatchNoticeSummary {
            headline: format!("{total} 个子会话已全部完成"),
            attention_suffix: None,
        };
    }

    let attention = branches.iter().filter(|b| b.fact.is_attention()).count();
    WatchNoticeSummary {
        headline: format!("{total} 个子会话返回"),
        attention_suffix: (attention > 0).then(|| format!("· {attention} 项异常")),
    }
}

pub fn clean_watch_display_title(raw: &str) -> String {
    raw.replace("**", "")
}

fn last_receipt(thread: &ThreadSummary) -> Option<BranchFact> {
    for item in thread.transcript.iter().rev() {
        match item {
            TranscriptItem::UserMessage { .. } | TranscriptItem::ToolCall(_) => break,
            TranscriptItem::Interaction { card, .. }
                if card.kind() == PendingInteractionKind::Approval =>
            {
                return match &card.resolution {
                    Some(InteractionResolution::Approved { .. }) => Some(BranchFact::Approved),
                    Some(InteractionResolution::Rejected { .. }) => Some(BranchFact::Rejected),
                    _ => None,
                };
            }
            _ => {}
        }
    }
    None
}

pub fn project_branches(
    store: &WorkbenchStore,
    parent: &str,
    notice: &WatchWakeNotice,
) -> Vec<WatchBranch> {
    let children: Vec<_> = store
        .threads
        .iter()
        .filter(|t| t.parent_thread_id.as_deref() == Some(parent))
        .collect();
    notice
        .entries
        .iter()
        .enumerate()
        .map(|(idx, entry)| {
            let mut branch = WatchBranch {
                number: idx + 1,
                title: entry.label.clone(),
                engine: String::new(),
                fact: BranchFact::from_outcome(entry.outcome),
                reason: entry.reason.clone(),
                target: None,
                is_live: false,
            };
            if let Some((host, id)) = &entry.remote_target {
                let pending = store.remote_host_states.get(host).and_then(|state| {
                    state
                        .pending_interactions
                        .iter()
                        .filter(|p| p.host_id == *host && p.thread_id == *id)
                        .min_by_key(|p| p.kind != PendingInteractionKind::Approval)
                });
                branch.engine =
                    pending.map_or_else(|| format!("@{host}"), |p| p.harness.label().to_string());
                if let Some(p) = pending {
                    branch.fact = if p.kind == PendingInteractionKind::Approval {
                        BranchFact::Pending
                    } else {
                        BranchFact::Waiting
                    };
                }
                branch.target = Some(WatchTarget {
                    host: Some(host.clone()),
                    workspace: pending.map(|p| p.shared_workspace_id.clone()),
                    thread: id.clone(),
                    interaction: pending
                        .filter(|p| p.kind == PendingInteractionKind::Approval)
                        .map(|p| p.interaction_id.clone()),
                });
            } else if let Some(id) = &entry.target_thread_id
                && store.active_remote_thread.is_none()
            {
                let child = store.threads.iter().find(|t| t.id == *id);
                let pending = child.and_then(|t| {
                    t.pending_interactions
                        .iter()
                        .min_by_key(|p| p.kind != PendingInteractionKind::Approval)
                });
                if let Some(t) = child {
                    branch.number = children
                        .iter()
                        .position(|c| c.id == *id)
                        .map_or(idx + 1, |i| i + 1);
                    branch.engine = t.harness.label().into();
                    if !t.title.trim().is_empty() {
                        branch.title = t.title.clone();
                    }
                    if let Some(p) = pending {
                        branch.fact = if p.kind == PendingInteractionKind::Approval {
                            BranchFact::Pending
                        } else {
                            BranchFact::Waiting
                        };
                    } else if entry.outcome == WatchNoticeOutcome::NeedsInput
                        && let Some(receipt) = last_receipt(t)
                    {
                        branch.fact = receipt;
                    }
                }
                branch.target = Some(WatchTarget {
                    host: None,
                    workspace: child.map(|t| t.workspace_id.clone()),
                    thread: id.clone(),
                    interaction: pending
                        .filter(|p| p.kind == PendingInteractionKind::Approval)
                        .map(|p| p.id.clone()),
                });
            }
            branch
        })
        .collect()
}

pub fn append_live_branches(store: &WorkbenchStore, parent: &str, branches: &mut Vec<WatchBranch>) {
    if store.active_remote_thread.is_some() {
        return;
    }
    for (i, child) in store
        .threads
        .iter()
        .filter(|t| t.parent_thread_id.as_deref() == Some(parent))
        .enumerate()
    {
        if branches.iter().any(|b| {
            b.target
                .as_ref()
                .is_some_and(|t| t.host.is_none() && t.thread == child.id)
        }) {
            continue;
        }
        let pending = child
            .pending_interactions
            .iter()
            .min_by_key(|p| p.kind != PendingInteractionKind::Approval);
        let fact = match pending {
            Some(p) if p.kind == PendingInteractionKind::Approval => BranchFact::Pending,
            Some(_) => BranchFact::Waiting,
            None => match last_receipt(child) {
                Some(fact) => fact,
                None => continue,
            },
        };
        branches.push(WatchBranch {
            number: i + 1,
            title: child.title.clone(),
            engine: child.harness.label().to_string(),
            fact,
            reason: None,
            target: Some(WatchTarget {
                host: None,
                workspace: Some(child.workspace_id.clone()),
                thread: child.id.clone(),
                interaction: pending
                    .filter(|p| p.kind == PendingInteractionKind::Approval)
                    .map(|p| p.id.clone()),
            }),
            is_live: true,
        });
    }
    branches.sort_by_key(|b| b.number);
}

/// Returns the latest `UserMessage` item ID when and only when the most recent user turn in
/// `items` is a `[workbench thread watch]` wake notice (`WO-024`, GPUI `current_wake` 1:1).
///
/// Historical wake messages preceding a later ordinary user prompt return `None`, ensuring live
/// branches are NEVER appended to stale historical wake cards.
pub fn current_wake_item_id(items: &[TranscriptItem]) -> Option<&str> {
    items
        .iter()
        .rev()
        .find_map(|item| match item {
            TranscriptItem::UserMessage { id, content, .. } => {
                Some(is_watch_wake_user_message(content).then_some(id.as_str()))
            }
            _ => None,
        })
        .flatten()
}

/// Resolved click action for a Watch Scheme A branch row (`P1-7`, GPUI 1:1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchTargetAction {
    InspectApproval {
        host: Option<String>,
        workspace: Option<String>,
        thread: String,
        interaction: String,
    },
    OpenLocalThread {
        thread_id: String,
    },
    OpenRemoteThread {
        host_id: String,
        thread_id: String,
        shared_workspace_id: Option<String>,
    },
    Warn(&'static str),
}

/// Resolves whether clicking a watch branch opens the pending-approval inspector, selects a
/// verified local/remote child thread, or warns that the target is missing/revoked (`P1-7`).
pub fn resolve_watch_target_action(
    store: &WorkbenchStore,
    has_core_handle: bool,
    target: &WatchTarget,
    inspect_approval: bool,
) -> WatchTargetAction {
    if inspect_approval {
        let Some(interaction) = target
            .interaction
            .as_deref()
            .filter(|id| !id.trim().is_empty())
        else {
            return WatchTargetAction::Warn("该请求已失效或正在处理，请核对待处理列表");
        };
        let approval_still_pending = match target.host.as_deref().filter(|h| !h.trim().is_empty()) {
            Some(host_id) => {
                !store
                    .paired_peers
                    .iter()
                    .any(|p| p.host_id == host_id && p.revoked)
                    && store.remote_host_states.get(host_id).is_some_and(|st| {
                        st.pending_interactions.iter().any(|p| {
                            p.host_id == host_id
                                && target
                                    .workspace
                                    .as_deref()
                                    .is_none_or(|w| w == p.shared_workspace_id)
                                && p.thread_id == target.thread
                                && p.interaction_id == interaction
                                && p.kind == PendingInteractionKind::Approval
                        })
                    })
            }
            None => store.threads.iter().any(|t| {
                t.id == target.thread
                    && target
                        .workspace
                        .as_deref()
                        .is_none_or(|w| w == t.workspace_id)
                    && t.pending_interactions
                        .iter()
                        .any(|p| p.id == interaction && p.kind == PendingInteractionKind::Approval)
            }),
        };
        return if approval_still_pending {
            WatchTargetAction::InspectApproval {
                host: target.host.clone(),
                workspace: target.workspace.clone(),
                thread: target.thread.clone(),
                interaction: interaction.to_string(),
            }
        } else {
            WatchTargetAction::Warn("该请求已失效或正在处理，请核对待处理列表")
        };
    }

    if let Some(host_id) = target.host.as_deref().filter(|h| !h.trim().is_empty()) {
        if target.thread.trim().is_empty()
            || store
                .paired_peers
                .iter()
                .any(|p| p.host_id == host_id && p.revoked)
        {
            return WatchTargetAction::Warn("未找到该远端子会话，可能已被移除或离线");
        }
        if let Some(remote) = store.remote_host_states.get(host_id).and_then(|st| {
            st.threads.iter().find(|t| {
                t.thread_id == target.thread
                    && target
                        .workspace
                        .as_deref()
                        .is_none_or(|w| w == t.shared_workspace_id)
            })
        }) {
            return WatchTargetAction::OpenRemoteThread {
                host_id: host_id.to_string(),
                thread_id: remote.thread_id.clone(),
                shared_workspace_id: target
                    .workspace
                    .clone()
                    .or_else(|| Some(remote.shared_workspace_id.clone())),
            };
        }
        if has_core_handle
            && store
                .paired_peers
                .iter()
                .any(|p| p.host_id == host_id && !p.revoked)
        {
            return WatchTargetAction::OpenRemoteThread {
                host_id: host_id.to_string(),
                thread_id: target.thread.clone(),
                shared_workspace_id: target.workspace.clone(),
            };
        }
        return WatchTargetAction::Warn("未找到该远端子会话，可能已被移除或离线");
    }

    if let Some(thread) = store.threads.iter().find(|t| {
        t.id == target.thread
            && target
                .workspace
                .as_deref()
                .is_none_or(|w| w == t.workspace_id)
    }) {
        WatchTargetAction::OpenLocalThread {
            thread_id: thread.id.clone(),
        }
    } else {
        WatchTargetAction::Warn("未找到该子会话，可能已被归档或移除")
    }
}

/// Dispatches a Watch Scheme A branch click using [`resolve_watch_target_action`], routing pending
/// approvals to the right-panel Pending inspector and showing a warning Toast for missing/revoked
/// targets instead of blindly emitting `SelectThread` (`P1-7`).
pub fn dispatch_watch_branch_click(cx: &FeatureCtx, branch: &WatchBranch) -> WatchTargetAction {
    let Some(target) = branch.target.as_ref() else {
        let msg = "未找到该子会话目标";
        show_watch_warning_toast(cx, msg);
        return WatchTargetAction::Warn(msg);
    };
    let inspect_approval = branch.fact == BranchFact::Pending;
    let action = {
        let model = cx.store.model.borrow();
        resolve_watch_target_action(&model, cx.store.core.is_some(), target, inspect_approval)
    };
    match &action {
        WatchTargetAction::InspectApproval {
            host,
            workspace,
            thread,
            interaction,
        } => {
            // §2.3 / P1-06: never mutate `store.model` directly from a view callback (preserve
            // single-writer reducer boundary); open Pending and dispatch the frozen 4-tuple
            // `InspectApprovalPayload` to `ACTION_DOMAIN_WORKSPACE / ACTION_INSPECT_APPROVAL`.
            let payload = InspectApprovalPayload {
                host_id: host.clone(),
                shared_workspace_id: workspace.clone(),
                thread_id: thread.clone(),
                interaction_id: interaction.clone(),
            };
            cx.dispatch(UiIntent::OpenRightRoute(RightPanelRoute::Review(
                ReviewSubTab::Pending,
            )));
            cx.dispatch(UiIntent::Custom {
                domain: ACTION_DOMAIN_WORKSPACE,
                action: ACTION_INSPECT_APPROVAL.to_owned(),
                payload: payload.encode(),
            });
        }
        WatchTargetAction::OpenLocalThread { thread_id } => {
            cx.dispatch(UiIntent::SelectThread {
                host_id: None,
                shared_workspace_id: None,
                thread_id: thread_id.clone(),
                target_seq: None,
            });
        }
        WatchTargetAction::OpenRemoteThread {
            host_id,
            thread_id,
            shared_workspace_id,
        } => {
            cx.dispatch(UiIntent::SelectThread {
                host_id: Some(host_id.clone()),
                shared_workspace_id: shared_workspace_id.clone(),
                thread_id: thread_id.clone(),
                target_seq: None,
            });
        }
        WatchTargetAction::Warn(msg) => {
            show_watch_warning_toast(cx, msg);
            // N04: when clicking an already-expired/resolved Watch approval `Y`, still notify
            // `211` via `ACTION_DOMAIN_WORKSPACE / ACTION_INSPECT_APPROVAL` with `Y`'s 4-tuple so
            // any previously selected valid approval `X` in the Pending pane is cleared instead of
            // staying stale on screen!
            if inspect_approval {
                let payload = InspectApprovalPayload {
                    host_id: target.host.clone(),
                    shared_workspace_id: target.workspace.clone(),
                    thread_id: target.thread.clone(),
                    interaction_id: target.interaction.clone().unwrap_or_default(),
                };
                cx.dispatch(UiIntent::Custom {
                    domain: ACTION_DOMAIN_WORKSPACE,
                    action: ACTION_INSPECT_APPROVAL.to_owned(),
                    payload: payload.encode(),
                });
            }
        }
    }
    action
}

fn show_watch_warning_toast(cx: &FeatureCtx, msg: &str) {
    let id = cx
        .store
        .toast
        .borrow_mut()
        .show(ToastTone::Warning, msg.to_owned());
    cx.store.signals.toast_action.set(None);
    cx.store.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
    let mut dirty = DirtyFlags::default();
    dirty.toast = true;
    cx.store.commit_dirty(&dirty);
}

/// Renders a `[workbench child stall check]` rail in NSH (`>= 15px` UI text).
pub fn render_child_stall_check(
    cx: &FeatureCtx,
    theme: &NshTheme,
    item_id: &str,
    raw: &str,
) -> AnyElement {
    let entries = parse_child_stall_check(raw);
    let ui_font = px(theme.typo.ui_sm_size.max(15.0));
    let mut rail = view()
        .test_id(&format!("watch-stall-check-{item_id}"))
        .w_full()
        .flex()
        .flex_col()
        .gap(px(4.));

    if entries.is_empty() {
        return rail
            .child(
                view().pl(px(32.)).child(
                    text(SharedString::from(raw.to_owned()))
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                ),
            )
            .into_element();
    }

    for (index, entry) in entries.iter().enumerate() {
        let uri = entry.uri.to_owned();
        let click_cx = cx.clone();
        let title = if entry.title.is_empty() {
            uri.clone()
        } else {
            clean_watch_display_title(entry.title)
        };
        let row_test_id = format!("stall-check-{item_id}-{index}");
        let row = view()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .child(
                view()
                    .w(px(32.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(view().size(px(6.)).rounded_full().bg(theme.text_faint)),
            )
            .child(
                text("子会话巡检")
                    .text_size(ui_font)
                    .text_color(theme.text_muted),
            )
            .child(
                view()
                    .test_id(&row_test_id)
                    .min_w(px(0.))
                    .cursor_pointer()
                    .on_press(move || {
                        let _ = dispatch_transcript_link(&click_cx, &uri, false);
                    })
                    .child(
                        text(SharedString::from(title))
                            .text_size(ui_font)
                            .text_color(theme.accent_ink)
                            .underline(),
                    ),
            )
            .when_some(entry.seconds, |row, secs| {
                row.child(
                    text(SharedString::from(format!("已静默 {secs} 秒")))
                        .text_size(ui_font)
                        .text_color(theme.text_faint),
                )
            });
        rail = rail.child(row);
    }

    rail.into_element()
}

/// Renders a WO-024 v2 Scheme A collaboration wake deck with collapsible multi-branch rows,
/// raw protocol toggle, and click-to-jump navigation (`>= 15px` UI text, `>= 13px` raw code).
#[allow(clippy::too_many_arguments)]
pub fn render_watch_wake_notice(
    cx: &FeatureCtx,
    theme: &NshTheme,
    item_id: &str,
    raw: &str,
    timestamp: &str,
    branches: &[WatchBranch],
    entries_collapsed: bool,
    raw_expanded: bool,
    on_toggle_entries: impl Fn() + 'static,
    on_toggle_raw: impl Fn() + 'static,
) -> AnyElement {
    let ui_font = px(theme.typo.ui_sm_size.max(15.0));
    let code_font = px(theme.typo.code_size.max(13.0));
    let severity = rail_severity(branches);
    let line_color = rail_line_color(severity, theme);
    let summary = branches_summary(branches);
    let hover_bg = theme.hover;
    let is_multi = branches.len() > 1;
    let ordered = ordered_branch_indices(branches);

    let header_dot_color = match severity {
        RailSeverity::Error => theme.signal_error,
        RailSeverity::Warning => theme.signal_pending,
        RailSeverity::Neutral => theme.signal_success,
    };

    let mut header = view()
        .test_id(&format!("watch-notice-header-{item_id}"))
        .w_full()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            view()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(
                    view()
                        .w(px(24.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(view().size(px(7.)).rounded_full().bg(header_dot_color)),
                )
                .child(
                    text(SharedString::from(summary.headline))
                        .text_size(ui_font)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text),
                )
                .when_some(summary.attention_suffix, |row, suffix| {
                    row.child(
                        text(SharedString::from(suffix))
                            .text_size(ui_font)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.signal_error_ink),
                    )
                }),
        );

    let mut controls = view().flex().flex_row().items_center().gap(px(8.));

    if is_multi {
        let toggle_label = if entries_collapsed {
            format!("展开 ({})", branches.len())
        } else {
            "收起".to_string()
        };
        controls = controls.child(
            view()
                .test_id(&format!("watch-notice-toggle-entries-{item_id}"))
                .px(px(8.))
                .py(px(2.))
                .rounded(theme.r_control)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_press(on_toggle_entries)
                .child(
                    text(SharedString::from(toggle_label))
                        .select_none()
                        .text_size(ui_font)
                        .text_color(theme.text_muted),
                ),
        );
    }

    let has_raw = !raw.trim().is_empty();
    controls = controls
        .when(has_raw, |row| {
            row.child(
                view()
                    .test_id(&format!("watch-notice-toggle-raw-{item_id}"))
                    .px(px(8.))
                    .py(px(2.))
                    .rounded(theme.r_control)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_press(on_toggle_raw)
                    .child(
                        text(if raw_expanded {
                            "隐藏原文"
                        } else {
                            "原文"
                        })
                        .select_none()
                        .text_size(ui_font)
                        .text_color(theme.text_faint),
                    ),
            )
        })
        .when(!timestamp.trim().is_empty(), |row| {
            row.child(
                text(SharedString::from(timestamp.to_owned()))
                    .select_none()
                    .text_size(ui_font)
                    .text_color(theme.text_faint),
            )
        });

    header = header.child(controls);

    let mut container = view()
        .test_id(&format!("watch-notice-card-{item_id}"))
        .w_full()
        .border_l(px(2.))
        .border_color(line_color)
        .pl(px(12.))
        .py(px(4.))
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(header);

    if !entries_collapsed {
        let mut branch_list = view().w_full().flex().flex_col().gap(px(4.));
        for (pos, &idx) in ordered.iter().enumerate() {
            let branch = &branches[idx];
            let dot_color = if branch.is_live && branch.fact == BranchFact::Waiting {
                theme.signal_running
            } else {
                branch.fact.dot_color(theme)
            };
            let status_ink = branch.fact.ink_color(theme);
            let title = clean_watch_display_title(&branch.title);
            let branch_for_click = branch.clone();
            let click_cx = cx.clone();
            let row_hover = theme.hover;
            let has_target = branch.target.is_some();

            let row = view()
                .test_id(&format!("watch-branch-{item_id}-{pos}"))
                .w_full()
                .px(px(8.))
                .py(px(4.))
                .rounded(theme.r_control)
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .when(has_target, |el| {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(row_hover))
                        .on_press(move || {
                            let _ = dispatch_watch_branch_click(&click_cx, &branch_for_click);
                        })
                })
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .child(view().size(px(6.)).rounded_full().bg(dot_color))
                        .child(
                            text(SharedString::from(title))
                                .text_size(ui_font)
                                .text_color(if branch.target.is_some() {
                                    theme.accent_ink
                                } else {
                                    theme.text
                                }),
                        )
                        .when(!branch.engine.trim().is_empty(), |r| {
                            r.child(
                                text(SharedString::from(branch.engine.clone()))
                                    .text_size(ui_font)
                                    .text_color(theme.text_faint),
                            )
                        }),
                )
                .child(
                    text(branch.fact.label())
                        .text_size(ui_font)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(status_ink),
                );
            branch_list = branch_list.child(row);

            if let Some(reason) = branch
                .reason
                .as_deref()
                .map(str::trim)
                .filter(|r| !r.is_empty())
            {
                branch_list = branch_list.child(
                    view().pl(px(22.)).child(
                        text(SharedString::from(reason.to_owned()))
                            .text_size(ui_font)
                            .text_color(theme.text_muted),
                    ),
                );
            }
        }
        container = container.child(branch_list);
    }

    if raw_expanded && has_raw {
        container = container.child(
            view()
                .test_id(&format!("watch-notice-raw-{item_id}"))
                .w_full()
                .p(px(10.))
                .rounded(theme.r_control)
                .bg(theme.inset)
                .border_1()
                .border_color(theme.line)
                .child(
                    text(SharedString::from(raw.to_owned()))
                        .font_family(theme.fonts.mono_stack.clone())
                        .text_size(code_font)
                        .text_color(theme.text_muted),
                ),
        );
    }

    container.into_element()
}

/// Renders the live tail watch deck when active child branches exist and the current turn is NOT
/// anchored on a watch wake user message (`P1-7`, GPUI `crates/app/src/thread/mod.rs:4787-4789`).
pub fn render_live_watch_deck(
    cx: &FeatureCtx,
    theme: &NshTheme,
    thread_id: &str,
    branches: &[WatchBranch],
    entries_collapsed: bool,
    on_toggle_entries: impl Fn() + 'static,
) -> AnyElement {
    let deck_id = format!("live-watch-{thread_id}");
    render_watch_wake_notice(
        cx,
        theme,
        &deck_id,
        "",
        "",
        branches,
        entries_collapsed,
        false,
        on_toggle_entries,
        || {},
    )
}
