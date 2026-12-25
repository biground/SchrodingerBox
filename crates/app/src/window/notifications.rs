//! Cross-platform desktop native notifications, taskbar/title todo badges,
//! focus-gated throttling/deduplication, and click-to-jump target resolution (`WO-158`).
//!
//! Platform strategy (zero new heavy dependencies):
//! - **Windows**: Lazy hidden message window + `Shell_NotifyIconW(NIF_INFO)` Action Center
//!   Toast/Balloon with `NIN_BALLOONUSERCLICK` click callback back to GPUI, plus
//!   `ITaskbarList3::SetOverlayIcon` 16×16 BGRA count badge, `FlashWindowEx`, and
//!   `ShowWindow(SW_RESTORE)` / `SetForegroundWindow` on click.
//! - **macOS**: Non-blocking `osascript` `display notification` via `on run argv` (immune to
//!   script injection, reaped on background thread) + window title `(N)` prefix badge.
//! - **Linux**: Non-blocking `notify-send` (`--action=default --wait` click callback when
//!   supported by libnotify, fallback to plain `notify-send` and `gdbus` Freedesktop DBus)
//!   with bounded waiter concurrency + window title `(N)` prefix badge.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::time::{Duration, Instant};

use workbench_core::model::{PendingInteractionKind, ThreadRunState, WorkbenchStore};

use super::APP_DISPLAY_NAME;

/// Bounded click-callback channel capacity from native OS notification handlers back to GPUI.
pub const NOTIFICATION_CLICK_CHANNEL_CAPACITY: usize = 16;

/// Deduplication window suppressing repeated notifications for the same logical event key.
pub const NOTIFICATION_DEDUP_WINDOW: Duration = Duration::from_secs(300);

/// Minimum global cooldown between consecutive OS notification banners to prevent storms.
pub const NOTIFICATION_MIN_INTERVAL: Duration = Duration::from_secs(2);

/// Sliding window for burst rate-limiting.
pub const NOTIFICATION_BURST_WINDOW: Duration = Duration::from_secs(15);

/// Maximum notifications allowed within [`NOTIFICATION_BURST_WINDOW`].
pub const NOTIFICATION_MAX_PER_BURST: usize = 3;

/// Hard bound on tracked deduplication keys (prevents unbounded growth in long-running sessions).
pub const NOTIFICATION_SEEN_CAPACITY: usize = 256;

/// Maximum title character count for OS notification banners.
pub const NOTIFICATION_TITLE_MAX_CHARS: usize = 60;

/// Maximum body character count for OS notification banners.
pub const NOTIFICATION_BODY_MAX_CHARS: usize = 180;

/// Semantic category for an unfocused desktop notification (`WO-158`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NotificationCategory {
    PendingApproval,
    PendingQuestion,
    NeedsAttention,
    TaskFailed,
}

impl NotificationCategory {
    pub const fn title_prefix(self) -> &'static str {
        match self {
            Self::PendingApproval => "待审批",
            Self::PendingQuestion => "待回答",
            Self::NeedsAttention => "需要关注",
            Self::TaskFailed => "任务异常",
        }
    }

    #[cfg(any(all(unix, not(target_os = "macos")), test))]
    pub const fn linux_urgency(self) -> &'static str {
        match self {
            Self::PendingApproval | Self::TaskFailed => "critical",
            Self::PendingQuestion | Self::NeedsAttention => "normal",
        }
    }
}

/// Canonical jump destination attached to a native notification or topbar todo entry (`WO-158`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum NotificationJumpTarget {
    Local {
        workspace_id: Option<String>,
        thread_id: String,
        interaction_id: Option<String>,
    },
    Remote {
        host_id: String,
        shared_workspace_id: Option<String>,
        thread_id: String,
        interaction_id: Option<String>,
    },
}

impl NotificationJumpTarget {
    pub fn local(
        workspace_id: Option<String>,
        thread_id: impl Into<String>,
        interaction_id: Option<String>,
    ) -> Self {
        Self::Local {
            workspace_id: clean_opt(workspace_id),
            thread_id: thread_id.into().trim().to_string(),
            interaction_id: clean_opt(interaction_id),
        }
    }

    pub fn remote(
        host_id: impl Into<String>,
        shared_workspace_id: Option<String>,
        thread_id: impl Into<String>,
        interaction_id: Option<String>,
    ) -> Self {
        Self::Remote {
            host_id: host_id.into().trim().to_string(),
            shared_workspace_id: clean_opt(shared_workspace_id),
            thread_id: thread_id.into().trim().to_string(),
            interaction_id: clean_opt(interaction_id),
        }
    }

    /// Serializes the jump target to a stable, percent-encoded internal URI (`p4d-notify://...`).
    pub fn to_action_uri(&self) -> String {
        let mut uri = match self {
            Self::Local { thread_id, .. } => {
                format!("p4d-notify://local/{}", percent_encode(thread_id))
            }
            Self::Remote {
                host_id, thread_id, ..
            } => format!(
                "p4d-notify://remote/{}/{}",
                percent_encode(host_id),
                percent_encode(thread_id)
            ),
        };
        let (ws, iid) = match self {
            Self::Local {
                workspace_id,
                interaction_id,
                ..
            } => (workspace_id.as_deref(), interaction_id.as_deref()),
            Self::Remote {
                shared_workspace_id,
                interaction_id,
                ..
            } => (shared_workspace_id.as_deref(), interaction_id.as_deref()),
        };
        let mut sep = '?';
        if let Some(ws) = ws.map(str::trim).filter(|s| !s.is_empty()) {
            uri.push(sep);
            uri.push_str("ws=");
            uri.push_str(&percent_encode(ws));
            sep = '&';
        }
        if let Some(iid) = iid.map(str::trim).filter(|s| !s.is_empty()) {
            uri.push(sep);
            uri.push_str("interaction=");
            uri.push_str(&percent_encode(iid));
        }
        uri
    }

    /// Parses a `p4d-notify://...` (or legacy `sb-notify://...`) URI produced by [`Self::to_action_uri`].
    pub fn from_action_uri(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let rest = trimmed
            .strip_prefix("p4d-notify://")
            .or_else(|| trimmed.strip_prefix("sb-notify://"))?;
        let (path_part, query_part) = match rest.split_once('?') {
            Some((p, q)) => (p, Some(q)),
            None => (rest, None),
        };
        let mut ws: Option<String> = None;
        let mut iid: Option<String> = None;
        if let Some(query) = query_part {
            for pair in query.split('&') {
                let Some((k, v)) = pair.split_once('=') else {
                    continue;
                };
                let decoded = percent_decode(v)?;
                let trimmed = decoded.trim().to_string();
                if trimmed.is_empty() {
                    continue;
                }
                match k {
                    "ws" => ws = Some(trimmed),
                    "interaction" => iid = Some(trimmed),
                    _ => {}
                }
            }
        }
        let segments: Vec<&str> = path_part.split('/').collect();
        match segments.as_slice() {
            ["local", raw_tid] => {
                let tid = percent_decode(raw_tid)?;
                let tid = tid.trim().to_string();
                if tid.is_empty() {
                    return None;
                }
                Some(Self::Local {
                    workspace_id: ws,
                    thread_id: tid,
                    interaction_id: iid,
                })
            }
            ["remote", raw_host, raw_tid] => {
                let host = percent_decode(raw_host)?;
                let tid = percent_decode(raw_tid)?;
                let host = host.trim().to_string();
                let tid = tid.trim().to_string();
                if host.is_empty() || tid.is_empty() {
                    return None;
                }
                Some(Self::Remote {
                    host_id: host,
                    shared_workspace_id: ws,
                    thread_id: tid,
                    interaction_id: iid,
                })
            }
            _ => None,
        }
    }
}

fn clean_opt(value: Option<String>) -> Option<String> {
    value
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_nibble(bytes[i + 1])?;
            let lo = hex_nibble(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Collapses whitespace/control chars and safely truncates to `max_chars` Unicode scalars.
pub fn compact_notification_text(raw: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let cleaned: String = raw
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let mut chars = cleaned
        .split_whitespace()
        .flat_map(|word| std::iter::once(' ').chain(word.chars()))
        .skip(1);
    let mut short: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        short.push('…');
    }
    short
}

/// Aggregated pending todo count across local threads and non-revoked paired remote hosts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TodoAttentionSummary {
    pub pending_approvals: usize,
    pub pending_questions: usize,
    pub needs_attention_only_threads: usize,
}

impl TodoAttentionSummary {
    /// Total pending todo items driving the window title badge, taskbar overlay, and topbar signal.
    pub const fn total_pending(&self) -> usize {
        self.pending_approvals + self.pending_questions + self.needs_attention_only_threads
    }

    #[cfg(test)]
    pub const fn interaction_count(&self) -> usize {
        self.pending_approvals + self.pending_questions
    }
}

/// Computes the authoritative todo attention summary across local and non-revoked remote hosts.
pub fn compute_todo_attention_summary(store: &WorkbenchStore) -> TodoAttentionSummary {
    let mut summary = TodoAttentionSummary::default();

    for thread in &store.threads {
        if thread.pending_interactions.is_empty() {
            if thread.state == ThreadRunState::NeedsAttention {
                summary.needs_attention_only_threads += 1;
            }
        } else {
            for pending in &thread.pending_interactions {
                match pending.kind {
                    PendingInteractionKind::Approval => summary.pending_approvals += 1,
                    PendingInteractionKind::Question => summary.pending_questions += 1,
                }
            }
        }
    }

    for (host_id, host_state) in &store.remote_host_states {
        let is_revoked = store
            .paired_peers
            .iter()
            .find(|p| p.host_id == *host_id)
            .is_some_and(|p| p.revoked);
        if is_revoked {
            continue;
        }
        let mut represented_threads: BTreeSet<&str> = BTreeSet::new();
        for item in &host_state.pending_interactions {
            if item.host_id != *host_id {
                continue;
            }
            represented_threads.insert(item.thread_id.as_str());
            match item.kind {
                PendingInteractionKind::Approval => summary.pending_approvals += 1,
                PendingInteractionKind::Question => summary.pending_questions += 1,
            }
        }
        for remote_thread in &host_state.threads {
            if remote_thread.state == ThreadRunState::NeedsAttention
                && remote_thread.pending_interaction_count == 0
                && !represented_threads.contains(remote_thread.thread_id.as_str())
            {
                summary.needs_attention_only_threads += 1;
            }
        }
    }

    summary
}

/// Formats the main window title with an optional `(N)` / `(99+)` prefix when `todo_count > 0`,
/// clearing back to `base_title` when `todo_count == 0`.
pub fn format_window_title_with_badge(base_title: &str, todo_count: usize) -> String {
    let trimmed = base_title.trim();
    let base = if trimmed.is_empty() {
        APP_DISPLAY_NAME
    } else {
        trimmed
    };
    match format_taskbar_badge_label(todo_count) {
        Some(badge) => format!("({badge}) {base}"),
        None => base.to_string(),
    }
}

/// Formats the default main window title (`哆啦A梦的四次元口袋`) with pending count prefix.
pub fn format_main_window_title_with_badge(todo_count: usize) -> String {
    format_window_title_with_badge(APP_DISPLAY_NAME, todo_count)
}

/// Formats the compact badge text (`1`..`99`, `99+`, or `None` when zero).
pub fn format_taskbar_badge_label(todo_count: usize) -> Option<String> {
    if todo_count == 0 {
        None
    } else if todo_count > 99 {
        Some("99+".to_string())
    } else {
        Some(todo_count.to_string())
    }
}

/// Concrete navigation plan resolved against the live [`WorkbenchStore`] when jumping to a
/// notification or topbar pending target (`WO-158`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedTodoJump {
    Local {
        thread_id: String,
        interaction_id: Option<String>,
        open_inspector_approval: bool,
    },
    Remote {
        host_id: String,
        shared_workspace_id: Option<String>,
        thread_id: String,
        interaction_id: Option<String>,
        open_inspector_approval: bool,
    },
    Unavailable {
        fallback_open_pending: bool,
        message: String,
    },
}

/// Selects the highest-priority pending todo across local and non-revoked remote hosts:
/// 1. Blocking Approvals (newest `updated_at_ms` first)
/// 2. Blocking Questions (newest `updated_at_ms` first)
/// 3. `NeedsAttention` threads without an explicit interaction card yet (newest first)
pub fn resolve_primary_todo_target(store: &WorkbenchStore) -> Option<NotificationJumpTarget> {
    #[derive(Clone)]
    struct Candidate {
        priority_rank: u8,
        updated_at_ms: i64,
        is_remote: bool,
        tie_key: String,
        target: NotificationJumpTarget,
    }

    let mut candidates: Vec<Candidate> = Vec::new();

    for thread in &store.threads {
        if thread.pending_interactions.is_empty() {
            if thread.state == ThreadRunState::NeedsAttention {
                candidates.push(Candidate {
                    priority_rank: 2,
                    updated_at_ms: thread.updated_at_ms,
                    is_remote: false,
                    tie_key: thread.id.clone(),
                    target: NotificationJumpTarget::local(
                        Some(thread.workspace_id.clone()),
                        thread.id.clone(),
                        None,
                    ),
                });
            }
        } else {
            for pending in &thread.pending_interactions {
                let rank = match pending.kind {
                    PendingInteractionKind::Approval => 0,
                    PendingInteractionKind::Question => 1,
                };
                candidates.push(Candidate {
                    priority_rank: rank,
                    updated_at_ms: thread.updated_at_ms,
                    is_remote: false,
                    tie_key: format!("{}:{}", thread.id, pending.id),
                    target: NotificationJumpTarget::local(
                        Some(thread.workspace_id.clone()),
                        thread.id.clone(),
                        Some(pending.id.clone()),
                    ),
                });
            }
        }
    }

    for (host_id, host_state) in &store.remote_host_states {
        let is_revoked = store
            .paired_peers
            .iter()
            .find(|p| p.host_id == *host_id)
            .is_some_and(|p| p.revoked);
        if is_revoked {
            continue;
        }
        let mut represented_threads: BTreeSet<&str> = BTreeSet::new();
        for item in &host_state.pending_interactions {
            if item.host_id != *host_id {
                continue;
            }
            represented_threads.insert(item.thread_id.as_str());
            let rank = match item.kind {
                PendingInteractionKind::Approval => 0,
                PendingInteractionKind::Question => 1,
            };
            candidates.push(Candidate {
                priority_rank: rank,
                updated_at_ms: item.updated_at_ms,
                is_remote: true,
                tie_key: format!("{}:{}:{}", item.host_id, item.thread_id, item.interaction_id),
                target: NotificationJumpTarget::remote(
                    item.host_id.clone(),
                    Some(item.shared_workspace_id.clone()),
                    item.thread_id.clone(),
                    Some(item.interaction_id.clone()),
                ),
            });
        }
        for remote_thread in &host_state.threads {
            if remote_thread.state == ThreadRunState::NeedsAttention
                && remote_thread.pending_interaction_count == 0
                && !represented_threads.contains(remote_thread.thread_id.as_str())
            {
                candidates.push(Candidate {
                    priority_rank: 2,
                    updated_at_ms: remote_thread.updated_at_ms,
                    is_remote: true,
                    tie_key: format!("{}:{}", host_id, remote_thread.thread_id),
                    target: NotificationJumpTarget::remote(
                        host_id.clone(),
                        Some(remote_thread.shared_workspace_id.clone()),
                        remote_thread.thread_id.clone(),
                        None,
                    ),
                });
            }
        }
    }

    candidates.sort_by(|a, b| {
        a.priority_rank
            .cmp(&b.priority_rank)
            .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
            .then_with(|| a.is_remote.cmp(&b.is_remote))
            .then_with(|| a.tie_key.cmp(&b.tie_key))
    });
    candidates.into_iter().next().map(|c| c.target)
}

/// Validates and enriches a [`NotificationJumpTarget`] against the current [`WorkbenchStore`].
pub fn resolve_jump_plan(
    store: &WorkbenchStore,
    target: &NotificationJumpTarget,
) -> ResolvedTodoJump {
    let has_other_pending = compute_todo_attention_summary(store).total_pending() > 0;
    match target {
        NotificationJumpTarget::Local {
            thread_id,
            interaction_id,
            ..
        } => {
            let trimmed_tid = thread_id.trim();
            if trimmed_tid.is_empty() {
                return ResolvedTodoJump::Unavailable {
                    fallback_open_pending: has_other_pending,
                    message: "通知目标会话无效".to_string(),
                };
            }
            let Some(thread) = store.threads.iter().find(|t| t.id == trimmed_tid) else {
                return ResolvedTodoJump::Unavailable {
                    fallback_open_pending: has_other_pending,
                    message: "目标会话已归档或不存在".to_string(),
                };
            };
            let requested_iid = interaction_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let resolved_iid = requested_iid
                .map(str::to_string)
                .or_else(|| thread.pending_interactions.first().map(|p| p.id.clone()));
            let open_inspector_approval = resolved_iid.as_deref().is_some_and(|iid| {
                thread
                    .pending_interactions
                    .iter()
                    .any(|p| p.id == iid && p.kind == PendingInteractionKind::Approval)
            });
            ResolvedTodoJump::Local {
                thread_id: thread.id.clone(),
                interaction_id: resolved_iid,
                open_inspector_approval,
            }
        }
        NotificationJumpTarget::Remote {
            host_id,
            shared_workspace_id,
            thread_id,
            interaction_id,
        } => {
            let trimmed_host = host_id.trim();
            let trimmed_tid = thread_id.trim();
            if trimmed_host.is_empty() || trimmed_tid.is_empty() {
                return ResolvedTodoJump::Unavailable {
                    fallback_open_pending: has_other_pending,
                    message: "远端通知目标无效".to_string(),
                };
            }
            if let Some(peer) = store
                .paired_peers
                .iter()
                .find(|p| p.host_id == trimmed_host)
            {
                if peer.revoked {
                    return ResolvedTodoJump::Unavailable {
                        fallback_open_pending: has_other_pending,
                        message: format!("远程主机「{}」已吊销信任", peer.display_name),
                    };
                }
            } else if !store.remote_host_states.contains_key(trimmed_host) {
                return ResolvedTodoJump::Unavailable {
                    fallback_open_pending: has_other_pending,
                    message: format!("远程主机 {trimmed_host} 已移除配对"),
                };
            }

            let host_state = store.remote_host_states.get(trimmed_host);
            let requested_iid = interaction_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let matched_pending = host_state.and_then(|st| {
                if let Some(iid) = requested_iid {
                    st.pending_interactions
                        .iter()
                        .find(|p| p.thread_id == trimmed_tid && p.interaction_id == iid)
                } else {
                    st.pending_interactions
                        .iter()
                        .find(|p| p.thread_id == trimmed_tid)
                }
            });
            let resolved_sw = shared_workspace_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| matched_pending.map(|p| p.shared_workspace_id.clone()))
                .or_else(|| {
                    host_state.and_then(|st| {
                        st.threads
                            .iter()
                            .find(|t| t.thread_id == trimmed_tid)
                            .map(|t| t.shared_workspace_id.clone())
                    })
                })
                .or_else(|| {
                    store
                        .active_remote_thread
                        .as_ref()
                        .filter(|r| r.host_id == trimmed_host && r.summary.thread_id == trimmed_tid)
                        .map(|r| r.shared_workspace_id.clone())
                });
            let resolved_iid = requested_iid
                .map(str::to_string)
                .or_else(|| matched_pending.map(|p| p.interaction_id.clone()));
            let open_inspector_approval =
                matched_pending.is_some_and(|p| p.kind == PendingInteractionKind::Approval);

            ResolvedTodoJump::Remote {
                host_id: trimmed_host.to_string(),
                shared_workspace_id: resolved_sw,
                thread_id: trimmed_tid.to_string(),
                interaction_id: resolved_iid,
                open_inspector_approval,
            }
        }
    }
}

/// Candidate event offered to [`NotificationGate`] before invoking any OS notification API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationCandidate {
    pub dedup_key: String,
    pub category: NotificationCategory,
    pub title: String,
    pub body: String,
    pub target: NotificationJumpTarget,
}

/// Sanitized, approved notification payload ready for platform dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeNotificationPayload {
    #[cfg(test)]
    pub id: u64,
    pub category: NotificationCategory,
    pub title: String,
    pub body: String,
    pub action_uri: String,
}

/// Reason why [`NotificationGate`] suppressed a notification candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub enum NotificationSuppressReason {
    DisabledByPreference,
    WindowFocused,
    DuplicateEvent,
    CooldownThrottled,
    BurstRateLimited,
}

/// Output of [`NotificationGate::evaluate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotificationGateDecision {
    Dispatch(NativeNotificationPayload),
    Suppressed(NotificationSuppressReason),
}

/// Pure, deterministic focus-gating, deduplication, and storm-throttling state machine (`WO-158`).
#[derive(Debug, Clone)]
pub struct NotificationGate {
    seen_dedup: BTreeMap<String, Instant>,
    recent_dispatches: VecDeque<Instant>,
    last_dispatched_at: Option<Instant>,
    #[cfg(test)]
    next_id: u64,
    dedup_window: Duration,
    min_interval: Duration,
    burst_window: Duration,
    max_per_burst: usize,
    seen_capacity: usize,
}

impl Default for NotificationGate {
    fn default() -> Self {
        Self::new()
    }
}

impl NotificationGate {
    pub fn new() -> Self {
        Self {
            seen_dedup: BTreeMap::new(),
            recent_dispatches: VecDeque::with_capacity(NOTIFICATION_MAX_PER_BURST + 1),
            last_dispatched_at: None,
            #[cfg(test)]
            next_id: 1,
            dedup_window: NOTIFICATION_DEDUP_WINDOW,
            min_interval: NOTIFICATION_MIN_INTERVAL,
            burst_window: NOTIFICATION_BURST_WINDOW,
            max_per_burst: NOTIFICATION_MAX_PER_BURST,
            seen_capacity: NOTIFICATION_SEEN_CAPACITY,
        }
    }

    #[cfg(test)]
    pub fn with_limits(
        dedup_window: Duration,
        min_interval: Duration,
        burst_window: Duration,
        max_per_burst: usize,
        seen_capacity: usize,
    ) -> Self {
        Self {
            seen_dedup: BTreeMap::new(),
            recent_dispatches: VecDeque::with_capacity(max_per_burst + 1),
            last_dispatched_at: None,
            next_id: 1,
            dedup_window,
            min_interval,
            burst_window,
            max_per_burst: max_per_burst.max(1),
            seen_capacity: seen_capacity.max(1),
        }
    }

    #[cfg(test)]
    pub fn seen_len(&self) -> usize {
        self.seen_dedup.len()
    }

    /// Marks an already-present pending item as known (e.g. during initial hydration) so it
    /// never triggers a stale notification burst right after startup.
    pub fn seed_known_key(&mut self, dedup_key: impl Into<String>, now: Instant) {
        let key = dedup_key.into();
        let trimmed = key.trim();
        if trimmed.is_empty() {
            return;
        }
        self.prune_expired(now);
        self.record_seen_key(trimmed.to_string(), now);
    }

    /// Clears a deduplication key once its interaction is resolved or thread restarts.
    pub fn forget_key(&mut self, dedup_key: &str) {
        self.seen_dedup.remove(dedup_key.trim());
    }

    /// Evaluates preference enablement, window focus gating, deduplication, cooldown, and burst
    /// throttling for one [`NotificationCandidate`].
    pub fn evaluate(
        &mut self,
        candidate: NotificationCandidate,
        enabled: bool,
        window_focused: bool,
        now: Instant,
    ) -> NotificationGateDecision {
        self.prune_expired(now);

        let key = candidate.dedup_key.trim().to_string();
        if !enabled {
            if !key.is_empty() {
                self.record_seen_key(key, now);
            }
            return NotificationGateDecision::Suppressed(
                NotificationSuppressReason::DisabledByPreference,
            );
        }

        if window_focused {
            // Mark the event as already observed while the user was actively looking at the app
            // so a duplicate state refresh after blurring does not raise a stale alert.
            if !key.is_empty() {
                self.record_seen_key(key, now);
            }
            return NotificationGateDecision::Suppressed(NotificationSuppressReason::WindowFocused);
        }

        if !key.is_empty() && self.seen_dedup.contains_key(&key) {
            return NotificationGateDecision::Suppressed(NotificationSuppressReason::DuplicateEvent);
        }

        if let Some(last) = self.last_dispatched_at
            && now.saturating_duration_since(last) < self.min_interval
        {
            if !key.is_empty() {
                self.record_seen_key(key, now);
            }
            return NotificationGateDecision::Suppressed(
                NotificationSuppressReason::CooldownThrottled,
            );
        }

        if self.recent_dispatches.len() >= self.max_per_burst {
            if !key.is_empty() {
                self.record_seen_key(key, now);
            }
            return NotificationGateDecision::Suppressed(
                NotificationSuppressReason::BurstRateLimited,
            );
        }

        if !key.is_empty() {
            self.record_seen_key(key, now);
        }
        self.last_dispatched_at = Some(now);
        self.recent_dispatches.push_back(now);

        #[cfg(test)]
        let id = {
            let next = self.next_id;
            self.next_id = self.next_id.saturating_add(1);
            next
        };

        let title = compact_notification_text(&candidate.title, NOTIFICATION_TITLE_MAX_CHARS);
        let body = compact_notification_text(&candidate.body, NOTIFICATION_BODY_MAX_CHARS);
        let action_uri = candidate.target.to_action_uri();

        NotificationGateDecision::Dispatch(NativeNotificationPayload {
            #[cfg(test)]
            id,
            category: candidate.category,
            title: if title.is_empty() {
                format!("{} · {APP_DISPLAY_NAME}", candidate.category.title_prefix())
            } else {
                title
            },
            body: if body.is_empty() {
                "点击查看并处理当前待办".to_string()
            } else {
                body
            },
            action_uri,
        })
    }

    fn prune_expired(&mut self, now: Instant) {
        let dedup_window = self.dedup_window;
        self.seen_dedup
            .retain(|_, ts| now.saturating_duration_since(*ts) < dedup_window);
        let burst_window = self.burst_window;
        while let Some(&front) = self.recent_dispatches.front() {
            if now.saturating_duration_since(front) >= burst_window {
                self.recent_dispatches.pop_front();
            } else {
                break;
            }
        }
    }

    fn record_seen_key(&mut self, key: String, now: Instant) {
        if !self.seen_dedup.contains_key(&key)
            && self.seen_dedup.len() >= self.seen_capacity
            && let Some(oldest_key) = self
                .seen_dedup
                .iter()
                .min_by_key(|(_, ts)| **ts)
                .map(|(k, _)| k.clone())
        {
            self.seen_dedup.remove(&oldest_key);
        }
        self.seen_dedup.insert(key, now);
    }
}

/// Builds safe argv arguments for macOS `osascript` `display notification` (zero interpolation).
#[cfg(any(target_os = "macos", test))]
pub fn macos_notification_osascript_args(
    title: &str,
    subtitle: &str,
    body: &str,
    with_sound: bool,
) -> Vec<std::ffi::OsString> {
    let script_line = if with_sound {
        "display notification (item 1 of argv) with title (item 2 of argv) subtitle (item 3 of argv) sound name \"default\""
    } else {
        "display notification (item 1 of argv) with title (item 2 of argv) subtitle (item 3 of argv)"
    };
    vec![
        "-e".into(),
        "on run argv".into(),
        "-e".into(),
        script_line.into(),
        "-e".into(),
        "end run".into(),
        "--".into(),
        body.into(),
        title.into(),
        subtitle.into(),
    ]
}

/// Builds safe argv arguments for Linux `notify-send`.
#[cfg(any(all(unix, not(target_os = "macos")), test))]
pub fn linux_notify_send_args(
    title: &str,
    body: &str,
    urgency: &str,
    with_click_action: bool,
) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = vec![
        format!("--app-name={APP_DISPLAY_NAME}").into(),
        format!("--urgency={urgency}").into(),
        "--expire-time=12000".into(),
    ];
    if with_click_action {
        args.push("--action=default=查看待办".into());
        args.push("--wait".into());
    }
    args.push("--".into());
    args.push(title.into());
    args.push(body.into());
    args
}

/// Builds safe argv arguments for Linux Freedesktop DBus `gdbus` fallback when `notify-send` is absent.
#[cfg(any(all(unix, not(target_os = "macos")), test))]
pub fn linux_gdbus_notify_args(title: &str, body: &str) -> Vec<std::ffi::OsString> {
    vec![
        "call".into(),
        "--session".into(),
        "--dest".into(),
        "org.freedesktop.Notifications".into(),
        "--object-path".into(),
        "/org/freedesktop/Notifications".into(),
        "--method".into(),
        "org.freedesktop.Notifications.Notify".into(),
        APP_DISPLAY_NAME.into(),
        "0".into(),
        String::new().into(),
        title.into(),
        body.into(),
        "[]".into(),
        "{}".into(),
        "8000".into(),
    ]
}

/// Renders a crisp 16×16 32-bit top-down premultiplied BGRA circular badge bitmap for Windows
/// `ITaskbarList3::SetOverlayIcon` (`1`..`99`, or `9+` when `>= 100`).
#[cfg(any(windows, test))]
pub fn render_taskbar_badge_bgra(todo_count: usize) -> [u8; 16 * 16 * 4] {
    const SIZE: usize = 16;
    let mut pixels = [0u8; SIZE * SIZE * 4];
    if todo_count == 0 {
        return pixels;
    }

    // 1. Draw anti-aliased high-contrast crimson-amber circle with subtle dark rim.
    let cx = 7.5_f32;
    let cy = 7.5_f32;
    let outer_r = 7.4_f32;
    let rim_r = 6.3_f32;
    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = x as f32 - cx;
            let dy = y as f32 - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist <= outer_r + 0.5 {
                let coverage = (outer_r + 0.5 - dist).clamp(0.0, 1.0);
                let (r, g, b) = if dist > rim_r {
                    (168u8, 42u8, 32u8)
                } else {
                    (224u8, 72u8, 50u8)
                };
                let a = (coverage * 255.0).round() as u8;
                let alpha_f = f32::from(a) / 255.0;
                let idx = (y * SIZE + x) * 4;
                pixels[idx] = (f32::from(b) * alpha_f).round() as u8;
                pixels[idx + 1] = (f32::from(g) * alpha_f).round() as u8;
                pixels[idx + 2] = (f32::from(r) * alpha_f).round() as u8;
                pixels[idx + 3] = a;
            }
        }
    }

    // 2. Plot crisp white pixel glyph(s) centered inside the badge.
    let set_white = |buf: &mut [u8; SIZE * SIZE * 4], x: usize, y: usize| {
        if x < SIZE && y < SIZE {
            let idx = (y * SIZE + x) * 4;
            buf[idx] = 255;
            buf[idx + 1] = 255;
            buf[idx + 2] = 255;
            buf[idx + 3] = 255;
        }
    };

    if todo_count <= 9 {
        let glyph = DIGIT_5X7[todo_count];
        for (row_ix, &row_bits) in glyph.iter().enumerate() {
            for col_ix in 0..5 {
                if (row_bits & (1 << (4 - col_ix))) != 0 {
                    set_white(&mut pixels, 5 + col_ix, 4 + row_ix);
                }
            }
        }
    } else if todo_count <= 99 {
        let tens = todo_count / 10;
        let ones = todo_count % 10;
        draw_glyph_3x5(&mut pixels, DIGIT_3X5[tens], 4, 5, set_white);
        draw_glyph_3x5(&mut pixels, DIGIT_3X5[ones], 8, 5, set_white);
    } else {
        draw_glyph_3x5(&mut pixels, DIGIT_3X5[9], 4, 5, set_white);
        draw_glyph_3x5(&mut pixels, PLUS_3X5, 8, 5, set_white);
    }

    pixels
}

#[cfg(any(windows, test))]
fn draw_glyph_3x5(
    buf: &mut [u8; 16 * 16 * 4],
    glyph: [u8; 5],
    x0: usize,
    y0: usize,
    plot: impl Fn(&mut [u8; 16 * 16 * 4], usize, usize),
) {
    for (row_ix, &row_bits) in glyph.iter().enumerate() {
        for col_ix in 0..3 {
            if (row_bits & (1 << (2 - col_ix))) != 0 {
                plot(buf, x0 + col_ix, y0 + row_ix);
            }
        }
    }
}

#[cfg(any(windows, test))]
const DIGIT_5X7: [[u8; 7]; 10] = [
    [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110], // 0
    [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110], // 1
    [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111], // 2
    [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110], // 3
    [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010], // 4
    [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110], // 5
    [0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110], // 6
    [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000], // 7
    [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110], // 8
    [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110], // 9
];

#[cfg(any(windows, test))]
const DIGIT_3X5: [[u8; 5]; 10] = [
    [0b111, 0b101, 0b101, 0b101, 0b111], // 0
    [0b010, 0b110, 0b010, 0b010, 0b111], // 1
    [0b111, 0b001, 0b111, 0b100, 0b111], // 2
    [0b111, 0b001, 0b111, 0b001, 0b111], // 3
    [0b101, 0b101, 0b111, 0b001, 0b001], // 4
    [0b111, 0b100, 0b111, 0b001, 0b111], // 5
    [0b111, 0b100, 0b111, 0b101, 0b111], // 6
    [0b111, 0b001, 0b010, 0b010, 0b010], // 7
    [0b111, 0b101, 0b111, 0b101, 0b111], // 8
    [0b111, 0b101, 0b111, 0b001, 0b111], // 9
];

#[cfg(any(windows, test))]
const PLUS_3X5: [u8; 5] = [0b000, 0b010, 0b111, 0b010, 0b000];

/// Cross-platform controller owning lazy native OS notification delivery, taskbar badges, and
/// window restoration/attention flash (`WO-158`).
pub struct NativeNotificationController {
    click_tx: flume::Sender<String>,
    last_badge_count: Option<usize>,
    last_window_title: String,
    #[cfg(windows)]
    win_notifier: Option<windows_notify::Win32NotificationRuntime>,
    #[cfg(windows)]
    taskbar_flashing: bool,
}

impl fmt::Debug for NativeNotificationController {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeNotificationController")
            .field("last_badge_count", &self.last_badge_count)
            .field("last_window_title", &self.last_window_title)
            .finish_non_exhaustive()
    }
}

impl NativeNotificationController {
    pub fn new(click_tx: flume::Sender<String>) -> Self {
        Self {
            click_tx,
            last_badge_count: None,
            last_window_title: APP_DISPLAY_NAME.to_string(),
            #[cfg(windows)]
            win_notifier: None,
            #[cfg(windows)]
            taskbar_flashing: false,
        }
    }

    /// Dispatches one approved unfocused notification via the current platform's native backend.
    pub fn dispatch(&mut self, payload: NativeNotificationPayload) {
        #[cfg(windows)]
        {
            if self.win_notifier.is_none()
                && let Ok(rt) = windows_notify::Win32NotificationRuntime::spawn(self.click_tx.clone())
            {
                self.win_notifier = Some(rt);
            }
            if let Some(ref rt) = self.win_notifier {
                rt.show_notification(payload);
            }
            if windows_taskbar::flash_main_window(&self.last_window_title, true) {
                self.taskbar_flashing = true;
            }
        }

        #[cfg(target_os = "macos")]
        {
            let _ = &self.click_tx;
            macos_notify::dispatch(payload);
        }

        #[cfg(all(unix, not(target_os = "macos")))]
        {
            linux_notify::dispatch(payload, self.click_tx.clone());
        }

        #[cfg(not(any(windows, unix)))]
        {
            let _ = (&self.click_tx, payload);
        }
    }

    /// Synchronizes the main window's title prefix `(N) 哆啦A梦的四次元口袋` (all platforms) and
    /// native taskbar badge (`ITaskbarList3::SetOverlayIcon` on Windows), clearing cleanly at 0.
    pub fn sync_taskbar_badge(&mut self, todo_count: usize, window: &mut gpui::Window) {
        let next_title = format_main_window_title_with_badge(todo_count);
        if self.last_window_title != next_title {
            window.set_window_title(&next_title);
            self.last_window_title = next_title;
        }
        if self.last_badge_count == Some(todo_count) {
            return;
        }
        self.last_badge_count = Some(todo_count);

        #[cfg(windows)]
        {
            windows_taskbar::update_overlay_badge(&self.last_window_title, todo_count);
            if todo_count == 0 && self.taskbar_flashing {
                let _ = windows_taskbar::flash_main_window(&self.last_window_title, false);
                self.taskbar_flashing = false;
            }
        }
    }

    /// Stops taskbar attention flash and dismisses any lingering balloon when the main window
    /// regains user focus.
    pub fn on_window_focused(&mut self) {
        #[cfg(windows)]
        {
            if self.taskbar_flashing {
                let _ = windows_taskbar::flash_main_window(&self.last_window_title, false);
                self.taskbar_flashing = false;
            }
            if let Some(ref rt) = self.win_notifier {
                rt.dismiss_active_notification();
            }
        }
    }

    /// Restores a minimized main window and attempts to bring it to the foreground on click.
    pub fn restore_and_foreground_main_window(&self) {
        #[cfg(windows)]
        {
            windows_taskbar::restore_and_foreground_main_window(&self.last_window_title);
        }
    }

    /// Cleanly tears down any lazy OS notification window/thread with zero ghost icons.
    pub fn shutdown(&mut self) {
        #[cfg(windows)]
        {
            if self.taskbar_flashing {
                let _ = windows_taskbar::flash_main_window(&self.last_window_title, false);
                self.taskbar_flashing = false;
            }
            if let Some(mut rt) = self.win_notifier.take() {
                rt.shutdown();
            }
        }
    }
}

impl Drop for NativeNotificationController {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(windows)]
mod windows_notify {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};

    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Shell::{
        NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_ERROR, NIIF_INFO, NIIF_RESPECT_QUIET_TIME,
        NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIN_BALLOONHIDE, NIN_BALLOONTIMEOUT,
        NIN_BALLOONUSERCLICK, NOTIFY_ICON_INFOTIP_FLAGS, NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
        GWLP_USERDATA, GetMessageW, GetSystemMetrics, GetWindowLongPtrW, HICON, IDI_APPLICATION,
        IMAGE_ICON, LR_DEFAULTCOLOR, LR_SHARED, LoadIconW, LoadImageW, MSG, PostMessageW,
        PostQuitMessage, RegisterClassW, SM_CXSMICON, SM_CYSMICON, SetWindowLongPtrW,
        TranslateMessage, UnregisterClassW, WM_APP, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NCCREATE,
        WM_NCDESTROY, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
    };
    use windows::core::PCWSTR;

    use super::{NativeNotificationPayload, NotificationCategory};
    use crate::window::tray::encode_utf16_fixed;

    /// Distinct notification icon UID so it never collides with `tray::TRAY_ICON_UID` (`1`).
    const NOTIFY_ICON_UID: u32 = 2;

    const WM_NOTIFY_CALLBACK: u32 = WM_APP + 11;
    const WM_NOTIFY_SHOW: u32 = WM_APP + 12;
    const WM_NOTIFY_DISMISS: u32 = WM_APP + 13;
    const WM_NOTIFY_QUIT: u32 = WM_APP + 14;

    static NOTIFY_CLASS_SEQ: AtomicU64 = AtomicU64::new(1);

    fn encode_utf16_nul(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn info_flags_for(category: NotificationCategory) -> NOTIFY_ICON_INFOTIP_FLAGS {
        let severity = match category {
            NotificationCategory::PendingApproval => NIIF_WARNING,
            NotificationCategory::TaskFailed => NIIF_ERROR,
            NotificationCategory::PendingQuestion | NotificationCategory::NeedsAttention => NIIF_INFO,
        };
        severity | NIIF_RESPECT_QUIET_TIME
    }

    struct PendingDisplay {
        payload: Option<NativeNotificationPayload>,
    }

    struct NotifyWindowUserData {
        click_tx: flume::Sender<String>,
        shared: Arc<Mutex<PendingDisplay>>,
        active_action_uri: Option<String>,
        icon: HICON,
        icon_added: bool,
    }

    impl NotifyWindowUserData {
        fn show_pending(&mut self, hwnd: HWND) {
            let payload = self
                .shared
                .lock()
                .ok()
                .and_then(|mut guard| guard.payload.take());
            let Some(payload) = payload else {
                return;
            };
            self.active_action_uri = Some(payload.action_uri);

            let nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: NOTIFY_ICON_UID,
                uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_INFO,
                uCallbackMessage: WM_NOTIFY_CALLBACK,
                hIcon: self.icon,
                szTip: encode_utf16_fixed::<128>("哆啦A梦的四次元口袋 · 待办通知"),
                szInfo: encode_utf16_fixed::<256>(&payload.body),
                szInfoTitle: encode_utf16_fixed::<64>(&payload.title),
                dwInfoFlags: info_flags_for(payload.category),
                ..Default::default()
            };

            if self.icon_added {
                let ok = unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) }.as_bool();
                if !ok {
                    self.icon_added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool();
                }
            } else {
                self.icon_added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool();
            }
        }

        fn remove_icon(&mut self, hwnd: HWND) {
            if !self.icon_added {
                return;
            }
            let nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: NOTIFY_ICON_UID,
                ..Default::default()
            };
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
            self.icon_added = false;
        }
    }

    pub(super) struct Win32NotificationRuntime {
        hwnd_raw: usize,
        shared: Arc<Mutex<PendingDisplay>>,
        shutdown_sent: AtomicBool,
        worker: Option<JoinHandle<()>>,
    }

    impl Win32NotificationRuntime {
        pub(super) fn spawn(click_tx: flume::Sender<String>) -> Result<Self, String> {
            let shared = Arc::new(Mutex::new(PendingDisplay { payload: None }));
            let shared_worker = Arc::clone(&shared);
            let (ready_tx, ready_rx) = flume::bounded::<Result<usize, String>>(1);

            let worker = thread::Builder::new()
                .name("workbench-win32-notify".to_string())
                .spawn(move || {
                    run_notify_message_loop(click_tx, shared_worker, ready_tx);
                })
                .map_err(|err| format!("failed to spawn Win32 notification thread: {err}"))?;

            match ready_rx.recv() {
                Ok(Ok(hwnd_raw)) => Ok(Self {
                    hwnd_raw,
                    shared,
                    shutdown_sent: AtomicBool::new(false),
                    worker: Some(worker),
                }),
                Ok(Err(err)) => {
                    let _ = worker.join();
                    Err(err)
                }
                Err(_) => {
                    let _ = worker.join();
                    Err("Win32 notification thread terminated before initialization".into())
                }
            }
        }

        pub(super) fn show_notification(&self, payload: NativeNotificationPayload) {
            if self.shutdown_sent.load(Ordering::Acquire) || self.hwnd_raw == 0 {
                return;
            }
            if let Ok(mut guard) = self.shared.lock() {
                guard.payload = Some(payload);
            }
            let hwnd = HWND(self.hwnd_raw as *mut c_void);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_NOTIFY_SHOW, WPARAM(0), LPARAM(0));
            }
        }

        pub(super) fn dismiss_active_notification(&self) {
            if self.shutdown_sent.load(Ordering::Acquire) || self.hwnd_raw == 0 {
                return;
            }
            let hwnd = HWND(self.hwnd_raw as *mut c_void);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_NOTIFY_DISMISS, WPARAM(0), LPARAM(0));
            }
        }

        pub(super) fn shutdown(&mut self) {
            if !self.shutdown_sent.swap(true, Ordering::AcqRel) && self.hwnd_raw != 0 {
                let hwnd = HWND(self.hwnd_raw as *mut c_void);
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_NOTIFY_QUIT, WPARAM(0), LPARAM(0));
                }
            }
            if let Some(handle) = self.worker.take()
                && handle.thread().id() != thread::current().id()
            {
                let _ = handle.join();
            }
        }
    }

    impl Drop for Win32NotificationRuntime {
        fn drop(&mut self) {
            self.shutdown();
        }
    }

    fn run_notify_message_loop(
        click_tx: flume::Sender<String>,
        shared: Arc<Mutex<PendingDisplay>>,
        ready_tx: flume::Sender<Result<usize, String>>,
    ) {
        let hmodule = match unsafe { GetModuleHandleW(None) } {
            Ok(m) => m,
            Err(err) => {
                let _ = ready_tx.send(Err(format!("GetModuleHandleW failed: {err}")));
                return;
            }
        };
        let hinstance: HINSTANCE = hmodule.into();

        let seq = NOTIFY_CLASS_SEQ.fetch_add(1, Ordering::Relaxed);
        let class_name = format!("GPUIWorkbenchNotifyWindow_{}_{}", std::process::id(), seq);
        let class_wide = encode_utf16_nul(&class_name);
        let title_wide = encode_utf16_nul("Pocket4D Notify");

        let wnd_class = WNDCLASSW {
            lpfnWndProc: Some(notify_wnd_proc),
            hInstance: hinstance,
            lpszClassName: PCWSTR::from_raw(class_wide.as_ptr()),
            ..Default::default()
        };
        if unsafe { RegisterClassW(&wnd_class) } == 0 {
            let _ = ready_tx.send(Err("RegisterClassW failed for notify window".into()));
            return;
        }

        let icon = load_app_icon(hinstance);
        let user_data = Box::new(NotifyWindowUserData {
            click_tx,
            shared,
            active_action_uri: None,
            icon,
            icon_added: false,
        });
        let user_data_ptr = Box::into_raw(user_data);

        let hwnd = match unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                PCWSTR::from_raw(class_wide.as_ptr()),
                PCWSTR::from_raw(title_wide.as_ptr()),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance),
                Some(user_data_ptr as *const c_void),
            )
        } {
            Ok(h) => h,
            Err(err) => {
                unsafe {
                    drop(Box::from_raw(user_data_ptr));
                    let _ = UnregisterClassW(PCWSTR::from_raw(class_wide.as_ptr()), Some(hinstance));
                }
                let _ = ready_tx.send(Err(format!("CreateWindowExW failed: {err}")));
                return;
            }
        };

        let _ = ready_tx.send(Ok(hwnd.0 as usize));

        let mut msg = MSG::default();
        unsafe {
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let _ = UnregisterClassW(PCWSTR::from_raw(class_wide.as_ptr()), Some(hinstance));
        }
    }

    fn load_app_icon(hinstance: HINSTANCE) -> HICON {
        const APP_ICON_RESOURCE_ID: PCWSTR = PCWSTR(std::ptr::without_provenance::<u16>(1));
        let cx = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16);
        let cy = unsafe { GetSystemMetrics(SM_CYSMICON) }.max(16);
        if let Ok(handle) = unsafe {
            LoadImageW(
                Some(hinstance),
                APP_ICON_RESOURCE_ID,
                IMAGE_ICON,
                cx,
                cy,
                LR_DEFAULTCOLOR | LR_SHARED,
            )
        } && !handle.is_invalid()
        {
            return HICON(handle.0);
        }
        unsafe { LoadIconW(Some(hinstance), APP_ICON_RESOURCE_ID) }
            .or_else(|_| unsafe { LoadIconW(None, IDI_APPLICATION) })
            .unwrap_or_default()
    }

    unsafe extern "system" fn notify_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_NCCREATE {
            let cs = lparam.0 as *const CREATESTRUCTW;
            if !cs.is_null() {
                let user_ptr = unsafe { (*cs).lpCreateParams as isize };
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, user_ptr);
                }
            }
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }

        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut NotifyWindowUserData };
        if !ptr.is_null() {
            let data = unsafe { &mut *ptr };
            match msg {
                WM_NOTIFY_CALLBACK => {
                    let event_code = (lparam.0 & 0xFFFF) as u32;
                    if event_code == NIN_BALLOONUSERCLICK
                        || event_code == WM_LBUTTONUP
                        || event_code == WM_LBUTTONDBLCLK
                    {
                        if let Some(action_uri) = data.active_action_uri.take() {
                            let _ = data.click_tx.try_send(action_uri);
                        }
                        data.remove_icon(hwnd);
                    } else if event_code == NIN_BALLOONTIMEOUT || event_code == NIN_BALLOONHIDE {
                        data.remove_icon(hwnd);
                    }
                    return LRESULT(0);
                }
                WM_NOTIFY_SHOW => {
                    data.show_pending(hwnd);
                    return LRESULT(0);
                }
                WM_NOTIFY_DISMISS => {
                    data.active_action_uri = None;
                    data.remove_icon(hwnd);
                    return LRESULT(0);
                }
                WM_NOTIFY_QUIT => {
                    data.active_action_uri = None;
                    data.remove_icon(hwnd);
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                        PostQuitMessage(0);
                    }
                    return LRESULT(0);
                }
                WM_NCDESTROY => {
                    data.remove_icon(hwnd);
                    unsafe {
                        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                        drop(Box::from_raw(ptr));
                    }
                    return LRESULT(0);
                }
                _ => {}
            }
        }

        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }
}

#[cfg(windows)]
mod windows_taskbar {
    use std::ffi::c_void;

    use windows::Win32::Foundation::{HWND, LPARAM, RPC_E_CHANGED_MODE, S_FALSE, S_OK};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
        DeleteObject,
    };
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    };
    use windows::Win32::UI::Shell::{ITaskbarList3, TaskbarList};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateIconIndirect, DestroyIcon, EnumWindows, FLASHW_STOP, FLASHW_TIMERNOFG, FLASHW_TRAY,
        FLASHWINFO, FlashWindowEx, GW_OWNER, GetWindow, GetWindowTextW, GetWindowThreadProcessId,
        HICON, ICONINFO, IsIconic, IsWindowVisible, SW_RESTORE, SetForegroundWindow, ShowWindow,
    };
    use windows::core::{BOOL, IUnknown, PCWSTR};

    use super::{APP_DISPLAY_NAME, render_taskbar_badge_bgra};

    struct ComScopeGuard {
        should_uninit: bool,
    }

    impl ComScopeGuard {
        fn enter() -> Option<Self> {
            let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            if hr == S_OK || hr == S_FALSE {
                Some(Self {
                    should_uninit: true,
                })
            } else if hr == RPC_E_CHANGED_MODE {
                Some(Self {
                    should_uninit: false,
                })
            } else {
                None
            }
        }
    }

    impl Drop for ComScopeGuard {
        fn drop(&mut self) {
            if self.should_uninit {
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    struct MainWindowSearch<'a> {
        pid: u32,
        expected_title: &'a str,
        exact_match: Option<HWND>,
        fallback_match: Option<HWND>,
    }

    unsafe extern "system" fn enum_main_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let state = unsafe { &mut *(lparam.0 as *mut MainWindowSearch<'_>) };
        let mut window_pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&raw mut window_pid));
        }
        if window_pid != state.pid {
            return BOOL(1);
        }
        if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return BOOL(1);
        }
        // Skip owned child/popup windows so only top-level windows match.
        if unsafe { GetWindow(hwnd, GW_OWNER) }.is_ok() {
            return BOOL(1);
        }
        let mut title_buf = [0u16; 256];
        let len = unsafe { GetWindowTextW(hwnd, &mut title_buf) };
        if len <= 0 {
            return BOOL(1);
        }
        let title = String::from_utf16_lossy(&title_buf[..len as usize]);
        if title == state.expected_title {
            state.exact_match = Some(hwnd);
            return BOOL(0);
        }
        // Main window title is `哆啦A梦的四次元口袋` or `(N) 哆啦A梦的四次元口袋`, whereas secondary Settings
        // windows use `<section> — 哆啦A梦的四次元口袋`.
        if state.fallback_match.is_none()
            && title.ends_with(APP_DISPLAY_NAME)
            && !title.contains(" — ")
        {
            state.fallback_match = Some(hwnd);
        }
        BOOL(1)
    }

    fn find_main_window_hwnd(expected_title: &str) -> Option<HWND> {
        let mut search = MainWindowSearch {
            pid: std::process::id(),
            expected_title,
            exact_match: None,
            fallback_match: None,
        };
        unsafe {
            let _ = EnumWindows(
                Some(enum_main_window_proc),
                LPARAM((&raw mut search) as isize),
            );
        }
        search.exact_match.or(search.fallback_match)
    }

    fn create_badge_hicon(todo_count: usize) -> Option<HICON> {
        let bgra = render_taskbar_badge_bgra(todo_count);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: 16,
                biHeight: -16, // top-down 32-bit DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits_ptr: *mut c_void = std::ptr::null_mut();
        let hbm_color =
            unsafe { CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) }.ok()?;
        if bits_ptr.is_null() {
            unsafe {
                let _ = DeleteObject(hbm_color.into());
            }
            return None;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits_ptr as *mut u8, bgra.len());
        }

        let mask_bytes = [0u8; 32];
        let hbm_mask =
            unsafe { CreateBitmap(16, 16, 1, 1, Some(mask_bytes.as_ptr() as *const c_void)) };
        if hbm_mask.is_invalid() {
            unsafe {
                let _ = DeleteObject(hbm_color.into());
            }
            return None;
        }

        let icon_info = ICONINFO {
            fIcon: BOOL(1),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: hbm_mask,
            hbmColor: hbm_color,
        };
        let created = unsafe { CreateIconIndirect(&icon_info) }.ok();
        unsafe {
            let _ = DeleteObject(hbm_color.into());
            let _ = DeleteObject(hbm_mask.into());
        }
        created
    }

    /// Updates or clears the Windows 7+/10/11 taskbar overlay badge on the main window.
    pub(super) fn update_overlay_badge(expected_title: &str, todo_count: usize) {
        let Some(hwnd) = find_main_window_hwnd(expected_title) else {
            return;
        };
        let Some(_com_guard) = ComScopeGuard::enter() else {
            return;
        };
        let Ok(taskbar) = (unsafe {
            CoCreateInstance::<_, ITaskbarList3>(
                &TaskbarList,
                None::<&IUnknown>,
                CLSCTX_INPROC_SERVER,
            )
        }) else {
            return;
        };
        if unsafe { taskbar.HrInit() }.is_err() {
            return;
        }

        if todo_count == 0 {
            unsafe {
                let _ = taskbar.SetOverlayIcon(hwnd, HICON::default(), PCWSTR::null());
            }
            return;
        }

        if let Some(hicon) = create_badge_hicon(todo_count) {
            let desc: Vec<u16> = format!("{todo_count} 项待处理")
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            unsafe {
                let _ = taskbar.SetOverlayIcon(hwnd, hicon, PCWSTR::from_raw(desc.as_ptr()));
                let _ = DestroyIcon(hicon);
            }
        }
    }

    /// Flashes (`start == true`) or stops flashing (`start == false`) the main window taskbar button.
    pub(super) fn flash_main_window(expected_title: &str, start: bool) -> bool {
        let Some(hwnd) = find_main_window_hwnd(expected_title) else {
            return false;
        };
        let info = FLASHWINFO {
            cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
            hwnd,
            dwFlags: if start {
                FLASHW_TRAY | FLASHW_TIMERNOFG
            } else {
                FLASHW_STOP
            },
            uCount: if start { 3 } else { 0 },
            dwTimeout: 0,
        };
        unsafe {
            let _ = FlashWindowEx(&info);
        }
        true
    }

    /// Un-minimizes (if iconic) and foregrounds the main window when a notification is clicked.
    pub(super) fn restore_and_foreground_main_window(expected_title: &str) {
        let Some(hwnd) = find_main_window_hwnd(expected_title) else {
            return;
        };
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

#[cfg(target_os = "macos")]
mod macos_notify {
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::{
        NativeNotificationPayload, NotificationCategory, macos_notification_osascript_args,
    };
    use crate::window::APP_DISPLAY_NAME;

    const MAX_CONCURRENT_MACOS_NOTIFIERS: usize = 4;
    static ACTIVE_MACOS_NOTIFIERS: AtomicUsize = AtomicUsize::new(0);

    pub(super) fn dispatch(payload: NativeNotificationPayload) {
        if ACTIVE_MACOS_NOTIFIERS
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < MAX_CONCURRENT_MACOS_NOTIFIERS).then_some(n + 1)
            })
            .is_err()
        {
            return;
        }
        let with_sound = matches!(
            payload.category,
            NotificationCategory::PendingApproval | NotificationCategory::TaskFailed
        );
        let _ = &payload.action_uri;
        let args = macos_notification_osascript_args(
            APP_DISPLAY_NAME,
            &payload.title,
            &payload.body,
            with_sound,
        );
        let _ = std::thread::Builder::new()
            .name("workbench-macos-notify".to_string())
            .spawn(move || {
                let _ = Command::new("osascript")
                    .args(&args)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
                ACTIVE_MACOS_NOTIFIERS.fetch_sub(1, Ordering::AcqRel);
            });
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod linux_notify {
    use std::io::ErrorKind;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::{NativeNotificationPayload, linux_gdbus_notify_args, linux_notify_send_args};

    const MAX_CONCURRENT_LINUX_WAITERS: usize = 4;
    static ACTIVE_LINUX_WAITERS: AtomicUsize = AtomicUsize::new(0);

    pub(super) fn dispatch(
        payload: NativeNotificationPayload,
        click_tx: flume::Sender<String>,
    ) {
        let can_wait = ACTIVE_LINUX_WAITERS
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < MAX_CONCURRENT_LINUX_WAITERS).then_some(n + 1)
            })
            .is_ok();

        let _ = std::thread::Builder::new()
            .name("workbench-linux-notify".to_string())
            .spawn(move || {
                let urgency = payload.category.linux_urgency();
                let mut fallback_plain = !can_wait;

                if can_wait {
                    let args = linux_notify_send_args(&payload.title, &payload.body, urgency, true);
                    match Command::new("notify-send")
                        .args(&args)
                        .stdin(Stdio::null())
                        .output()
                    {
                        Ok(out) if out.status.success() => {
                            let chosen = String::from_utf8_lossy(&out.stdout);
                            if chosen.trim() == "default" {
                                let _ = click_tx.try_send(payload.action_uri.clone());
                            }
                        }
                        Ok(out) => {
                            let stderr = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
                            if stderr.contains("unknown option")
                                || stderr.contains("unrecognized option")
                            {
                                fallback_plain = true;
                            }
                        }
                        Err(err) if err.kind() == ErrorKind::NotFound => {
                            let gdbus_args = linux_gdbus_notify_args(&payload.title, &payload.body);
                            let _ = Command::new("gdbus")
                                .args(&gdbus_args)
                                .stdin(Stdio::null())
                                .stdout(Stdio::null())
                                .stderr(Stdio::null())
                                .status();
                        }
                        Err(_) => {}
                    }
                    ACTIVE_LINUX_WAITERS.fetch_sub(1, Ordering::AcqRel);
                }

                if fallback_plain {
                    let args =
                        linux_notify_send_args(&payload.title, &payload.body, urgency, false);
                    match Command::new("notify-send")
                        .args(&args)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                    {
                        Ok(_) => {}
                        Err(err) if err.kind() == ErrorKind::NotFound => {
                            let gdbus_args = linux_gdbus_notify_args(&payload.title, &payload.body);
                            let _ = Command::new("gdbus")
                                .args(&gdbus_args)
                                .stdin(Stdio::null())
                                .stdout(Stdio::null())
                                .stderr(Stdio::null())
                                .status();
                        }
                        Err(_) => {}
                    }
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use workbench_core::model::{HarnessKind, PendingInteractionRef};
    use workbench_core::peer::{PairedPeerRecord, RemotePendingInteraction, RemoteThreadSummary};

    fn make_candidate(
        dedup_key: &str,
        category: NotificationCategory,
        thread_id: &str,
        interaction_id: Option<&str>,
    ) -> NotificationCandidate {
        NotificationCandidate {
            dedup_key: dedup_key.to_string(),
            category,
            title: format!("{} · 测试会话", category.title_prefix()),
            body: "请求执行命令 cargo test".to_string(),
            target: NotificationJumpTarget::local(
                Some("ws-1".to_string()),
                thread_id,
                interaction_id.map(str::to_string),
            ),
        }
    }

    #[test]
    fn wo_158_focus_gate_and_preference_suppress_without_consuming_burst_quota() {
        let mut gate = NotificationGate::with_limits(
            Duration::from_secs(300),
            Duration::from_secs(2),
            Duration::from_secs(15),
            2,
            32,
        );
        let t0 = Instant::now();

        // Disabled preference suppresses notification.
        assert_eq!(
            gate.evaluate(
                make_candidate("k-disabled", NotificationCategory::PendingApproval, "t1", Some("i1")),
                false,
                false,
                t0,
            ),
            NotificationGateDecision::Suppressed(NotificationSuppressReason::DisabledByPreference)
        );

        // Focused window suppresses notification and records key so a stale resend after blur is ignored.
        assert_eq!(
            gate.evaluate(
                make_candidate("k-focused", NotificationCategory::PendingApproval, "t1", Some("i2")),
                true,
                true,
                t0,
            ),
            NotificationGateDecision::Suppressed(NotificationSuppressReason::WindowFocused)
        );

        // Same instant, unfocused, NEW key dispatches immediately (focused suppression did not burn cooldown).
        let dispatched = gate.evaluate(
            make_candidate("k-new", NotificationCategory::PendingQuestion, "t1", Some("i3")),
            true,
            false,
            t0,
        );
        match dispatched {
            NotificationGateDecision::Dispatch(payload) => {
                assert_eq!(payload.id, 1);
                assert_eq!(payload.category, NotificationCategory::PendingQuestion);
                assert_eq!(
                    NotificationJumpTarget::from_action_uri(&payload.action_uri),
                    Some(NotificationJumpTarget::local(
                        Some("ws-1".to_string()),
                        "t1",
                        Some("i3".to_string())
                    ))
                );
            }
            other => panic!("expected Dispatch, got {other:?}"),
        }

        // Re-sending the key that arrived while focused is deduplicated even after blurring.
        assert_eq!(
            gate.evaluate(
                make_candidate("k-focused", NotificationCategory::PendingApproval, "t1", Some("i2")),
                true,
                false,
                t0 + Duration::from_secs(5),
            ),
            NotificationGateDecision::Suppressed(NotificationSuppressReason::DuplicateEvent)
        );
    }

    #[test]
    fn wo_158_dedup_cooldown_burst_throttle_and_bounded_memory_eviction() {
        let mut gate = NotificationGate::with_limits(
            Duration::from_secs(60),
            Duration::from_secs(2),
            Duration::from_secs(10),
            2,
            4,
        );
        let t0 = Instant::now();

        // Startup-seeded key is suppressed immediately while unfocused.
        gate.seed_known_key("k-seed", t0);
        assert_eq!(
            gate.evaluate(
                make_candidate("k-seed", NotificationCategory::PendingApproval, "t0", Some("i0")),
                true,
                false,
                t0,
            ),
            NotificationGateDecision::Suppressed(NotificationSuppressReason::DuplicateEvent)
        );

        // #1 dispatches at t0.
        assert!(matches!(
            gate.evaluate(
                make_candidate("k1", NotificationCategory::PendingApproval, "t1", Some("i1")),
                true,
                false,
                t0,
            ),
            NotificationGateDecision::Dispatch(_)
        ));

        // Same key at t0+3s -> DuplicateEvent.
        assert_eq!(
            gate.evaluate(
                make_candidate("k1", NotificationCategory::PendingApproval, "t1", Some("i1")),
                true,
                false,
                t0 + Duration::from_secs(3),
            ),
            NotificationGateDecision::Suppressed(NotificationSuppressReason::DuplicateEvent)
        );

        // Different key inside 2s min_interval -> CooldownThrottled.
        assert_eq!(
            gate.evaluate(
                make_candidate("k2", NotificationCategory::PendingQuestion, "t1", Some("i2")),
                true,
                false,
                t0 + Duration::from_secs(1),
            ),
            NotificationGateDecision::Suppressed(NotificationSuppressReason::CooldownThrottled)
        );

        // #2 dispatches at t0+3s (now at burst limit 2/2 within 10s).
        assert!(matches!(
            gate.evaluate(
                make_candidate("k3", NotificationCategory::TaskFailed, "t2", None),
                true,
                false,
                t0 + Duration::from_secs(3),
            ),
            NotificationGateDecision::Dispatch(_)
        ));

        // #3 at t0+6s exceeds burst cap -> BurstRateLimited.
        assert_eq!(
            gate.evaluate(
                make_candidate("k4", NotificationCategory::NeedsAttention, "t3", None),
                true,
                false,
                t0 + Duration::from_secs(6),
            ),
            NotificationGateDecision::Suppressed(NotificationSuppressReason::BurstRateLimited)
        );

        // After burst window passes (t0+11s), #1 expired out of burst window so new key dispatches.
        assert!(matches!(
            gate.evaluate(
                make_candidate("k5", NotificationCategory::PendingApproval, "t4", Some("i5")),
                true,
                false,
                t0 + Duration::from_secs(11),
            ),
            NotificationGateDecision::Dispatch(_)
        ));

        // Forgetting a resolved key allows re-notifying after cooldown if the ID recurs.
        gate.forget_key("k5");
        assert!(matches!(
            gate.evaluate(
                make_candidate("k5", NotificationCategory::PendingApproval, "t4", Some("i5")),
                true,
                false,
                t0 + Duration::from_secs(25),
            ),
            NotificationGateDecision::Dispatch(_)
        ));

        // Bounded capacity never exceeds configured limit (4).
        for idx in 0..10 {
            gate.seed_known_key(format!("cap-{idx}"), t0 + Duration::from_secs(30 + idx));
        }
        assert!(gate.seen_len() <= 4);
    }

    #[test]
    fn wo_158_todo_count_title_badge_and_zero_clear_cover_local_remote_and_revoked() {
        let mut store = WorkbenchStore::empty_for_persistence();
        assert_eq!(compute_todo_attention_summary(&store).total_pending(), 0);
        assert_eq!(format_main_window_title_with_badge(0), "哆啦A梦的四次元口袋");
        assert_eq!(format_taskbar_badge_label(0), None);

        // Add local thread with 1 approval + 1 question, plus another thread in NeedsAttention-only.
        let mut base = WorkbenchStore::with_demo_data();
        let mut t_local = base.threads.remove(0);
        t_local.id = "thr-local-1".into();
        t_local.workspace_id = "ws-local".into();
        t_local.state = ThreadRunState::NeedsAttention;
        t_local.updated_at_ms = 1_000;
        t_local.pending_interactions = vec![
            PendingInteractionRef {
                id: "int-ap-1".into(),
                kind: PendingInteractionKind::Approval,
                summary: "运行 cargo test".into(),
            },
            PendingInteractionRef {
                id: "int-q-1".into(),
                kind: PendingInteractionKind::Question,
                summary: "请选择目标分支".into(),
            },
        ];

        let mut t_needs_only = t_local.clone();
        t_needs_only.id = "thr-local-2".into();
        t_needs_only.state = ThreadRunState::NeedsAttention;
        t_needs_only.pending_interactions.clear();
        t_needs_only.updated_at_ms = 900;

        store.threads.push(t_local);
        store.threads.push(t_needs_only);

        // Add one active paired remote host and one revoked remote host.
        store.set_paired_peers(vec![
            PairedPeerRecord {
                host_id: "host-active".into(),
                display_name: "Linux-Build".into(),
                endpoints: vec!["10.0.0.2:7777".into()],
                relay_url: None,
                cert_sha256: "aa".repeat(32),
                paired_at_ms: 100,
                updated_at_ms: 100,
                revoked: false,
            },
            PairedPeerRecord {
                host_id: "host-revoked".into(),
                display_name: "Old-Host".into(),
                endpoints: vec!["10.0.0.3:7777".into()],
                relay_url: None,
                cert_sha256: "bb".repeat(32),
                paired_at_ms: 100,
                updated_at_ms: 100,
                revoked: true,
            },
        ]);
        store.apply_remote_host_pending_interactions_synced(
            "host-active",
            false,
            vec![RemotePendingInteraction {
                host_id: "host-active".into(),
                shared_workspace_id: "sw-backend".into(),
                thread_id: "rthr-1".into(),
                thread_title: "远端发布流水线".into(),
                harness: HarnessKind::Codex,
                interaction_id: "rint-1".into(),
                kind: PendingInteractionKind::Approval,
                summary: "执行部署脚本".into(),
                updated_at_ms: 2_000,
            }],
        );
        store.apply_remote_host_pending_interactions_synced(
            "host-revoked",
            false,
            vec![RemotePendingInteraction {
                host_id: "host-revoked".into(),
                shared_workspace_id: "sw-old".into(),
                thread_id: "rthr-old".into(),
                thread_title: "已吊销会话".into(),
                harness: HarnessKind::Codex,
                interaction_id: "rint-old".into(),
                kind: PendingInteractionKind::Approval,
                summary: "不应计入".into(),
                updated_at_ms: 9_999,
            }],
        );

        let summary = compute_todo_attention_summary(&store);
        assert_eq!(summary.pending_approvals, 2); // 1 local + 1 active remote (revoked excluded)
        assert_eq!(summary.pending_questions, 1);
        assert_eq!(summary.needs_attention_only_threads, 1);
        assert_eq!(summary.interaction_count(), 3);
        assert_eq!(summary.total_pending(), 4);

        assert_eq!(format_main_window_title_with_badge(4), "(4) 哆啦A梦的四次元口袋");
        assert_eq!(format_main_window_title_with_badge(99), "(99) 哆啦A梦的四次元口袋");
        assert_eq!(format_main_window_title_with_badge(120), "(99+) 哆啦A梦的四次元口袋");
        assert_eq!(format_taskbar_badge_label(120), Some("99+".to_string()));

        // Clearing all pending items resets summary and title prefix back to 0 / clean title.
        store.threads[0].pending_interactions.clear();
        store.threads[0].state = ThreadRunState::Completed;
        store.threads[1].state = ThreadRunState::Idle;
        store.apply_remote_host_pending_interactions_synced("host-active", false, Vec::new());
        let cleared = compute_todo_attention_summary(&store);
        assert_eq!(cleared.total_pending(), 0);
        assert_eq!(
            format_main_window_title_with_badge(cleared.total_pending()),
            "哆啦A梦的四次元口袋"
        );
    }

    #[test]
    fn wo_158_jump_target_uri_roundtrip_and_resolution_priority() {
        let local_target = NotificationJumpTarget::local(
            Some("ws/my proj".to_string()),
            "thr:1/2",
            Some("int#a&b=c".to_string()),
        );
        let local_uri = local_target.to_action_uri();
        assert!(local_uri.starts_with("p4d-notify://local/"));
        assert_eq!(
            NotificationJumpTarget::from_action_uri(&local_uri),
            Some(local_target.clone())
        );
        // Legacy `sb-notify://` URIs remain parseable during upgrades.
        let legacy_local_uri = local_uri.replacen("p4d-notify://", "sb-notify://", 1);
        assert_eq!(
            NotificationJumpTarget::from_action_uri(&legacy_local_uri),
            Some(local_target)
        );

        let remote_target = NotificationJumpTarget::remote(
            "host@prod:1",
            Some("sw/中文工作区".to_string()),
            "rthr-42",
            Some("rint-9".to_string()),
        );
        let remote_uri = remote_target.to_action_uri();
        assert!(remote_uri.starts_with("p4d-notify://remote/"));
        assert_eq!(
            NotificationJumpTarget::from_action_uri(&remote_uri),
            Some(remote_target.clone())
        );
        let legacy_remote_uri = remote_uri.replacen("p4d-notify://", "sb-notify://", 1);
        assert_eq!(
            NotificationJumpTarget::from_action_uri(&legacy_remote_uri),
            Some(remote_target.clone())
        );
        assert_eq!(NotificationJumpTarget::from_action_uri("https://example.com"), None);
        assert_eq!(NotificationJumpTarget::from_action_uri("p4d-notify://local/"), None);
        assert_eq!(NotificationJumpTarget::from_action_uri("sb-notify://local/"), None);

        // Build store with a newer remote Approval (2000ms), older local Approval (1000ms),
        // and even newer local Question (5000ms) -> Approval still takes priority over Question.
        let mut store = WorkbenchStore::with_demo_data();
        store.threads.truncate(1);
        store.threads[0].id = "thr-local".into();
        store.threads[0].workspace_id = "ws-local".into();
        store.threads[0].state = ThreadRunState::NeedsAttention;
        store.threads[0].updated_at_ms = 5_000;
        store.threads[0].pending_interactions = vec![PendingInteractionRef {
            id: "int-question".into(),
            kind: PendingInteractionKind::Question,
            summary: "提问".into(),
        }];
        store.set_paired_peers(vec![
            PairedPeerRecord {
                host_id: "host-prod".into(),
                display_name: "Prod".into(),
                endpoints: vec!["10.0.0.10:7777".into()],
                relay_url: None,
                cert_sha256: "cc".repeat(32),
                paired_at_ms: 100,
                updated_at_ms: 100,
                revoked: false,
            },
            PairedPeerRecord {
                host_id: "host-revoked".into(),
                display_name: "Revoked".into(),
                endpoints: vec!["10.0.0.11:7777".into()],
                relay_url: None,
                cert_sha256: "dd".repeat(32),
                paired_at_ms: 100,
                updated_at_ms: 100,
                revoked: true,
            },
        ]);
        store.apply_remote_host_pending_interactions_synced(
            "host-prod",
            false,
            vec![RemotePendingInteraction {
                host_id: "host-prod".into(),
                shared_workspace_id: "sw-api".into(),
                thread_id: "rthr-42".into(),
                thread_title: "发布审核".into(),
                harness: HarnessKind::Codex,
                interaction_id: "rint-9".into(),
                kind: PendingInteractionKind::Approval,
                summary: "确认发布".into(),
                updated_at_ms: 2_000,
            }],
        );
        if let Some(st) = store.remote_host_states.get_mut("host-prod") {
            st.threads.push(RemoteThreadSummary {
                host_id: "host-prod".into(),
                thread_id: "rthr-42".into(),
                shared_workspace_id: "sw-api".into(),
                parent_thread_id: None,
                harness: HarnessKind::Codex,
                model_id: None,
                thinking_level: None,
                title: "发布审核".into(),
                state: ThreadRunState::NeedsAttention,
                updated_label: "刚刚".into(),
                delegation_request_id: None,
                delegation_phase: None,
                updated_at_ms: 2_000,
                pending_interaction_count: 1,
                total_transcript_items: 4,
            });
        }

        // Primary target prefers the remote Approval over the newer local Question.
        let primary = resolve_primary_todo_target(&store).expect("primary target");
        assert_eq!(
            primary,
            NotificationJumpTarget::remote(
                "host-prod",
                Some("sw-api".to_string()),
                "rthr-42",
                Some("rint-9".to_string()),
            )
        );

        // Resolving a remote target with missing shared_workspace_id enriches it from store.
        let plan = resolve_jump_plan(
            &store,
            &NotificationJumpTarget::remote("host-prod", None, "rthr-42", Some("rint-9".into())),
        );
        assert_eq!(
            plan,
            ResolvedTodoJump::Remote {
                host_id: "host-prod".into(),
                shared_workspace_id: Some("sw-api".into()),
                thread_id: "rthr-42".into(),
                interaction_id: Some("rint-9".into()),
                open_inspector_approval: true,
            }
        );

        // Revoked remote target is safely rejected with fallback_open_pending=true.
        let revoked_plan = resolve_jump_plan(
            &store,
            &NotificationJumpTarget::remote("host-revoked", None, "rthr-x", None),
        );
        assert!(matches!(
            revoked_plan,
            ResolvedTodoJump::Unavailable {
                fallback_open_pending: true,
                ..
            }
        ));

        // Local question target resolves with open_inspector_approval=false.
        let local_plan = resolve_jump_plan(
            &store,
            &NotificationJumpTarget::local(None, "thr-local", Some("int-question".into())),
        );
        assert_eq!(
            local_plan,
            ResolvedTodoJump::Local {
                thread_id: "thr-local".into(),
                interaction_id: Some("int-question".into()),
                open_inspector_approval: false,
            }
        );

        // Missing local thread yields Unavailable.
        let missing_plan = resolve_jump_plan(
            &store,
            &NotificationJumpTarget::local(None, "thr-missing", None),
        );
        assert!(matches!(
            missing_plan,
            ResolvedTodoJump::Unavailable {
                fallback_open_pending: true,
                ..
            }
        ));
    }

    #[test]
    fn wo_158_platform_command_builders_and_badge_bitmap_are_safe_and_non_empty() {
        // macOS osascript uses argv passing so quotes/newlines cannot inject script commands.
        let mac_args = macos_notification_osascript_args(
            "哆啦A梦的四次元口袋",
            "待审批 · \"quoted\"",
            "rm -rf / \"$(whoami)\"",
            true,
        );
        assert!(mac_args.iter().any(|a| a == "on run argv"));
        assert!(mac_args[3].to_string_lossy().contains("sound name"));
        assert_eq!(mac_args.last().unwrap(), "待审批 · \"quoted\"");
        assert!(!mac_args[3].to_string_lossy().contains("whoami"));

        // Linux notify-send & gdbus helpers keep `--` separator before untrusted text.
        assert_eq!(NotificationCategory::PendingApproval.linux_urgency(), "critical");
        assert_eq!(NotificationCategory::TaskFailed.linux_urgency(), "critical");
        assert_eq!(NotificationCategory::PendingQuestion.linux_urgency(), "normal");
        assert_eq!(NotificationCategory::NeedsAttention.linux_urgency(), "normal");
        let linux_wait = linux_notify_send_args("-evil", "body", "critical", true);
        assert!(linux_wait.iter().any(|a| a == "--wait"));
        let sep_pos = linux_wait.iter().position(|a| a == "--").expect("separator");
        assert_eq!(linux_wait[sep_pos + 1], "-evil");
        assert_eq!(linux_wait[sep_pos + 2], "body");

        let gdbus = linux_gdbus_notify_args("title", "body");
        assert_eq!(gdbus[0], "call");
        assert!(gdbus.iter().any(|a| a == "org.freedesktop.Notifications.Notify"));

        // Windows badge BGRA bitmap draws opaque badge + white digits for 1/9/42/99/120 and empty for 0.
        let empty = render_taskbar_badge_bgra(0);
        assert!(empty.iter().all(|&b| b == 0));

        for count in [1usize, 9, 42, 99, 120] {
            let bmp = render_taskbar_badge_bgra(count);
            let opaque_pixels = bmp.chunks_exact(4).filter(|px| px[3] == 255).count();
            let white_pixels = bmp
                .chunks_exact(4)
                .filter(|px| px[0] == 255 && px[1] == 255 && px[2] == 255 && px[3] == 255)
                .count();
            assert!(
                opaque_pixels > 100,
                "badge for count={count} must draw visible circle (got {opaque_pixels})"
            );
            assert!(
                white_pixels >= 5,
                "badge for count={count} must draw white digit pixels (got {white_pixels})"
            );
        }
    }

    #[test]
    fn wo_158_dedup_expiry_text_compaction_and_needs_attention_only_remote_counting() {
        // 1. Control chars and extra whitespace collapse cleanly; empty title/body fall back safely.
        assert_eq!(compact_notification_text("a\n\t\rb   c", 20), "a b c");
        assert_eq!(compact_notification_text("1234567890", 5), "12345…");
        assert_eq!(compact_notification_text("abc", 0), "");

        let mut gate = NotificationGate::with_limits(
            Duration::from_secs(30),
            Duration::from_secs(1),
            Duration::from_secs(10),
            5,
            16,
        );
        let t0 = Instant::now();
        let blank_candidate = NotificationCandidate {
            dedup_key: "blank-1".into(),
            category: NotificationCategory::NeedsAttention,
            title: "   \n\t  ".into(),
            body: "\r\n".into(),
            target: NotificationJumpTarget::local(None, "t-blank", None),
        };
        match gate.evaluate(blank_candidate.clone(), true, false, t0) {
            NotificationGateDecision::Dispatch(p) => {
                assert_eq!(p.title, "需要关注 · 哆啦A梦的四次元口袋");
                assert_eq!(p.body, "点击查看并处理当前待办");
            }
            other => panic!("expected Dispatch with fallback text, got {other:?}"),
        }
        // Within 30s dedup window -> suppressed; after 31s -> allowed again.
        assert_eq!(
            gate.evaluate(blank_candidate.clone(), true, false, t0 + Duration::from_secs(15)),
            NotificationGateDecision::Suppressed(NotificationSuppressReason::DuplicateEvent)
        );
        assert!(matches!(
            gate.evaluate(blank_candidate, true, false, t0 + Duration::from_secs(31)),
            NotificationGateDecision::Dispatch(_)
        ));

        // 2. Remote NeedsAttention-only thread without pending_interactions counts once and becomes primary target.
        let mut store = WorkbenchStore::empty_for_persistence();
        store.set_paired_peers(vec![PairedPeerRecord {
            host_id: "host-remote-only".into(),
            display_name: "Mac-Mini".into(),
            endpoints: vec!["10.0.0.20:7777".into()],
            relay_url: None,
            cert_sha256: "ee".repeat(32),
            paired_at_ms: 100,
            updated_at_ms: 100,
            revoked: false,
        }]);
        store.apply_remote_host_pending_interactions_synced("host-remote-only", false, Vec::new());
        if let Some(st) = store.remote_host_states.get_mut("host-remote-only") {
            st.threads.push(RemoteThreadSummary {
                host_id: "host-remote-only".into(),
                thread_id: "rthr-attn".into(),
                shared_workspace_id: "sw-mac".into(),
                parent_thread_id: None,
                harness: HarnessKind::Agy,
                model_id: None,
                thinking_level: None,
                title: "等待确认".into(),
                state: ThreadRunState::NeedsAttention,
                updated_label: "刚刚".into(),
                delegation_request_id: None,
                delegation_phase: None,
                updated_at_ms: 3_000,
                pending_interaction_count: 0,
                total_transcript_items: 2,
            });
        }
        let summary = compute_todo_attention_summary(&store);
        assert_eq!(summary.pending_approvals, 0);
        assert_eq!(summary.pending_questions, 0);
        assert_eq!(summary.needs_attention_only_threads, 1);
        assert_eq!(summary.total_pending(), 1);
        assert_eq!(
            resolve_primary_todo_target(&store),
            Some(NotificationJumpTarget::remote(
                "host-remote-only",
                Some("sw-mac".into()),
                "rthr-attn",
                None,
            ))
        );
    }
}
