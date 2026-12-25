//! Stage 2 Slot — Shared Cards & Tool Aggregation Factory (`WO-209`).
//!
//! Exclusive writable subtree for WO-209: `crates/app-nsh/src/features/cards/**`.
//!
//! Houses:
//! - [`approval`]: Inline approval card with session-allow rules, optional note, strict
//!   [`CardTargetContext`] dispatch, anti-double-submit state machine, and error recovery
//! - [`question`]: Single-prompt & multi-prompt structured question card with custom text & cancel
//! - [`diff`]: Real Myers O(ND) multi-hunk Diff computation, [`plan_diff_render_lines`] folding,
//!   high-contrast line tinting, and one-click Diff copy via global `cx.store.toast`
//! - [`plan`]: Structured execution plan card (`AgyPlanSnapshot`) with segmented progress bar
//! - [`tool_group`]: Frameless C+A rail tool-call rows, adjacent tool-call group merging,
//!   and folded turn process timeline summaries
//! - [`humor`]: Complete 7-pool (159-line) deterministic FNV-1a 64 humorous process copy engine

pub mod approval;
pub mod diff;
pub mod humor;
pub mod plan;
pub mod question;
pub mod tool_group;

#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::{Rc, Weak};
use std::time::Instant;

use nsh_core::element::ImageSrc;
use nsh_core::prelude::*;
use workbench_core::command::CoreEvent;
use workbench_core::model::{
    HarnessKind, InteractionCard, InteractionPayload, InteractionResolution, QuestionDetail,
    TranscriptItem,
};
use workbench_core::theme::SignalPriority;

use crate::contracts::{CardRenderPort, CardTargetContext, FeatureCtx};
use crate::store::{SharedInteractionKey, SharedSubmissionState, UiStore};
use crate::theme::{NshTheme, TOAST_DEFAULT_DURATION, ToastTone, current_theme};

pub use approval::{
    approval_diff_expand_key, approval_target_supports_session_allow, build_approval_decision,
    render_approval_body, session_approval_submission_note, should_show_session_allow_button,
    try_submit_approval,
};
pub use diff::{
    DEFAULT_DIFF_MAX_RENDER_LINES, DiffRenderPlan, MYERS_MAX_EDIT_DISTANCE,
    UNIFIED_DIFF_CONTEXT_LINES, build_myers_unified_diff, compute_myers_unified_diff_file,
    format_unified_diff_for_copy, plan_diff_render_lines, render_diff_stat_pair,
    render_muted_diff_stat_pair, render_unified_diff_file,
};
pub use humor::{
    CollapsedProcessHumorContext, HUMOR_FAILED, HUMOR_PARTIAL, HUMOR_RUNNING, HUMOR_SUCCEEDED,
    HUMOR_THINKING, HUMOR_THOUGHT_DONE, HUMOR_WAITING_USER, HumorCopyPool,
    format_collapsed_process_sentence, format_collapsed_tool_group_sentence,
    format_collapsed_turn_process_sentence, format_running_footer_humor, pick_humor_quip,
    resolve_collapsed_humor_pool, single_tool_rail_humor_copy,
};
pub use plan::{
    PlanProgressSummary, plan_progress_segment_colors, render_execution_plan_card,
    summarize_plan_snapshot,
};
pub use question::{
    QuestionCardDraft, QuestionPromptDraft, build_question_submission, render_question_body,
    try_submit_question,
};
pub use tool_group::{
    OUTPUT_PAGE_BYTES, SummaryStatus, ToolCallGroupSummary, ToolGroupAggregateStatus,
    ToolGroupKind, TurnProcessSummary, failure_label, group_sentence, output_page_end, output_text,
    render_tool_call_card, render_tool_call_group_card, render_turn_process_card,
    summarize_tool_call_group, summarize_turn_process, tool_header, tool_record_rail_severity,
    tool_sentence,
};

/// Left rail gutter geometry shared across C+A card layouts (`WO-021`).
pub const CARD_RAIL_GUTTER_WIDTH: f32 = 32.0;
pub const CARD_RAIL_LINE_LEFT: f32 = 15.5;
pub const CARD_RAIL_ROW_MIN_HEIGHT: f32 = 26.0;

/// Minimum body/button/badge font size in DIP enforced across all WO-209 cards.
pub const CARD_MIN_UI_FONT_PX: f32 = 15.0;
/// Minimum monospace code/Diff font size in DIP enforced across all WO-209 cards.
pub const CARD_MIN_CODE_FONT_PX: f32 = 13.0;

/// Resolves body/button/summary typography size clamped to `>= 15.0 px`.
pub fn card_ui_font_px(theme: &NshTheme) -> f32 {
    theme.typo.ui_size.max(CARD_MIN_UI_FONT_PX)
}

/// Resolves code/Diff typography size clamped to `>= 13.0 px`.
pub fn card_code_font_px(theme: &NshTheme) -> f32 {
    theme.typo.code_size.max(CARD_MIN_CODE_FONT_PX)
}

/// Visual severity of the connecting vertical rail line in C+A card layouts (`WO-021`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CardRailSeverity {
    Neutral,
    Warning,
    Error,
}

/// Maps a [`CardRailSeverity`] to its 1 DIP rail line color.
pub fn card_rail_line_color(severity: CardRailSeverity, theme: &NshTheme) -> Hsla {
    match severity {
        CardRailSeverity::Error => theme.signal_error.opacity(0.40),
        CardRailSeverity::Warning => theme.signal_pending.opacity(0.40),
        CardRailSeverity::Neutral => theme.line_strong,
    }
}

/// Computes the rail severity for an inline [`InteractionCard`].
pub fn interaction_rail_severity(card: &InteractionCard) -> CardRailSeverity {
    if card.is_pending() {
        CardRailSeverity::Warning
    } else if matches!(
        card.resolution,
        Some(InteractionResolution::Rejected { .. })
    ) {
        CardRailSeverity::Error
    } else {
        CardRailSeverity::Neutral
    }
}

/// Vector icon set rendered as inline `currentColor` SVGs tinted explicitly with `.text_color(...)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CardIcon {
    Check,
    X,
    ChevronRight,
    ChevronDown,
    ChevronUp,
    Circle,
    CircleDot,
    CircleCheck,
    CircleX,
    CircleAlert,
    Square,
    SquareCheck,
    ShieldAlert,
    ShieldCheck,
    ShieldX,
    FileDiff,
    FileText,
    Terminal,
    Pencil,
    Globe,
    Bot,
    Sparkles,
    Layers,
    Copy,
}

impl CardIcon {
    pub const fn markup(self) -> &'static str {
        match self {
            Self::Check => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M20 6 9 17l-5-5"/></svg>"#
            }
            Self::X => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M18 6 6 18"/><path d="m6 6 12 12"/></svg>"#
            }
            Self::ChevronRight => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m9 18 6-6-6-6"/></svg>"#
            }
            Self::ChevronDown => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m6 9 6 6 6-6"/></svg>"#
            }
            Self::ChevronUp => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m18 15-6-6-6 6"/></svg>"#
            }
            Self::Circle => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><circle cx="12" cy="12" r="9"/></svg>"#
            }
            Self::CircleDot => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><circle cx="12" cy="12" r="9"/><circle cx="12" cy="12" r="3" fill="currentColor"/></svg>"#
            }
            Self::CircleCheck => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="9"/><path d="m9 12 2 2 4-4"/></svg>"#
            }
            Self::CircleX => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="9"/><path d="m15 9-6 6"/><path d="m9 9 6 6"/></svg>"#
            }
            Self::CircleAlert => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="9"/><path d="M12 8v4"/><path d="M12 16h.01"/></svg>"#
            }
            Self::Square => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="16" height="16" x="4" y="4" rx="3"/></svg>"#
            }
            Self::SquareCheck => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="16" height="16" x="4" y="4" rx="3"/><path d="m9 12 2 2 4-4"/></svg>"#
            }
            Self::ShieldAlert => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3 4 7v6c0 5 3.5 7.5 8 9 4.5-1.5 8-4 8-9V7l-8-4Z"/><path d="M12 9v4"/><path d="M12 16h.01"/></svg>"#
            }
            Self::ShieldCheck => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3 4 7v6c0 5 3.5 7.5 8 9 4.5-1.5 8-4 8-9V7l-8-4Z"/><path d="m9 12 2 2 4-4"/></svg>"#
            }
            Self::ShieldX => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3 4 7v6c0 5 3.5 7.5 8 9 4.5-1.5 8-4 8-9V7l-8-4Z"/><path d="m14.5 9.5-5 5"/><path d="m9.5 9.5 5 5"/></svg>"#
            }
            Self::FileDiff => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8Z"/><path d="M9 10h6"/><path d="M12 7v6"/><path d="M9 17h6"/></svg>"#
            }
            Self::FileText => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8Z"/><path d="M14 2v6h6"/><path d="M16 13H8"/><path d="M16 17H8"/></svg>"#
            }
            Self::Terminal => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m4 17 6-6-6-6"/><path d="M12 19h8"/></svg>"#
            }
            Self::Pencil => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M17 3a2.85 2.83 0 1 1 4 4L7.5 20.5 2 22l1.5-5.5Z"/></svg>"#
            }
            Self::Globe => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="9"/><path d="M3 12h18"/><path d="M12 3a13 13 0 0 1 0 18"/><path d="M12 3a13 13 0 0 0 0 18"/></svg>"#
            }
            Self::Bot => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="16" height="12" x="4" y="8" rx="2"/><path d="M12 8V4"/><path d="M9 14h.01"/><path d="M15 14h.01"/></svg>"#
            }
            Self::Sparkles => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m12 3 1.9 5.1L19 10l-5.1 1.9L12 17l-1.9-5.1L5 10l5.1-1.9Z"/></svg>"#
            }
            Self::Layers => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m12 2 9 5-9 5-9-5Z"/><path d="m3 12 9 5 9-5"/><path d="m3 17 9 5 9-5"/></svg>"#
            }
            Self::Copy => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="12" height="12" x="8" y="8" rx="2"/><path d="M4 16V6a2 2 0 0 1 2-2h10"/></svg>"#
            }
        }
    }
}

/// Renders a theme-tinted inline SVG icon (every SVG in `features/cards` passes through here
/// and explicitly calls `.text_color(...)`).
pub fn render_card_svg(icon: CardIcon, size_px: f32, color: Hsla) -> AnyElement {
    svg(ImageSrc::svg_markup(icon.markup()))
        .size(px(size_px))
        .flex_shrink_0()
        .text_color(color)
        .into_element()
}

/// Renders the 32 DIP C+A left rail gutter hosting the semantic status icon and optional vertical track.
pub fn render_card_rail_gutter(
    icon: AnyElement,
    connect_top: bool,
    connect_bottom: bool,
    line_color: Hsla,
) -> AnyElement {
    view()
        .w(px(CARD_RAIL_GUTTER_WIDTH))
        .flex_shrink_0()
        .relative()
        .flex()
        .flex_col()
        .items_center()
        .when(connect_top, |el| {
            el.child(
                view()
                    .absolute()
                    .left(px(CARD_RAIL_LINE_LEFT))
                    .top(px(-2.))
                    .h(px(6.))
                    .w(px(1.))
                    .bg(line_color),
            )
        })
        .when(connect_bottom, |el| {
            el.child(
                view()
                    .absolute()
                    .left(px(CARD_RAIL_LINE_LEFT))
                    .top(px(22.))
                    .bottom(px(-2.))
                    .w(px(1.))
                    .bg(line_color),
            )
        })
        .child(
            view()
                .w_full()
                .h(px(CARD_RAIL_ROW_MIN_HEIGHT))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(icon),
        )
        .into_element()
}

/// Renders the continuous 1 DIP vertical guiding rail stem aligned to `x = 15.5`.
pub fn render_card_rail_stem(
    line_color: Hsla,
    extend_top: bool,
    extend_bottom: bool,
) -> AnyElement {
    view()
        .w(px(CARD_RAIL_GUTTER_WIDTH))
        .flex_shrink_0()
        .relative()
        .child(
            view()
                .absolute()
                .left(px(CARD_RAIL_LINE_LEFT))
                .top(if extend_top { px(-2.) } else { px(0.) })
                .bottom(if extend_bottom { px(-2.) } else { px(0.) })
                .w(px(1.))
                .bg(line_color),
        )
        .into_element()
}

/// Renders the immutable post-resolution audit strip beneath a resolved approval or question card.
pub fn render_resolution_audit_strip(
    theme: &NshTheme,
    summary: &str,
    positive: bool,
) -> AnyElement {
    let ui_px = card_ui_font_px(theme);
    let ui_lh = theme.typo.ui_line_height.max(ui_px + 5.0);
    let sig = theme.signal(if positive {
        SignalPriority::Success
    } else {
        SignalPriority::Idle
    });
    view()
        .w_full()
        .px(px(10.))
        .py(px(7.))
        .rounded(theme.r_control)
        .bg(sig.bg)
        .border_1()
        .border_color(sig.border)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.))
        .child(render_card_svg(
            if positive {
                CardIcon::CircleCheck
            } else {
                CardIcon::CircleX
            },
            14.0,
            sig.ink,
        ))
        .child(
            text(SharedString::from(summary.to_owned()))
                .flex_1()
                .min_w(px(0.))
                .text_size(px(ui_px))
                .line_height(px(ui_lh))
                .font_weight(FontWeight::MEDIUM)
                .text_color(sig.ink),
        )
        .into_element()
}

/// Emits a deduplicated Toast strictly through the shared global `store.toast` (`204`).
/// WO-209 NEVER mounts a separate global Toast layer.
pub fn push_card_toast(
    store: &UiStore,
    dedup_key: &str,
    tone: ToastTone,
    message: impl Into<String>,
) -> u64 {
    let id = store.toast.borrow_mut().show_deduped(
        dedup_key,
        tone,
        message,
        TOAST_DEFAULT_DURATION,
        Instant::now(),
    );
    store.schedule_toast_expiry(id, TOAST_DEFAULT_DURATION);
    let next = store.signals.toast_rev.get_untracked().saturating_add(1);
    store.signals.toast_rev.set(next);
    id
}

/// Copies `content` to the system clipboard (when running inside an OS engine) and shows a
/// deduplicated feedback Toast through `store.toast`.
pub fn copy_text_with_toast(store: &UiStore, dedup_key: &str, content: &str, toast_msg: &str) {
    if try_os().is_some() {
        let _ = set_clipboard_text(content.to_owned());
    }
    push_card_toast(store, dedup_key, ToastTone::Info, toast_msg);
}

/// Exact composite key isolating interaction submission state across local & multi-host remote
/// sessions even when two hosts share an identical `thread_id` (`F5` / `R2 §四`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct InteractionSubmissionKey {
    pub host_id: Option<String>,
    pub shared_workspace_id: Option<String>,
    pub thread_id: String,
    pub interaction_id: String,
}

impl InteractionSubmissionKey {
    pub fn from_target(target: &CardTargetContext, interaction_id: &str) -> Self {
        Self {
            host_id: target.host_id.clone(),
            shared_workspace_id: target.shared_workspace_id.clone(),
            thread_id: target.thread_id.clone(),
            interaction_id: interaction_id.to_owned(),
        }
    }

    pub fn to_shared_key(&self) -> SharedInteractionKey {
        SharedInteractionKey {
            host_id: self.host_id.clone(),
            shared_workspace_id: self.shared_workspace_id.clone(),
            thread_id: self.thread_id.clone(),
            interaction_id: self.interaction_id.clone(),
        }
    }
}

/// Distinguishes approval vs question in-flight submissions for scoped error recovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmissionKind {
    Approval,
    Question,
}

/// Local anti-double-submit lifecycle for one interaction card (`F5` / `R4`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SubmissionStatus {
    #[default]
    Idle,
    /// Accepted by UI intent bus and awaiting one-shot Core receipt; duplicate clicks are ignored.
    Submitting,
    /// Confirmed resolved by Core receipt; terminal immutable state.
    Settled,
    /// Rejected or failed; unlocks controls so the user can retry explicitly.
    Failed(String),
}

/// Outcome of attempting to submit an approval or question card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitAttempt {
    Dispatched,
    AlreadyInFlight,
    AlreadyResolved,
    InvalidPayload,
    FailedImmediate,
}

#[derive(Debug, Clone)]
struct SubmissionRecord {
    kind: SubmissionKind,
    status: SubmissionStatus,
}

/// Maximum number of submission records (including `Settled` tombstones) kept per `UiStore`
/// before evicting the oldest non-`Submitting` entry (`P2-4`).
pub const MAX_CARD_SUBMISSION_RECORDS: usize = 512;
/// Maximum number of per-card UI cache entries (`diff_full_expanded`, `tool_expanded`,
/// `tool_output_budgets`) kept per `UiStore` before deterministic FIFO eviction (`P2-4`).
pub const MAX_CARD_UI_CACHE_ENTRIES: usize = 1024;

/// Scoped per-`UiStore` local state for WO-209 cards (submissions, notes, question drafts,
/// diff full-expand toggles, tool-call expand toggles, output budgets).
pub struct CardDomainStore {
    pub rev: Signal<u64>,
    store: Weak<UiStore>,
    submissions: RefCell<BTreeMap<InteractionSubmissionKey, SubmissionRecord>>,
    submission_order: RefCell<VecDeque<InteractionSubmissionKey>>,
    approval_notes: RefCell<BTreeMap<InteractionSubmissionKey, String>>,
    question_drafts: RefCell<BTreeMap<InteractionSubmissionKey, QuestionCardDraft>>,
    diff_full_expanded: RefCell<BTreeSet<String>>,
    diff_full_expanded_order: RefCell<VecDeque<String>>,
    tool_expanded: RefCell<BTreeMap<String, bool>>,
    tool_expanded_order: RefCell<VecDeque<String>>,
    tool_output_budgets: RefCell<BTreeMap<String, usize>>,
    tool_output_budgets_order: RefCell<VecDeque<String>>,
}

impl CardDomainStore {
    fn new(store: Weak<UiStore>) -> Self {
        Self {
            rev: signal(0),
            store,
            submissions: RefCell::new(BTreeMap::new()),
            submission_order: RefCell::new(VecDeque::new()),
            approval_notes: RefCell::new(BTreeMap::new()),
            question_drafts: RefCell::new(BTreeMap::new()),
            diff_full_expanded: RefCell::new(BTreeSet::new()),
            diff_full_expanded_order: RefCell::new(VecDeque::new()),
            tool_expanded: RefCell::new(BTreeMap::new()),
            tool_expanded_order: RefCell::new(VecDeque::new()),
            tool_output_budgets: RefCell::new(BTreeMap::new()),
            tool_output_budgets_order: RefCell::new(VecDeque::new()),
        }
    }

    fn bump(&self) {
        let next = self.rev.get_untracked().saturating_add(1);
        self.rev.set(next);
    }

    fn prune_submissions_if_needed(
        map: &mut BTreeMap<InteractionSubmissionKey, SubmissionRecord>,
        order: &mut VecDeque<InteractionSubmissionKey>,
    ) {
        while map.len() > MAX_CARD_SUBMISSION_RECORDS {
            // Evict the oldest entry that is NOT actively `Submitting` (Settled/Failed tombstones
            // first) so live in-flight submission locks are never lost under long-session load.
            let Some(pos) = order.iter().position(|k| {
                map.get(k)
                    .is_some_and(|rec| !matches!(rec.status, SubmissionStatus::Submitting))
            }) else {
                break;
            };
            if let Some(evicted) = order.remove(pos) {
                map.remove(&evicted);
            }
        }
    }

    pub fn submission_status(&self, key: &InteractionSubmissionKey) -> SubmissionStatus {
        self.submissions
            .borrow()
            .get(key)
            .map(|r| r.status.clone())
            .unwrap_or(SubmissionStatus::Idle)
    }

    pub fn submission_count(&self) -> usize {
        self.submissions.borrow().len()
    }

    pub fn diff_full_expanded_count(&self) -> usize {
        self.diff_full_expanded.borrow().len()
    }

    pub fn tool_expanded_count(&self) -> usize {
        self.tool_expanded.borrow().len()
    }

    pub fn tool_output_budget_count(&self) -> usize {
        self.tool_output_budgets.borrow().len()
    }

    /// Transitions `Idle | Failed -> Submitting`. Returns `false` if already `Submitting` or `Settled`.
    pub fn begin_submission(&self, key: InteractionSubmissionKey, kind: SubmissionKind) -> bool {
        let mut map = self.submissions.borrow_mut();
        if let Some(existing) = map.get(&key)
            && matches!(
                existing.status,
                SubmissionStatus::Submitting | SubmissionStatus::Settled
            )
        {
            return false;
        }
        let mut order = self.submission_order.borrow_mut();
        let is_new = !map.contains_key(&key);
        map.insert(
            key.clone(),
            SubmissionRecord {
                kind,
                status: SubmissionStatus::Submitting,
            },
        );
        if is_new {
            order.push_back(key);
        }
        Self::prune_submissions_if_needed(&mut map, &mut order);
        drop(order);
        drop(map);
        self.bump();
        true
    }

    /// Transitions matching interaction(s) to terminal `Settled` and clears draft buffers.
    ///
    /// Matches full `(host_id, shared_workspace_id, thread_id, interaction_id)` when
    /// `shared_workspace_id` is provided (`P2-3`). When `shared_workspace_id` is `None`:
    /// - Local (`host_id.is_none()`): strictly matches `k.shared_workspace_id.is_none()`.
    /// - Remote (`host_id.is_some()`): matches keys with `k.shared_workspace_id.is_none()`, or
    ///   uniquely settles the single matching `(host_id, thread_id, interaction_id)` entry
    ///   without cross-settling distinct workspaces.
    pub fn settle_interaction(
        &self,
        host_id: Option<&str>,
        shared_workspace_id: Option<&str>,
        thread_id: &str,
        interaction_id: &str,
    ) -> bool {
        let mut changed = false;
        let matched_keys: Vec<InteractionSubmissionKey> = {
            let mut map = self.submissions.borrow_mut();
            let base_matches: Vec<InteractionSubmissionKey> = map
                .keys()
                .filter(|k| {
                    k.host_id.as_deref() == host_id
                        && k.thread_id == thread_id
                        && k.interaction_id == interaction_id
                })
                .cloned()
                .collect();
            let target_keys: Vec<InteractionSubmissionKey> = match shared_workspace_id {
                Some(sw) => base_matches
                    .into_iter()
                    .filter(|k| k.shared_workspace_id.as_deref() == Some(sw))
                    .collect(),
                None if host_id.is_none() => base_matches
                    .into_iter()
                    .filter(|k| k.shared_workspace_id.is_none())
                    .collect(),
                None => {
                    let none_ws: Vec<InteractionSubmissionKey> = base_matches
                        .iter()
                        .filter(|k| k.shared_workspace_id.is_none())
                        .cloned()
                        .collect();
                    if !none_ws.is_empty() {
                        none_ws
                    } else if base_matches.len() == 1 {
                        base_matches
                    } else {
                        Vec::new()
                    }
                }
            };
            for k in &target_keys {
                if let Some(rec) = map.get_mut(k)
                    && rec.status != SubmissionStatus::Settled
                {
                    rec.status = SubmissionStatus::Settled;
                    changed = true;
                }
            }
            let mut order = self.submission_order.borrow_mut();
            Self::prune_submissions_if_needed(&mut map, &mut order);
            target_keys
        };
        let key_matches_cleanup = |k: &InteractionSubmissionKey| -> bool {
            if !matched_keys.is_empty() {
                return matched_keys.contains(k);
            }
            k.host_id.as_deref() == host_id
                && k.thread_id == thread_id
                && k.interaction_id == interaction_id
                && match shared_workspace_id {
                    Some(sw) => k.shared_workspace_id.as_deref() == Some(sw),
                    None => k.shared_workspace_id.is_none(),
                }
        };
        {
            let mut notes = self.approval_notes.borrow_mut();
            let before = notes.len();
            notes.retain(|k, _| !key_matches_cleanup(k));
            changed |= notes.len() != before;
        }
        {
            let mut drafts = self.question_drafts.borrow_mut();
            let before = drafts.len();
            drafts.retain(|k, _| !key_matches_cleanup(k));
            changed |= drafts.len() != before;
        }
        if let Some(ui) = self.store.upgrade() {
            for k in &matched_keys {
                let _ = ui.clear_interaction_submission(&k.to_shared_key());
            }
            let _ = ui.clear_interaction_submissions_matching(
                host_id,
                shared_workspace_id,
                thread_id,
                interaction_id,
            );
        }
        if changed {
            self.bump();
        }
        changed
    }

    /// Transitions a specific submission from `Submitting` to `Failed(reason)` so retry is enabled.
    pub fn fail_submission(&self, key: &InteractionSubmissionKey, reason: String) -> bool {
        let mut changed = false;
        {
            let mut map = self.submissions.borrow_mut();
            if let Some(rec) = map.get_mut(key)
                && matches!(rec.status, SubmissionStatus::Submitting)
            {
                rec.status = SubmissionStatus::Failed(reason.clone());
                changed = true;
            }
        }
        if let Some(ui) = self.store.upgrade() {
            let _ = ui.fail_interaction_submission(&key.to_shared_key(), reason);
        }
        if changed {
            self.bump();
        }
        changed
    }

    /// Reconciles a local `Submitting` entry to `Failed(reason)` when the parent `UiStore`
    /// shared lock has already transitioned out of `InFlight` (e.g. async disconnect, backpressure
    /// exhaustion, or manual cancellation) without mutating `UiStore` (`P1-A`).
    pub fn reconcile_failed_from_shared(
        &self,
        key: &InteractionSubmissionKey,
        reason: String,
    ) -> bool {
        let mut changed = false;
        {
            let mut map = self.submissions.borrow_mut();
            if let Some(rec) = map.get_mut(key)
                && matches!(rec.status, SubmissionStatus::Submitting)
            {
                rec.status = SubmissionStatus::Failed(reason);
                changed = true;
            }
        }
        if changed {
            self.bump();
        }
        changed
    }

    /// Handles `CoreEvent::Error { operation, message }` (`B03`):
    /// - For `SubmissionKind::Approval` (`ResolveApproval*` and approval-kind
    ///   `ResolveRemoteInteraction`): NEVER independently guesses candidates or mutates
    ///   `ui.shared_interaction_submissions` (sole attribution lives in `bridge::reducer`);
    ///   strictly mirrors `SharedSubmissionState::Failed(msg)` written by parent reducer.
    /// - For `SubmissionKind::Question` (`ResolveQuestion*`, `CancelQuestion`, and question-kind
    ///   `ResolveRemoteInteraction`): retains fail-closed single-candidate unlock without touching
    ///   approval locks in `ui.shared_interaction_submissions`.
    pub fn handle_core_error(&self, ui: &UiStore, operation: &str, message: &str) -> usize {
        let (base_op, target_arg) = parse_operation_and_target(operation);
        let mut unlocked = 0usize;
        {
            let mut map = self.submissions.borrow_mut();
            match base_op {
                "ResolveApproval" | "ResolveApprovalForSession" => {
                    for (k, rec) in map.iter_mut() {
                        if k.host_id.is_none()
                            && rec.kind == SubmissionKind::Approval
                            && matches!(rec.status, SubmissionStatus::Submitting)
                            && let Some(SharedSubmissionState::Failed(reason)) =
                                ui.interaction_submission_state(&k.to_shared_key())
                        {
                            rec.status = SubmissionStatus::Failed(reason);
                            unlocked += 1;
                        }
                    }
                }
                "ResolveQuestion" | "ResolveMultiQuestion" | "CancelQuestion" => {
                    let candidates: Vec<InteractionSubmissionKey> = map
                        .iter()
                        .filter(|(k, rec)| {
                            k.host_id.is_none()
                                && rec.kind == SubmissionKind::Question
                                && matches!(rec.status, SubmissionStatus::Submitting)
                        })
                        .map(|(k, _)| k.clone())
                        .collect();
                    if candidates.len() == 1
                        && let Some(rec) = map.get_mut(&candidates[0])
                    {
                        rec.status = SubmissionStatus::Failed(message.to_owned());
                        unlocked = 1;
                    }
                }
                "ResolveRemoteInteraction" => {
                    // 1. Approvals: strictly mirror parent reducer attribution without guessing.
                    for (k, rec) in map.iter_mut() {
                        if k.host_id.is_some()
                            && rec.kind == SubmissionKind::Approval
                            && matches!(rec.status, SubmissionStatus::Submitting)
                            && let Some(SharedSubmissionState::Failed(reason)) =
                                ui.interaction_submission_state(&k.to_shared_key())
                        {
                            rec.status = SubmissionStatus::Failed(reason);
                            unlocked += 1;
                        }
                    }
                    // 2. Questions: fail-closed single-candidate unlock scoped by `(host, thread)`
                    //    without touching approval locks in `ui.shared_interaction_submissions`.
                    if let Some((err_host, err_tid)) = target_arg
                        .and_then(|arg| arg.split_once('/'))
                        .filter(|(h, t)| !h.trim().is_empty() && !t.trim().is_empty())
                    {
                        let q_candidates: Vec<InteractionSubmissionKey> = map
                            .iter()
                            .filter(|(k, rec)| {
                                rec.kind == SubmissionKind::Question
                                    && matches!(rec.status, SubmissionStatus::Submitting)
                                    && k.host_id.as_deref() == Some(err_host)
                                    && k.thread_id == err_tid
                            })
                            .map(|(k, _)| k.clone())
                            .collect();
                        if q_candidates.len() == 1
                            && let Some(rec) = map.get_mut(&q_candidates[0])
                        {
                            rec.status = SubmissionStatus::Failed(message.to_owned());
                            unlocked += 1;
                        }
                    }
                }
                _ => {}
            }
        }
        if unlocked > 0 {
            self.bump();
            push_card_toast(
                ui,
                &format!("card-submit-err:{operation}"),
                ToastTone::Error,
                format!("交互提交失败，请重试：{message}"),
            );
        }
        unlocked
    }

    pub fn approval_note(&self, key: &InteractionSubmissionKey) -> String {
        self.approval_notes
            .borrow()
            .get(key)
            .cloned()
            .unwrap_or_default()
    }

    pub fn set_approval_note(&self, key: InteractionSubmissionKey, note: String) {
        self.approval_notes.borrow_mut().insert(key, note);
        self.bump();
    }

    pub fn question_draft(
        &self,
        key: &InteractionSubmissionKey,
        detail: &QuestionDetail,
    ) -> QuestionCardDraft {
        let mut drafts = self.question_drafts.borrow_mut();
        drafts
            .entry(key.clone())
            .or_insert_with(|| QuestionCardDraft::from_detail(detail))
            .clone()
    }

    pub fn toggle_question_option(
        &self,
        key: InteractionSubmissionKey,
        detail: &QuestionDetail,
        prompt_index: Option<usize>,
        option_id: &str,
    ) -> bool {
        let changed = {
            let mut drafts = self.question_drafts.borrow_mut();
            let draft = drafts
                .entry(key)
                .or_insert_with(|| QuestionCardDraft::from_detail(detail));
            draft.toggle_option(detail, prompt_index, option_id)
        };
        if changed {
            self.bump();
        }
        changed
    }

    pub fn set_question_free_text(
        &self,
        key: InteractionSubmissionKey,
        detail: &QuestionDetail,
        prompt_index: Option<usize>,
        value: String,
    ) -> bool {
        let changed = {
            let mut drafts = self.question_drafts.borrow_mut();
            let draft = drafts
                .entry(key)
                .or_insert_with(|| QuestionCardDraft::from_detail(detail));
            draft.set_free_text(detail, prompt_index, value)
        };
        if changed {
            self.bump();
        }
        changed
    }

    pub fn is_diff_full_expanded(&self, key: &str) -> bool {
        self.diff_full_expanded.borrow().contains(key)
    }

    pub fn toggle_diff_full_expanded(&self, key: &str) -> bool {
        let expanded = {
            let mut set = self.diff_full_expanded.borrow_mut();
            let mut order = self.diff_full_expanded_order.borrow_mut();
            if set.contains(key) {
                set.remove(key);
                order.retain(|k| k != key);
                false
            } else {
                let owned = key.to_owned();
                set.insert(owned.clone());
                order.push_back(owned);
                while set.len() > MAX_CARD_UI_CACHE_ENTRIES {
                    if let Some(oldest) = order.pop_front() {
                        set.remove(&oldest);
                    } else {
                        break;
                    }
                }
                true
            }
        };
        self.bump();
        expanded
    }

    pub fn is_tool_expanded(&self, key: &str, default_expanded: bool) -> bool {
        self.tool_expanded
            .borrow()
            .get(key)
            .copied()
            .unwrap_or(default_expanded)
    }

    pub fn toggle_tool_expanded(&self, key: &str, default_expanded: bool) -> bool {
        let next = {
            let mut map = self.tool_expanded.borrow_mut();
            let mut order = self.tool_expanded_order.borrow_mut();
            let current = map.get(key).copied().unwrap_or(default_expanded);
            let next = !current;
            let is_new = !map.contains_key(key);
            let owned = key.to_owned();
            map.insert(owned.clone(), next);
            if is_new {
                order.push_back(owned);
                while map.len() > MAX_CARD_UI_CACHE_ENTRIES {
                    if let Some(oldest) = order.pop_front() {
                        map.remove(&oldest);
                    } else {
                        break;
                    }
                }
            }
            next
        };
        self.bump();
        next
    }

    pub fn tool_output_budget(&self, key: &str) -> usize {
        self.tool_output_budgets
            .borrow()
            .get(key)
            .copied()
            .unwrap_or(0)
    }

    pub fn set_tool_output_budget(&self, key: &str, budget: usize) {
        {
            let mut map = self.tool_output_budgets.borrow_mut();
            let mut order = self.tool_output_budgets_order.borrow_mut();
            let is_new = !map.contains_key(key);
            let owned = key.to_owned();
            map.insert(owned.clone(), budget);
            if is_new {
                order.push_back(owned);
                while map.len() > MAX_CARD_UI_CACHE_ENTRIES {
                    if let Some(oldest) = order.pop_front() {
                        map.remove(&oldest);
                    } else {
                        break;
                    }
                }
            }
        }
        self.bump();
    }
}

fn parse_operation_and_target(operation: &str) -> (&str, Option<&str>) {
    if let Some((op, rest)) = operation.split_once('(')
        && let Some(arg) = rest.strip_suffix(')')
    {
        return (op.trim(), Some(arg.trim()));
    }
    (operation.trim(), None)
}

thread_local! {
    static CARD_DOMAIN_STORES: RefCell<Vec<(Weak<UiStore>, Rc<CardDomainStore>)>> =
        const { RefCell::new(Vec::new()) };
}

/// Looks up (or lazily allocates) the [`CardDomainStore`] bound to this exact `Rc<UiStore>`
/// instance while pruning dropped stores so unit tests stay 100% isolated and leak-free.
pub fn card_domain_store(store: &Rc<UiStore>) -> Rc<CardDomainStore> {
    CARD_DOMAIN_STORES.with(|cell| {
        let mut list = cell.borrow_mut();
        list.retain(|(weak, _)| weak.strong_count() > 0);
        if let Some((_, existing)) = list
            .iter()
            .find(|(weak, _)| weak.as_ptr() == Rc::as_ptr(store))
        {
            return Rc::clone(existing);
        }
        let created = Rc::new(CardDomainStore::new(Rc::downgrade(store)));
        list.push((Rc::downgrade(store), Rc::clone(&created)));
        created
    })
}

/// Resolves the authoritative [`HarnessKind`] for `target` strictly by `(target.host_id,
/// target.shared_workspace_id, target.thread_id)` without consulting any active-thread pointer.
///
/// Returns `None` when the target thread is not present in authoritative model metadata so
/// approval UI fails closed and hides Codex-only session-allow controls (`P2-1`).
pub fn resolve_target_harness(store: &UiStore, target: &CardTargetContext) -> Option<HarnessKind> {
    let model = store.model.borrow();
    if let Some(ref host_id) = target.host_id {
        if let Some(host_state) = model.remote_host_states.get(host_id) {
            if let Some(ref sw) = target.shared_workspace_id
                && let Some(summary) = host_state
                    .threads
                    .iter()
                    .find(|t| t.thread_id == target.thread_id && t.shared_workspace_id == *sw)
            {
                return Some(summary.harness);
            }
            if target.shared_workspace_id.is_none()
                && let Some(summary) = host_state
                    .threads
                    .iter()
                    .find(|t| t.thread_id == target.thread_id)
            {
                return Some(summary.harness);
            }
        }
        if let Some(cached) = model
            .pinned_remote_thread_cache
            .get(&(host_id.clone(), target.thread_id.clone()))
            && target
                .shared_workspace_id
                .as_deref()
                .is_none_or(|sw| cached.shared_workspace_id == sw)
        {
            return Some(cached.harness);
        }
        return None;
    }
    model
        .threads
        .iter()
        .find(|t| t.id == target.thread_id)
        .or_else(|| {
            model
                .viewing_archived_thread
                .as_ref()
                .filter(|t| t.id == target.thread_id)
        })
        .map(|thread| thread.harness)
}

fn resolve_unique_remote_workspace_id(
    store: &UiStore,
    host_id: &str,
    thread_id: &str,
) -> Option<String> {
    let model = store.model.borrow();
    if let Some(host_state) = model.remote_host_states.get(host_id) {
        let mut matches = host_state
            .threads
            .iter()
            .filter(|t| t.thread_id == thread_id)
            .map(|t| t.shared_workspace_id.as_str());
        if let Some(first) = matches.next()
            && matches.all(|other| other == first)
            && !first.is_empty()
        {
            return Some(first.to_owned());
        }
    }
    model
        .pinned_remote_thread_cache
        .get(&(host_id.to_owned(), thread_id.to_owned()))
        .map(|s| s.shared_workspace_id.clone())
        .filter(|s| !s.is_empty())
}

/// Resolves a readable remote host label for `target.host_id` strictly from `paired_peers`.
pub fn resolve_remote_host_label(store: &UiStore, target: &CardTargetContext) -> Option<String> {
    let host_id = target.host_id.as_deref()?;
    let model = store.model.borrow();
    let label = model
        .paired_peers
        .iter()
        .find(|peer| peer.host_id == host_id)
        .map(|peer| peer.display_name.trim())
        .filter(|name| !name.is_empty())
        .unwrap_or(host_id);
    Some(label.to_owned())
}

/// One-time root installation hook for WO-209.
///
/// Registers the read-only `CoreEvent` observer that settles in-flight interaction submissions
/// on `InteractionResolved` / `RemoteInteractionResolved` and unlocks retry on scoped `Error`s
/// (never auto-replaying on reconnect, recovery, or thread switch).
pub fn install(cx: &FeatureCtx) {
    let domain = card_domain_store(&cx.store);
    cx.register_event_observer("wo-209-cards", move |ui, event| match event {
        CoreEvent::InteractionResolved {
            updated_thread,
            interaction_id,
            ..
        } => {
            domain.settle_interaction(None, None, &updated_thread.id, interaction_id);
            let _ = ui.clear_interaction_submissions_matching(
                None,
                None,
                &updated_thread.id,
                interaction_id,
            );
        }
        CoreEvent::RemoteInteractionResolved {
            host_id,
            thread_id,
            interaction_id,
            ..
        } => {
            let shared_ws = resolve_unique_remote_workspace_id(ui, host_id, thread_id);
            domain.settle_interaction(
                Some(host_id.as_str()),
                shared_ws.as_deref(),
                thread_id,
                interaction_id,
            );
            let _ = ui.clear_interaction_submissions_matching(
                Some(host_id.as_str()),
                shared_ws.as_deref(),
                thread_id,
                interaction_id,
            );
        }
        CoreEvent::Error { operation, message } => {
            // B03: parent `bridge::reducer` is the sole attribution writer for shared approval
            // locks; card observer strictly mirrors approval failures and handles Question cards.
            let _ = domain.handle_core_error(ui, operation, message);
        }
        _ => {}
    });
}

fn render_interaction_card_view(
    cx: &FeatureCtx,
    theme: &NshTheme,
    target: &CardTargetContext,
    card: &InteractionCard,
) -> AnyElement {
    let resolved = card.is_resolved();
    let severity = interaction_rail_severity(card);
    let line_color = card_rail_line_color(severity, theme);
    let pending_sig = theme.signal(SignalPriority::Pending);
    let success_sig = theme.signal(SignalPriority::Success);
    let ui_px = card_ui_font_px(theme);
    let ui_lh = theme.typo.ui_line_height.max(ui_px + 5.0);

    let harness = resolve_target_harness(&cx.store, target);
    let remote_host_label = resolve_remote_host_label(&cx.store, target);
    let is_focused =
        cx.store.model.borrow().focused_interaction_id.as_deref() == Some(card.id.as_str());

    let (header_icon, icon_color, badge_color, badge_label): (CardIcon, Hsla, Hsla, String) =
        match (&card.payload, &card.resolution) {
            (InteractionPayload::Approval(detail), None) => (
                CardIcon::ShieldAlert,
                theme.signal_pending,
                pending_sig.ink,
                detail.target.label().to_owned(),
            ),
            (InteractionPayload::Question(detail), None) => (
                CardIcon::CircleAlert,
                theme.signal_pending,
                pending_sig.ink,
                if detail.has_structured_prompts() {
                    format!("待提问 · {} 题", detail.prompts.len())
                } else if detail.multiline {
                    "待提问 · 编辑".to_owned()
                } else if detail.options.is_empty() {
                    "待提问 · 输入".to_owned()
                } else if detail.multi_select {
                    "待提问 · 多选".to_owned()
                } else {
                    "待提问 · 单选".to_owned()
                },
            ),
            (_, Some(res)) if res.is_positive() => (
                CardIcon::ShieldCheck,
                theme.signal_success,
                success_sig.ink,
                res.badge().to_owned(),
            ),
            (_, Some(res @ InteractionResolution::Rejected { .. })) => (
                CardIcon::ShieldX,
                theme.signal_error,
                theme.signal_error_ink,
                res.badge().to_owned(),
            ),
            (_, Some(res)) => (
                CardIcon::ShieldX,
                theme.signal_idle,
                theme.text_muted,
                res.badge().to_owned(),
            ),
        };

    let gutter_icon = render_card_svg(header_icon, 15.0, icon_color);
    let body_el = match &card.payload {
        InteractionPayload::Approval(detail) => approval::render_approval_body(
            cx,
            theme,
            target,
            harness,
            card,
            detail,
            remote_host_label.as_deref(),
        ),
        InteractionPayload::Question(detail) => {
            question::render_question_body(cx, theme, target, card, detail)
        }
    };

    view()
        .test_id(&format!("interaction-card-{}", card.id))
        .w_full()
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(
            view()
                .w_full()
                .flex()
                .flex_row()
                .items_stretch()
                .child(render_card_rail_gutter(
                    gutter_icon,
                    false,
                    true,
                    line_color,
                ))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.))
                        .min_h(px(CARD_RAIL_ROW_MIN_HEIGHT))
                        .flex()
                        .flex_col()
                        .justify_center()
                        .gap(px(2.))
                        .child(
                            view()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    text(SharedString::from(badge_label))
                                        .text_size(px(ui_px))
                                        .line_height(px(ui_lh))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(badge_color)
                                        .flex_shrink_0(),
                                )
                                .child(
                                    text(SharedString::from(card.title.clone()))
                                        .flex_1()
                                        .min_w(px(0.))
                                        .text_size(px(ui_px))
                                        .line_height(px(ui_lh))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.text),
                                )
                                .when_some(remote_host_label, |row, host_label| {
                                    row.child(
                                        text(SharedString::from(format!("@{host_label}")))
                                            .text_size(px(ui_px))
                                            .line_height(px(ui_lh))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.text_faint)
                                            .flex_shrink_0(),
                                    )
                                })
                                .when(!resolved && is_focused, |row| {
                                    row.child(
                                        view()
                                            .px(px(8.))
                                            .min_h(px(24.))
                                            .rounded(theme.r_chip)
                                            .bg(pending_sig.bg)
                                            .border_1()
                                            .border_color(pending_sig.border)
                                            .flex()
                                            .items_center()
                                            .flex_shrink_0()
                                            .child(
                                                text("已从收件箱定位")
                                                    .text_size(px(ui_px))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(pending_sig.ink),
                                            ),
                                    )
                                }),
                        ),
                ),
        )
        .child(
            view()
                .w_full()
                .flex()
                .flex_row()
                .items_stretch()
                .child(render_card_rail_stem(line_color, true, false))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.))
                        .pt(px(4.))
                        .pb(px(4.))
                        .when(!resolved && is_focused, |el| {
                            el.px(px(10.))
                                .py(px(8.))
                                .rounded(theme.r_control)
                                .bg(pending_sig.bg)
                                .border_1()
                                .border_color(pending_sig.dot)
                        })
                        .child(body_el),
                ),
        )
        .into_element()
}

struct NshCardRenderPort;

impl CardRenderPort for NshCardRenderPort {
    fn render_interaction_card(
        &self,
        cx: &FeatureCtx,
        target: &CardTargetContext,
        card: &InteractionCard,
    ) -> AnyElement {
        let cx_dyn = cx.clone();
        let target_dyn = target.clone();
        let card_dyn = card.clone();
        let domain = card_domain_store(&cx.store);

        dynamic(move || {
            let _ = domain.rev.get();
            let _ = cx_dyn.store.signals.transient_rev.get();
            let _ = cx_dyn.store.signals.theme_mode.get();
            let theme = current_theme();
            render_interaction_card_view(&cx_dyn, &theme, &target_dyn, &card_dyn)
        })
    }

    fn render_transcript_card(
        &self,
        cx: &FeatureCtx,
        target: &CardTargetContext,
        item: &TranscriptItem,
    ) -> Option<AnyElement> {
        match item {
            TranscriptItem::Interaction { card, .. } => {
                Some(self.render_interaction_card(cx, target, card))
            }
            TranscriptItem::ToolCall(record) => {
                let cx_dyn = cx.clone();
                let target_dyn = target.clone();
                let record_dyn = record.clone();
                let domain = card_domain_store(&cx.store);
                Some(dynamic(move || {
                    let _ = domain.rev.get();
                    let _ = cx_dyn.store.signals.theme_mode.get();
                    let theme = current_theme();
                    render_tool_call_card(&cx_dyn, &theme, &target_dyn, &record_dyn, false)
                }))
            }
            TranscriptItem::UserMessage { .. }
            | TranscriptItem::AssistantMessage { .. }
            | TranscriptItem::SystemNotice { .. } => None,
        }
    }
}

/// Returns WO-209's production [`CardRenderPort`] implementation.
pub fn card_render_port() -> Rc<dyn CardRenderPort> {
    Rc::new(NshCardRenderPort)
}
